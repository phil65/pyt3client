//! The `pyt3` command: drive a (possibly remote) T3 Code environment from a shell.
//!
//! T3 Code's own `t3` CLI only works on the machine that runs the server (it reads the local data
//! directory). `pyt3` signs in to any environment's `/mcp` once (`pyt3 login`) and then works from
//! anywhere that can reach it. The binary and the Python package's `pyt3` both run [`main_with`].
//!
//! Exit codes follow upstream `t3 thread ... --wait`: 0 when the run completed, 1 when it failed,
//! was cancelled or interrupted (or on any error), 2 when the agent waits for an answer or approval
//! (also on a usage error), and 3 when `--timeout` ran out first.

mod auth;
mod automation;
mod common;
mod env;
mod forge;
mod moving;
mod projects;
mod threads;
mod tools;
mod watch;

use std::ffi::OsString;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use common::{Context, Outcome};

#[derive(Parser)]
#[command(
    name = "pyt3",
    version,
    about = "Drive T3 Code environments (local or remote) over MCP and native WebSocket RPC.",
    arg_required_else_help = true
)]
struct Cli {
    /// Saved environment alias (see `pyt3 envs`); defaults to `PYT3_ENV`.
    #[arg(long = "env", global = true, value_name = "ALIAS")]
    alias: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Auth(auth::Command),
    #[command(flatten)]
    Threads(threads::Command),
    #[command(flatten)]
    Watch(watch::Command),
    #[command(flatten)]
    Moving(moving::Command),
    #[command(flatten)]
    Tools(tools::Command),
    /// List projects (shortcut for `pyt3 project list`).
    Projects {
        #[command(flatten)]
        output: common::Output,
    },
    /// List providers and their models.
    Models {
        #[command(flatten)]
        output: common::Output,
    },
    /// Configure, organize, queue, and fork threads.
    #[command(subcommand)]
    Thread(threads::ThreadCommand),
    /// List, inspect, create, update, delete, and clone projects, or list worktrees.
    #[command(subcommand)]
    Project(projects::Command),
    /// Inspect environment status/pressure, preferences, and themes.
    #[command(subcommand)]
    Env(env::Command),
    /// List or configure MCP servers that T3 Code provides to agents.
    #[command(subcommand)]
    Mcp(env::McpCommand),
    /// List, create, run, and delete scheduled tasks.
    #[command(subcommand)]
    Schedule(automation::ScheduleCommand),
    /// Inspect, start, signal, resume, cancel, and stop durable workflow runs.
    #[command(subcommand)]
    Workflow(automation::WorkflowCommand),
    /// List, read, create, update, review, merge, and watch pull requests.
    #[command(subcommand)]
    Pr(forge::PrCommand),
    /// Read failing CI check logs or re-run checks on a pull request.
    #[command(subcommand)]
    Ci(forge::CiCommand),
    /// List, read, create, comment on, and update tracker issues.
    #[command(subcommand)]
    Issue(forge::IssueCommand),
}

impl Command {
    async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::Auth(command) => command.run(context).await,
            Self::Threads(command) => command.run(context).await,
            Self::Watch(command) => command.run(context).await,
            Self::Moving(command) => command.run(context).await,
            Self::Tools(command) => command.run(context).await,
            Self::Projects { output } => projects::Command::List { output }.run(context).await,
            Self::Models { output } => env::models(context, output).await,
            Self::Thread(command) => command.run(context).await,
            Self::Project(command) => command.run(context).await,
            Self::Env(command) => command.run(context).await,
            Self::Mcp(command) => command.run(context).await,
            Self::Schedule(command) => command.run(context).await,
            Self::Workflow(command) => command.run(context).await,
            Self::Pr(command) => command.run(context).await,
            Self::Ci(command) => command.run(context).await,
            Self::Issue(command) => command.run(context).await,
        }
    }
}

/// Run a command line (the program's name first) to its exit code.
pub fn main_with(arguments: impl IntoIterator<Item = OsString>) -> u8 {
    let cli = match Cli::try_parse_from(arguments) {
        Ok(cli) => cli,
        Err(error) => {
            // `--help` and `--version` are such "errors" too, with exit code 0.
            let _ = error.print();
            return u8::try_from(error.exit_code()).unwrap_or(common::EXIT_FAILED);
        }
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_env("PYT3_LOG"))
        .with_writer(std::io::stderr)
        .try_init();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: {error}");
            return common::EXIT_FAILED;
        }
    };
    let context = Context::new(cli.alias);
    runtime.block_on(async {
        match cli.command.run(&context).await {
            Ok(code) => code,
            Err(failure) => {
                failure.print();
                common::EXIT_FAILED
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_consistent() {
        super::Cli::command().debug_assert();
    }
}
