//! Pull requests (`pyt3 pr`): which ones a thread is told about.
//!
//! The server's other tools for pull requests, CI and issues only work for an agent inside a T3
//! thread, whatever a client sends (see "Server policy" in AGENTS.md), so they have no commands.

use clap::{Args, Subcommand, value_parser};
use t3client::T3Client;
use t3client::models::tools::*;

use crate::common::{Context, EXIT_OK, Outcome, Output, literal, or_dash, say, say_json};

/// Which pull request to watch, for which thread.
#[derive(Args)]
pub struct WatchTarget {
    /// PR URL.
    #[arg(long)]
    url: Option<String>,
    /// PR number.
    #[arg(long, value_parser = value_parser!(i64).range(1..))]
    number: Option<i64>,
    /// Repository (`owner/repo`).
    #[arg(long)]
    repo: Option<String>,
    /// Thread to notify.
    #[arg(long)]
    thread: String,
}

#[derive(Subcommand)]
pub enum PrCommand {
    /// Start watching a pull request for CI/merge updates.
    Watch {
        #[command(flatten)]
        target: WatchTarget,
        /// Watch until checks or merged.
        #[arg(long, value_parser = literal::<WatchPullRequestInputUntil>(WatchPullRequestInputUntil::VALUES))]
        until: Option<WatchPullRequestInputUntil>,
        #[command(flatten)]
        output: Output,
    },
    /// Stop watching a pull request.
    Unwatch {
        #[command(flatten)]
        target: WatchTarget,
        #[command(flatten)]
        output: Output,
    },
}

impl PrCommand {
    pub async fn run(self, context: &Context) -> Outcome {
        context.run_mcp(async |t3| self.call(t3).await).await
    }

    async fn call(self, t3: &T3Client) -> Outcome {
        match self {
            Self::Watch {
                target,
                until,
                output,
            } => {
                let params = WatchPullRequestInput {
                    url: target.url,
                    repository: target.repo,
                    number: target.number,
                    thread_id: Some(target.thread),
                    until,
                    ..WatchPullRequestInput::default()
                };
                let result = t3.call(&WATCH_PULL_REQUEST, &params).await?;
                if output.json {
                    say_json(&result);
                } else {
                    let state = or_dash(result.state.as_ref().map(PullRequestEndState::as_str));
                    say!("Watching #{} ({state})\t{}", result.number, result.url);
                }
            }
            Self::Unwatch { target, output } => {
                let params = UnwatchPullRequestInput {
                    url: target.url,
                    repository: target.repo,
                    number: target.number,
                    thread_id: Some(target.thread),
                    ..UnwatchPullRequestInput::default()
                };
                let result = t3.call(&UNWATCH_PULL_REQUEST, &params).await?;
                if output.json {
                    say_json(&result)
                } else {
                    say!("Unwatched #{}\t{}", result.number, result.url)
                }
            }
        }
        Ok(EXIT_OK)
    }
}
