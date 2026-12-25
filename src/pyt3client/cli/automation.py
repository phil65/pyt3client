"""Scheduled task and durable workflow CLI groups (`pyt3 schedule`, `pyt3 workflow`)."""

from typing import TYPE_CHECKING, Annotated, Literal

from pydantic import ValidationError
import typer

from pyt3client.cli._common import (
    EXIT_OK,
    JsonFlag,
    echo_json,
    fail,
    fail_validation,
    read_json_value,
    read_message,
    resolve_project,
    run_mcp,
)
from pyt3client.models.tools import (
    DELETE_SCHEDULED_TASK,
    LIST_SCHEDULED_TASKS,
    RUN_SCHEDULED_TASK_NOW,
    SCHEDULE_TASK,
    WORKFLOW,
    WORKFLOW_STOP,
    DeleteScheduledTaskInput,
    ListScheduledTasksInput,
    RunScheduledTaskNowInput,
    ScheduleTaskInput,
    ScheduleTaskInputSchedule,
    WorkflowInput,
    WorkflowStopInput,
)


if TYPE_CHECKING:
    from pyt3client.client import T3Client


schedule_app = typer.Typer(
    name="schedule",
    help="List, create, run, and delete scheduled tasks.",
    no_args_is_help=True,
)

workflow_app = typer.Typer(
    name="workflow",
    help="Inspect, start, signal, resume, cancel, and stop durable workflow runs.",
    no_args_is_help=True,
)


# --- `pyt3 schedule` -------------------------------------------------------------


@schedule_app.command("list")
def schedule_list(
    ctx: typer.Context,
    project: Annotated[
        str | None, typer.Option(help="Project id or folder (default: all projects).")
    ] = None,
    task_id: Annotated[str | None, typer.Option("--id", help="Read one scheduled task id.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """List scheduled tasks; with --id, also print the task's prompt."""

    async def go(t3: T3Client) -> int:
        params = ListScheduledTasksInput()
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        if task_id is not None:
            params.scheduled_task_id = task_id
        listed = await t3.call(LIST_SCHEDULED_TASKS, params)
        if as_json:
            echo_json(listed)
            return EXIT_OK
        if not listed.tasks:
            typer.echo("No scheduled tasks.")
            return EXIT_OK
        for task in listed.tasks:
            state = "on" if task.enabled else "off"
            nxt = task.next_run_at or "-"
            typer.echo(
                f"{task.scheduled_task_id}\t[{state}]\t{task.schedule.type}"
                f"\t{task.last_run_status}\tnext={nxt}\t{task.title}"
            )
            if task_id is not None and task.prompt is not None:
                typer.echo(f"\n{task.prompt}")
        return EXIT_OK

    run_mcp(ctx, go)


@schedule_app.command("create")
def schedule_create(
    ctx: typer.Context,
    project: Annotated[str, typer.Argument(help="Project id or folder inside a project.")],
    prompt: Annotated[str, typer.Argument(help="Prompt to run; `-` reads stdin.")],
    title: Annotated[str | None, typer.Option(help="Task title.")] = None,
    every_seconds: Annotated[
        int | None, typer.Option("--every", min=60, help="Interval schedule in seconds (min 60).")
    ] = None,
    at: Annotated[
        str | None, typer.Option("--at", help="Fixed daily time (`HH:MM`, 24-hour local).")
    ] = None,
    weekday: Annotated[
        list[int] | None,
        typer.Option(
            "--weekday", min=0, max=6, help="Weekday 0=Sun..6=Sat for `--at` (repeatable)."
        ),
    ] = None,
    once: Annotated[
        str | None, typer.Option("--once", help="One-shot ISO-8601 run timestamp.")
    ] = None,
    webhook: Annotated[
        bool, typer.Option("--webhook", help="Create a webhook-triggered scheduled task.")
    ] = False,
    fresh_session: Annotated[
        bool, typer.Option("--fresh-session", help="Start a fresh thread on each run.")
    ] = False,
    disabled: Annotated[bool, typer.Option("--disabled", help="Create paused/disabled.")] = False,
    as_json: JsonFlag = False,
) -> None:
    """Create a scheduled task (pass one of --every, --at, --once, or --webhook)."""
    kinds = sum(
        bool(x) for x in (every_seconds is not None, at is not None, once is not None, webhook)
    )
    if kinds != 1:
        fail("pass exactly one of --every, --at, --once, or --webhook")
    try:
        if every_seconds is not None:
            schedule = ScheduleTaskInputSchedule(type="interval", every_ms=every_seconds * 1000)
        elif at is not None:
            schedule = ScheduleTaskInputSchedule(
                type="fixed_time",
                time_of_day=at,
                weekdays=weekday or None,
            )
        elif once is not None:
            schedule = ScheduleTaskInputSchedule(type="once", run_at=once)
        else:
            schedule = ScheduleTaskInputSchedule(type="webhook")
    except ValidationError as error:
        fail_validation(error)
    text = read_message(prompt)

    async def go(t3: T3Client) -> int:
        params = ScheduleTaskInput(
            project_id=await resolve_project(t3, project),
            prompt=text,
            schedule=schedule,
        )
        if title is not None:
            params.title = title
        if fresh_session:
            params.fresh_session = True
        if disabled:
            params.enabled = False
        created = await t3.call(SCHEDULE_TASK, params)
        if as_json:
            echo_json(created)
        else:
            typer.echo(f"{created.scheduled_task_id}\t{created.title}")
            if created.webhook_url:
                typer.echo(f"webhook: {created.webhook_url}")
        return EXIT_OK

    run_mcp(ctx, go)


@schedule_app.command("run")
def schedule_run(
    ctx: typer.Context,
    task_id: Annotated[str, typer.Argument(help="Scheduled task id.")],
    as_json: JsonFlag = False,
) -> None:
    """Trigger a scheduled task immediately."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(RUN_SCHEDULED_TASK_NOW, RunScheduledTaskNowInput(task_id=task_id))
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"{result.task_id}\tthread={result.thread_id}\t{result.last_run_status}")
        return EXIT_OK

    run_mcp(ctx, go)


@schedule_app.command("delete")
def schedule_delete(
    ctx: typer.Context,
    task_id: Annotated[str, typer.Argument(help="Scheduled task id.")],
    as_json: JsonFlag = False,
) -> None:
    """Delete a scheduled task."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(
            DELETE_SCHEDULED_TASK, DeleteScheduledTaskInput(scheduled_task_id=task_id)
        )
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"Deleted {result.scheduled_task_id}.")
        return EXIT_OK

    run_mcp(ctx, go)


# --- `pyt3 workflow` -------------------------------------------------------------


@workflow_app.command("list")
def workflow_list(
    ctx: typer.Context,
    status: Annotated[
        Literal["running", "waiting", "paused", "completed", "stopped", "skipped", "cancelled"]
        | None,
        typer.Option(help="Filter runs by status."),
    ] = None,
    workflow_name: Annotated[
        str | None, typer.Option("--workflow", help="Filter by workflow name.")
    ] = None,
    tag: Annotated[str | None, typer.Option(help="Filter by tag.")] = None,
    subject: Annotated[str | None, typer.Option(help="Filter by subject.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """List durable workflow runs."""

    async def go(t3: T3Client) -> int:
        params = WorkflowInput(action="list")
        if status is not None:
            params.status = status
        if tag is not None:
            params.tag = tag
        if subject is not None:
            params.subject = subject
        result = await t3.call(WORKFLOW, params)
        if workflow_name is not None and result.runs is not None:
            result = result.model_copy(
                update={"runs": [r for r in result.runs if r.workflow == workflow_name]}
            )
        if as_json:
            echo_json(result)
            return EXIT_OK
        runs = result.runs or []
        if not runs:
            typer.echo("No workflow runs.")
            return EXIT_OK
        for run in runs:
            typer.echo(f"{run.run_id}\t[{run.status}]\t{run.workflow}\t{run.updated_at}")
        return EXIT_OK

    run_mcp(ctx, go)


@workflow_app.command("show")
def workflow_show(
    ctx: typer.Context,
    run_id: Annotated[str, typer.Argument(help="Workflow run id.")],
    as_json: JsonFlag = False,
) -> None:
    """Show a workflow run and its steps."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(WORKFLOW, WorkflowInput(action="read", run_id=run_id))
        if as_json or result.run is None:
            echo_json(result)
            return EXIT_OK
        run = result.run
        typer.echo(f"{run.run_id}  [{run.status}]  {run.workflow}")
        for step in result.steps or []:
            typer.echo(f"  {step.name}\t[{step.status}]")
        return EXIT_OK

    run_mcp(ctx, go)


@workflow_app.command("start")
def workflow_start(
    ctx: typer.Context,
    workflow_name: Annotated[str, typer.Argument(help="Workflow name.")],
    idempotency_key: Annotated[
        str, typer.Option("--key", help="Idempotency key (same key returns same run).")
    ],
    input_json: Annotated[
        str | None,
        typer.Option("--input", help="Workflow input as JSON, `@file.json`, or `-` (stdin)."),
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Start a durable workflow run."""
    payload = (
        read_json_value(input_json, label="workflow input") if input_json is not None else None
    )

    async def go(t3: T3Client) -> int:
        params = WorkflowInput(
            action="start", workflow=workflow_name, idempotency_key=idempotency_key
        )
        if payload is not None:
            params.input = payload
        result = await t3.call(WORKFLOW, params)
        if as_json or result.run is None:
            echo_json(result)
        else:
            typer.echo(f"{result.run.run_id}\t[{result.run.status}]\t{result.run.workflow}")
        return EXIT_OK

    run_mcp(ctx, go)


@workflow_app.command("signal")
def workflow_signal(
    ctx: typer.Context,
    run_id: Annotated[str | None, typer.Argument(help="Workflow run id.")] = None,
    wait: Annotated[
        str | None, typer.Argument(help="Wait/question name (from `pyt3 workflow questions`).")
    ] = None,
    *,
    value_json: Annotated[
        str,
        typer.Option("--value", help="Signal payload as JSON, `@file.json`, or `-` (stdin)."),
    ],
    workflow_name: Annotated[
        str | None, typer.Option("--workflow", help="Target workflow name (with --channel).")
    ] = None,
    channel: Annotated[
        str | None, typer.Option("--channel", help="Target signal channel (with --workflow).")
    ] = None,
    signal_id: Annotated[str | None, typer.Option("--id", help="Idempotent signal id.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Deliver a signal by `RUN_ID WAIT` or by `--workflow` and `--channel`."""
    by_run = run_id is not None or wait is not None
    by_channel = workflow_name is not None or channel is not None
    if by_run and by_channel:
        fail("pass either RUN_ID WAIT or --workflow and --channel, not both")
    if by_run:
        if run_id is None or wait is None:
            fail("pass both RUN_ID and WAIT")
    elif by_channel:
        if workflow_name is None or channel is None:
            fail("pass both --workflow and --channel")
    else:
        fail("pass RUN_ID WAIT, or --workflow and --channel")
    payload = read_json_value(value_json, label="signal value")

    async def go(t3: T3Client) -> int:
        params = WorkflowInput(action="signal", value=payload)
        if by_run:
            params.run_id = run_id
            params.wait = wait
        else:
            params.workflow = workflow_name
            params.channel = channel
        if signal_id is not None:
            params.signal_id = signal_id
        result = await t3.call(WORKFLOW, params)
        echo_json(result)
        return EXIT_OK

    run_mcp(ctx, go)


@workflow_app.command("questions")
def workflow_questions(
    ctx: typer.Context,
    run_id: Annotated[str | None, typer.Option("--run", help="Filter to one workflow run.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """List pending workflow questions."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(WORKFLOW, WorkflowInput(action="questions"))
        if run_id is not None and result.questions is not None:
            result = result.model_copy(
                update={"questions": [q for q in result.questions if q.run_id == run_id]}
            )
        echo_json(result)
        return EXIT_OK

    run_mcp(ctx, go)


@workflow_app.command("resume")
def workflow_resume(
    ctx: typer.Context,
    run_id: Annotated[str, typer.Argument(help="Workflow run id.")],
    as_json: JsonFlag = False,
) -> None:
    """Resume a paused or stopped workflow run."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(WORKFLOW, WorkflowInput(action="resume", run_id=run_id))
        if as_json or result.run is None:
            echo_json(result)
        else:
            typer.echo(f"{result.run.run_id}\t[{result.run.status}]")
        return EXIT_OK

    run_mcp(ctx, go)


@workflow_app.command("cancel")
def workflow_cancel(
    ctx: typer.Context,
    run_id: Annotated[str, typer.Argument(help="Workflow run id.")],
    reason: Annotated[str | None, typer.Option(help="Optional cancellation reason.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Cancel a durable workflow run."""

    async def go(t3: T3Client) -> int:
        params = WorkflowInput(action="cancel", run_id=run_id)
        if reason is not None:
            params.reason = reason
        result = await t3.call(WORKFLOW, params)
        if as_json or result.run is None:
            echo_json(result)
        else:
            typer.echo(f"{result.run.run_id}\t[{result.run.status}]")
        return EXIT_OK

    run_mcp(ctx, go)


@workflow_app.command("stop")
def workflow_stop(
    ctx: typer.Context,
    thread_id: Annotated[str, typer.Argument(help="Thread id.")],
    subagent_id: Annotated[str, typer.Argument(help="Workflow subagent id to stop.")],
    as_json: JsonFlag = False,
) -> None:
    """Stop a thread's workflow subagent (`t3_workflow_stop`)."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(
            WORKFLOW_STOP, WorkflowStopInput(thread_id=thread_id, subagent_id=subagent_id)
        )
        echo_json(result if as_json else result.root)
        return EXIT_OK

    run_mcp(ctx, go)


def register(app: typer.Typer) -> None:
    """Register `schedule` and `workflow` subcommand groups."""
    app.add_typer(schedule_app, name="schedule", rich_help_panel="Subcommand Groups")
    app.add_typer(workflow_app, name="workflow", rich_help_panel="Subcommand Groups")
