//! Typed handles for T3 Code's MCP tools.
//!
//! Every tool in [`models::tools`](crate::models::tools) is exposed as a [`ToolSpec`] constant (for
//! example `THREAD_LAUNCH`) that ties the tool's wire name to its generated input and output
//! types. [`T3Client::call`](crate::T3Client::call) takes one, so calls are type-checked end to end
//! without a hand-written method for each of the ~70 tools.

use std::fmt;
use std::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::json;
use crate::rules::{self, Rule};

/// A T3 Code MCP tool: its wire name plus the types of its arguments and result.
///
/// Tools whose server advertises no `outputSchema` (for example `t3_pending_request` or
/// `t3_queue`) have [`Value`] as their output.
pub struct ToolSpec<I, O> {
    /// Tool name as advertised in `tools/list`, such as `t3_thread_launch`.
    pub name: &'static str,
    /// The tool's `readOnlyHint`. Read-only sign-ins can call only these tools.
    pub read_only: bool,
    rules: &'static [Rule],
    types: PhantomData<fn(I) -> O>,
}

impl<I, O> ToolSpec<I, O> {
    #[must_use]
    pub const fn new(name: &'static str, read_only: bool) -> Self {
        Self {
            name,
            read_only,
            rules: &[],
            types: PhantomData,
        }
    }

    pub(crate) const fn with_rules(mut self, rules: &'static [Rule]) -> Self {
        self.rules = rules;
        self
    }

    /// Whether `arguments` keep the limits the server advertises: lengths, ranges, literals.
    pub(crate) fn check_limits(&self, arguments: &Value) -> Result<()> {
        rules::check(self.rules, arguments).map_err(|error| invalid_arguments(self.name, &error))
    }
}

impl<I, O> Clone for ToolSpec<I, O> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I, O> Copy for ToolSpec<I, O> {}

impl<I, O> fmt::Debug for ToolSpec<I, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolSpec")
            .field("name", &self.name)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

impl<I: DeserializeOwned, O: DeserializeOwned> ToolSpec<I, O> {
    /// The tool without its types, for [`ALL_TOOLS`](crate::models::tools::ALL_TOOLS).
    #[must_use]
    pub const fn erase(self) -> AnyTool {
        AnyTool {
            name: self.name,
            read_only: self.read_only,
            rules: self.rules,
            check_input: json::check::<I>,
            check_output: json::check::<O>,
        }
    }
}

/// A [`ToolSpec`] whose types are only known at run time.
#[derive(Debug, Clone, Copy)]
pub struct AnyTool {
    pub name: &'static str,
    pub read_only: bool,
    rules: &'static [Rule],
    check_input: fn(&Value) -> std::result::Result<(), String>,
    check_output: fn(&Value) -> std::result::Result<(), String>,
}

impl AnyTool {
    /// The tool with this wire name, if the snapshot has it.
    #[must_use]
    pub fn find(name: &str) -> Option<&'static Self> {
        crate::models::tools::ALL_TOOLS
            .iter()
            .find(|tool| tool.name == name)
    }

    /// Whether `arguments` have the shape of the tool's input type and keep its limits.
    ///
    /// # Errors
    ///
    /// [`Error::Arguments`] says where they do not.
    pub fn check_input(&self, arguments: &Value) -> Result<()> {
        (self.check_input)(arguments)
            .and_then(|()| rules::check(self.rules, arguments))
            .map_err(|error| invalid_arguments(self.name, &error))
    }

    /// Whether `result` has the shape of the tool's output type.
    ///
    /// # Errors
    ///
    /// [`Error::Protocol`] says where it does not. Unknown fields and literals are no error.
    pub fn check_output(&self, result: &Value) -> Result<()> {
        (self.check_output)(result).map_err(|error| model_mismatch(self.name, &error))
    }
}

fn invalid_arguments(tool: &str, detail: &str) -> Error {
    Error::Arguments {
        tool: tool.to_owned(),
        message: detail.to_owned(),
    }
}

/// The error for a tool result in another shape than its generated type.
pub(crate) fn model_mismatch(tool: &str, detail: &str) -> Error {
    Error::Protocol(format!(
        "{tool}: result does not match the generated model; the server may be newer than the snapshot \
         (regenerate with `cargo run -p t3client-codegen`): {detail}"
    ))
}
