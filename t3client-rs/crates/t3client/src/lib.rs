//! Thin, typed async client for [T3 Code](https://github.com/pingdotgg/t3code) environments.
//!
//! T3 Code runs coding agents (Claude Code, Codex, Cursor, OpenCode, ACP agents, ...) on a machine
//! and exposes them to its clients. This crate talks to an environment through its MCP endpoint
//! (`/mcp`), the interface T3 Code offers to outside agents and scripts, and through the
//! [`native`] WebSocket RPC of its own apps.
//!
//! ```no_run
//! use t3client::models::tools::{THREAD_LIST, ThreadListInput};
//! use t3client::{T3Client, pair};
//!
//! # async fn run() -> t3client::Result<()> {
//! let credentials = pair("http://127.0.0.1:3773", "PAIRING-CODE").await?;
//! let t3 = T3Client::from_credentials(&credentials)?;
//! let params = ThreadListInput { all_projects: Some(true), ..Default::default() };
//! for thread in t3.call(&THREAD_LIST, &params).await?.threads {
//!     println!("{} {}", thread.thread_id, thread.title);
//! }
//! t3.close().await;
//! # Ok(())
//! # }
//! ```

mod auth;
mod client;
pub mod credentials;
mod error;
mod http;
mod json;
mod mcp;
pub mod models;
pub mod native;
mod rules;
mod tool;

/// The HTTP client this crate's builders take.
pub use reqwest;
/// The container of tokens: hides them from `Debug`.
pub use secrecy;

pub use auth::{
    DEFAULT_CLIENT_NAME, PairOptions, fetch_descriptor, pair, pair_with, parse_approval_code,
    revoke,
};
pub use client::{
    DEFAULT_CLOSE_TIMEOUT, DEFAULT_TIMEOUT, RetryPolicy, T3Client, T3ClientBuilder, WaitOptions,
};
pub use credentials::CredentialStore;
pub use error::{Error, Result, failure_code};
pub use mcp::{CallToolResult, ContentBlock, PROTOCOL_VERSION, ToolAnnotations, ToolInfo};
pub use models::auth::{SignIn, T3Credentials, T3NativeCredentials};
pub use models::environment::EnvironmentDescriptor;
pub use models::wait::ThreadWaitResult;
pub use tool::{AnyTool, ToolSpec};

/// Compiles the README's examples.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;
