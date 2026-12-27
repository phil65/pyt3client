//! High-level async client for a T3 Code environment.

use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use secrecy::SecretString;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::auth::{DEFAULT_CLIENT_NAME, descriptor};
use crate::error::{Error, Result, failure_code};
use crate::http;
use crate::json;
use crate::mcp::{CallToolResult, McpHttpSession, SessionConfig, ToolInfo};
use crate::models::auth::{InteractionMode, RuntimeMode, T3Credentials};
use crate::models::environment::EnvironmentDescriptor;
use crate::models::tools::{
    THREAD_READ, THREAD_WAIT, ThreadReadInput, ThreadStatus, ThreadWaitInput, ThreadWaitOutput,
};
use crate::models::wait::ThreadWaitResult;
use crate::tool::{ToolSpec, model_mismatch};

/// Default HTTP timeout of a tool call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Default upper bound on the farewell of [`T3Client::close`].
pub const DEFAULT_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Longest single `t3_thread_wait` call `wait_for_thread` makes.
///
/// Matches the upstream CLI's 15 s slice (`WAIT_SLICE_MS` in `apps/server/src/cli/thread.ts`), so
/// pending approvals and questions are noticed promptly while staying well under the 45 s server
/// limit and T3 Connect's ~100 s idle timeout.
const MAX_WAIT_CHUNK: Duration = Duration::from_secs(15);

/// Extra HTTP read time beyond a wait's own timeout, for server-side overhead.
const WAIT_SLACK: Duration = Duration::from_secs(30);

/// How [`T3Client::wait_for_thread`] deals with a server that drops out once connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How long dropped connections, 502 and 503 are retried.
    pub window: Duration,
    /// Pause between two tries.
    pub delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(120),
            delay: Duration::from_secs(2),
        }
    }
}

/// Settings of a [`T3Client`]; see [`T3Client::builder`].
#[derive(Debug)]
#[must_use]
pub struct T3ClientBuilder {
    base_url: String,
    token: SecretString,
    mode_limit: Option<(RuntimeMode, InteractionMode)>,
    client_name: String,
    timeout: Duration,
    close_timeout: Duration,
    retry: RetryPolicy,
    http_client: Option<Client>,
    environment_id: Option<String>,
}

impl T3ClientBuilder {
    /// Narrow this client below its approved level for every call: threads it starts or steers run
    /// with at most this runtime and interaction mode.
    ///
    /// Sent as the `t3-mode-limit` header, which the server only ever uses to narrow (upstream
    /// `MODE_LIMIT_HEADER` in `apps/server/src/mcp/McpInvocationContext.ts`).
    pub fn mode_limit(mut self, runtime: RuntimeMode, interaction: InteractionMode) -> Self {
        self.mode_limit = Some((runtime, interaction));
        self
    }

    /// Name reported in the MCP `initialize` handshake.
    pub fn client_name(mut self, name: impl Into<String>) -> Self {
        self.client_name = name.into();
        self
    }

    /// Default HTTP timeout ([`DEFAULT_TIMEOUT`] when not set).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Upper bound on the best-effort `DELETE /mcp` that [`T3Client::close`] sends
    /// ([`DEFAULT_CLOSE_TIMEOUT`] when not set).
    pub fn close_timeout(mut self, timeout: Duration) -> Self {
        self.close_timeout = timeout;
        self
    }

    /// How [`T3Client::wait_for_thread`] retries once connected.
    pub fn retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Client to use for every request; one with this crate's defaults otherwise.
    pub fn http_client(mut self, client: Client) -> Self {
        self.http_client = Some(client);
        self
    }

    /// The environment the token belongs to. If given, every session starts with a check that it
    /// answers at the base URL, before the token is sent there.
    pub fn environment_id(mut self, id: impl Into<String>) -> Self {
        self.environment_id = Some(id.into());
        self
    }

    /// Create the client; the MCP session opens on first use.
    ///
    /// # Errors
    ///
    /// [`Error::Connection`] when the TLS setup of this machine is broken.
    pub fn build(self) -> Result<T3Client> {
        let session = McpHttpSession::new(SessionConfig {
            origin: http::origin(&self.base_url),
            token: self.token,
            http: self.http_client.map_or_else(http::client, Ok)?,
            mode_limit: self
                .mode_limit
                .map(|(runtime, interaction)| format!("{runtime}/{interaction}")),
            client_name: self.client_name,
            timeout: self.timeout,
            close_timeout: self.close_timeout,
            environment_id: self.environment_id,
        });
        Ok(T3Client {
            session: Arc::new(session),
            retry: self.retry,
        })
    }
}

/// What [`T3Client::wait_for_thread`] waits for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaitOptions {
    /// Run to wait for. Without it the server pins the thread's latest run on the first call, and
    /// later chunks keep waiting on that run.
    pub run_id: Option<String>,
    /// Overall limit; waits until the run ends otherwise.
    pub timeout: Option<Duration>,
    /// Also wait for the run's subagents and background tasks; `result_run` then names the run with
    /// the answer.
    pub until_delegated_work_settled: bool,
    /// Also wait for the typed `output` requested via `output_schema`, which a later turn may
    /// submit; stops once the run and any delegated work have settled even if no output was
    /// submitted.
    pub until_output: bool,
    /// Linked environment the thread lives in, if not this one.
    pub environment_id: Option<String>,
}

/// Typed client for one T3 Code environment, over its `/mcp` endpoint.
///
/// Every tool the environment offers is reachable through [`call`](Self::call), typed by the
/// [`ToolSpec`] constants in [`models::tools`](crate::models::tools):
///
/// ```no_run
/// use t3client::models::tools::{THREAD_LAUNCH, ThreadLaunchInput};
/// use t3client::{T3Client, WaitOptions, pair};
///
/// # async fn run() -> t3client::Result<()> {
/// let credentials = pair("http://127.0.0.1:3773", "PAIRING-CODE").await?;
/// let t3 = T3Client::from_credentials(&credentials)?;
/// let launched = t3
///     .call(&THREAD_LAUNCH, &ThreadLaunchInput {
///         project_id: Some("project-id".into()),
///         message: Some("Fix the tests".into()),
///         ..ThreadLaunchInput::new("Fix tests")
///     })
///     .await?;
/// let options = WaitOptions { run_id: launched.run_id, ..WaitOptions::default() };
/// let done = t3.wait_for_thread(&launched.thread_id, options).await?;
/// println!("{}", done.status);
/// t3.close().await;
/// # Ok(())
/// # }
/// ```
///
/// Clones share one MCP session. Get credentials with [`pair`](crate::pair); T3 Code's server
/// reference for the tools is `docs/orchestration-v2/orchestrator-mcp-server.md` upstream.
#[derive(Clone)]
pub struct T3Client {
    session: Arc<McpHttpSession>,
    retry: RetryPolicy,
}

impl std::fmt::Debug for T3Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("T3Client")
            .field("base_url", &self.base_url())
            .finish_non_exhaustive()
    }
}

impl T3Client {
    /// Settings for a client of the environment at `base_url` (such as `http://127.0.0.1:3773`),
    /// with an MCP bearer token as returned by [`pair`](crate::pair).
    pub fn builder(base_url: impl Into<String>, token: impl Into<SecretString>) -> T3ClientBuilder {
        T3ClientBuilder {
            base_url: base_url.into(),
            token: token.into(),
            mode_limit: None,
            client_name: DEFAULT_CLIENT_NAME.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            close_timeout: DEFAULT_CLOSE_TIMEOUT,
            retry: RetryPolicy::default(),
            http_client: None,
            environment_id: None,
        }
    }

    /// Settings for a client from the result of [`pair`](crate::pair), which checks the environment
    /// before it sends the token.
    pub fn builder_from(credentials: &T3Credentials) -> T3ClientBuilder {
        Self::builder(&credentials.base_url, credentials.access_token.clone())
            .environment_id(&credentials.environment_id)
    }

    /// A client from the result of [`pair`](crate::pair), with default settings.
    ///
    /// # Errors
    ///
    /// As [`T3ClientBuilder::build`].
    pub fn from_credentials(credentials: &T3Credentials) -> Result<Self> {
        Self::builder_from(credentials).build()
    }

    /// The environment's origin.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.session.config().origin
    }

    /// `serverInfo` from the MCP handshake, once a request has been made.
    #[must_use]
    pub fn server_info(&self) -> Option<Map<String, Value>> {
        self.session.server_info()
    }

    /// End the MCP session on the server (best effort). A later call opens a new one.
    pub async fn close(&self) {
        self.session.close().await;
    }

    /// The environment's public descriptor (id, version, capability flags).
    ///
    /// # Errors
    ///
    /// As [`fetch_descriptor`](crate::fetch_descriptor).
    pub async fn descriptor(&self) -> Result<EnvironmentDescriptor> {
        descriptor(&self.session.config().http, self.base_url()).await
    }

    /// Tools the server offers this credential, with their JSON Schemas.
    ///
    /// Useful to detect drift against the generated models: a newer server may offer tools
    /// [`models::tools`](crate::models::tools) does not know yet.
    ///
    /// # Errors
    ///
    /// As [`call_raw`](Self::call_raw), except for [`Error::Tool`].
    pub async fn list_tools(&self) -> Result<Vec<ToolInfo>> {
        self.session.list_tools().await
    }

    /// Call a tool with typed arguments and return its typed result.
    ///
    /// # Errors
    ///
    /// - [`Error::Tool`]: the tool refused, such as `thread_not_found` or `capability_denied` (a
    ///   read-only sign-in calling a write tool).
    /// - [`Error::Arguments`]: the arguments break a limit the server advertises, such as a length;
    ///   nothing was sent.
    /// - [`Error::Mcp`]: the request was rejected, such as invalid arguments.
    /// - [`Error::Protocol`]: the result does not match the generated type.
    /// - [`Error::Auth`], [`Error::Http`], [`Error::Connection`]: see there.
    pub async fn call<I: Serialize, O: DeserializeOwned>(
        &self,
        tool: &ToolSpec<I, O>,
        params: &I,
    ) -> Result<O> {
        self.call_within(tool, params, None).await
    }

    /// [`call`](Self::call) with an HTTP timeout of its own; the client's default when `None`.
    ///
    /// # Errors
    ///
    /// As [`call`](Self::call).
    pub async fn call_within<I: Serialize, O: DeserializeOwned>(
        &self,
        tool: &ToolSpec<I, O>,
        params: &I,
        timeout: Option<Duration>,
    ) -> Result<O> {
        let arguments = serde_json::to_value(params).map_err(|error| Error::Arguments {
            tool: tool.name.to_owned(),
            message: error.to_string(),
        })?;
        tool.check_limits(&arguments)?;
        let result = self.call_raw(tool.name, &arguments, timeout).await?;
        json::decode(result).map_err(|error| model_mismatch(tool.name, &error))
    }

    /// Call any tool by name with untyped arguments (a JSON object); for tools newer than the
    /// models.
    ///
    /// Returns the result's JSON, or a string when the tool answers prose.
    ///
    /// # Errors
    ///
    /// As [`call`](Self::call), except that any result is accepted.
    pub async fn call_raw(
        &self,
        name: &str,
        arguments: &Value,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        payload(
            name,
            self.session.call_tool(name, arguments, timeout).await?,
        )
    }

    /// Wait until a thread's run ends, for longer than one HTTP request may stay idle.
    ///
    /// Repeats `t3_thread_wait` in chunks of at most 15 s. A run ends as `completed`, `failed`,
    /// `cancelled`, `interrupted` or `rolled_back`; an idle thread returns at once. If a slice times
    /// out while the thread has a pending approval or question, returns with `needs_input` set.
    /// Timing out does not stop the run: the result then has `timed_out` set and the latest status.
    ///
    /// Once the server has answered, dropped connections, 502 and 503 are retried
    /// ([`RetryPolicy`]).
    ///
    /// # Errors
    ///
    /// As [`call`](Self::call).
    pub async fn wait_for_thread(
        &self,
        thread_id: &str,
        options: WaitOptions,
    ) -> Result<ThreadWaitResult> {
        let deadline = options
            .timeout
            .and_then(|timeout| Instant::now().checked_add(timeout));
        Waiter {
            client: self,
            thread_id,
            options,
            deadline,
            retry_until: None,
        }
        .run()
        .await
    }
}

/// One `wait_for_thread` call.
struct Waiter<'a> {
    client: &'a T3Client,
    thread_id: &'a str,
    options: WaitOptions,
    deadline: Option<Instant>,
    /// Set while requests fail: when to give up.
    retry_until: Option<Instant>,
}

impl Waiter<'_> {
    async fn run(mut self) -> Result<ThreadWaitResult> {
        let until_delegated = self.options.until_delegated_work_settled;
        let mut waiting_for_output = false;
        loop {
            let chunk = self
                .left()
                .map_or(MAX_WAIT_CHUNK, |left| left.min(MAX_WAIT_CHUNK));
            let mut result = self
                .wait_once(chunk, waiting_for_output, until_delegated)
                .await?;
            if self.options.run_id.is_none() {
                self.options.run_id.clone_from(&result.run_id);
            }

            if result.timed_out {
                if self.has_pending_requests().await? {
                    let recheck = self
                        .wait_once(Duration::ZERO, waiting_for_output, until_delegated)
                        .await?;
                    if recheck.timed_out {
                        return Ok(ThreadWaitResult {
                            wait: recheck,
                            needs_input: true,
                        });
                    }
                    result = recheck;
                } else if waiting_for_output {
                    let probe = self.wait_once(Duration::ZERO, false, true).await?;
                    if !probe.timed_out {
                        return Ok(ThreadWaitResult::settled(probe));
                    }
                    if self.is_over() {
                        return Ok(ThreadWaitResult::settled(result));
                    }
                    continue;
                } else if self.is_over() {
                    return Ok(ThreadWaitResult::settled(result));
                } else {
                    continue;
                }
            }

            if self.options.until_output
                && result.status == ThreadStatus::Completed
                && result.output.is_none()
            {
                let probe = self.wait_once(Duration::ZERO, false, true).await?;
                if !probe.timed_out {
                    if probe.output.is_some() {
                        result = probe;
                    }
                } else if self.is_over() {
                    result = probe;
                } else {
                    waiting_for_output = true;
                    continue;
                }
            }
            return Ok(ThreadWaitResult::settled(result));
        }
    }

    fn left(&self) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    fn is_over(&self) -> bool {
        self.left() == Some(Duration::ZERO)
    }

    async fn wait_once(
        &mut self,
        chunk: Duration,
        until_output: bool,
        until_delegated: bool,
    ) -> Result<ThreadWaitOutput> {
        loop {
            // The server requires 1..45000 ms; a zero remainder still checks once. After a retry
            // less time may be left.
            let chunk = self
                .left()
                .map_or(chunk, |left| left.min(chunk))
                .max(Duration::from_millis(1));
            let params = ThreadWaitInput {
                run_id: self.options.run_id.clone(),
                timeout_ms: Some((chunk.as_secs_f64() * 1000.0).floor()),
                until_delegated_work_settled: until_delegated.then_some(true),
                until_output: until_output.then_some(true),
                environment_id: self.options.environment_id.clone(),
                ..ThreadWaitInput::new(self.thread_id)
            };
            match self
                .client
                .call_within(&THREAD_WAIT, &params, Some(chunk + WAIT_SLACK))
                .await
            {
                Ok(output) => {
                    self.retry_until = None;
                    return Ok(output);
                }
                Err(error) => self.pause_before_retry(error).await?,
            }
        }
    }

    async fn has_pending_requests(&mut self) -> Result<bool> {
        let params = ThreadReadInput {
            limit: Some(1),
            run_limit: Some(1),
            environment_id: self.options.environment_id.clone(),
            ..ThreadReadInput::new(self.thread_id)
        };
        loop {
            match self.client.call(&THREAD_READ, &params).await {
                Ok(read) => {
                    self.retry_until = None;
                    return Ok(read
                        .thread
                        .pending_request_count
                        .is_some_and(|count| count > 0));
                }
                Err(error) => self.pause_before_retry(error).await?,
            }
        }
    }

    /// Wait for another try after a transient `error`; anything else is passed on.
    async fn pause_before_retry(&mut self, error: Error) -> Result<()> {
        let is_transient = matches!(
            error,
            Error::Connection { .. }
                | Error::Http {
                    status: 502 | 503,
                    ..
                }
        );
        // Without server info this address has never answered.
        if !is_transient || self.client.server_info().is_none() {
            return Err(error);
        }
        let now = Instant::now();
        let window_end = *self
            .retry_until
            .get_or_insert(now + self.client.retry.window);
        let limit = self
            .deadline
            .map_or(window_end, |deadline| deadline.min(window_end));
        if now >= limit {
            return Err(error);
        }
        tokio::time::sleep(self.client.retry.delay.min(limit - now)).await;
        Ok(())
    }
}

/// The JSON a tool returned, or its refusal as [`Error::Tool`].
///
/// T3 Code puts the result JSON in a single text block and, for tools with an `outputSchema`, also
/// in `structuredContent`. Refusals are `isError: true` with
/// `{"_tag": "OrchestratorMcpFailure", "code", "message"}` as text (upstream
/// `OrchestratorMcpFailure`, `packages/contracts/src/orchestratorMcp.ts`).
fn payload(tool: &str, result: CallToolResult) -> Result<Value> {
    let text = result.text();
    if result.is_error {
        let failure = json::parse(text.as_bytes()).unwrap_or_default();
        let (code, message) = match (failure["code"].as_str(), failure["message"].as_str()) {
            (Some(code), Some(message)) => (code.to_owned(), message.to_owned()),
            _ => {
                let message = if text.is_empty() {
                    "the tool refused the call".to_owned()
                } else {
                    text
                };
                (failure_code::ORCHESTRATION_ERROR.to_owned(), message)
            }
        };
        return Err(Error::Tool {
            tool: tool.to_owned(),
            code,
            message,
        });
    }
    if let Some(content) = result.structured_content {
        return Ok(content.into());
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    // A few tools answer plain prose; hand it back unchanged.
    Ok(json::parse(text.as_bytes()).unwrap_or(Value::String(text)))
}
