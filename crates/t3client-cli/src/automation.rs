//! Scheduled tasks and durable workflows: `pyt3 schedule`, `pyt3 workflow`.

use clap::{ArgGroup, Subcommand, value_parser};
use t3client::T3Client;
use t3client::models::tools::*;

use crate::common::{
    Context, EXIT_OK, Outcome, Output, literal, or_dash, read_json, read_message, resolve_optional,
    resolve_project, say, say_json, set, some_items,
};

#[derive(Subcommand)]
pub enum ScheduleCommand {
    /// List scheduled tasks; with --id, also print the task's prompt.
    List {
        /// Project id or folder (default: all projects).
        #[arg(long)]
        project: Option<String>,
        /// Read one scheduled task id.
        #[arg(long)]
        id: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Create a scheduled task (pass one of --every, --at, --once, or --webhook).
    #[command(group(ArgGroup::new("kind").required(true).args(["every", "at", "once", "webhook"])))]
    Create {
        /// Project id or folder inside a project.
        project: String,
        /// Prompt to run; `-` reads stdin.
        prompt: String,
        /// Task title.
        #[arg(long)]
        title: Option<String>,
        /// Interval schedule in seconds (min 60).
        #[arg(long, value_name = "SECONDS", value_parser = value_parser!(i64).range(60..=9_000_000_000))]
        every: Option<i64>,
        /// Fixed daily time (`HH:MM`, 24-hour local).
        #[arg(long, value_name = "HH:MM")]
        at: Option<String>,
        /// Weekday 0=Sun..6=Sat for `--at` (repeatable).
        #[arg(long = "weekday", value_parser = value_parser!(i64).range(0..=6))]
        weekdays: Vec<i64>,
        /// One-shot ISO-8601 run timestamp.
        #[arg(long, value_name = "TIMESTAMP")]
        once: Option<String>,
        /// Create a webhook-triggered scheduled task.
        #[arg(long)]
        webhook: bool,
        /// Start a fresh thread on each run.
        #[arg(long)]
        fresh_session: bool,
        /// Create paused/disabled.
        #[arg(long)]
        disabled: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Trigger a scheduled task immediately.
    Run {
        /// Scheduled task id.
        task_id: String,
        #[command(flatten)]
        output: Output,
    },
    /// Delete a scheduled task.
    Delete {
        /// Scheduled task id.
        task_id: String,
        #[command(flatten)]
        output: Output,
    },
}

impl ScheduleCommand {
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::List {
                project,
                id,
                output,
            } => {
                context
                    .run_mcp(async |t3| list_tasks(t3, project.as_deref(), id, output).await)
                    .await
            }
            Self::Create {
                project,
                prompt,
                title,
                every,
                at,
                weekdays,
                once,
                webhook: _,
                fresh_session,
                disabled,
                output,
            } => {
                let kind = match (&every, &at, &once) {
                    (Some(_), ..) => ScheduleKind::Interval,
                    (_, Some(_), _) => ScheduleKind::FixedTime,
                    (.., Some(_)) => ScheduleKind::Once,
                    _ => ScheduleKind::Webhook,
                };
                let schedule = ScheduleTaskInputSchedule {
                    every_ms: every.map(|seconds| seconds * 1000),
                    weekdays: some_items(weekdays).filter(|_| at.is_some()),
                    time_of_day: at,
                    run_at: once,
                    ..ScheduleTaskInputSchedule::new(kind)
                };
                let mut params = ScheduleTaskInput {
                    prompt: Some(read_message(prompt)?),
                    schedule: Some(schedule),
                    title,
                    fresh_session: set(fresh_session),
                    enabled: disabled.then_some(false),
                    ..ScheduleTaskInput::default()
                };
                let create = async |t3: &T3Client| {
                    params.project_id = Some(resolve_project(t3, &project, false).await?);
                    let created = t3.call(&SCHEDULE_TASK, &params).await?;
                    if output.json {
                        say_json(&created);
                        return Ok(EXIT_OK);
                    }
                    say!("{}\t{}", created.scheduled_task_id, created.title);
                    if let Some(url) = &created.webhook_url {
                        say!("webhook: {url}");
                    }
                    Ok(EXIT_OK)
                };
                context.run_mcp(create).await
            }
            Self::Run { task_id, output } => {
                let run = async |t3: &T3Client| {
                    let result = t3
                        .call(
                            &RUN_SCHEDULED_TASK_NOW,
                            &RunScheduledTaskNowInput::new(task_id),
                        )
                        .await?;
                    if output.json {
                        say_json(&result);
                    } else {
                        let thread = or_dash(result.thread_id.as_deref());
                        say!(
                            "{}\tthread={thread}\t{}",
                            result.task_id,
                            result.last_run_status
                        );
                    }
                    Ok(EXIT_OK)
                };
                context.run_mcp(run).await
            }
            Self::Delete { task_id, output } => {
                let delete = async |t3: &T3Client| {
                    let result = t3
                        .call(
                            &DELETE_SCHEDULED_TASK,
                            &DeleteScheduledTaskInput::new(task_id),
                        )
                        .await?;
                    if output.json {
                        say_json(&result)
                    } else {
                        say!("Deleted {}.", result.scheduled_task_id)
                    }
                    Ok(EXIT_OK)
                };
                context.run_mcp(delete).await
            }
        }
    }
}

async fn list_tasks(
    t3: &T3Client,
    project: Option<&str>,
    id: Option<String>,
    output: Output,
) -> Outcome {
    let is_one = id.is_some();
    let project_id = resolve_optional(t3, project).await?;
    let params = ListScheduledTasksInput {
        project_id,
        scheduled_task_id: id,
        ..ListScheduledTasksInput::default()
    };
    let listed = t3.call(&LIST_SCHEDULED_TASKS, &params).await?;
    if output.json {
        say_json(&listed);
        return Ok(EXIT_OK);
    }
    if listed.tasks.is_empty() {
        say!("No scheduled tasks.");
    }
    for task in listed.tasks {
        let state = if task.enabled { "on" } else { "off" };
        let kind = match &task.schedule {
            ScheduleTaskOutputSchedule::Interval(_) => "interval",
            ScheduleTaskOutputSchedule::FixedTime(_) => "fixed_time",
            ScheduleTaskOutputSchedule::Once(_) => "once",
            ScheduleTaskOutputSchedule::Webhook(_) => "webhook",
            _ => "?",
        };
        let next = or_dash(task.next_run_at.as_deref());
        let (id, status) = (&task.scheduled_task_id, &task.last_run_status);
        say!(
            "{id}\t[{state}]\t{kind}\t{status}\tnext={next}\t{}",
            task.title
        );
        if let Some(prompt) = task.prompt.filter(|_| is_one) {
            say!("\n{prompt}");
        }
    }
    Ok(EXIT_OK)
}

#[derive(Subcommand)]
pub enum WorkflowCommand {
    /// List durable workflow runs.
    List {
        /// Filter runs by status.
        #[arg(long, value_parser = literal::<WorkflowStatus>(WorkflowStatus::VALUES))]
        status: Option<WorkflowStatus>,
        /// Filter by workflow name.
        #[arg(long)]
        workflow: Option<String>,
        /// Filter by tag.
        #[arg(long)]
        tag: Option<String>,
        /// Filter by subject.
        #[arg(long)]
        subject: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Show a workflow run and its steps.
    Show {
        /// Workflow run id.
        run_id: String,
        #[command(flatten)]
        output: Output,
    },
    /// Start a durable workflow run.
    Start {
        /// Workflow name.
        workflow: String,
        /// Idempotency key (same key returns same run).
        #[arg(long)]
        key: String,
        /// Workflow input as JSON, `@file.json`, or `-` (stdin).
        #[arg(long)]
        input: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Deliver a signal by `RUN_ID WAIT` or by `--workflow` and `--channel`.
    Signal {
        /// Workflow run id.
        #[arg(requires = "wait", conflicts_with_all = ["workflow", "channel"])]
        run_id: Option<String>,
        /// Wait/question name (from `pyt3 workflow questions`).
        wait: Option<String>,
        /// Signal payload as JSON, `@file.json`, or `-` (stdin).
        #[arg(long)]
        value: String,
        /// Target workflow name (with --channel).
        #[arg(long, requires = "channel", required_unless_present = "run_id")]
        workflow: Option<String>,
        /// Target signal channel (with --workflow).
        #[arg(long, requires = "workflow")]
        channel: Option<String>,
        /// Idempotent signal id.
        #[arg(long)]
        id: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// List pending workflow questions.
    Questions {
        /// Filter to one workflow run.
        #[arg(long)]
        run: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Resume a paused or stopped workflow run.
    Resume {
        /// Workflow run id.
        run_id: String,
        #[command(flatten)]
        output: Output,
    },
    /// Cancel a durable workflow run.
    Cancel {
        /// Workflow run id.
        run_id: String,
        /// Optional cancellation reason.
        #[arg(long)]
        reason: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Stop a thread's workflow subagent (`t3_workflow_stop`).
    Stop {
        /// Thread id.
        thread_id: String,
        /// Workflow subagent id to stop.
        subagent_id: String,
        #[command(flatten)]
        output: Output,
    },
}

impl WorkflowCommand {
    pub async fn run(self, context: &Context) -> Outcome {
        // What `-` stands for is read before anything is sent.
        let payload = match &self {
            Self::Start {
                input: Some(input), ..
            } => Some(read_json(input, "workflow input")?),
            Self::Signal { value, .. } => Some(read_json(value, "signal value")?),
            _ => None,
        };
        context
            .run_mcp(async |t3| self.call(t3, payload).await)
            .await
    }

    async fn call(self, t3: &T3Client, payload: Option<serde_json::Value>) -> Outcome {
        match self {
            Self::List {
                status,
                workflow,
                tag,
                subject,
                output,
            } => {
                let params = WorkflowInput {
                    status,
                    tag,
                    subject,
                    ..WorkflowInput::new(WorkflowInputAction::List)
                };
                let mut result = t3.call(&WORKFLOW, &params).await?;
                if let (Some(name), Some(runs)) = (workflow, &mut result.runs) {
                    runs.retain(|run| run.workflow == name);
                }
                if output.json {
                    say_json(&result);
                    return Ok(EXIT_OK);
                }
                let runs = result.runs.unwrap_or_default();
                if runs.is_empty() {
                    say!("No workflow runs.");
                }
                for run in runs {
                    say!(
                        "{}\t[{}]\t{}\t{}",
                        run.run_id,
                        run.status,
                        run.workflow,
                        run.updated_at
                    );
                }
            }
            Self::Show { run_id, output } => {
                let params = WorkflowInput {
                    run_id: Some(run_id),
                    ..WorkflowInput::new(WorkflowInputAction::Read)
                };
                let result = t3.call(&WORKFLOW, &params).await?;
                let Some(run) = result.run.as_ref().filter(|_| !output.json) else {
                    say_json(&result);
                    return Ok(EXIT_OK);
                };
                say!("{}  [{}]  {}", run.run_id, run.status, run.workflow);
                for step in result.steps.iter().flatten() {
                    say!("  {}\t[{}]", step.name, step.status);
                }
            }
            Self::Start {
                workflow,
                key,
                input: _,
                output,
            } => {
                let params = WorkflowInput {
                    workflow: Some(workflow),
                    idempotency_key: Some(key),
                    input: payload.filter(|input| !input.is_null()),
                    ..WorkflowInput::new(WorkflowInputAction::Start)
                };
                let result = t3.call(&WORKFLOW, &params).await?;
                print_run(&result, output, true);
            }
            Self::Signal {
                run_id,
                wait,
                value: _,
                workflow,
                channel,
                id,
                output: _,
            } => {
                let params = WorkflowInput {
                    run_id,
                    wait,
                    workflow,
                    channel,
                    signal_id: id,
                    value: payload,
                    ..WorkflowInput::new(WorkflowInputAction::Signal)
                };
                say_json(&t3.call(&WORKFLOW, &params).await?);
            }
            Self::Questions { run, output: _ } => {
                let mut result = t3
                    .call(
                        &WORKFLOW,
                        &WorkflowInput::new(WorkflowInputAction::Questions),
                    )
                    .await?;
                if let (Some(run), Some(questions)) = (run, &mut result.questions) {
                    questions.retain(|question| question.run_id == run);
                }
                say_json(&result);
            }
            Self::Resume { run_id, output } => {
                let params = WorkflowInput {
                    run_id: Some(run_id),
                    ..WorkflowInput::new(WorkflowInputAction::Resume)
                };
                print_run(&t3.call(&WORKFLOW, &params).await?, output, false);
            }
            Self::Cancel {
                run_id,
                reason,
                output,
            } => {
                let params = WorkflowInput {
                    run_id: Some(run_id),
                    reason,
                    ..WorkflowInput::new(WorkflowInputAction::Cancel)
                };
                print_run(&t3.call(&WORKFLOW, &params).await?, output, false);
            }
            Self::Stop {
                thread_id,
                subagent_id,
                output: _,
            } => {
                say_json(
                    &t3.call(
                        &WORKFLOW_STOP,
                        &WorkflowStopInput::new(thread_id, subagent_id),
                    )
                    .await?,
                );
            }
        }
        Ok(EXIT_OK)
    }
}

fn print_run(result: &WorkflowOutput, output: Output, with_name: bool) {
    match &result.run {
        Some(run) if !output.json => {
            let name = if with_name {
                format!("\t{}", run.workflow)
            } else {
                String::new()
            };
            say!("{}\t[{}]{name}", run.run_id, run.status);
        }
        _ => say_json(result),
    }
}
