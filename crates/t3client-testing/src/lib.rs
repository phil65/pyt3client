//! In-process stand-ins for a T3 Code environment.
//!
//! - [`TestServer`]: a small HTTP server with a scripted handler, which can also delay an answer,
//!   drop a connection or upgrade to a WebSocket.
//! - [`FakeMcp`]: answers `/mcp` like T3 Code's server (sessions, `tools/list`, `tools/call`).
//! - [`FakeOAuth`]: checks the sign-in flow the way `apps/server/src/auth/McpOAuth.ts` does.
//! - [`FakeNative`], [`native_server`]: the native sign-in and Effect RPC over a WebSocket.

mod http;
mod mcp;
mod native;
mod oauth;

pub use http::{Reply, Request, TestServer};
pub use mcp::{FakeMcp, McpServer, TOKEN, tool_failure, tool_result, tool_text};
pub use native::{FakeNative, NativeServer, RpcConnection, native_server};
pub use oauth::{FakeOAuth, OAuthServer};

use serde_json::{Value, json};

/// The public environment descriptor, which clients read before they send a token.
#[must_use]
pub fn descriptor(environment_id: &str) -> Value {
    json!({
        "environmentId": environment_id,
        "label": "test",
        "platform": {"os": "linux", "arch": "x64"},
        "serverVersion": "test",
        "capabilities": {},
    })
}
