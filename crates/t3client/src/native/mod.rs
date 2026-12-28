//! T3 Code's native surface: the WebSocket RPC its web, desktop and mobile clients use.
//!
//! Unlike `/mcp`, it streams a thread's events as they happen and can answer approvals. It needs
//! its own sign-in (see [`sign_in_native`]).
//!
//! ```no_run
//! use t3client::native::{Resume, T3NativeClient, ThreadStreamItem, sign_in_native};
//!
//! # async fn run() -> t3client::Result<()> {
//! let credentials = sign_in_native("http://127.0.0.1:3773", "PAIRING-TOKEN").await?;
//! let t3 = T3NativeClient::connect(&credentials).await?;
//! let mut items = t3.subscribe_thread("thread-id", &Resume::default())?;
//! while let Some(item) = items.next().await {
//!     if let ThreadStreamItem::Event(event) = item? {
//!         println!("{} {}", event.sequence, event.event.r#type);
//!     }
//! }
//! # Ok(())
//! # }
//! ```

mod client;
mod models;
mod rpc;

pub use client::{
    CreateThread, LinkEnvironment, NativeOptions, NativeSignInOptions, ORCHESTRATION_PROTOCOL,
    RequestResponse, Resume, SendMessage, Subscription, T3NativeClient, sign_in_native,
    sign_in_native_with, websocket_url,
};
pub use models::*;
pub use rpc::{RpcSocket, RpcStream};
