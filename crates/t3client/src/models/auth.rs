//! Models for signing in to a T3 Code environment.
//!
//! Upstream schemas live in `packages/contracts/src/auth.ts`
//! (<https://github.com/pingdotgg/t3code>); names are noted per model.

use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};

/// Upstream `ProviderInteractionMode`.
pub use super::tools::InteractionMode;
/// Access level an outside MCP client is approved at (upstream `AuthMcpClientAccess`).
///
/// - `read-only`: read projects, threads, providers and models.
/// - `approval-required` ("Supervised") through `full-access`: also start, message and stop
///   threads. A thread the client starts or steers can never run with a broader runtime mode than
///   this level.
///
/// A plain pairing code must carry the scopes the level needs (upstream `mcpClientScopes`):
/// `orchestration:read` for `read-only`, plus `orchestration:operate` for the others, plus
/// `settings:write` and `source-control:write` for `full-access`. The default code from
/// `t3 auth pairing create` carries all of them.
pub use super::tools::McpAccess;
/// Upstream `RuntimeMode` (`packages/contracts/src/providerPolicy.ts`).
pub use super::tools::RuntimeMode;

/// `GET /.well-known/oauth-authorization-server` (upstream `AuthMcpAuthorizationServerMetadata`).
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct AuthorizationServerMetadata {
    pub token_endpoint: String,
    pub registration_endpoint: String,
    /// RFC 7009 token revocation endpoint; absent on older environments.
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
}

/// `POST /oauth/mcp/register` result (upstream `AuthMcpRegisteredClient`).
///
/// Registration is stateless: `client_id` is a signed blob of the metadata, so registering costs
/// the server nothing and needs no cleanup.
#[derive(Deserialize)]
pub(crate) struct RegisteredClient {
    pub client_id: String,
}

/// `POST /oauth/mcp/decision` result (upstream `AuthMcpApprovalRedirect`).
///
/// `redirect_to` is the registered redirect URI carrying `code` and `state`, or `error` and
/// `error_description` when the approval failed.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApprovalRedirect {
    pub redirect_to: String,
}

#[derive(Deserialize)]
pub(crate) enum TokenType {
    Bearer,
}

/// `POST /oauth/mcp/token` result (upstream `AuthMcpTokenResult`).
#[derive(Deserialize)]
pub(crate) struct McpTokenResult {
    pub access_token: SecretString,
    #[serde(rename = "token_type")]
    pub _token_type: TokenType,
    /// Seconds. Outside MCP clients get a fixed 30 days; their sessions do not renew.
    pub expires_in: f64,
    /// Space-separated scopes, such as `orchestration:read orchestration:operate`.
    pub scope: String,
}

/// `POST /oauth/token` result.
#[derive(Deserialize)]
pub(crate) struct NativeTokenResult {
    pub access_token: SecretString,
    pub expires_in: f64,
    #[serde(default)]
    pub scope: String,
}

/// The time `seconds` from now, to the microsecond (as pyt3client saves it).
pub(crate) fn expiry(seconds: f64) -> DateTime<Utc> {
    let lifetime = TimeDelta::try_milliseconds((seconds * 1000.0) as i64).unwrap_or(TimeDelta::MAX);
    let now = Utc::now().trunc_subsecs(6);
    now.checked_add_signed(lifetime)
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn expose<S: Serializer>(secret: &SecretString, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(secret.expose_secret())
}

/// What a successful sign-in yields; persist it to reconnect without pairing again.
///
/// The token is an ordinary environment session with subject `mcp-client`. `/mcp` is the only
/// endpoint that accepts it: the native WebSocket RPC and REST API reject this subject, because
/// their surface would let the client act above its approved level. Revoke it with
/// [`revoke`](crate::revoke), or in T3 Code under Settings -> Sharing & access.
///
/// `Debug` hides the token. **`Serialize` writes it out**, for the
/// [credentials file](crate::credentials).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct T3Credentials {
    /// Environment origin without a trailing slash, such as `http://127.0.0.1:3773`.
    pub base_url: String,
    /// The environment the token belongs to; every session starts by checking it.
    pub environment_id: String,
    #[serde(serialize_with = "expose")]
    pub access_token: SecretString,
    pub expires_at: DateTime<Utc>,
    pub scopes: Vec<String>,
    pub access: McpAccess,
    pub client_id: String,
}

/// A sign-in for T3 Code's native surface: its WebSocket RPC and REST API.
///
/// That surface is what the web, desktop and mobile clients use. It streams a thread's events as
/// they happen and can answer approvals, which `/mcp` cannot. It rejects MCP tokens, and `/mcp`
/// rejects this one, so a client that uses both holds two sign-ins. Obtained by exchanging a
/// one-time pairing token (`t3 auth pairing create`, or Settings -> Sharing & access) with
/// [`sign_in_native`](crate::native::sign_in_native).
///
/// `Debug` hides the token. **`Serialize` writes it out**, for the
/// [credentials file](crate::credentials).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct T3NativeCredentials {
    /// Environment origin without a trailing slash.
    pub base_url: String,
    #[serde(serialize_with = "expose")]
    pub access_token: SecretString,
    pub expires_at: DateTime<Utc>,
    pub scopes: Vec<String>,
    /// The environment the token belongs to; `None` in sign-ins saved by older versions.
    #[serde(default)]
    pub environment_id: Option<String>,
}

/// What both kinds of sign-in have in common.
pub trait SignIn {
    fn base_url(&self) -> &str;
    fn environment_id(&self) -> Option<&str>;
    fn expires_at(&self) -> DateTime<Utc>;

    #[must_use]
    fn is_expired(&self) -> bool {
        self.expires_at() <= Utc::now()
    }
}

impl SignIn for T3Credentials {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn environment_id(&self) -> Option<&str> {
        Some(&self.environment_id)
    }

    fn expires_at(&self) -> DateTime<Utc> {
        self.expires_at
    }
}

impl SignIn for T3NativeCredentials {
    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn environment_id(&self) -> Option<&str> {
        self.environment_id.as_deref()
    }

    fn expires_at(&self) -> DateTime<Utc> {
        self.expires_at
    }
}
