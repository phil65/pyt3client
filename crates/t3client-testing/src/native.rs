use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::{SinkExt, StreamExt};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use crate::{Reply, Request, TestServer, descriptor};

/// The server's end of an RPC socket.
pub struct RpcConnection {
    socket: WebSocketStream<TokioIo<Upgraded>>,
    log: Arc<Mutex<Vec<Value>>>,
}

impl RpcConnection {
    pub(crate) fn new(socket: WebSocketStream<TokioIo<Upgraded>>) -> Self {
        Self {
            socket,
            log: Arc::default(),
        }
    }

    /// The next frame of the client; `None` once it closed the socket.
    pub async fn receive(&mut self) -> Option<Value> {
        loop {
            match self.socket.next().await? {
                Ok(Message::Text(text)) => {
                    let frame: Value = serde_json::from_str(&text).expect("a JSON frame");
                    self.log.lock().expect("no panic").push(frame.clone());
                    return Some(frame);
                }
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    /// The next `Request` frame, skipping others.
    pub async fn request(&mut self) -> Option<Value> {
        loop {
            let frame = self.receive().await?;
            if frame["_tag"] == "Request" {
                return Some(frame);
            }
        }
    }

    pub async fn send(&mut self, frame: Value) {
        self.send_text(&frame.to_string()).await;
    }

    pub async fn send_text(&mut self, text: &str) {
        // The client may be gone already.
        let _ = self.socket.send(Message::text(text)).await;
    }

    /// Send items of the stream that `request` started.
    pub async fn chunk(&mut self, request: &Value, values: Value) {
        self.send(json!({"_tag": "Chunk", "requestId": request["id"], "values": values}))
            .await;
    }

    /// End `request` with a result.
    pub async fn succeed(&mut self, request: &Value, value: Value) {
        let exit = json!({"_tag": "Success", "value": value});
        self.send(json!({"_tag": "Exit", "requestId": request["id"], "exit": exit}))
            .await;
    }

    /// End `request` with a typed error.
    pub async fn fail(&mut self, request: &Value, tag: &str, message: &str) {
        let cause = json!([{"_tag": "Fail", "error": {"_tag": tag, "message": message}}]);
        let exit = json!({"_tag": "Failure", "cause": cause});
        self.send(json!({"_tag": "Exit", "requestId": request["id"], "exit": exit}))
            .await;
    }

    pub async fn close(&mut self) {
        let _ = self.socket.close(None).await;
    }

    /// Read what the client still sends, until it closes the socket.
    pub async fn wait_closed(&mut self) {
        while self.receive().await.is_some() {}
    }
}

/// A running environment with a native surface.
pub struct NativeServer {
    pub url: String,
    received: Arc<Mutex<Vec<Value>>>,
    requests: Arc<Mutex<Vec<Request>>>,
    _server: TestServer,
}

impl NativeServer {
    /// Every frame the client sent.
    #[must_use]
    pub fn received(&self) -> Vec<Value> {
        self.received.lock().expect("no panic").clone()
    }

    /// Tag and payload of the client's RPC requests.
    #[must_use]
    pub fn rpc_requests(&self) -> Vec<(String, Value)> {
        let received = self.received();
        let requests = received
            .into_iter()
            .filter(|frame| frame["_tag"] == "Request");
        requests
            .map(|frame| {
                (
                    frame["tag"].as_str().expect("a tag").to_owned(),
                    frame["payload"].clone(),
                )
            })
            .collect()
    }

    /// The HTTP requests, except for the descriptor.
    pub fn requests(&self) -> MutexGuard<'_, Vec<Request>> {
        self.requests.lock().expect("no panic")
    }

    /// The socket's address, as `RpcSocket` takes it.
    #[must_use]
    pub fn socket_url(&self) -> String {
        format!("{}/ws", self.url.replacen("http", "ws", 1))
    }
}

/// An environment that takes the pairing token `GOOD` and the bearer `bearer-1`, and runs `script`
/// on each socket.
pub async fn native_server<F>(
    script: impl Fn(RpcConnection) -> F + Send + Sync + 'static,
) -> NativeServer
where
    F: Future<Output = ()> + Send + 'static,
{
    let received = Arc::<Mutex<Vec<Value>>>::default();
    let requests = Arc::<Mutex<Vec<Request>>>::default();
    let (log, seen, script) = (
        Arc::clone(&received),
        Arc::clone(&requests),
        Arc::new(script),
    );
    let server = TestServer::start(move |request| {
        if request.path == "/.well-known/t3/environment" {
            return Reply::json(200, &descriptor("env-1"));
        }
        seen.lock().expect("no panic").push(request.clone());
        match request.path.as_str() {
            "/oauth/token" if request.form()["subject_token"] == "GOOD" => Reply::json(
                200,
                &json!({"access_token": "bearer-1", "expires_in": 3600, "scope": "a b"}),
            ),
            "/oauth/token" => Reply::json(400, &json!({"error": "invalid_grant"})),
            "/api/auth/websocket-ticket"
                if request.header("authorization") == Some("Bearer bearer-1") =>
            {
                Reply::json(200, &json!({"ticket": "t/1+", "expiresAt": "x"}))
            }
            "/api/auth/websocket-ticket" => Reply::json(401, &json!({"error": "unauthorized"})),
            "/ws" => {
                let (log, script) = (Arc::clone(&log), Arc::clone(&script));
                Reply::WebSocket(Box::new(move |mut connection| {
                    connection.log = log;
                    Box::pin(async move { script(connection).await })
                }))
            }
            _ => Reply::status(404),
        }
    })
    .await;
    NativeServer {
        url: server.url.clone(),
        received,
        requests,
        _server: server,
    }
}

/// A native surface that answers each method with a fixed value and streams fixed items.
#[derive(Clone, Default)]
pub struct FakeNative {
    /// Result per method.
    pub results: HashMap<String, Value>,
    /// Error (tag and message) per method.
    pub failures: HashMap<String, (String, String)>,
    /// Items per streaming method, sent one by one.
    pub streams: HashMap<String, Vec<Value>>,
    /// End the streams after their items; a live one stays open.
    pub end_streams: bool,
    /// Methods that get no answer.
    pub silent: Vec<String>,
    /// Hold the answer to a method until this many stream items were taken.
    pub answer_after: HashMap<String, usize>,
}

impl FakeNative {
    #[must_use]
    pub fn result(mut self, method: &str, value: Value) -> Self {
        self.results.insert(method.to_owned(), value);
        self
    }

    #[must_use]
    pub fn stream(mut self, method: &str, items: Vec<Value>) -> Self {
        self.streams.insert(method.to_owned(), items);
        self
    }

    pub async fn start(self) -> NativeServer {
        native_server(move |connection| self.clone().run(connection)).await
    }

    async fn run(self, mut connection: RpcConnection) {
        let mut streams: HashMap<String, (Value, VecDeque<Value>)> = HashMap::new();
        let mut held: Vec<(Value, usize)> = Vec::new();
        let mut taken = 0;
        while let Some(frame) = connection.receive().await {
            match frame["_tag"].as_str().unwrap_or_default() {
                "Request" => {
                    let method = frame["tag"].as_str().expect("a tag").to_owned();
                    if let Some(items) = self.streams.get(&method) {
                        let id = frame["id"].as_str().expect("an id").to_owned();
                        streams.insert(id.clone(), (frame, items.clone().into()));
                        self.advance(&mut connection, &mut streams, &id).await;
                    } else if let Some(after) = self.answer_after.get(&method) {
                        held.push((frame, *after));
                    } else {
                        self.answer(&mut connection, &frame).await;
                    }
                }
                "Ack" => {
                    taken += 1;
                    let id = frame["requestId"].as_str().expect("an id").to_owned();
                    self.advance(&mut connection, &mut streams, &id).await;
                }
                _ => {}
            }
            for (request, after) in std::mem::take(&mut held) {
                if taken >= after {
                    self.answer(&mut connection, &request).await;
                } else {
                    held.push((request, after));
                }
            }
        }
    }

    async fn advance(
        &self,
        connection: &mut RpcConnection,
        streams: &mut HashMap<String, (Value, VecDeque<Value>)>,
        id: &str,
    ) {
        let Some((request, items)) = streams.get_mut(id) else {
            return;
        };
        if let Some(item) = items.pop_front() {
            connection.chunk(request, json!([item])).await;
        } else if self.end_streams {
            connection.succeed(request, Value::Null).await;
        }
    }

    async fn answer(&self, connection: &mut RpcConnection, request: &Value) {
        let method = request["tag"].as_str().expect("a tag");
        if self.silent.iter().any(|silent| silent == method) {
            return;
        }
        if let Some((tag, message)) = self.failures.get(method) {
            return connection.fail(request, tag, message).await;
        }
        match self.results.get(method) {
            Some(value) => connection.succeed(request, value.clone()).await,
            None => connection.fail(request, "Unexpected", method).await,
        }
    }
}
