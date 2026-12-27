//! The `t3c` command: drive a (possibly remote) T3 Code environment from a shell.
//!
//! T3 Code's own `t3` CLI only works on the machine that runs the server (it reads the local data
//! directory). `t3c` signs in to any environment's `/mcp` once (`t3c login`) and then works from
//! anywhere that can reach it. It is a port of pyt3client's `pyt3` and shares its credentials file.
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

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use common::{Context, Outcome};

#[derive(Parser)]
#[command(
    name = "t3c",
    version,
    about = "Drive T3 Code environments (local or remote) over MCP and native WebSocket RPC.",
    arg_required_else_help = true
)]
struct Cli {
    /// Saved environment alias (see `t3c envs`); defaults to `T3C_ENV`, then `PYT3_ENV`.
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
    /// List projects (shortcut for `t3c project list`).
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

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_env("T3C_LOG"))
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let context = Context::new(cli.alias);
    match cli.command.run(&context).await {
        Ok(code) => code.into(),
        Err(failure) => {
            failure.print();
            common::EXIT_FAILED.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_consistent() {
        super::Cli::command().debug_assert();
    }
}
