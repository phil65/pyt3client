//! Thread driving, and the `pyt3 thread` management commands.

use std::time::Duration;

use clap::{Subcommand, value_parser};
use futures_util::future::try_join_all;
use serde_json::{Map, Value};
use t3client::models::auth::{InteractionMode, RuntimeMode};
use t3client::models::tools::*;
use t3client::{T3Client, WaitOptions};
use uuid::Uuid;

use crate::common::{
    Context, EXIT_OK, Failure, ModelArgs, Outcome, Output, literal, note, or_dash,
    read_json_object, read_message, read_newest, resolve_optional, resolve_project, say, say_json,
    seconds, set, some_items, wait_and_report, wait_exit_code, wait_state,
};

/// Longest title made from a message.
const TITLE_CHARS: usize = 120;

#[derive(Subcommand)]
pub enum Command {
    /// List threads, newest first, or search them.
    Threads {
        /// Project id or folder (default: all projects).
        #[arg(long)]
        project: Option<String>,
        /// Include subagent threads.
        #[arg(long)]
        all: bool,
        /// Only threads in this status (repeatable).
        #[arg(long, value_parser = literal::<ThreadStatus>(ThreadStatus::VALUES))]
        status: Vec<ThreadStatus>,
        /// List archived threads instead.
        #[arg(long)]
        archived: bool,
        /// Search titles, branches, PRs and messages instead.
        #[arg(long)]
        search: Option<String>,
        #[arg(long, default_value_t = 50, value_parser = value_parser!(i64).range(1..))]
        limit: i64,
        #[command(flatten)]
        output: Output,
    },
    /// Show a thread's state and its latest messages.
    Show {
        /// Thread id.
        thread: String,
        /// Include tool calls, reasoning and runtime requests.
        #[arg(long)]
        activity: bool,
        /// Latest items to show.
        #[arg(long, default_value_t = 10, value_parser = value_parser!(i64).range(1..=100))]
        limit: i64,
        #[command(flatten)]
        output: Output,
    },
    /// Start a thread and print its id (or, with --wait, the agent's reply).
    Start {
        /// Project id, or a folder inside a project.
        project: String,
        /// First prompt; `-` reads stdin.
        message: String,
        /// Thread title (default: the message's first line).
        #[arg(long)]
        title: Option<String>,
        #[command(flatten)]
        model: ModelArgs,
        /// Runtime mode (default: the project's).
        #[arg(long, value_parser = literal::<RuntimeMode>(RuntimeMode::VALUES))]
        mode: Option<RuntimeMode>,
        /// Start in plan mode.
        #[arg(long)]
        plan: bool,
        /// Run in a new worktree from this branch, tag or commit.
        #[arg(long, value_name = "BASE")]
        worktree: Option<String>,
        /// Branch name for the new worktree.
        #[arg(long)]
        branch: Option<String>,
        /// Run in the project folder, even when new threads default to a worktree.
        #[arg(long)]
        local: bool,
        /// JSON Schema (inline JSON or `@file.json`) for a typed turn result.
        #[arg(long)]
        output_schema: Option<String>,
        #[command(flatten)]
        wait: WaitArgs,
        #[command(flatten)]
        output: Output,
    },
    /// Send a message to a thread.
    Send {
        /// Thread id.
        thread: String,
        /// Message; `-` reads stdin.
        message: String,
        /// auto (default): start an idle thread, steer or queue a busy one; queue: run after active
        /// work; steer: into the running turn; restart: interrupt and restart with this message.
        #[arg(long, value_parser = literal::<ThreadSendInputMode>(ThreadSendInputMode::VALUES))]
        mode: Option<ThreadSendInputMode>,
        /// Start a fresh provider session (like /clear).
        #[arg(long)]
        fresh: bool,
        /// JSON Schema (inline JSON or `@file.json`) for a typed turn result.
        #[arg(long)]
        output_schema: Option<String>,
        #[command(flatten)]
        wait: WaitArgs,
        #[command(flatten)]
        output: Output,
    },
    /// Wait until a thread's run ends; the exit code tells how it ended.
    Wait {
        /// Thread id.
        thread: String,
        /// Run to wait for (default: the latest).
        #[arg(long)]
        run: Option<String>,
        /// Also wait for typed output from outputSchema.
        #[arg(long)]
        until_output: bool,
        /// Stop waiting after this many seconds (exit 3).
        #[arg(long, value_parser = seconds)]
        timeout: Option<Duration>,
        #[command(flatten)]
        output: Output,
    },
    /// Interrupt a thread's running turn.
    Interrupt {
        /// Thread id.
        thread: String,
        /// Run to interrupt (default: the newest running).
        #[arg(long)]
        run: Option<String>,
        /// Why; shown in the thread.
        #[arg(long)]
        reason: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// List the questions a thread's agent waits on (approvals use `pyt3 watch`/`approve`).
    Pending {
        /// Thread id.
        thread: String,
        #[command(flatten)]
        output: Output,
    },
    /// Answer an agent's pending question. For permission approvals use `pyt3 approve`.
    Answer {
        /// Thread id.
        thread: String,
        /// Request id from `pyt3 pending`.
        request_id: String,
        /// question-id=answer, where the answer is an option value or label, or free text. Repeat a
        /// question id to select several options.
        #[arg(required = true)]
        answers: Vec<String>,
        #[command(flatten)]
        output: Output,
    },
}

#[derive(clap::Args)]
pub struct WaitArgs {
    /// Wait for the run and print the reply.
    #[arg(long)]
    wait: bool,
    /// Stop waiting after this many seconds (exit 3).
    #[arg(long, value_parser = seconds)]
    timeout: Option<Duration>,
}

impl WaitArgs {
    fn options(&self, run_id: Option<String>, until_output: bool) -> WaitOptions {
        WaitOptions {
            run_id,
            timeout: self.timeout,
            until_output,
            ..WaitOptions::default()
        }
    }
}

fn read_schema(raw: Option<&str>) -> Result<Option<Map<String, Value>>, Failure> {
    raw.map(|raw| read_json_object(raw, "output schema"))
        .transpose()
}

impl Command {
    #[allow(clippy::too_many_lines)]
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::Threads {
                project,
                all,
                status,
                archived,
                search,
                limit,
                output,
            } => {
                if let Some(query) = search {
                    if !status.is_empty() || archived || all {
                        return Err(Failure::new(
                            "--search cannot be combined with --status, --archived, or --all",
                        ));
                    }
                    let run = async |t3: &T3Client| {
                        search_threads(t3, query, project.as_deref(), limit, output).await
                    };
                    return context.run_mcp(run).await;
                }
                let filter = ThreadListInput {
                    include_subagents: set(all),
                    statuses: some_items(status),
                    archived: set(archived),
                    ..ThreadListInput::default()
                };
                context
                    .run_mcp(async |t3| {
                        list_threads(t3, filter, project.as_deref(), limit, output).await
                    })
                    .await
            }
            Self::Show {
                thread,
                activity,
                limit,
                output,
            } => {
                context
                    .run_mcp(async |t3| {
                        let read = read_newest(t3, &thread, limit, activity).await?;
                        if output.json {
                            say_json(&read)
                        } else {
                            print_thread(&read)
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Start {
                project,
                message,
                title,
                model,
                mode,
                plan,
                worktree,
                branch,
                local,
                output_schema,
                wait,
                output,
            } => {
                if local && (worktree.is_some() || branch.is_some()) {
                    return Err(Failure::new(
                        "--local can't be combined with --worktree or --branch",
                    ));
                }
                if branch.is_some() && worktree.is_none() {
                    return Err(Failure::new("--branch needs --worktree"));
                }
                let strategy = match worktree {
                    Some(base) => Some(ThreadLaunchInputWorkspaceStrategy {
                        base_ref: Some(base),
                        branch,
                        ..ThreadLaunchInputWorkspaceStrategy::new(
                            ThreadLaunchInputWorkspaceStrategyType::Worktree,
                        )
                    }),
                    None => local.then(|| {
                        ThreadLaunchInputWorkspaceStrategy::new(
                            ThreadLaunchInputWorkspaceStrategyType::Root,
                        )
                    }),
                };
                let schema = read_schema(output_schema.as_deref())?;
                let message = read_message(message)?;
                let first_line = message.trim().lines().next().unwrap_or_default();
                let title = title.unwrap_or_else(|| first_line.chars().take(TITLE_CHARS).collect());
                let mut params = ThreadLaunchInput {
                    message: Some(message),
                    model_selection: model.selection(),
                    runtime_mode: mode,
                    interaction_mode: plan.then_some(InteractionMode::Plan),
                    workspace_strategy: strategy,
                    output_schema: schema,
                    ..ThreadLaunchInput::new(title)
                };
                context
                    .run_mcp(async |t3| {
                        params.project_id = Some(resolve_project(t3, &project, false).await?);
                        let launched = t3.call(&THREAD_LAUNCH, &params).await?;
                        if wait.wait {
                            let options = wait
                                .options(launched.run_id.clone(), params.output_schema.is_some());
                            return wait_and_report(
                                t3,
                                &launched.thread_id,
                                &launched,
                                options,
                                output,
                            )
                            .await;
                        }
                        if output.json {
                            say_json(&launched)
                        } else {
                            say!("{}", launched.thread_id)
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Send {
                thread,
                message,
                mode,
                fresh,
                output_schema,
                wait,
                output,
            } => {
                let schema = read_schema(output_schema.as_deref())?;
                let params = ThreadSendInput {
                    mode,
                    fresh_context: set(fresh),
                    output_schema: schema,
                    ..ThreadSendInput::new(&thread, read_message(message)?)
                };
                context
                    .run_mcp(async |t3| {
                        let sent = t3.call(&THREAD_SEND, &params).await?;
                        if wait.wait {
                            let options = wait
                                .options(Some(sent.run_id.clone()), params.output_schema.is_some());
                            return wait_and_report(t3, &thread, &sent, options, output).await;
                        }
                        if output.json {
                            say_json(&sent)
                        } else {
                            say!("{}\t{}", sent.run_id, sent.status)
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Wait {
                thread,
                run,
                until_output,
                timeout,
                output,
            } => {
                let options = WaitOptions {
                    run_id: run,
                    timeout,
                    until_output,
                    ..WaitOptions::default()
                };
                context
                    .run_mcp(async |t3| {
                        let result = t3.wait_for_thread(&thread, options).await?;
                        if output.json {
                            say_json(&result);
                        } else {
                            let state = wait_state(&result, until_output);
                            say!("{}\t{state}", or_dash(result.run_id.as_deref()));
                        }
                        Ok(wait_exit_code(&result, until_output))
                    })
                    .await
            }
            Self::Interrupt {
                thread,
                run,
                reason,
                output,
            } => {
                let params = ThreadInterruptInput {
                    run_id: run,
                    reason,
                    ..ThreadInterruptInput::new(thread)
                };
                context
                    .run_mcp(async |t3| {
                        let result = t3.call(&THREAD_INTERRUPT, &params).await?;
                        if output.json {
                            say_json(&result);
                        } else {
                            say!("{}\t{}", or_dash(result.run_id.as_deref()), result.status);
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Pending { thread, output } => {
                context
                    .run_mcp(async |t3| pending(t3, &thread, output).await)
                    .await
            }
            Self::Answer {
                thread,
                request_id,
                answers,
                output,
            } => {
                let params = PendingRequestInput {
                    thread_id: Some(thread),
                    request_id: Some(request_id),
                    answers: Some(parse_answers(&answers)?),
                    ..PendingRequestInput::new(PendingRequestInputAction::Respond)
                };
                context
                    .run_mcp(async |t3| {
                        let result = t3.call(&PENDING_REQUEST, &params).await?;
                        if output.json {
                            say_json(&result)
                        } else {
                            say!("Answered.")
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
        }
    }
}

async fn search_threads(
    t3: &T3Client,
    query: String,
    project: Option<&str>,
    limit: i64,
    output: Output,
) -> Outcome {
    let params = ThreadSearchInput {
        limit: Some(limit.min(50)),
        project_id: resolve_optional(t3, project).await?,
        ..ThreadSearchInput::new(query)
    };
    let found = t3.call(&THREAD_SEARCH, &params).await?;
    if output.json {
        say_json(&found);
        return Ok(EXIT_OK);
    }
    for hit in found.matches {
        let snippet = hit.snippet.filter(|snippet| !snippet.is_empty());
        let snippet = snippet
            .map(|snippet| format!("  {snippet}"))
            .unwrap_or_default();
        say!(
            "{}\t{}\t[{}]{snippet}",
            hit.thread_id,
            hit.title,
            hit.source
        );
    }
    Ok(EXIT_OK)
}

/// List up to `limit` threads; the server caps its pages by size, whatever the limit.
async fn list_threads(
    t3: &T3Client,
    mut params: ThreadListInput,
    project: Option<&str>,
    limit: i64,
    output: Output,
) -> Outcome {
    params.project_id = resolve_optional(t3, project).await?;
    params.all_projects = set(params.project_id.is_none());
    let mut threads: Vec<ThreadListOutputThreadsItem> = Vec::new();
    let mut listed = loop {
        let missing = limit - i64::try_from(threads.len()).unwrap_or(limit);
        params.limit = Some(missing.min(100));
        let mut page = t3.call(&THREAD_LIST, &params).await?;
        let is_last = page.threads.is_empty()
            || page.next_cursor.is_none()
            || page.next_cursor == params.cursor;
        threads.append(&mut page.threads);
        if is_last || i64::try_from(threads.len()).unwrap_or(limit) >= limit {
            break page;
        }
        params.cursor = page.next_cursor;
    };
    threads.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let more = listed.total - i64::try_from(threads.len()).unwrap_or(limit);
    listed.threads = threads;
    if more <= 0 {
        listed.next_cursor = None;
    }
    if output.json {
        say_json(&listed);
        return Ok(EXIT_OK);
    }
    for thread in listed.threads {
        let ThreadListOutputThreadsItem {
            thread_id,
            status,
            title,
            provider_instance_id,
            model,
            ..
        } = thread;
        say!("{thread_id}\t{status}\t{title}\t{provider_instance_id}/{model}");
    }
    if more > 0 {
        note(&format!("… {more} more (raise --limit)"));
    }
    Ok(EXIT_OK)
}

fn print_thread(read: &ThreadReadOutput) {
    let state = &read.thread;
    let status = state.status.as_ref().map_or("?", ThreadStatus::as_str);
    let provider = state.provider_instance_id.as_deref().unwrap_or("?");
    say!(
        "{}  [{status}]  {provider}/{}",
        state.title,
        state.model.as_deref().unwrap_or("?")
    );
    let runtime = state.runtime_mode.as_ref().map_or("?", RuntimeMode::as_str);
    let interaction = state
        .interaction_mode
        .as_ref()
        .map_or("?", InteractionMode::as_str);
    say!("{}  {runtime}/{interaction}", state.thread_id);
    if let Some(class) = &state.last_error_class {
        let resets = state
            .usage_limit_reset_at
            .as_ref()
            .map(|time| format!(", resets at {time}"));
        say!("error: {class}{}", resets.unwrap_or_default());
    }
    if let Some(link) = state.link.as_deref().filter(|link| !link.is_empty()) {
        say!("{link}");
    }
    say!("");
    for item in &read.items {
        let role = item.r#type.strip_suffix("_message").unwrap_or(&item.r#type);
        let text = item
            .text
            .as_deref()
            .or(item.title.as_deref())
            .unwrap_or_default();
        let cut = if item.text_truncated == Some(true) {
            " …"
        } else {
            ""
        };
        say!("[{role}] {}{cut}", text.trim());
    }
    if let Some(text) = read.note.as_deref().filter(|text| !text.is_empty()) {
        note(&format!("\nNote: {text}"));
    }
}

async fn pending(t3: &T3Client, thread: &str, output: Output) -> Outcome {
    let request = |action, request_id| PendingRequestInput {
        thread_id: Some(thread.to_owned()),
        request_id,
        ..PendingRequestInput::new(action)
    };
    let listed = t3
        .call(
            &PENDING_REQUEST,
            &request(PendingRequestInputAction::List, None),
        )
        .await?;
    let ids = listed["requestIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    let reads = ids.map(|id| async move {
        t3.call(
            &PENDING_REQUEST,
            &request(PendingRequestInputAction::Read, Some(id.to_owned())),
        )
        .await
    });
    let requests: Vec<Value> = try_join_all(reads).await?;
    if output.json {
        say_json(&requests);
        return Ok(EXIT_OK);
    }
    if requests.is_empty() {
        let params = ThreadReadInput {
            limit: Some(1),
            run_limit: Some(1),
            ..ThreadReadInput::new(thread)
        };
        let read = t3.call(&THREAD_READ, &params).await?;
        match read.thread.pending_request_count {
            Some(count) if count > 0 => say!(
                "No pending questions (but {count} pending request(s), likely approval(s); \
                 run `pyt3 watch {thread}` to get the id for `pyt3 approve`)."
            ),
            _ => say!("No pending questions."),
        }
    }
    for request in &requests {
        print_request(request);
    }
    Ok(EXIT_OK)
}

/// Print a `t3_pending_request` read result: request id plus its questions. Its results have no
/// schema.
fn print_request(request: &Value) {
    let text = |value: &Value| value.as_str().unwrap_or("?").to_owned();
    if !request.is_object() {
        say!("{request}");
        return;
    }
    say!("request {}", text(&request["requestId"]));
    for question in request["questions"].as_array().into_iter().flatten() {
        let multi = if question["multiSelect"] == true {
            " (several allowed)"
        } else {
            ""
        };
        say!(
            "  {}: {}{multi}",
            text(&question["id"]),
            text(&question["question"])
        );
        for option in question["options"].as_array().into_iter().flatten() {
            let value = option["value"]
                .as_str()
                .map(|value| format!(" = {value}"))
                .unwrap_or_default();
            let description = option["description"]
                .as_str()
                .filter(|text| !text.is_empty());
            let description = description
                .map(|text| format!(": {text}"))
                .unwrap_or_default();
            say!("    - {}{value}{description}", text(&option["label"]));
        }
    }
}

/// `question-id=answer` arguments; a repeated id collects its answers in a list.
fn parse_answers(raw: &[String]) -> Result<Map<String, Value>, Failure> {
    let mut answers = Map::new();
    for raw in raw {
        let (id, answer) = raw
            .split_once('=')
            .filter(|(id, _)| !id.trim().is_empty())
            .ok_or_else(|| Failure::new(format!("answers take question-id=answer, got '{raw}'")))?;
        let answer = Value::from(answer);
        match answers.get_mut(id.trim()) {
            None => drop(answers.insert(id.trim().to_owned(), answer)),
            Some(Value::Array(earlier)) => earlier.push(answer),
            Some(earlier) => *earlier = Value::Array(vec![earlier.take(), answer]),
        }
    }
    Ok(answers)
}

#[derive(Subcommand)]
pub enum ThreadCommand {
    /// Change a thread's model selection.
    Configure {
        /// Thread id.
        thread: String,
        #[command(flatten)]
        model: ModelArgs,
        #[command(flatten)]
        output: Output,
    },
    /// Rename a thread.
    Rename {
        /// Thread id.
        thread: String,
        /// New title.
        title: String,
        #[command(flatten)]
        output: Output,
    },
    /// Ask the server to regenerate a thread's title from its messages.
    RegenerateTitle {
        /// Thread id.
        thread: String,
        #[command(flatten)]
        output: Output,
    },
    /// Pin, archive, settle, snooze, or mark a thread unread.
    Organize {
        /// Thread id.
        thread: String,
        /// Organization action.
        #[arg(value_parser = literal::<ThreadOrganizeInputAction>(ThreadOrganizeInputAction::VALUES))]
        action: ThreadOrganizeInputAction,
        /// ISO-8601 timestamp for `snooze`.
        #[arg(long)]
        until: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Inspect or edit a thread's queued messages.
    ///
    /// `promote_to_steer` hands one to the running turn now (servers before T3 Code 0.1.19-nightly
    /// refuse it without a target run).
    Queue {
        /// Thread id.
        thread: String,
        /// Queue action.
        #[arg(default_value = "list", value_parser = literal::<QueueInputAction>(QueueInputAction::VALUES))]
        action: QueueInputAction,
        /// Queued run id (for read/edit/cancel/reorder/promote).
        #[arg(long)]
        run: Option<String>,
        /// Replacement message text (for `edit`).
        #[arg(long)]
        text: Option<String>,
        /// Place before this run id (`reorder`; omit: to the end).
        #[arg(long)]
        before: Option<String>,
        #[arg(long, value_parser = value_parser!(i64).range(1..=100))]
        limit: Option<i64>,
        #[command(flatten)]
        output: Output,
    },
    /// Fork a thread, merge a fork back, or inspect transfer status.
    Transfer {
        /// Thread id.
        thread: String,
        /// Transfer action.
        #[arg(value_parser = literal::<ThreadTransferInputAction>(ThreadTransferInputAction::VALUES))]
        action: ThreadTransferInputAction,
        /// Target thread id (for `merge_back`).
        #[arg(long)]
        target: Option<String>,
        /// Title for a forked thread.
        #[arg(long)]
        title: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Put a thread in a group (threads sharing a group id stay together across machines).
    ///
    /// Needs the Thread groups beta on the server. A thread in another group needs `--ungroup`
    /// first.
    Group {
        /// Thread id.
        thread: String,
        /// Group name; a new group unless --id names one.
        #[arg(long)]
        name: Option<String>,
        /// Join this group id (as `pyt3 threads --json` shows it).
        #[arg(long)]
        id: Option<String>,
        /// Take it out of its group.
        #[arg(long)]
        ungroup: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Force stop a run that ignores Stop; this can kill the thread's agent process.
    ForceStop {
        /// Thread id.
        thread: String,
        /// The run that ignored `pyt3 interrupt`.
        run: String,
        #[command(flatten)]
        output: Output,
    },
}

impl ThreadCommand {
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::Configure {
                thread,
                model,
                output,
            } => {
                let selection = model
                    .selection()
                    .ok_or_else(|| Failure::new("pass --provider and --model together"))?;
                let shown = format!("{}/{}", selection.instance_id, selection.model);
                let params = ThreadConfigureInput {
                    thread_id: Some(thread.clone()),
                    model_selection: Some(selection),
                    ..ThreadConfigureInput::default()
                };
                context
                    .run_mcp(async |t3| {
                        let result = t3.call(&THREAD_CONFIGURE, &params).await?;
                        if output.json {
                            say_json(&result)
                        } else {
                            say!("Configured {thread} to {shown}.")
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Rename {
                thread,
                title,
                output,
            } => {
                update_title(
                    context,
                    thread,
                    ThreadUpdateAction::Rename,
                    Some(title),
                    output,
                )
                .await
            }
            Self::RegenerateTitle { thread, output } => {
                update_title(
                    context,
                    thread,
                    ThreadUpdateAction::RegenerateTitle,
                    None,
                    output,
                )
                .await
            }
            Self::Organize {
                thread,
                action,
                until,
                output,
            } => {
                let done = format!("{thread}: {action}");
                let params = ThreadOrganizeInput {
                    thread_id: Some(thread),
                    snoozed_until: until,
                    ..ThreadOrganizeInput::new(action)
                };
                context
                    .run_mcp(async |t3| {
                        let result = t3.call(&THREAD_ORGANIZE, &params).await?;
                        if output.json {
                            say_json(&result)
                        } else {
                            say!("{done}")
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Queue {
                thread,
                action,
                run,
                text,
                before,
                limit,
                output: _,
            } => {
                let is_reorder = action == QueueInputAction::Reorder;
                let params = QueueInput {
                    thread_id: Some(thread),
                    queued_run_id: run,
                    text,
                    // null moves it to the end
                    before_run_id: (before.is_some() || is_reorder).then_some(before),
                    limit,
                    ..QueueInput::new(action)
                };
                context
                    .run_mcp(async |t3| {
                        say_json(&t3.call(&QUEUE, &params).await?);
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Transfer {
                thread,
                action,
                target,
                title,
                output: _,
            } => {
                let params = ThreadTransferInput {
                    thread_id: Some(thread),
                    target_thread_id: target,
                    title,
                    ..ThreadTransferInput::new(action)
                };
                context
                    .run_mcp(async |t3| {
                        say_json(&t3.call(&THREAD_TRANSFER, &params).await?);
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::Group {
                thread,
                name,
                id,
                ungroup,
                output,
            } => {
                let group = parse_group(name, id, ungroup)?;
                let action = if ungroup {
                    ThreadGroupInputAction::Ungroup
                } else {
                    ThreadGroupInputAction::Group
                };
                let done = match &group {
                    Some(group) => format!("Grouped {thread} in {} ({}).", group.name, group.id),
                    None => format!("Ungrouped {thread}."),
                };
                let params = ThreadGroupInput {
                    thread_id: Some(thread),
                    group,
                    ..ThreadGroupInput::new(action)
                };
                context
                    .run_mcp(async |t3| {
                        let result = t3.call(&THREAD_GROUP, &params).await?;
                        if output.json {
                            say_json(&result)
                        } else {
                            say!("{done}")
                        }
                        Ok(EXIT_OK)
                    })
                    .await
            }
            Self::ForceStop {
                thread,
                run,
                output,
            } => {
                let params = ThreadForceStopInput::new(thread, run);
                context
                    .run_mcp(async |t3| {
                        let result = t3.call(&THREAD_FORCE_STOP, &params).await?;
                        if output.json {
                            say_json(&result);
                            return Ok(EXIT_OK);
                        }
                        let shared = result.shared_with_thread_ids.join(", ");
                        let shared = if shared.is_empty() {
                            shared
                        } else {
                            format!(" (process shared with {shared})")
                        };
                        say!("{}{shared}", result.outcome);
                        Ok(EXIT_OK)
                    })
                    .await
            }
        }
    }
}

async fn update_title(
    context: &Context,
    thread: String,
    action: ThreadUpdateAction,
    title: Option<String>,
    output: Output,
) -> Outcome {
    let params = ThreadUpdateInput {
        thread_id: Some(thread),
        title,
        ..ThreadUpdateInput::new(action)
    };
    context
        .run_mcp(async |t3| {
            let result = t3.call(&THREAD_UPDATE, &params).await?;
            if output.json {
                say_json(&result)
            } else {
                say!("{}\t{}", result.thread_id, result.title)
            }
            Ok(EXIT_OK)
        })
        .await
}

fn parse_group(
    name: Option<String>,
    id: Option<String>,
    ungroup: bool,
) -> Result<Option<ThreadGroupInputGroup>, Failure> {
    if ungroup == (name.is_some() || id.is_some()) {
        return Err(Failure::new(
            "pass --name (and optionally --id) to group, or --ungroup",
        ));
    }
    if ungroup {
        return Ok(None);
    }
    let name = name.unwrap_or_default().trim().to_owned();
    if name.is_empty() {
        return Err(Failure::new("a group needs a non-empty --name"));
    }
    let is_group_id = |id: &str| {
        (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
    };
    if let Some(id) = id.as_deref().filter(|id| !is_group_id(id)) {
        return Err(Failure::new(format!(
            "--id '{id}' is not a group id (1-64 of A-Z a-z 0-9 _ -)"
        )));
    }
    let id = id.unwrap_or_else(|| Uuid::new_v4().to_string());
    Ok(Some(ThreadGroupInputGroup::new(id, name)))
}
