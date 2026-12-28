//! Errors raised by this crate.

use serde_json::Value;

/// Result alias for this crate's operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Longest part of a response body an error message quotes.
const MAX_BODY_CHARS: usize = 500;

/// Everything that can go wrong talking to a T3 Code environment.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The server answered with an unexpected HTTP status.
    #[error("{message} (HTTP {status}): {}", truncate(body))]
    Http {
        message: String,
        status: u16,
        body: String,
    },

    /// The server could not be reached, or the connection failed or timed out.
    #[error("{message}")]
    Connection {
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },

    /// Signing in failed, or the server no longer accepts the credential.
    ///
    /// Raised for a rejected pairing code, a revoked or expired token (HTTP 401 on `/mcp`), and
    /// OAuth errors from `/oauth/mcp/*`.
    #[error("{0}")]
    Auth(String),

    /// The server answered in a shape this client does not understand.
    ///
    /// Usually a version mismatch: regenerate the models against the server (see AGENTS.md) or
    /// update t3client.
    #[error("{0}")]
    Protocol(String),

    /// Arguments that do not fit the tool; nothing was sent.
    #[error("{tool}: invalid arguments: {message}")]
    Arguments { tool: String, message: String },

    /// The server answered a request with a JSON-RPC error.
    ///
    /// Unlike [`Error::Tool`] (a tool that ran and refused), this means the request itself was
    /// rejected: an unknown tool, arguments that fail the tool's input schema, or a malformed
    /// request.
    #[error("{method}: JSON-RPC error {code}: {message}")]
    Mcp {
        method: String,
        code: i64,
        message: String,
    },

    /// A tool call was refused.
    ///
    /// T3 Code reports expected refusals as an MCP result with `isError: true` whose text is
    /// `{"_tag": "OrchestratorMcpFailure", "code": ..., "message": ...}`. The codes (such as
    /// `thread_not_found` or `capability_denied`) are in upstream
    /// `packages/contracts/src/orchestratorMcp.ts`; those known here are [`failure_code`]s, and a
    /// newer server may send others.
    #[error("{tool}: {code}: {message}")]
    Tool {
        tool: String,
        code: String,
        message: String,
    },

    /// A native RPC failed: the server ended the request with a failure, or the socket closed.
    ///
    /// Native RPC is Effect RPC over T3 Code's WebSocket (see [`native`](crate::native)). A
    /// request that fails ends with an `Exit` whose cause is a typed error (`Fail`, such as
    /// `OrchestrationV2DispatchCommandError`), a defect (`Die`) or an interruption.
    #[error("{tag}: {message}")]
    Rpc {
        tag: String,
        message: String,
        /// The failure as the server encoded it, if any.
        cause: Option<Value>,
    },

    /// The credentials file cannot be read or written, or no saved environment matches.
    #[error("{0}")]
    Store(String),
}

impl Error {
    pub(crate) fn connection(
        what: &str,
        url: &str,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Connection {
            message: format!("{what}: {url}: {}", chain(&source)),
            source: Some(Box::new(source)),
        }
    }

    /// A failed request. The error's own URL is dropped: it can carry a one-time ticket.
    pub(crate) fn request(what: &str, url: &str, source: reqwest::Error) -> Self {
        Self::connection(what, url, source.without_url())
    }

    pub(crate) fn socket(message: impl Into<String>) -> Self {
        Self::Rpc {
            tag: "socket".into(),
            message: message.into(),
            cause: None,
        }
    }

    /// The code of a refused tool call.
    #[must_use]
    pub fn tool_code(&self) -> Option<&str> {
        match self {
            Self::Tool { code, .. } => Some(code),
            _ => None,
        }
    }
}

/// An error with those that caused it; `reqwest` names the reason only in the last one.
fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text = format!("{text}: {cause_text}");
        }
        source = cause.source();
    }
    text
}

fn truncate(body: &str) -> &str {
    prefix(body, MAX_BODY_CHARS)
}

/// At most `chars` characters of `text`.
pub(crate) fn prefix(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

/// Codes of a refused tool call ([`Error::Tool`]).
///
/// Mirrors `OrchestratorMcpFailure.code` in upstream `packages/contracts/src/orchestratorMcp.ts`.
pub mod failure_code {
    pub const CAPABILITY_DENIED: &str = "capability_denied";
    pub const PARENT_NOT_ACTIVE: &str = "parent_not_active";
    pub const PROVIDER_UNAVAILABLE: &str = "provider_unavailable";
    pub const MODEL_UNAVAILABLE: &str = "model_unavailable";
    pub const RUNTIME_MODE_ESCALATION_DENIED: &str = "runtime_mode_escalation_denied";
    pub const INTERACTION_MODE_ESCALATION_DENIED: &str = "interaction_mode_escalation_denied";
    pub const TASK_NOT_FOUND: &str = "task_not_found";
    pub const TASK_NOT_CANCELLABLE: &str = "task_not_cancellable";
    pub const THREAD_NOT_FOUND: &str = "thread_not_found";
    pub const RUN_NOT_FOUND: &str = "run_not_found";
    pub const THREAD_NOT_SENDABLE: &str = "thread_not_sendable";
    pub const THREAD_NOT_INTERRUPTIBLE: &str = "thread_not_interruptible";
    pub const INVALID_REQUEST: &str = "invalid_request";
    /// Also stands for a refusal without a code of its own.
    pub const ORCHESTRATION_ERROR: &str = "orchestration_error";
    pub const THREAD_CREDENTIAL_REQUIRED: &str = "thread_credential_required";
    pub const TARGET_REQUIRED: &str = "target_required";
}
