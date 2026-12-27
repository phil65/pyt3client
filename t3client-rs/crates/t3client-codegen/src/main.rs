//! Regenerate `t3client`'s tool models from a T3 Code server's advertised MCP tools.
//!
//! T3 Code's MCP tools are defined with Effect Schema in TypeScript and advertised over
//! `tools/list` as JSON Schema. Instead of porting the TypeScript by hand, this snapshots what a
//! real server advertises and prints Rust types and Python typed dictionaries from it.
//!
//! Upstream (<https://github.com/pingdotgg/t3code>):
//!
//! - Tool definitions: `apps/server/src/mcp/toolkits/*/tools.ts`
//! - Source schemas: `packages/contracts/src/orchestratorMcp.ts` and friends
//! - Simplification for advertising: `apps/server/src/mcp/advertisedJsonSchema.ts`
//!
//! See AGENTS.md for how to run an isolated server to snapshot.

mod fetch;
mod ir;
mod names;
mod patch;
mod python;
mod rules;
mod rust;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::Value;

#[derive(Parser)]
#[command(about = "Generate t3client's tool models")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Regenerate the models from the committed snapshot.
    Generate,
    /// Fail when the committed models differ from what the snapshot generates.
    Check,
    /// Snapshot `tools/list` from a running server, then regenerate.
    Fetch {
        /// Environment origin, without `/mcp`.
        #[arg(long)]
        url: String,
        /// MCP bearer token.
        #[arg(long, env = "T3_TOKEN", hide_env_values = true)]
        token: String,
        /// Only write the snapshot.
        #[arg(long)]
        no_generate: bool,
    },
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn snapshot_path() -> PathBuf {
    root().join("schemas/mcp_tools.json")
}

/// Path and content of every generated file.
fn outputs() -> Vec<(PathBuf, String)> {
    let text = std::fs::read_to_string(snapshot_path()).expect("the committed snapshot");
    let snapshot: Value = serde_json::from_str(&text).expect("a JSON snapshot");
    let model = ir::lower(&snapshot);
    vec![
        (
            root().join("crates/t3client/src/models/tools.rs"),
            rust::render(&model),
        ),
        (
            root().join("crates/t3client-py/python/t3client_rs/tools.py"),
            python::render(&model),
        ),
    ]
}

/// Generated files whose committed content is out of date.
fn stale() -> Vec<PathBuf> {
    outputs()
        .into_iter()
        .filter(|(path, content)| {
            // Git may check files out with CRLF on Windows.
            std::fs::read_to_string(path)
                .map(|text| text.replace("\r\n", "\n"))
                .ok()
                .as_ref()
                != Some(content)
        })
        .map(|(path, _)| path)
        .collect()
}

fn generate() {
    for (path, content) in outputs() {
        std::fs::write(&path, content).expect("a writable source tree");
        println!("Wrote {}", path.display());
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Generate => generate(),
        Command::Check => {
            let stale = stale();
            for path in &stale {
                eprintln!(
                    "{} is out of date: run `cargo run -p t3client-codegen -- generate`",
                    path.display()
                );
            }
            if !stale.is_empty() {
                return ExitCode::FAILURE;
            }
        }
        Command::Fetch {
            url,
            token,
            no_generate,
        } => {
            match fetch::snapshot(&url, &token).await {
                Ok(snapshot) => {
                    std::fs::write(snapshot_path(), snapshot).expect("a writable source tree");
                    println!("Wrote {}", snapshot_path().display());
                }
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::FAILURE;
                }
            }
            if !no_generate {
                generate();
            }
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    #[test]
    fn committed_models_are_current() {
        assert_eq!(
            super::stale(),
            Vec::<std::path::PathBuf>::new(),
            "run `cargo run -p t3client-codegen -- generate`"
        );
    }
}
