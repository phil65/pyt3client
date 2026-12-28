use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};

use crate::{Reply, Request, TestServer, descriptor};

/// The bearer token [`FakeMcp`] accepts.
pub const TOKEN: &str = "test-token";

type ToolHandler = Box<dyn FnMut(&Value) -> Value + Send>;
type Interceptor = Box<dyn FnMut(&Request) -> Option<Reply> + Send>;

/// Answers `/mcp` like T3 Code's server: sessions, `tools/list`, `tools/call`.
///
/// Tool handlers return the raw MCP `tools/call` result
/// (`{"content": [...], "structuredContent": ..., "isError": ...}`).
#[derive(Default)]
pub struct FakeMcp {
    tools: BTreeMap<String, ToolHandler>,
    /// Asked first; `None` passes the request on.
    pub intercept: Option<Interceptor>,
    /// Answer with `text/event-stream` instead of JSON, as some MCP servers do.
    pub sse: bool,
    pub sessions_opened: usize,
    pub requests: Vec<Request>,
    pub calls: Vec<(String, Value)>,
    /// Answer the next session request with 404, as after a server restart.
    pub drop_session_once: bool,
    pub environment_id: Option<String>,
    /// Page `tools/list` with this many tools per page (`nextCursor`), as MCP allows.
    pub tools_page_size: Option<usize>,
    live_session: Option<String>,
}

impl FakeMcp {
    pub fn tool(&mut self, name: &str, handler: impl FnMut(&Value) -> Value + Send + 'static) {
        self.tools.insert(name.to_owned(), Box::new(handler));
    }

    /// The arguments of every call of `name`, in order.
    #[must_use]
    pub fn calls_of(&self, name: &str) -> Vec<Value> {
        self.calls
            .iter()
            .filter(|(tool, _)| tool == name)
            .map(|(_, arguments)| arguments.clone())
            .collect()
    }

    pub fn handle(&mut self, request: &Request) -> Reply {
        if let Some(reply) = self
            .intercept
            .as_mut()
            .and_then(|intercept| intercept(request))
        {
            return reply;
        }
        if request.path == "/.well-known/t3/environment" {
            return Reply::json(
                200,
                &descriptor(self.environment_id.as_deref().unwrap_or("env-1")),
            );
        }
        self.requests.push(request.clone());
        if request.header("authorization") != Some(&format!("Bearer {TOKEN}")) {
            return Reply::json(401, &json!({"error": "invalid_token"}));
        }
        if request.method == "DELETE" {
            self.live_session = None;
            return Reply::status(200);
        }
        let body = request.json();
        let method = body["method"].as_str().unwrap_or_default();
        if method == "initialize" {
            self.sessions_opened += 1;
            let session = format!("session-{}", self.sessions_opened);
            self.live_session = Some(session.clone());
            let result = json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "T3 Code", "version": "test"},
            });
            return self
                .respond(&body["id"], &result)
                .with_header("mcp-session-id", &session);
        }
        if std::mem::take(&mut self.drop_session_once) {
            self.live_session = None;
        }
        let session = request.header("mcp-session-id");
        if session.is_none() || session != self.live_session.as_deref() {
            return Reply::status(404);
        }
        if request.header("mcp-protocol-version") != Some("2025-06-18") {
            return Reply::status(400);
        }
        match method {
            "notifications/initialized" => Reply::status(202),
            "tools/list" => self.list_tools(&body),
            "tools/call" => self.call_tool(&body),
            _ => error(&body["id"], -32601, &format!("Unknown method {method}")),
        }
    }

    fn list_tools(&self, body: &Value) -> Reply {
        let tools: Vec<Value> = self
            .tools
            .keys()
            .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}))
            .collect();
        let Some(size) = self.tools_page_size else {
            return self.respond(&body["id"], &json!({"tools": tools}));
        };
        let start = body["params"]["cursor"]
            .as_str()
            .map_or(0, |cursor| cursor.parse().expect("our cursor"));
        let end = (start + size).min(tools.len());
        let mut page = json!({"tools": tools[start..end]});
        if end < tools.len() {
            page["nextCursor"] = json!(end.to_string());
        }
        self.respond(&body["id"], &page)
    }

    fn call_tool(&mut self, body: &Value) -> Reply {
        let name = body["params"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let arguments = body["params"]["arguments"].clone();
        self.calls.push((name.clone(), arguments.clone()));
        let Some(handler) = self.tools.get_mut(&name) else {
            return error(&body["id"], -32602, &format!("Tool {name} not found"));
        };
        let timeout = arguments["timeoutMs"].as_f64().unwrap_or_default();
        let result = if name == "t3_thread_wait" && !(1.0..=45_000.0).contains(&timeout) {
            tool_failure(
                "orchestration_error",
                &format!("timeoutMs ({timeout}) must be between 1 and 45000 ms"),
            )
        } else {
            handler(&arguments)
        };
        self.respond(&body["id"], &result)
    }

    fn respond(&self, id: &Value, result: &Value) -> Reply {
        let message = json!({"jsonrpc": "2.0", "id": id, "result": result});
        if self.sse {
            let progress =
                json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}});
            let events =
                format!("event: message\ndata: {progress}\n\nevent: message\ndata: {message}\n\n");
            return Reply::text(200, "text/event-stream", &events);
        }
        Reply::json(200, &message)
    }

    /// Serve this environment on a loopback port.
    pub async fn start(self) -> McpServer {
        let state = Arc::new(Mutex::new(self));
        let shared = Arc::clone(&state);
        let server =
            TestServer::start(move |request| shared.lock().expect("no panic").handle(&request))
                .await;
        McpServer {
            url: server.url.clone(),
            state,
            _server: server,
        }
    }
}

fn error(id: &Value, code: i64, message: &str) -> Reply {
    Reply::json(
        200,
        &json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    )
}

/// A running [`FakeMcp`].
pub struct McpServer {
    pub url: String,
    state: Arc<Mutex<FakeMcp>>,
    _server: TestServer,
}

impl McpServer {
    /// The environment, to look at what it got or to change it.
    pub fn state(&self) -> MutexGuard<'_, FakeMcp> {
        self.state.lock().expect("no panic")
    }
}

/// A successful T3 tool result: JSON text block plus `structuredContent`.
#[must_use]
pub fn tool_result(payload: Value) -> Value {
    let mut result = tool_text(&payload);
    result["structuredContent"] = payload;
    result
}

/// The result of a tool without an `outputSchema`: a JSON text block only.
#[must_use]
pub fn tool_text(payload: &Value) -> Value {
    json!({"content": [{"type": "text", "text": payload.to_string()}]})
}

/// A T3 tool refusal, as `OrchestratorMcpFailure` text with `isError`.
#[must_use]
pub fn tool_failure(code: &str, message: &str) -> Value {
    let failure = json!({"_tag": "OrchestratorMcpFailure", "code": code, "message": message});
    json!({"content": [{"type": "text", "text": failure.to_string()}], "isError": true})
}
