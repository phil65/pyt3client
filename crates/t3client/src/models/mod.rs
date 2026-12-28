//! Data models.
//!
//! - [`tools`]: generated from the server's advertised MCP tool schemas
//!   (`crates/t3client-codegen`); one [`ToolSpec`](crate::ToolSpec) constant per tool.
//! - [`auth`], [`environment`]: hand-written mirrors of upstream `packages/contracts/src/auth.ts`
//!   and `environment.ts`.

pub mod auth;
pub(crate) mod common;
pub mod environment;
#[rustfmt::skip]
pub mod tools;
pub mod wait;

pub use common::{IntOrString, StringOrBool, UnknownLiteral};
