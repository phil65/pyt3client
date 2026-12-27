//! Snapshot `initialize` + `tools/list` from a live server.
//!
//! Kept apart from the `t3client` library, so a snapshot can be taken and generated from even
//! while the generated models do not compile.

use std::error::Error;

use reqwest::Client;
use reqwest::header::HeaderMap;
use serde_json::ser::PrettyFormatter;
use serde_json::{Serializer, Value, json};

/// The MCP revision T3's server speaks; see `PROTOCOL_VERSION` in
/// `apps/server/src/peer/PeerMcpClient.ts` upstream.
const PROTOCOL_VERSION: &str = "2025-06-18";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Session<'a> {
    client: Client,
    endpoint: String,
    token: &'a str,
    id: Option<String>,
}

impl Session<'_> {
    /// Send a message; the answer's headers and body (`Null` when empty).
    async fn post(&self, message: &Value) -> Result<(HeaderMap, Value)> {
        let mut request = self
            .client
            .post(&self.endpoint)
            .bearer_auth(self.token)
            .header("accept", "application/json, text/event-stream")
            .json(message);
        if let Some(id) = &self.id {
            request = request
                .header("mcp-session-id", id)
                .header("mcp-protocol-version", PROTOCOL_VERSION);
        }
        let response = request.send().await?.error_for_status()?;
        let headers = response.headers().clone();
        let text = response.text().await?;
        let is_sse = headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/event-stream"));
        let body = if is_sse {
            text.lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim)
                .collect()
        } else {
            text
        };
        let value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&body)?
        };
        Ok((headers, value))
    }
}

/// The snapshot file's content.
pub async fn snapshot(url: &str, token: &str) -> Result<String> {
    let mut session = Session {
        client: Client::new(),
        endpoint: format!("{}/mcp", url.trim_end_matches('/')),
        token,
        id: None,
    };
    let (headers, initialized) = session
        .post(&json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "t3client-codegen", "version": "1"},
            },
        }))
        .await?;
    let id = headers
        .get("mcp-session-id")
        .ok_or("the server did not start an MCP session")?;
    session.id = Some(id.to_str()?.to_owned());
    session
        .post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .await?;

    let mut tools: Vec<Value> = Vec::new();
    let mut params = json!({});
    loop {
        let (_, listed) = session
            .post(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": params}))
            .await?;
        let page = listed["result"]["tools"]
            .as_array()
            .ok_or_else(|| format!("no tools in {listed}"))?;
        tools.extend(page.iter().cloned());
        match listed["result"]["nextCursor"].as_str() {
            Some(cursor) if !cursor.is_empty() => params = json!({"cursor": cursor}),
            _ => break,
        }
    }
    session
        .client
        .delete(&session.endpoint)
        .bearer_auth(token)
        .header("mcp-session-id", session.id.as_deref().unwrap_or_default())
        .header("mcp-protocol-version", PROTOCOL_VERSION)
        .send()
        .await?;

    tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let snapshot = json!({"serverInfo": initialized["result"]["serverInfo"], "tools": tools});
    let mut out = Vec::new();
    let mut serializer = Serializer::with_formatter(&mut out, PrettyFormatter::with_indent(b" "));
    serde::Serialize::serialize(&snapshot, &mut serializer)?;
    Ok(String::from_utf8(out)? + "\n")
}
