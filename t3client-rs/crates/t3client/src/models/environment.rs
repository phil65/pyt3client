//! The public descriptor every T3 Code environment serves without authentication.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Upstream `ExecutionEnvironmentPlatform` (`packages/contracts/src/environment.ts`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentPlatform {
    pub os: String,
    pub arch: String,
    /// Forward compatible upstream (`EnvironmentMachineKind`), so a plain string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `GET /.well-known/t3/environment`.
///
/// Upstream `ExecutionEnvironmentDescriptor` in `packages/contracts/src/environment.ts`. Clients
/// read it before sending any credential: an address only gets a token when it reports the
/// expected `environment_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentDescriptor {
    /// Stable across restarts and address changes; identifies the environment.
    pub environment_id: String,
    pub label: String,
    pub platform: EnvironmentPlatform,
    pub server_version: String,
    /// Version of the native WebSocket RPC protocol (`ORCHESTRATION_PROTOCOL_VERSION`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestration_protocol_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_migration: Option<i64>,
    /// Feature flags (upstream `ExecutionEnvironmentCapabilities`).
    ///
    /// Dozens of mostly-boolean flags that grow with every release, so kept as a map; use
    /// [`supports`](Self::supports) to check one.
    pub capabilities: Map<String, Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl EnvironmentDescriptor {
    /// Whether the server advertises `capability` (such as `mcpApprovalCodes`) as enabled.
    #[must_use]
    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities.get(capability) == Some(&Value::Bool(true))
    }
}
