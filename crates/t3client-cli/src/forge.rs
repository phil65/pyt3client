//! Forge commands: pull requests (`pyt3 pr`), CI (`pyt3 ci`), and issues (`pyt3 issue`).

use clap::{Args, Subcommand, value_parser};
use t3client::T3Client;
use t3client::models::tools::*;

use crate::common::{
    Context, EXIT_OK, Failure, Outcome, Output, literal, or_dash, read_message, resolve_optional,
    say, say_json, set, some_items, toggle, when,
};

fn read_body(body: Option<String>) -> Result<Option<String>, Failure> {
    body.map(read_message).transpose()
}

/// Which pull request; the branch's own by default.
#[derive(Args)]
pub struct Target {
    /// PR number.
    #[arg(long, value_parser = value_parser!(i64).range(1..))]
    number: Option<i64>,
    /// Repository (`owner/repo`).
    #[arg(long)]
    repo: Option<String>,
}

/// As [`Target`], with the number as argument.
#[derive(Args)]
pub struct NumberedTarget {
    /// PR number.
    #[arg(value_parser = value_parser!(i64).range(1..))]
    number: Option<i64>,
    /// Repository (`owner/repo`).
    #[arg(long)]
    repo: Option<String>,
}

/// Which pull request to watch, for which thread.
#[derive(Args)]
pub struct WatchTarget {
    /// PR URL.
    #[arg(long)]
    url: Option<String>,
    #[command(flatten)]
    target: Target,
    /// Thread to notify.
    #[arg(long)]
    thread: Option<String>,
}

#[derive(Subcommand)]
pub enum PrCommand {
    /// List pull requests.
    List {
        /// PR state filter.
        #[arg(long, value_parser = literal::<PullRequestListInputState>(PullRequestListInputState::VALUES))]
        state: Option<PullRequestListInputState>,
        /// Filter by your involvement.
        #[arg(
            long,
            value_parser = literal::<PullRequestListInputInvolvement>(PullRequestListInputInvolvement::VALUES)
        )]
        involvement: Option<PullRequestListInputInvolvement>,
        /// Search query.
        #[arg(long)]
        query: Option<String>,
        #[arg(long, value_parser = value_parser!(i64).range(1..=100))]
        limit: Option<i64>,
        #[command(flatten)]
        output: Output,
    },
    /// Read a pull request's state, checks, and optional details.
    Show {
        #[command(flatten)]
        target: NumberedTarget,
        /// Extra detail (repeatable).
        #[arg(long, value_parser = literal::<PullRequestReadInputIncludeItem>(PullRequestReadInputIncludeItem::VALUES))]
        include: Vec<PullRequestReadInputIncludeItem>,
        #[command(flatten)]
        output: Output,
    },
    /// Create a pull request.
    Create {
        /// PR title.
        title: String,
        /// PR body; `-` reads stdin.
        body: String,
        /// Head branch.
        #[arg(long)]
        head: Option<String>,
        /// Base branch.
        #[arg(long)]
        base: Option<String>,
        /// Open as draft.
        #[arg(long)]
        draft: bool,
        /// Label (repeatable).
        #[arg(long = "label")]
        labels: Vec<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Update a pull request's metadata, state, labels, or reviewers.
    Update {
        #[command(flatten)]
        target: NumberedTarget,
        /// New title.
        #[arg(long)]
        title: Option<String>,
        /// New body (`-` reads stdin).
        #[arg(long)]
        body: Option<String>,
        /// Open or close the PR.
        #[arg(long, value_parser = literal::<OpenState>(OpenState::VALUES))]
        state: Option<OpenState>,
        /// Mark ready for review.
        #[arg(long)]
        ready: bool,
        /// Mark as draft.
        #[arg(long, conflicts_with = "ready")]
        draft: bool,
        #[arg(long = "add-label")]
        add_labels: Vec<String>,
        #[arg(long = "remove-label")]
        remove_labels: Vec<String>,
        #[arg(long = "reviewer")]
        reviewers: Vec<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Submit a pull request review.
    Review {
        /// Review verdict.
        #[arg(value_parser = literal::<PullRequestReviewInputVerdict>(PullRequestReviewInputVerdict::VALUES))]
        verdict: PullRequestReviewInputVerdict,
        #[command(flatten)]
        target: Target,
        /// Review summary (`-` reads stdin).
        #[arg(long)]
        body: Option<String>,
        /// Expected head commit SHA.
        #[arg(long)]
        sha: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Comment on a PR, or reply to / resolve a review thread.
    Respond {
        #[command(flatten)]
        target: Target,
        /// Review thread id to reply to / resolve.
        #[arg(long)]
        thread: Option<String>,
        /// Comment or reply (`-` reads stdin).
        #[arg(long)]
        body: Option<String>,
        /// Resolve the review thread.
        #[arg(long)]
        resolve: bool,
        /// Reopen the review thread.
        #[arg(long, conflicts_with = "resolve")]
        reopen: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Merge a pull request.
    Merge {
        /// Expected head SHA (from `pyt3 pr show`).
        expected_head_sha: String,
        #[command(flatten)]
        target: Target,
        /// Merge method.
        #[arg(long, value_parser = literal::<PullRequestMergeInputMethod>(PullRequestMergeInputMethod::VALUES))]
        method: Option<PullRequestMergeInputMethod>,
        /// Enable auto-merge once checks pass.
        #[arg(long)]
        auto: bool,
        #[command(flatten)]
        output: Output,
    },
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
    pub async fn run(mut self, context: &Context) -> Outcome {
        // What `-` stands for is read before anything is sent.
        match &mut self {
            Self::Create { body, .. } => *body = read_message(std::mem::take(body))?,
            Self::Update { body, .. } | Self::Review { body, .. } | Self::Respond { body, .. } => {
                *body = read_body(body.take())?;
            }
            _ => {}
        }
        context.run_mcp(async |t3| self.call(t3).await).await
    }

    #[allow(clippy::too_many_lines)]
    async fn call(self, t3: &T3Client) -> Outcome {
        match self {
            Self::List {
                state,
                involvement,
                query,
                limit,
                output,
            } => {
                let params = PullRequestListInput {
                    state,
                    involvement,
                    query,
                    limit,
                    ..PullRequestListInput::default()
                };
                let listed = t3.call(&PULL_REQUEST_LIST, &params).await?;
                if output.json {
                    say_json(&listed);
                    return Ok(EXIT_OK);
                }
                if listed.pull_requests.is_empty() {
                    say!("No pull requests.");
                }
                for pr in listed.pull_requests {
                    let draft = when(pr.is_draft, " (draft)");
                    say!(
                        "#{}\t[{}{draft}]\t{}\t{}",
                        pr.number,
                        pr.state,
                        pr.title,
                        pr.url
                    );
                }
            }
            Self::Show {
                target,
                include,
                output,
            } => {
                let params = PullRequestReadInput {
                    number: target.number,
                    repository: target.repo,
                    include: some_items(include),
                    ..PullRequestReadInput::default()
                };
                let pr = t3.call(&PULL_REQUEST_READ, &params).await?;
                if output.json {
                    say_json(&pr);
                    return Ok(EXIT_OK);
                }
                say!(
                    "#{} {}  [{}{}]",
                    pr.number,
                    pr.title,
                    pr.state,
                    when(pr.is_draft, " (draft)")
                );
                say!(
                    "{} -> {}  sha={}",
                    pr.head_branch,
                    pr.base_branch,
                    or_dash(pr.head_sha.as_deref())
                );
                say!("{}", pr.url);
                if let Some(body) = pr.body.filter(|body| !body.is_empty()) {
                    say!("\n{body}");
                }
            }
            Self::Create {
                title,
                body,
                head,
                base,
                draft,
                labels,
                output,
            } => {
                let params = PullRequestCreateInput {
                    head,
                    base,
                    draft: set(draft),
                    labels: some_items(labels),
                    ..PullRequestCreateInput::new(title, body)
                };
                let created = t3.call(&PULL_REQUEST_CREATE, &params).await?;
                if output.json {
                    say_json(&created)
                } else {
                    say!("#{}\t{}", created.number, created.url)
                }
            }
            Self::Update {
                target,
                title,
                body,
                state,
                ready,
                draft,
                add_labels,
                remove_labels,
                reviewers,
                output,
            } => {
                let params = PullRequestUpdateInput {
                    number: target.number,
                    repository: target.repo,
                    title,
                    body,
                    state,
                    ready: toggle(ready, draft),
                    add_labels: some_items(add_labels),
                    remove_labels: some_items(remove_labels),
                    request_reviewers: some_items(reviewers),
                    ..PullRequestUpdateInput::default()
                };
                let updated = t3.call(&PULL_REQUEST_UPDATE, &params).await?;
                if output.json {
                    say_json(&updated)
                } else {
                    say!("Updated #{}\t{}", updated.number, updated.url)
                }
            }
            Self::Review {
                verdict,
                target,
                body,
                sha,
                output,
            } => {
                let params = PullRequestReviewInput {
                    number: target.number,
                    repository: target.repo,
                    body,
                    expected_head_sha: sha,
                    ..PullRequestReviewInput::new(verdict.clone())
                };
                let reviewed = t3.call(&PULL_REQUEST_REVIEW, &params).await?;
                if output.json {
                    say_json(&reviewed);
                } else {
                    say!(
                        "Reviewed #{} ({verdict})\t{}",
                        reviewed.number,
                        reviewed.url
                    );
                }
            }
            Self::Respond {
                target,
                thread,
                body,
                resolve,
                reopen,
                output,
            } => {
                let params = PullRequestRespondInput {
                    number: target.number,
                    repository: target.repo,
                    review_thread_id: thread,
                    body,
                    resolved: toggle(resolve, reopen),
                    ..PullRequestRespondInput::default()
                };
                let result = t3.call(&PULL_REQUEST_RESPOND, &params).await?;
                if output.json {
                    say_json(&result)
                } else {
                    say!("#{}\t{}", result.number, result.url)
                }
            }
            Self::Merge {
                expected_head_sha,
                target,
                method,
                auto,
                output,
            } => {
                let params = PullRequestMergeInput {
                    number: target.number,
                    repository: target.repo,
                    method,
                    auto: set(auto),
                    ..PullRequestMergeInput::new(expected_head_sha)
                };
                let result = t3.call(&PULL_REQUEST_MERGE, &params).await?;
                if output.json {
                    say_json(&result);
                } else {
                    let state = or_dash(result.state.as_ref().map(PullRequestState::as_str));
                    say!("#{}\t[{state}]\t{}", result.number, result.url);
                }
            }
            Self::Watch {
                target,
                until,
                output,
            } => {
                let params = WatchPullRequestInput {
                    url: target.url,
                    repository: target.target.repo,
                    number: target.target.number,
                    thread_id: target.thread,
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
                    repository: target.target.repo,
                    number: target.target.number,
                    thread_id: target.thread,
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

#[derive(Subcommand)]
pub enum CiCommand {
    /// Read tail of a PR's failing CI check logs.
    Logs {
        #[command(flatten)]
        target: Target,
        /// Specific check name.
        #[arg(long)]
        check: Option<String>,
        /// Lines per check.
        #[arg(long, value_parser = value_parser!(i64).range(1..=2000))]
        tail: Option<i64>,
        #[command(flatten)]
        output: Output,
    },
    /// Re-run failing CI checks (or one named check) on a PR.
    Rerun {
        #[command(flatten)]
        target: Target,
        /// Specific check name.
        #[arg(long)]
        check: Option<String>,
        #[command(flatten)]
        output: Output,
    },
}

impl CiCommand {
    pub async fn run(self, context: &Context) -> Outcome {
        context.run_mcp(async |t3| self.call(t3).await).await
    }

    async fn call(self, t3: &T3Client) -> Outcome {
        let filled = |text: Option<String>| text.filter(|text| !text.is_empty());
        match self {
            Self::Logs {
                target,
                check,
                tail,
                output,
            } => {
                let params = CiLogsInput {
                    number: target.number,
                    repository: target.repo,
                    check,
                    tail_lines: tail,
                    ..CiLogsInput::default()
                };
                let result = t3.call(&CI_LOGS, &params).await?;
                if output.json {
                    say_json(&result);
                    return Ok(EXIT_OK);
                }
                for entry in result.checks {
                    say!("=== {} ===", entry.name);
                    if let Some(text) = filled(entry.log).or(filled(entry.detail)) {
                        say!("{text}");
                    }
                }
            }
            Self::Rerun {
                target,
                check,
                output,
            } => {
                let params = CiRerunInput {
                    number: target.number,
                    repository: target.repo,
                    check,
                    ..CiRerunInput::default()
                };
                let result = t3.call(&CI_RERUN, &params).await?;
                if output.json {
                    say_json(&result);
                    return Ok(EXIT_OK);
                }
                for entry in result.checks {
                    let status = if entry.rerun { "rerun" } else { "skipped" };
                    let detail = filled(entry.detail)
                        .map(|detail| format!(" ({detail})"))
                        .unwrap_or_default();
                    say!("{}\t{status}{detail}", entry.name);
                }
            }
        }
        Ok(EXIT_OK)
    }
}

#[derive(Subcommand)]
pub enum IssueCommand {
    /// List tracker issues.
    List {
        /// Project id or folder.
        #[arg(long)]
        project: Option<String>,
        /// Issue state filter.
        #[arg(long, value_parser = literal::<ListIssuesInputState>(ListIssuesInputState::VALUES))]
        state: Option<ListIssuesInputState>,
        /// Search query.
        #[arg(long)]
        query: Option<String>,
        #[arg(long, value_parser = value_parser!(i64).range(1..=100))]
        limit: Option<i64>,
        #[command(flatten)]
        output: Output,
    },
    /// Read an issue and its comments.
    Show {
        /// Issue key (e.g. PROJ-12, #42) or full URL.
        issue: String,
        /// Project id or folder.
        #[arg(long)]
        project: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Create an issue in the configured tracker.
    Create {
        /// Issue title.
        title: String,
        /// Issue body (`-` reads stdin).
        #[arg(long)]
        body: Option<String>,
        /// Project id or folder.
        #[arg(long)]
        project: Option<String>,
        /// Tracker scope/team/repo.
        #[arg(long)]
        scope: Option<String>,
        #[arg(long = "label")]
        labels: Vec<String>,
        #[arg(long = "assignee")]
        assignees: Vec<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Post a comment on an issue.
    Comment {
        /// Issue key or URL.
        issue: String,
        /// Comment text (`-` reads stdin).
        body: String,
        /// Project id or folder.
        #[arg(long)]
        project: Option<String>,
        /// Comment visibility (for trackers that support internal notes).
        #[arg(long, value_parser = literal::<CommentOnIssueInputAudience>(CommentOnIssueInputAudience::VALUES))]
        audience: Option<CommentOnIssueInputAudience>,
        #[command(flatten)]
        output: Output,
    },
    /// Change an issue's state.
    State {
        /// Issue key or URL.
        issue: String,
        /// Target state name (e.g. closed, Done).
        state: String,
        /// Project id or folder.
        #[arg(long)]
        project: Option<String>,
        #[command(flatten)]
        output: Output,
    },
}

/// An issue reference as the tools take it: `(url, key)`.
fn issue_reference(issue: String) -> (Option<String>, Option<String>) {
    let is_url = issue.starts_with("http://") || issue.starts_with("https://");
    if is_url {
        (Some(issue), None)
    } else {
        (None, Some(issue))
    }
}

impl IssueCommand {
    pub async fn run(mut self, context: &Context) -> Outcome {
        match &mut self {
            Self::Create { body, .. } => *body = read_body(body.take())?,
            Self::Comment { body, .. } => *body = read_message(std::mem::take(body))?,
            Self::State { state, .. } if state.trim().is_empty() => {
                return Err(Failure::new("state must not be empty"));
            }
            _ => {}
        }
        context.run_mcp(async |t3| self.call(t3).await).await
    }

    async fn call(self, t3: &T3Client) -> Outcome {
        match self {
            Self::List {
                project,
                state,
                query,
                limit,
                output,
            } => {
                let project_id = resolve_optional(t3, project.as_deref()).await?;
                let params = ListIssuesInput {
                    project_id,
                    state,
                    query,
                    limit,
                    ..ListIssuesInput::default()
                };
                let listed = t3.call(&LIST_ISSUES, &params).await?;
                if output.json {
                    say_json(&listed);
                    return Ok(EXIT_OK);
                }
                if listed.issues.is_empty() {
                    say!("No issues.");
                }
                for issue in listed.issues {
                    say!(
                        "{}\t[{}]\t{}\t{}",
                        issue.display_key,
                        issue.state.name,
                        issue.title,
                        issue.url
                    );
                }
            }
            Self::Show {
                issue,
                project,
                output,
            } => {
                let (url, key) = issue_reference(issue);
                let project_id = resolve_optional(t3, project.as_deref()).await?;
                let params = ReadIssueInput {
                    url,
                    key,
                    project_id,
                };
                let issue = t3.call(&READ_ISSUE, &params).await?;
                if output.json {
                    say_json(&issue);
                    return Ok(EXIT_OK);
                }
                say!(
                    "{} {}  [{}]",
                    issue.display_key,
                    issue.title,
                    issue.state.name
                );
                say!("{}", issue.url);
                if !issue.body.is_empty() {
                    say!("\n{}", issue.body);
                }
            }
            Self::Create {
                title,
                body,
                project,
                scope,
                labels,
                assignees,
                output,
            } => {
                let params = CreateIssueInput {
                    project_id: resolve_optional(t3, project.as_deref()).await?,
                    scope,
                    body,
                    labels: some_items(labels),
                    assignees: some_items(assignees),
                    ..CreateIssueInput::new(title)
                };
                let created = t3.call(&CREATE_ISSUE, &params).await?;
                if output.json {
                    say_json(&created)
                } else {
                    say!("{}\t{}", created.display_key, created.url)
                }
            }
            Self::Comment {
                issue,
                body,
                project,
                audience,
                output,
            } => {
                let (url, key) = issue_reference(issue);
                let project_id = resolve_optional(t3, project.as_deref()).await?;
                let params = CommentOnIssueInput {
                    url,
                    key,
                    project_id,
                    audience,
                    ..CommentOnIssueInput::new(body)
                };
                let result = t3.call(&COMMENT_ON_ISSUE, &params).await?;
                if output.json {
                    say_json(&result);
                } else {
                    say!(
                        "Commented on {}\t{}",
                        result.key,
                        or_dash(result.url.as_deref())
                    );
                }
            }
            Self::State {
                issue,
                state,
                project,
                output,
            } => {
                let (url, key) = issue_reference(issue);
                let project_id = resolve_optional(t3, project.as_deref()).await?;
                let params = SetIssueStateInput {
                    url,
                    key,
                    project_id,
                    ..SetIssueStateInput::new(&state)
                };
                let result = t3.call(&SET_ISSUE_STATE, &params).await?;
                if output.json {
                    say_json(&result);
                } else {
                    say!(
                        "{} -> {state}\t{}",
                        result.key,
                        or_dash(result.url.as_deref())
                    );
                }
            }
        }
        Ok(EXIT_OK)
    }
}
