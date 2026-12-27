//! Generic MCP escape hatches: `tools` (discover) and `call` (invoke any tool).

use std::time::Duration;

use clap::Subcommand;
use serde_json::{Map, Value};
use t3client::T3Client;

use crate::common::{
    Context, EXIT_OK, Failure, Outcome, Output, read_json_object, say, say_json, seconds,
};

#[derive(Subcommand)]
pub enum Command {
    /// List MCP tools the server offers this sign-in, or inspect one tool's schema.
    Tools {
        /// Filter by name or description substring.
        #[arg(long)]
        search: Option<String>,
        /// Only list read-only tools.
        #[arg(long)]
        read_only: bool,
        /// Print input/output JSON Schema of one tool.
        #[arg(long, value_name = "TOOL")]
        schema: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Call any MCP tool directly and print its JSON result.
    Call {
        /// MCP tool name, e.g. t3_environment_read.
        tool: String,
        /// JSON object, `@file.json`, `-` (stdin), or `key=value`. Omit for `{}`.
        arguments: Option<String>,
        /// Argument as `key=value` (repeatable; values are JSON-decoded if valid).
        #[arg(short, long = "param", value_name = "KEY=VALUE")]
        params: Vec<String>,
        /// HTTP timeout in seconds.
        #[arg(long, value_parser = seconds)]
        timeout: Option<Duration>,
    },
}

impl Command {
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::Tools {
                search,
                read_only,
                schema,
                output,
            } => {
                let list = async |t3: &T3Client| {
                    let mut tools = t3.list_tools().await?;
                    tools.sort_by(|a, b| a.name.cmp(&b.name));
                    if let Some(name) = schema {
                        let tool = tools.into_iter().find(|tool| tool.name == name);
                        say_json(
                            &tool.ok_or_else(|| Failure::new(format!("unknown tool '{name}'")))?,
                        );
                        return Ok(EXIT_OK);
                    }
                    let needle = search.unwrap_or_default().to_lowercase();
                    tools.retain(|tool| {
                        let description = tool.description.as_deref().unwrap_or_default();
                        let is_match = [&tool.name, description]
                            .iter()
                            .any(|text| text.to_lowercase().contains(&needle));
                        is_match && (!read_only || tool.is_read_only())
                    });
                    if output.json {
                        say_json(&tools);
                        return Ok(EXIT_OK);
                    }
                    for tool in tools {
                        let mode = if tool.is_read_only() { "RO" } else { "RW" };
                        let description = tool.description.unwrap_or_default();
                        say!(
                            "{mode}\t{}\t{}",
                            tool.name,
                            description.lines().next().unwrap_or_default()
                        );
                    }
                    Ok(EXIT_OK)
                };
                context.run_mcp(list).await
            }
            Self::Call {
                tool,
                arguments,
                params,
                timeout,
            } => {
                let arguments = Value::from(call_arguments(arguments.as_deref(), &params)?);
                let call = async |t3: &T3Client| {
                    say_json(&t3.call_raw(&tool, &arguments, timeout).await?);
                    Ok(EXIT_OK)
                };
                context.run_mcp(call).await
            }
        }
    }
}

/// `key=value`, decoding JSON literals (bool/int/object/array/null) when valid.
fn key_value(raw: &str) -> Result<(String, Value), Failure> {
    let (key, value) = raw
        .split_once('=')
        .filter(|(key, _)| !key.trim().is_empty())
        .ok_or_else(|| Failure::new(format!("expected key=value or a JSON object, got '{raw}'")))?;
    let value = value.trim();
    Ok((
        key.trim().to_owned(),
        serde_json::from_str(value).unwrap_or_else(|_| value.into()),
    ))
}

fn call_arguments(
    arguments: Option<&str>,
    params: &[String],
) -> Result<Map<String, Value>, Failure> {
    let mut result = match arguments {
        Some(json) if json == "-" || json.starts_with(['@', '{']) => {
            read_json_object(json, "arguments")?
        }
        Some(pair) => Map::from_iter([key_value(pair)?]),
        None => Map::new(),
    };
    for pair in params {
        result.extend([key_value(pair)?]);
    }
    Ok(result)
}
