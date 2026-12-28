//! Effect RPC over a WebSocket, the protocol of T3 Code's native clients.
//!
//! Frames are JSON objects tagged by `_tag` (upstream, vendored Effect:
//! `.repos/effect/packages/effect/src/rpc/RpcMessage.ts`):
//!
//! - client -> server: `Request {id, tag, payload, headers}`; `Ack {requestId}` after each chunk of
//!   a stream (the server sends the next chunk once acked); `Interrupt {requestId, interruptors}` to
//!   end a request early; `Ping`.
//! - server -> client: `Chunk {requestId, values}` (items of a stream); `Exit {requestId, exit}`,
//!   where `exit` is `{_tag: "Success", value}` or `{_tag: "Failure", cause: [...]}`;
//!   `Defect {defect}` and `ClientProtocolError`, which end every request; `Pong`.
//!
//! Methods (`tag`) and their payloads are in upstream `packages/contracts/src/rpc.ts` and
//! `orchestrationV2.ts` (`ORCHESTRATION_V2_WS_METHODS`).

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, Stream, StreamExt};
use reqwest::header::{
    CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use reqwest::{Client, StatusCode, Upgraded, Version};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::{client::generate_key, derive_accept_key};
use tokio_tungstenite::tungstenite::protocol::{Message, Role, WebSocketConfig};
use tracing::{debug, warn};

use crate::error::{Error, Result, prefix};
use crate::http;
use crate::json;

/// Interval of RPC `Ping`s, which keep idle subscriptions open through proxies.
const KEEPALIVE: Duration = Duration::from_secs(15);

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_DETAIL_CHARS: usize = 500;

/// What the reader hands to the request a frame answers. The channel closes with the socket.
enum Delivery {
    Chunk(Vec<Value>),
    Success(Value),
    Failure {
        message: String,
        cause: Value,
    },
    /// A frame for this request that could not be decoded.
    Unreadable(String),
}

enum Outgoing {
    Frame(Value),
    Close(oneshot::Sender<()>),
}

#[derive(Default)]
struct State {
    requests: HashMap<String, mpsc::UnboundedSender<Delivery>>,
    next_id: u64,
    /// Why the socket ended, once it did.
    closed: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    outgoing: mpsc::UnboundedSender<Outgoing>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, frame: Value) {
        // Fails only once the socket ended, which every request learns from the reader.
        let _ = self.outgoing.send(Outgoing::Frame(frame));
    }

    /// Mark the socket as ended; every open request fails once it has read what came before.
    fn end(&self, reason: &str) {
        let mut state = self.state();
        state.closed.get_or_insert_with(|| reason.to_owned());
        state.requests.clear();
    }

    fn closed_error(&self) -> Error {
        Error::socket(
            self.state()
                .closed
                .as_deref()
                .unwrap_or("the connection closed"),
        )
    }
}

struct Connection {
    shared: Arc<Shared>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Connection {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Requests and streams over one Effect RPC WebSocket; many may run at once.
///
/// Clones share the socket. It closes when the last clone and stream are dropped, or with
/// [`close`](Self::close).
#[derive(Clone)]
pub struct RpcSocket {
    connection: Arc<Connection>,
}

impl std::fmt::Debug for RpcSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.connection.shared.state();
        f.debug_struct("RpcSocket")
            .field("open_requests", &state.requests.len())
            .field("closed", &state.closed)
            .finish_non_exhaustive()
    }
}

impl RpcSocket {
    /// Open the socket at `url` (`ws://` or `wss://`, with its `wsTicket`).
    ///
    /// # Errors
    ///
    /// [`Error::Connection`] when the socket could not be opened (refused, failed handshake,
    /// timeout).
    pub async fn connect(url: &str) -> Result<Self> {
        Self::connect_with(&http::client()?, url).await
    }

    /// [`connect`](Self::connect) with a client of yours, for its proxy and TLS settings. It must
    /// speak HTTP/1.1 (in `reqwest`: no `http2` feature, or `http1_only`).
    ///
    /// # Errors
    ///
    /// As [`connect`](Self::connect).
    pub async fn connect_with(client: &Client, url: &str) -> Result<Self> {
        // Without the query: it carries the one-time `wsTicket`.
        let address = url.split('?').next().unwrap_or_default();
        let opened = timeout(OPEN_TIMEOUT, open(client, url, address)).await;
        let socket =
            opened.unwrap_or_else(|error| Err(Error::connection("websocket", address, error)))?;
        let (sink, stream) = socket.split();
        let (outgoing, frames) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            outgoing,
        });
        let tasks = [
            tokio::spawn(read(Arc::clone(&shared), stream)),
            tokio::spawn(write(Arc::clone(&shared), sink, frames)),
        ];
        Ok(Self {
            connection: Arc::new(Connection { shared, tasks }),
        })
    }

    fn request(&self, tag: &str, payload: &Value) -> Result<Request> {
        let shared = &self.connection.shared;
        let (sender, deliveries) = mpsc::unbounded_channel();
        let id = {
            let mut state = shared.state();
            if let Some(reason) = &state.closed {
                return Err(Error::socket(reason));
            }
            state.next_id += 1;
            let id = state.next_id.to_string();
            state.requests.insert(id.clone(), sender);
            id
        };
        shared.send(
            json!({"_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": []}),
        );
        Ok(Request {
            connection: Arc::clone(&self.connection),
            id,
            tag: tag.to_owned(),
            deliveries,
        })
    }

    /// Send a request and return its result.
    ///
    /// Dropping the future does not stop the request on the server.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the request failed, or the socket closed before it ended.
    pub async fn call(&self, tag: &str, payload: &Value) -> Result<Value> {
        let mut request = self.request(tag, payload)?;
        loop {
            match request.deliveries.recv().await {
                Some(Delivery::Success(value)) => return Ok(value),
                Some(Delivery::Failure { message, cause }) => {
                    return Err(request.failure(message, cause));
                }
                Some(Delivery::Unreadable(message)) => return Err(Error::socket(message)),
                // Not expected for a plain request
                Some(Delivery::Chunk(_)) => {}
                None => return Err(request.connection.shared.closed_error()),
            }
        }
    }

    /// Send a streaming request; its items arrive until the server ends it.
    ///
    /// Dropping the stream early interrupts the request on the server.
    ///
    /// # Errors
    ///
    /// [`Error::Rpc`] when the socket is closed.
    pub fn stream(&self, tag: &str, payload: &Value) -> Result<RpcStream> {
        let request = self.request(tag, payload)?;
        Ok(RpcStream {
            request,
            items: VecDeque::new(),
            ended: false,
        })
    }

    /// Close the socket; open requests fail.
    pub async fn close(&self) {
        let (done, closed) = oneshot::channel();
        if self
            .connection
            .shared
            .outgoing
            .send(Outgoing::Close(done))
            .is_ok()
        {
            let _ = timeout(CLOSE_TIMEOUT, closed).await;
        }
        self.connection.shared.end("the connection was closed");
        for task in &self.connection.tasks {
            task.abort();
        }
    }
}

/// One request the server has not ended yet; dropping it stops listening for its frames.
struct Request {
    connection: Arc<Connection>,
    id: String,
    tag: String,
    deliveries: mpsc::UnboundedReceiver<Delivery>,
}

impl Request {
    fn failure(&self, message: String, cause: Value) -> Error {
        Error::Rpc {
            tag: self.tag.clone(),
            message,
            cause: Some(cause),
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.connection.shared.state().requests.remove(&self.id);
    }
}

/// The items of a streaming request, as JSON.
pub struct RpcStream {
    request: Request,
    items: VecDeque<Value>,
    ended: bool,
}

impl std::fmt::Debug for RpcStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcStream")
            .field("tag", &self.request.tag)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl RpcStream {
    /// The next item, or `None` once the server ended the stream. An error is the last item.
    pub async fn next(&mut self) -> Option<Result<Value>> {
        std::future::poll_fn(|context| self.poll_item(context)).await
    }

    fn poll_item(&mut self, context: &mut Context<'_>) -> Poll<Option<Result<Value>>> {
        loop {
            if let Some(item) = self.items.pop_front() {
                return Poll::Ready(Some(Ok(item)));
            }
            if self.ended {
                return Poll::Ready(None);
            }
            let error = match ready!(self.request.deliveries.poll_recv(context)) {
                Some(Delivery::Chunk(items)) => {
                    // The server waits for this before it sends more.
                    self.request
                        .connection
                        .shared
                        .send(json!({"_tag": "Ack", "requestId": self.request.id}));
                    self.items = items.into();
                    continue;
                }
                Some(Delivery::Success(_)) => {
                    self.ended = true;
                    return Poll::Ready(None);
                }
                Some(Delivery::Failure { message, cause }) => self.request.failure(message, cause),
                Some(Delivery::Unreadable(message)) => {
                    // The server goes on.
                    self.interrupt();
                    Error::socket(message)
                }
                None => self.request.connection.shared.closed_error(),
            };
            self.ended = true;
            return Poll::Ready(Some(Err(error)));
        }
    }

    fn interrupt(&self) {
        let id = &self.request.id;
        self.request
            .connection
            .shared
            .send(json!({"_tag": "Interrupt", "requestId": id, "interruptors": []}));
    }
}

impl Stream for RpcStream {
    type Item = Result<Value>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_item(context)
    }
}

impl Drop for RpcStream {
    fn drop(&mut self) {
        if !self.ended {
            self.interrupt();
        }
    }
}

type Socket = WebSocketStream<Upgraded>;

/// The WebSocket handshake, as a plain HTTP upgrade: so the socket goes through the same proxy and
/// TLS settings as every other request.
async fn open(client: &Client, url: &str, address: &str) -> Result<Socket> {
    let refused = |message: String| Error::Connection {
        message: format!("websocket: {address}: {message}"),
        source: None,
    };
    let http_url = match url.split_once("://") {
        Some(("ws", rest)) => format!("http://{rest}"),
        Some(("wss", rest)) => format!("https://{rest}"),
        _ => return Err(refused("not a ws:// or wss:// address".to_owned())),
    };
    let key = generate_key();
    let response = client
        .get(http_url)
        .version(Version::HTTP_11)
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .header(SEC_WEBSOCKET_VERSION, "13")
        .header(SEC_WEBSOCKET_KEY, &key)
        .send()
        .await
        .map_err(|error| Error::request("websocket", address, error))?;
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(refused(format!(
            "the server answered HTTP {}",
            response.status().as_u16()
        )));
    }
    let accepted = response.headers().get(SEC_WEBSOCKET_ACCEPT);
    if accepted.is_none_or(|accepted| accepted != derive_accept_key(key.as_bytes()).as_str()) {
        return Err(refused(
            "the server did not accept the WebSocket handshake".to_owned(),
        ));
    }
    let upgraded = response
        .upgrade()
        .await
        .map_err(|error| Error::request("websocket", address, error))?;
    let config = WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None);
    Ok(WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await)
}

async fn write(
    shared: Arc<Shared>,
    mut sink: SplitSink<Socket, Message>,
    mut frames: mpsc::UnboundedReceiver<Outgoing>,
) {
    let mut keepalive = interval(KEEPALIVE);
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
    keepalive.tick().await; // The first tick is immediate.
    loop {
        let frame = tokio::select! {
            next = frames.recv() => match next {
                Some(Outgoing::Frame(frame)) => frame,
                Some(Outgoing::Close(done)) => {
                    let _ = sink.send(Message::Close(None)).await;
                    let _ = done.send(());
                    return;
                }
                None => return,
            },
            _ = keepalive.tick() => json!({"_tag": "Ping"}),
        };
        if let Err(error) = sink.send(Message::text(frame.to_string())).await {
            // What the server sent before is still to be read; the reader ends the socket.
            debug!(%error, "writing to the socket failed");
            frames.close();
            let _ = shared;
            return;
        }
    }
}

async fn read(shared: Arc<Shared>, mut stream: SplitStream<Socket>) {
    let reason = loop {
        let frame = match stream.next().await {
            Some(Ok(Message::Text(text))) => text.as_bytes().to_vec(),
            Some(Ok(Message::Binary(data))) => data.to_vec(),
            Some(Ok(Message::Close(frame))) => {
                break match frame {
                    Some(frame) if !frame.reason.is_empty() => {
                        format!(
                            "the connection closed: {} ({})",
                            frame.reason,
                            u16::from(frame.code)
                        )
                    }
                    Some(frame) => format!("the connection closed ({})", u16::from(frame.code)),
                    None => "the connection closed".to_owned(),
                };
            }
            Some(Ok(_)) => continue,
            Some(Err(error)) => break format!("the connection closed: {error}"),
            None => break "the connection closed".to_owned(),
        };
        if let Err(reason) = shared.receive(&frame) {
            break reason;
        }
    };
    shared.end(&reason);
}

impl Shared {
    /// Route a frame to the request it answers; an error ends the socket.
    fn receive(&self, raw: &[u8]) -> std::result::Result<(), String> {
        let Ok(mut frame) = json::parse(raw) else {
            warn!(bytes = raw.len(), "ignoring an RPC frame that is not JSON");
            return Ok(());
        };
        let delivery = match frame["_tag"].as_str().unwrap_or_default() {
            "Ping" => {
                self.send(json!({"_tag": "Pong"}));
                return Ok(());
            }
            "Pong" => return Ok(()),
            "Defect" => return Err(format!("server defect: {}", quote(&frame["defect"]))),
            "ClientProtocolError" => {
                return Err(format!("protocol error: {}", quote(&frame["error"])));
            }
            "Chunk" => match frame["values"].take() {
                Value::Array(values) => Ok(Delivery::Chunk(values)),
                _ => Err("a chunk without a list of values"),
            },
            "Exit" => exit(frame["exit"].take()),
            _ => Err("an unknown kind of frame"),
        };
        let id = match &frame["requestId"] {
            Value::String(id) => id.clone(),
            Value::Number(id) => id.to_string(),
            _ => String::new(),
        };
        let state = self.state();
        let Some(request) = state.requests.get(&id) else {
            debug!(id, "ignoring an RPC frame for no open request");
            return Ok(());
        };
        let _ = request.send(delivery.unwrap_or_else(|problem| {
            warn!(id, problem, "unreadable RPC frame");
            Delivery::Unreadable(format!("unreadable RPC frame: {problem}"))
        }));
        Ok(())
    }
}

fn exit(mut exit: Value) -> std::result::Result<Delivery, &'static str> {
    match exit["_tag"].as_str() {
        Some("Success") => Ok(Delivery::Success(exit["value"].take())),
        Some("Failure") => Ok(Delivery::Failure {
            message: failure_message(&exit["cause"]),
            cause: exit,
        }),
        _ => Err("an exit that is neither a success nor a failure"),
    }
}

/// A readable message for a failed request: the typed error's message if it has one.
fn failure_message(causes: &Value) -> String {
    for cause in causes.as_array().into_iter().flatten() {
        match cause["_tag"].as_str() {
            Some("Fail") => {
                let error = &cause["error"];
                return match (error["_tag"].as_str(), error["message"].as_str()) {
                    (Some(tag), Some(message)) => format!("{tag}: {message}"),
                    (None, Some(message)) => message.to_owned(),
                    _ => quote(error),
                };
            }
            Some("Die") => return format!("defect: {}", quote(&cause["defect"])),
            Some("Interrupt") => return "interrupted".to_owned(),
            _ => {}
        }
    }
    "failed".to_owned()
}

fn quote(value: &Value) -> String {
    prefix(&value.to_string(), MAX_DETAIL_CHARS).to_owned()
}
