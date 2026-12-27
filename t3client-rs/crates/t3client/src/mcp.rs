//! Minimal MCP Streamable HTTP client, just enough for T3 Code's `/mcp`.
//!
//! T3 Code needs only `initialize`, `tools/list` and `tools/call`, with no sampling, elicitation or
//! server-initiated requests, so this speaks that subset directly instead of pulling in a full MCP
//! SDK. It mirrors upstream's own client for linked environments,
//! `apps/server/src/peer/PeerMcpClient.ts` (<https://github.com/pingdotgg/t3code>):
//!
//! - POST JSON-RPC to `/mcp` with `accept: application/json, text/event-stream`.
//! - `initialize` answers with an `mcp-session-id` header; later requests send it plus
//!   `mcp-protocol-version`. The server returns 400 without that header.
//! - Sessions live in server memory, so after a server restart a request gets 404. The session is
//!   then opened again and the request retried once.
//! - Requests must not carry an `Origin` header: `/mcp` answers 403 to anything that looks like a
//!   browser (`apps/server/src/mcp/McpHttpServer.ts`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Client, StatusCode};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tracing::debug;

use crate::auth::check_environment;
use crate::error::{Error, Result};
use crate::http::{self, Answer};
use crate::json;

/// MCP revision T3 Code speaks (`PROTOCOL_VERSION` in upstream `PeerMcpClient.ts`).
pub const PROTOCOL_VERSION: &str = "2025-06-18";

const SESSION_ID: &str = "mcp-session-id";
const PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";

#[derive(Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct JsonRpcResponse {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    result: Option<Map<String, Value>>,
    #[serde(default)]
    error: Option<JsonRpcError>,
}

/// One block of a tool result. T3 Code answers with a single JSON `text` block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentBlock {
    pub r#type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// MCP `tools/call` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    /// Present for tools with an `outputSchema`; the same JSON as the text block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Map<String, Value>>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CallToolResult {
    /// All text blocks joined, as upstream reads them.
    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|block| block.text.as_deref())
            .collect()
    }
}

/// Hints a server gives about a tool.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One entry of `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ToolAnnotations>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ToolInfo {
    /// Whether the server says that the tool changes nothing.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.annotations
            .as_ref()
            .is_some_and(|hints| hints.read_only_hint == Some(true))
    }
}

/// Decode a JSON body, or every `data:` event of an SSE body.
fn parse_messages(is_sse: bool, body: &[u8]) -> std::result::Result<Vec<JsonRpcResponse>, String> {
    if !is_sse {
        let message = json::parse(body).map_err(|error| error.to_string())?;
        return Ok(vec![json::decode(message)?]);
    }
    let mut messages = Vec::new();
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n");
    for event in text.split("\n\n") {
        let data: Vec<&str> = event
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim_start)
            .collect();
        let data = data.join("\n");
        if data.is_empty() {
            continue;
        }
        let message = json::parse(data.as_bytes()).map_err(|error| error.to_string())?;
        // Notifications (progress, logging) have no `id`; skip them.
        if message.get("id").is_some() {
            messages.push(json::decode(message)?);
        }
    }
    Ok(messages)
}

pub(crate) struct SessionConfig {
    /// Environment origin.
    pub origin: String,
    pub token: SecretString,
    pub http: Client,
    /// `t3-mode-limit`, sent with every request.
    pub mode_limit: Option<String>,
    pub client_name: String,
    pub timeout: Duration,
    pub close_timeout: Duration,
    /// The environment the token belongs to; checked before each session is opened (also after a
    /// server restart), so that a reassigned address does not get the token.
    pub environment_id: Option<String>,
}

/// One MCP session against a T3 Code environment's `/mcp`.
///
/// Safe for concurrent use: requests are independent HTTP POSTs, and the session is opened once,
/// lazily, under a lock.
pub(crate) struct McpHttpSession {
    config: SessionConfig,
    url: String,
    session_id: tokio::sync::Mutex<Option<HeaderValue>>,
    server_info: Mutex<Option<Map<String, Value>>>,
    next_id: AtomicU64,
}

impl McpHttpSession {
    /// Create a session; nothing is sent until the first request.
    pub fn new(config: SessionConfig) -> Self {
        Self {
            url: format!("{}/mcp", config.origin),
            config,
            session_id: tokio::sync::Mutex::new(None),
            server_info: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// `serverInfo` from `initialize`, such as `{"name": "T3 Code", "version": ...}`.
    pub fn server_info(&self) -> Option<Map<String, Value>> {
        self.server_info
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn headers(&self, session_id: Option<&HeaderValue>) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(AUTHORIZATION, http::bearer(&self.config.token)?);
        if let Some(limit) = &self.config.mode_limit {
            let limit = HeaderValue::from_str(limit).map_err(|_| {
                Error::Protocol(format!("mode limit {limit:?} is no HTTP header value"))
            })?;
            headers.insert("t3-mode-limit", limit);
        }
        if let Some(session_id) = session_id {
            headers.insert(SESSION_ID, session_id.clone());
            headers.insert(
                PROTOCOL_VERSION_HEADER,
                HeaderValue::from_static(PROTOCOL_VERSION),
            );
        }
        Ok(headers)
    }

    async fn post(
        &self,
        method: &str,
        message: &Value,
        session_id: Option<&HeaderValue>,
        timeout: Option<Duration>,
    ) -> Result<(HeaderMap, Answer)> {
        let request = self
            .config
            .http
            .post(&self.url)
            .headers(self.headers(session_id)?)
            .timeout(timeout.unwrap_or(self.config.timeout))
            .json(message);
        let response = request
            .send()
            .await
            .map_err(|error| Error::request(method, &self.url, error))?;
        let headers = response.headers().clone();
        Ok((headers, Answer::read(response, method).await?))
    }

    async fn open(&self) -> Result<HeaderValue> {
        if let Some(environment_id) = &self.config.environment_id {
            check_environment(&self.config.http, &self.config.origin, environment_id).await?;
        }
        let initialize = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": self.config.client_name, "version": env!("CARGO_PKG_VERSION")},
            },
        });
        let (headers, answer) = self.post("initialize", &initialize, None, None).await?;
        check_status(&answer, "initialize")?;
        let session_id = headers
            .get(SESSION_ID)
            .ok_or_else(|| {
                Error::Protocol("initialize: the server did not start an MCP session".into())
            })?
            .clone();
        let mut result = result("initialize", &headers, &answer, 0)?;
        let info = match result.remove("serverInfo") {
            Some(Value::Object(info)) => Some(info),
            _ => None,
        };
        *self
            .server_info
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = info;
        // The session counts as open only once the server took the notification; until then a
        // failure leaves it unset, so the next request opens a new one.
        let method = "notifications/initialized";
        let notification = json!({"jsonrpc": "2.0", "method": method});
        let (_, answer) = self
            .post(method, &notification, Some(&session_id), None)
            .await?;
        check_status(&answer, method)?;
        debug!(url = %self.url, "opened an MCP session");
        Ok(session_id)
    }

    /// The open session, opened first if there is none or only the `stale` one.
    async fn ensure_session(&self, stale: Option<&HeaderValue>) -> Result<HeaderValue> {
        let mut current = self.session_id.lock().await;
        // Another task may already have replaced the stale session.
        if let Some(session_id) = current.as_ref().filter(|id| Some(*id) != stale) {
            return Ok(session_id.clone());
        }
        *current = None;
        let session_id = self.open().await?;
        *current = Some(session_id.clone());
        Ok(session_id)
    }

    /// Send one JSON-RPC request and return its `result`.
    pub async fn request(
        &self,
        method: &str,
        params: &Value,
        timeout: Option<Duration>,
    ) -> Result<Map<String, Value>> {
        let mut session_id = self.ensure_session(None).await?;
        let mut retried = false;
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            let (headers, answer) = self
                .post(method, &message, Some(&session_id), timeout)
                .await?;
            if answer.status == StatusCode::NOT_FOUND && !retried {
                debug!(url = %self.url, "the MCP session is gone (server restart?); reopening");
                session_id = self.ensure_session(Some(&session_id)).await?;
                retried = true;
                continue;
            }
            check_status(&answer, method)?;
            return result(method, &headers, &answer, id);
        }
    }

    /// All tools the server offers this credential, following pagination.
    pub async fn list_tools(&self) -> Result<Vec<ToolInfo>> {
        let mut tools = Vec::new();
        let mut params = json!({});
        loop {
            let mut page = self.request("tools/list", &params, None).await?;
            let listed = page.remove("tools").unwrap_or_default();
            let listed: Vec<ToolInfo> = json::decode(listed).map_err(|error| {
                Error::Protocol(format!("tools/list: unexpected tool shape: {error}"))
            })?;
            tools.extend(listed);
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(cursor) if !cursor.is_empty() => params = json!({"cursor": cursor}),
                _ => return Ok(tools),
            }
        }
    }

    /// Call a tool and return the raw MCP result (refusals are no error here).
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: &Value,
        timeout: Option<Duration>,
    ) -> Result<CallToolResult> {
        let params = json!({"name": name, "arguments": arguments});
        let result = self.request("tools/call", &params, timeout).await?;
        json::decode(result.into()).map_err(|error| {
            Error::Protocol(format!(
                "tools/call {name}: unexpected result shape: {error}"
            ))
        })
    }

    /// End the session on the server (best effort).
    pub async fn close(&self) {
        let Some(session_id) = self.session_id.lock().await.take() else {
            return;
        };
        let Ok(headers) = self.headers(Some(&session_id)) else {
            return;
        };
        let request = self
            .config
            .http
            .delete(&self.url)
            .headers(headers)
            .timeout(self.config.close_timeout);
        if let Err(error) = request.send().await {
            debug!(error = %error.without_url(), "closing the MCP session failed");
        }
    }
}

fn check_status(answer: &Answer, method: &str) -> Result<()> {
    match answer.status {
        StatusCode::OK | StatusCode::ACCEPTED => Ok(()),
        StatusCode::UNAUTHORIZED => Err(Error::Auth(format!(
            "{method}: the environment no longer accepts this credential. It may have been revoked \
             under Settings -> Sharing & access or expired; pair again."
        ))),
        _ => Err(answer.unexpected(format!("{method} was refused"))),
    }
}

fn result(
    method: &str,
    headers: &HeaderMap,
    answer: &Answer,
    id: u64,
) -> Result<Map<String, Value>> {
    let is_sse = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));
    let messages = parse_messages(is_sse, &answer.body)
        .map_err(|error| Error::Protocol(format!("{method}: unreadable response: {error}")))?;
    let message = messages
        .into_iter()
        .find(|message| message.id == id)
        .ok_or_else(|| {
            Error::Protocol(format!(
                "{method}: the server sent no response for request {id}"
            ))
        })?;
    if let Some(error) = message.error {
        return Err(Error::Mcp {
            method: method.to_owned(),
            code: error.code,
            message: error.message,
        });
    }
    message.result.ok_or_else(|| {
        Error::Protocol(format!(
            "{method}: the server returned neither a result nor an error"
        ))
    })
}
