//! Sign-in and client for T3 Code's native surface (WebSocket RPC).
//!
//! Sign-in (upstream `packages/client-runtime/src/authorization/remote.ts`,
//! `bootstrapRemoteBearerSession`): a one-time pairing token is exchanged at `/oauth/token`
//! (`grant_type` token exchange, `subject_token_type`
//! `urn:t3:params:oauth:token-type:environment-bootstrap`) for a bearer. Each socket then needs a
//! short-lived ticket from `POST /api/auth/websocket-ticket` and opens
//! `/ws?orchestrationProtocol=2&wsTicket=...`. Pairing tokens come from `t3 auth pairing create` or
//! Settings -> Sharing & access in T3 Code.

use std::pin::Pin;
use std::task::{Context, Poll};

use chrono::{SecondsFormat, Utc};
use futures_util::Stream;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::header::AUTHORIZATION;
use reqwest::{Client, StatusCode};
use secrecy::SecretString;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::models::{
    Actor, ApprovalDecision, CreationSource, HandoffOption, LinkedEnvironment, PeerLink,
    PeerLinkRemoved, ShellStreamItem, ThreadGroup, ThreadHandoff, ThreadStreamItem,
    parse_shell_stream_item, parse_stream_item,
};
use super::rpc::{RpcSocket, RpcStream};
use crate::auth::{DEFAULT_CLIENT_NAME, check_environment, descriptor, send};
use crate::error::{Error, Result, prefix};
use crate::http;
use crate::json;
use crate::models::auth::{
    InteractionMode, McpAccess, NativeTokenResult, RuntimeMode, T3NativeCredentials, expiry,
};
use crate::models::tools::ModelSelection;

/// `ORCHESTRATION_PROTOCOL_VERSION` (upstream `packages/contracts/src/environment.ts`).
pub const ORCHESTRATION_PROTOCOL: u32 = 2;

const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const BOOTSTRAP_TOKEN: &str = "urn:t3:params:oauth:token-type:environment-bootstrap";
const ACCESS_TOKEN: &str = "urn:ietf:params:oauth:token-type:access_token";

/// Everything but RFC 3986 unreserved characters.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// How to sign in, for [`sign_in_native_with`].
#[derive(Debug, Clone)]
pub struct NativeSignInOptions {
    /// Client name shown in T3 Code under Settings -> Sharing & access.
    pub label: String,
    /// Scopes to ask for, at most those of the pairing token; all of them when empty.
    pub scopes: Vec<String>,
    /// Client to reuse; a short-lived one is created otherwise.
    pub http_client: Option<Client>,
}

impl Default for NativeSignInOptions {
    fn default() -> Self {
        Self {
            label: DEFAULT_CLIENT_NAME.to_owned(),
            scopes: Vec::new(),
            http_client: None,
        }
    }
}

/// Exchange a one-time pairing token for a native bearer with all its scopes.
///
/// # Errors
///
/// As [`sign_in_native_with`].
pub async fn sign_in_native(base_url: &str, pairing_token: &str) -> Result<T3NativeCredentials> {
    sign_in_native_with(base_url, pairing_token, NativeSignInOptions::default()).await
}

/// Exchange a one-time pairing token (its credential) for a native bearer.
///
/// # Errors
///
/// - [`Error::Auth`]: the pairing token was refused (used, expired or revoked).
/// - [`Error::Connection`]: the environment could not be reached.
pub async fn sign_in_native_with(
    base_url: &str,
    pairing_token: &str,
    options: NativeSignInOptions,
) -> Result<T3NativeCredentials> {
    let origin = http::origin(base_url);
    let client = options.http_client.map_or_else(http::client, Ok)?;
    let environment = descriptor(&client, &origin).await?;
    let scope = options.scopes.join(" ");
    let mut form = vec![
        ("grant_type", TOKEN_EXCHANGE),
        ("subject_token", pairing_token.trim()),
        ("subject_token_type", BOOTSTRAP_TOKEN),
        ("requested_token_type", ACCESS_TOKEN),
        ("client_label", &options.label),
        ("client_device_type", "bot"),
    ];
    if !scope.is_empty() {
        form.push(("scope", &scope));
    }
    let url = format!("{origin}/oauth/token");
    let answer = send(client.post(&url).form(&form), "native sign-in", &url).await?;
    match answer.status {
        StatusCode::OK => {}
        StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED => {
            let detail = answer.text();
            return Err(Error::Auth(format!(
                "the pairing token was refused: {}",
                prefix(&detail, 300)
            )));
        }
        _ => return Err(answer.unexpected("native sign-in failed")),
    }
    let token: NativeTokenResult = json::decode_auth(&answer.body, "native sign-in", &answer.url)?;
    Ok(T3NativeCredentials {
        base_url: origin,
        access_token: token.access_token,
        expires_at: expiry(token.expires_in),
        scopes: token.scope.split_whitespace().map(str::to_owned).collect(),
        environment_id: Some(environment.environment_id),
    })
}

/// The URL of a new socket, with a fresh one-time ticket.
///
/// # Errors
///
/// - [`Error::Auth`]: the bearer was refused (revoked, expired, or an MCP token).
/// - [`Error::Connection`]: the environment could not be reached.
pub async fn websocket_url(base_url: &str, access_token: &SecretString) -> Result<String> {
    ticket_url(&http::client()?, &http::origin(base_url), access_token).await
}

async fn ticket_url(client: &Client, origin: &str, access_token: &SecretString) -> Result<String> {
    #[derive(Deserialize)]
    struct Ticket {
        ticket: String,
    }

    let url = format!("{origin}/api/auth/websocket-ticket");
    let request = client
        .post(&url)
        .header(AUTHORIZATION, http::bearer(access_token)?)
        .header("x-t3-orchestration-protocol", ORCHESTRATION_PROTOCOL);
    let answer = send(request, "websocket ticket", &url).await?;
    match answer.status {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED => {
            return Err(Error::Auth(
                "the environment refused the native credential: it may be revoked or expired, or be an \
                 MCP token (the native surface needs its own sign-in)"
                    .to_owned(),
            ));
        }
        _ => return Err(answer.unexpected("websocket ticket")),
    }
    let Ticket { ticket } = json::decode_auth(&answer.body, "websocket ticket", &answer.url)?;
    let (scheme, host) = match origin.split_once("://") {
        Some(("https", host)) => ("wss", host),
        Some((_, host)) => ("ws", host),
        None => ("ws", origin),
    };
    let ticket = utf8_percent_encode(&ticket, QUERY_VALUE);
    Ok(format!(
        "{scheme}://{host}/ws?orchestrationProtocol={ORCHESTRATION_PROTOCOL}&wsTicket={ticket}"
    ))
}

/// How to connect, for [`T3NativeClient::connect_with`].
#[derive(Debug, Clone, Default)]
pub struct NativeOptions {
    /// Client to reuse. It must speak HTTP/1.1, see [`RpcSocket::connect_with`].
    pub http_client: Option<Client>,
    /// The environment the token belongs to. If given, connecting starts with a check that it
    /// answers at the base URL.
    pub environment_id: Option<String>,
}

/// Where a subscription starts.
///
/// By default with a snapshot. `after_sequence` (a snapshot's `snapshot_sequence` or an event's
/// `sequence`) resumes after that event instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resume {
    pub after_sequence: Option<i64>,
    /// The log `after_sequence` belongs to (`event_log_id` of
    /// [`ThreadSynchronized`](super::ThreadSynchronized) or
    /// [`ShellSnapshotData`](super::ShellSnapshotData)). A server restored from a backup reuses
    /// sequences: with the id it answers a cursor it does not hold with a snapshot, without it later
    /// events may be missing. Older servers ignore it.
    pub event_log_id: Option<String>,
    /// Also yield a `Synchronized` item once caught up.
    pub completion_marker: bool,
}

impl Resume {
    fn payload(&self) -> Map<String, Value> {
        let mut payload = Map::new();
        put(&mut payload, "afterSequence", self.after_sequence);
        put(&mut payload, "eventLogId", self.event_log_id.as_deref());
        put(
            &mut payload,
            "requestCompletionMarker",
            self.completion_marker.then_some(true),
        );
        payload
    }
}

/// Items of a subscription; dropping it ends the subscription on the server.
#[derive(Debug)]
pub struct Subscription<T> {
    stream: RpcStream,
    parse: fn(Value) -> Result<T>,
}

impl<T> Subscription<T> {
    /// The next item, or `None` once the server ended the subscription.
    pub async fn next(&mut self) -> Option<Result<T>> {
        Some(self.stream.next().await?.and_then(self.parse))
    }
}

impl<T> Stream for Subscription<T> {
    type Item = Result<T>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let parse = self.parse;
        Pin::new(&mut self.stream)
            .poll_next(context)
            .map(|item| Some(item?.and_then(parse)))
    }
}

/// A user message for [`T3NativeClient::send_message`].
#[derive(Debug, Clone)]
pub struct SendMessage {
    pub thread_id: String,
    pub text: String,
    /// Upstream `OrchestrationV2MessageDispatchMode`; `{"type": "start_immediately"}` when `None`.
    pub dispatch_mode: Option<Value>,
    pub model_selection: Option<ModelSelection>,
    pub created_by: Actor,
    pub creation_source: CreationSource,
}

impl SendMessage {
    #[must_use]
    pub fn new(thread_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
            text: text.into(),
            dispatch_mode: None,
            model_selection: None,
            created_by: Actor::User,
            creation_source: CreationSource::Web,
        }
    }
}

/// A thread for [`T3NativeClient::create_thread`].
#[derive(Debug, Clone)]
pub struct CreateThread {
    pub project_id: String,
    pub title: String,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    /// The new thread's id; a random one when `None`.
    pub thread_id: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub tool_overrides: Option<Map<String, Value>>,
    /// Ignored while the server's Thread groups beta is off.
    pub group: Option<ThreadGroup>,
    pub created_by: Actor,
    pub creation_source: CreationSource,
}

impl CreateThread {
    #[must_use]
    pub fn new(
        project_id: impl Into<String>,
        title: impl Into<String>,
        model_selection: ModelSelection,
    ) -> Self {
        Self {
            project_id: project_id.into(),
            title: title.into(),
            model_selection,
            runtime_mode: RuntimeMode::ApprovalRequired,
            interaction_mode: InteractionMode::Default,
            thread_id: None,
            branch: None,
            worktree_path: None,
            tool_overrides: None,
            group: None,
            created_by: Actor::User,
            creation_source: CreationSource::Web,
        }
    }
}

/// The peer for [`T3NativeClient::link_environment`].
#[derive(Clone)]
pub struct LinkEnvironment {
    /// Where the peer answers: an https, Tailscale or loopback base URL, or plain http at a private
    /// IPv4 address (10.x, 172.16-31.x, 192.168.x; not a host name). Plain http sends the pairing
    /// code and the link's token unencrypted.
    pub url: String,
    /// The one-time pairing code from the peer.
    pub pairing_code: String,
    /// The most the link may do there.
    pub access: McpAccess,
    /// More addresses of the same peer. If any address is encrypted, T3 Code leaves out the plain
    /// http ones, `url` included (0.1.19-nightly or later: don't mix them for an older one).
    pub alternate_urls: Vec<String>,
    /// Skip addresses that answer as another environment.
    pub expected_environment_id: Option<String>,
    /// What to call the peer while it cannot be reached.
    pub expected_label: Option<String>,
}

impl LinkEnvironment {
    /// A link at access level `approval-required`.
    #[must_use]
    pub fn new(url: impl Into<String>, pairing_code: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            pairing_code: pairing_code.into(),
            access: McpAccess::ApprovalRequired,
            alternate_urls: Vec::new(),
            expected_environment_id: None,
            expected_label: None,
        }
    }
}

impl std::fmt::Debug for LinkEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkEnvironment")
            .field("url", &self.url)
            .field("access", &self.access)
            .finish_non_exhaustive()
    }
}

/// An answer for [`T3NativeClient::respond_to_request`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestResponse {
    /// For approvals.
    pub decision: Option<ApprovalDecision>,
    /// For questions: question id -> answer.
    pub answers: Option<Map<String, Value>>,
    /// Text sent along with the decision, where the provider takes it.
    pub feedback: Option<String>,
}

/// One socket to an environment's native RPC; subscriptions and commands share it.
///
/// Clones share the socket too. It closes with [`close`](Self::close), or when the last clone and
/// subscription are dropped.
#[derive(Debug, Clone)]
pub struct T3NativeClient {
    base_url: String,
    socket: RpcSocket,
}

impl T3NativeClient {
    /// Connect with a saved sign-in.
    ///
    /// # Errors
    ///
    /// As [`connect_with`](Self::connect_with).
    pub async fn connect(credentials: &T3NativeCredentials) -> Result<Self> {
        let options = NativeOptions {
            http_client: None,
            environment_id: credentials.environment_id.clone(),
        };
        Self::connect_with(&credentials.base_url, &credentials.access_token, options).await
    }

    /// Connect to the environment at `base_url` with a native bearer.
    ///
    /// # Errors
    ///
    /// - [`Error::Auth`]: another environment answers there, or the bearer was refused.
    /// - [`Error::Connection`]: the environment could not be reached.
    pub async fn connect_with(
        base_url: &str,
        access_token: &SecretString,
        options: NativeOptions,
    ) -> Result<Self> {
        let base_url = http::origin(base_url);
        let client = options.http_client.map_or_else(http::client, Ok)?;
        if let Some(environment_id) = &options.environment_id {
            check_environment(&client, &base_url, environment_id).await?;
        }
        let url = ticket_url(&client, &base_url, access_token).await?;
        Ok(Self {
            socket: RpcSocket::connect_with(&client, &url).await?,
            base_url,
        })
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The open socket, for methods this client has no wrapper for.
    #[must_use]
    pub fn socket(&self) -> &RpcSocket {
        &self.socket
    }

    /// Close the socket; open requests and subscriptions fail.
    pub async fn close(&self) {
        self.socket.close().await;
    }

    async fn call<T: DeserializeOwned>(&self, method: &str, payload: Value) -> Result<T> {
        let result = self.socket.call(method, &payload).await?;
        json::decode(result)
            .map_err(|error| Error::Protocol(format!("{method}: unexpected result: {error}")))
    }

    /// Workspace shell snapshot (projects and threads), then live updates (`subscribeShell`).
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the socket is closed.
    pub fn subscribe_shell(&self, resume: &Resume) -> Result<Subscription<ShellStreamItem>> {
        let stream = self
            .socket
            .stream("orchestration.subscribeShell", &resume.payload().into())?;
        Ok(Subscription {
            stream,
            parse: parse_shell_stream_item,
        })
    }

    /// The thread's snapshot, then its events as they happen (`subscribeThread`).
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the socket is closed.
    pub fn subscribe_thread(
        &self,
        thread_id: &str,
        resume: &Resume,
    ) -> Result<Subscription<ThreadStreamItem>> {
        let mut payload = Map::new();
        put(&mut payload, "threadId", Some(thread_id));
        payload.extend(resume.payload());
        let stream = self
            .socket
            .stream("orchestration.subscribeThread", &payload.into())?;
        Ok(Subscription {
            stream,
            parse: parse_stream_item,
        })
    }

    /// Server configuration (providers, models, capabilities; `server.getConfig`).
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the request failed.
    pub async fn get_server_config(&self) -> Result<Value> {
        self.socket.call("server.getConfig", &json!({})).await
    }

    /// Run an orchestration command (`dispatchCommand`); returns its event sequence.
    ///
    /// `command` is an `OrchestrationV2Command` (upstream `orchestrationV2.ts`), such as
    /// `{"type": "thread.stop", "threadId": ...}`; a `commandId` is added when missing.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the command was refused.
    pub async fn dispatch(&self, command: Map<String, Value>) -> Result<i64> {
        #[derive(Deserialize)]
        struct Dispatched {
            sequence: i64,
        }

        let mut payload = Map::new();
        put(&mut payload, "commandId", Some(Uuid::new_v4().to_string()));
        payload.extend(command);
        let result: Dispatched = self
            .call("orchestration.dispatchCommand", payload.into())
            .await?;
        Ok(result.sequence)
    }

    /// Dispatch a user message to a thread (`message.dispatch`).
    ///
    /// # Errors
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn send_message(&self, message: SendMessage) -> Result<i64> {
        let mut command = object(json!({
            "type": "message.dispatch",
            "threadId": message.thread_id,
            "messageId": Uuid::new_v4().to_string(),
            "text": message.text,
            "attachments": [],
            "dispatchMode": message.dispatch_mode.unwrap_or_else(|| json!({"type": "start_immediately"})),
            "createdBy": message.created_by,
            "creationSource": message.creation_source,
        }));
        put(
            &mut command,
            "modelSelection",
            message.model_selection.map(|selection| json!(selection)),
        );
        self.dispatch(command).await
    }

    /// Stop the active run on a thread (`thread.stop`).
    ///
    /// # Errors
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn stop_thread(&self, thread_id: &str, reason: Option<&str>) -> Result<i64> {
        let mut command = object(json!({"type": "thread.stop", "threadId": thread_id}));
        put(&mut command, "reason", reason);
        self.dispatch(command).await
    }

    /// Record that the user viewed a thread (`thread.visit`).
    ///
    /// # Errors
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn visit_thread(&self, thread_id: &str, opened: bool) -> Result<i64> {
        self.dispatch(object(json!({
            "type": "thread.visit",
            "threadId": thread_id,
            "visitedAt": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            "opened": opened,
        })))
        .await
    }

    /// Create a new thread (`thread.create`). Returns its id and the event sequence.
    ///
    /// # Errors
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn create_thread(&self, thread: CreateThread) -> Result<(String, i64)> {
        let thread_id = thread
            .thread_id
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut command = object(json!({
            "type": "thread.create",
            "threadId": thread_id,
            "projectId": thread.project_id,
            "title": thread.title,
            "modelSelection": thread.model_selection,
            "runtimeMode": thread.runtime_mode,
            "interactionMode": thread.interaction_mode,
            "branch": thread.branch,
            "worktreePath": thread.worktree_path,
            "createdBy": thread.created_by,
            "creationSource": thread.creation_source,
        }));
        put(&mut command, "toolOverrides", thread.tool_overrides);
        put(
            &mut command,
            "group",
            thread.group.map(|group| json!(group)),
        );
        let sequence = self.dispatch(command).await?;
        Ok((thread_id, sequence))
    }

    /// Put a thread in `group`, or take it out with `None` (`thread.group.set`).
    ///
    /// Threads sharing a group's `id` form one group across projects and machines. With
    /// `expected`, refuse unless the thread is in that group now (`Some(None)`: in none), to not
    /// overwrite a concurrent change.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when refused, for example while the Thread groups beta is off.
    pub async fn set_thread_group(
        &self,
        thread_id: &str,
        group: Option<&ThreadGroup>,
        expected: Option<Option<&ThreadGroup>>,
    ) -> Result<i64> {
        let mut command =
            object(json!({"type": "thread.group.set", "threadId": thread_id, "group": group}));
        put(
            &mut command,
            "expectedGroup",
            expected.map(|group| json!(group)),
        );
        self.dispatch(command).await
    }

    /// The unexpired linked environments' ids and names (`peerLinks.names`).
    ///
    /// Needs only thread read access. Links exist unless a managed policy turns them off (before
    /// T3 Code 0.1.16-nightly.6030: while the Linked environments beta is on).
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the request failed.
    pub async fn linked_environments(&self) -> Result<Vec<LinkedEnvironment>> {
        Ok(self
            .call::<Links<_>>("peerLinks.names", json!({}))
            .await?
            .links)
    }

    /// The links with addresses, access and health (`peerLinks.list`; needs `access:read`).
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the request failed.
    pub async fn list_links(&self) -> Result<Vec<PeerLink>> {
        Ok(self
            .call::<Links<_>>("peerLinks.list", json!({}))
            .await?
            .links)
    }

    /// Link this environment to another machine, so threads can move and run there.
    ///
    /// Calls `peerLinks.link`: this environment signs in to the peer's `/mcp` with a pairing code
    /// made there (`t3 auth pairing create` or its Sharing & access settings). The peer enforces the
    /// access level. Refused while a managed policy turns links off (before T3 Code
    /// 0.1.16-nightly.6030: unless the Linked environments beta is on).
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`]: `PeerLinkError` (`unreachable`, `pairing_rejected`, `self`, ...).
    pub async fn link_environment(&self, peer: LinkEnvironment) -> Result<PeerLink> {
        let mut payload = object(json!({
            "url": peer.url,
            "pairingCode": peer.pairing_code,
            "access": peer.access,
        }));
        let alternates = Some(peer.alternate_urls).filter(|urls| !urls.is_empty());
        put(&mut payload, "alternateUrls", alternates);
        put(
            &mut payload,
            "expectedEnvironmentId",
            peer.expected_environment_id,
        );
        put(&mut payload, "expectedLabel", peer.expected_label);
        self.call("peerLinks.link", payload.into()).await
    }

    /// Remove the link to `environment_id` (`peerLinks.unlink`).
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the request failed.
    pub async fn unlink_environment(&self, environment_id: &str) -> Result<PeerLinkRemoved> {
        self.call("peerLinks.unlink", json!({"environmentId": environment_id}))
            .await
    }

    /// The machines `thread_id` can move to (`threadHandoff.options`).
    ///
    /// An option with a `reason` cannot take the thread now; one with `project_selection_required`
    /// needs a project from its `project_choices`.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`]: `ThreadHandoffError` (`not_found`, `refused`, ...).
    pub async fn handoff_options(&self, thread_id: &str) -> Result<Vec<HandoffOption>> {
        #[derive(Deserialize)]
        struct Options {
            options: Vec<HandoffOption>,
        }
        Ok(self
            .call::<Options>("threadHandoff.options", json!({"threadId": thread_id}))
            .await?
            .options)
    }

    /// Move an idle thread, with its conversation and code, to a linked machine
    /// (`threadHandoff.start`).
    ///
    /// The move sends unpushed commits, uncommitted edits and new files as a git bundle (ignored
    /// files such as `.env` stay; over 50 MB is refused); the thread continues there in a new
    /// worktree and the copy here turns read-only. Follow the returned `state` through the shell
    /// stream ([`ThreadShell::handoff`](super::ThreadShell::handoff)) until it is `departed` or
    /// `failed`.
    ///
    /// `environment_id` comes from [`handoff_options`](Self::handoff_options); `project_id` is the
    /// destination project, when the option needs one; `turn_item_id` the agent's `handoff_request`
    /// item this accepts, if any.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`]: `ThreadHandoffError` (`refused`, `project_required`, ...).
    pub async fn start_handoff(
        &self,
        thread_id: &str,
        environment_id: &str,
        project_id: Option<&str>,
        turn_item_id: Option<&str>,
    ) -> Result<ThreadHandoff> {
        let mut payload = object(json!({"threadId": thread_id, "environmentId": environment_id}));
        put(&mut payload, "projectId", project_id);
        put(&mut payload, "turnItemId", turn_item_id);
        self.call("threadHandoff.start", payload.into()).await
    }

    /// Cancel a move still waiting on its turn, clear a failed one, or decline a request
    /// (`threadHandoff.cancel`).
    ///
    /// With `turn_item_id` it declines that `handoff_request`. With `handoff_id`
    /// ([`ThreadHandoff::handoff_id`]) it only ends that move, so a stale cancel can't end a newer
    /// one; servers before 0.1.16-nightly.6030 ignore it.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the request failed.
    pub async fn cancel_handoff(
        &self,
        thread_id: &str,
        turn_item_id: Option<&str>,
        handoff_id: Option<&str>,
    ) -> Result<()> {
        let mut payload = object(json!({"threadId": thread_id}));
        put(&mut payload, "turnItemId", turn_item_id);
        put(&mut payload, "handoffId", handoff_id);
        self.socket
            .call("threadHandoff.cancel", &payload.into())
            .await
            .map(drop)
    }

    /// Make a thread moved here over a limited link an ordinary thread (`threadHandoff.adopt`).
    ///
    /// Call it on the destination environment.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the request failed.
    pub async fn adopt_handoff(&self, thread_id: &str) -> Result<()> {
        self.socket
            .call("threadHandoff.adopt", &json!({"threadId": thread_id}))
            .await
            .map(drop)
    }

    /// Answer an approval (`decision`) or a question (`answers`) a thread waits on.
    ///
    /// `request_id` is the runtime request ([`TurnItem::request_id`](super::TurnItem::request_id)).
    ///
    /// # Errors
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn respond_to_request(
        &self,
        thread_id: &str,
        request_id: &str,
        response: RequestResponse,
    ) -> Result<i64> {
        let mut command = object(json!({
            "type": "runtime-request.respond",
            "threadId": thread_id,
            "requestId": request_id,
        }));
        put(
            &mut command,
            "decision",
            response.decision.map(|decision| decision.to_string()),
        );
        put(&mut command, "answers", response.answers);
        put(&mut command, "feedback", response.feedback);
        self.dispatch(command).await
    }
}

#[derive(Deserialize)]
struct Links<T> {
    links: Vec<T>,
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(object) => object,
        _ => unreachable!("commands are written as objects"),
    }
}

/// Set `key` unless there is no value.
fn put(payload: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        payload.insert(key.to_owned(), value.into());
    }
}
