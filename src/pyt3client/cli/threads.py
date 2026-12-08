"""Thread driving, live native streaming/approvals, and `pyt3 thread` management commands."""

import asyncio
import json
from typing import TYPE_CHECKING, Annotated, Literal

import typer

from pyt3client.cli._common import (
    EXIT_FAILED,
    EXIT_OK,
    EXIT_TIMEOUT,
    JsonFlag,
    ThreadStatus,
    TimeoutOption,
    build_model_selection,
    dump_model,
    echo_json,
    fail,
    item_line,
    read_json_object,
    read_message,
    read_newest,
    resolve_project,
    run_mcp,
    run_native,
    wait_and_report,
    wait_exit_code,
)
from pyt3client.models.tools import (
    PENDING_REQUEST,
    QUEUE,
    THREAD_CONFIGURE,
    THREAD_INTERRUPT,
    THREAD_LAUNCH,
    THREAD_LIST,
    THREAD_ORGANIZE,
    THREAD_SEARCH,
    THREAD_SEND,
    THREAD_TRANSFER,
    THREAD_UPDATE,
    PendingRequestInput,
    QueueInput,
    ThreadConfigureInput,
    ThreadInterruptInput,
    ThreadLaunchInput,
    ThreadListInput,
    ThreadOrganizeInput,
    ThreadSearchInput,
    ThreadSendInput,
    ThreadTransferInput,
    ThreadUpdateInput,
    WorkspaceStrategy,
)


if TYPE_CHECKING:
    from pydantic import JsonValue

    from pyt3client.client import T3Client
    from pyt3client.models.auth import InteractionMode, RuntimeMode
    from pyt3client.native import T3NativeClient
    from pyt3client.native.models import ApprovalDecision, HandoffOption, ThreadHandoff


thread_app = typer.Typer(
    name="thread",
    help="Configure, organize, queue, and fork threads.",
    no_args_is_help=True,
)

_APPROVAL_DECISIONS: dict[str, ApprovalDecision] = {
    "accept": "accept",
    "accept-session": "acceptForSession",
    "accept-always": "acceptAlways",
    "decline": "decline",
    "cancel": "cancel",
}


def _string_list(value: JsonValue, key: str) -> list[str]:
    """`value[key]` as a list of strings; pending-request results have no schema."""
    if isinstance(value, dict):
        items = value.get(key)
        if isinstance(items, list):
            return [item for item in items if isinstance(item, str)]
    return []


def _print_request(request: JsonValue) -> None:
    """Print a `t3_pending_request` read result: request id plus its questions."""
    if not isinstance(request, dict):
        typer.echo(json.dumps(request))
        return
    typer.echo(f"request {request.get('requestId')}")
    questions = request.get("questions")
    for question in questions if isinstance(questions, list) else []:
        if not isinstance(question, dict):
            continue
        multi = " (several allowed)" if question.get("multiSelect") is True else ""
        typer.echo(f"  {question.get('id')}: {question.get('question')}{multi}")
        options = question.get("options")
        for option in options if isinstance(options, list) else []:
            if isinstance(option, dict):
                value = option.get("value")
                shown = f"{option.get('label')}" + (f" = {value}" if isinstance(value, str) else "")
                description = option.get("description")
                typer.echo(f"    - {shown}" + (f": {description}" if description else ""))


# --- `pyt3 thread` management subcommands ----------------------------------------


@thread_app.command("configure")
def thread_configure(
    ctx: typer.Context,
    thread: Annotated[str, typer.Argument(help="Thread id.")],
    provider: Annotated[str, typer.Option(help="Provider instance id (see `pyt3 models`).")],
    model: Annotated[str, typer.Option(help="Model slug of that provider.")],
    option: Annotated[
        list[str] | None, typer.Option(help="Model option id=value (repeatable).")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Change a thread's model selection."""
    selection = build_model_selection(provider, model, option)

    async def go(t3: T3Client) -> int:
        result = await t3.call(
            THREAD_CONFIGURE, ThreadConfigureInput(thread_id=thread, model_selection=selection)
        )
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"Configured {thread} to {provider}/{model}.")
        return EXIT_OK

    run_mcp(ctx, go)


@thread_app.command("rename")
def thread_rename(
    ctx: typer.Context,
    thread: Annotated[str, typer.Argument(help="Thread id.")],
    title: Annotated[str, typer.Argument(help="New title.")],
    as_json: JsonFlag = False,
) -> None:
    """Rename a thread."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(
            THREAD_UPDATE, ThreadUpdateInput(thread_id=thread, action="rename", title=title)
        )
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"{result.thread_id}\t{result.title}")
        return EXIT_OK

    run_mcp(ctx, go)


@thread_app.command("regenerate-title")
def thread_regenerate_title(
    ctx: typer.Context,
    thread: Annotated[str, typer.Argument(help="Thread id.")],
    as_json: JsonFlag = False,
) -> None:
    """Ask the server to regenerate a thread's title from its messages."""

    async def go(t3: T3Client) -> int:
        result = await t3.call(
            THREAD_UPDATE, ThreadUpdateInput(thread_id=thread, action="regenerate_title")
        )
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"{result.thread_id}\t{result.title}")
        return EXIT_OK

    run_mcp(ctx, go)


@thread_app.command("organize")
def thread_organize(
    ctx: typer.Context,
    thread: Annotated[str, typer.Argument(help="Thread id.")],
    action: Annotated[
        Literal[
            "pin",
            "unpin",
            "snooze",
            "unsnooze",
            "settle",
            "unsettle",
            "archive",
            "unarchive",
            "mark_unread",
        ],
        typer.Argument(help="Organization action."),
    ],
    until: Annotated[
        str | None,
        typer.Option("--until", help="ISO-8601 timestamp for `snooze`."),
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Pin, archive, settle, snooze, or mark a thread unread."""

    async def go(t3: T3Client) -> int:
        params = ThreadOrganizeInput(thread_id=thread, action=action)
        if until is not None:
            params.snoozed_until = until
        result = await t3.call(THREAD_ORGANIZE, params)
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"{thread}: {action}")
        return EXIT_OK

    run_mcp(ctx, go)


@thread_app.command("queue")
def thread_queue(
    ctx: typer.Context,
    thread: Annotated[str, typer.Argument(help="Thread id.")],
    action: Annotated[
        Literal["list", "read", "edit", "cancel", "reorder", "promote_to_steer"],
        typer.Argument(help="Queue action."),
    ] = "list",
    queued_run: Annotated[
        str | None,
        typer.Option("--run", help="Queued run id (for read/edit/cancel/reorder/promote)."),
    ] = None,
    text: Annotated[str | None, typer.Option(help="Replacement message text (for `edit`).")] = None,
    before_run: Annotated[
        str | None, typer.Option("--before", help="Place before this run id (for `reorder`).")
    ] = None,
    limit: Annotated[int | None, typer.Option(min=1, max=100)] = None,
    as_json: JsonFlag = False,
) -> None:
    """Inspect or edit a thread's queued messages."""

    async def go(t3: T3Client) -> int:
        params = QueueInput(thread_id=thread, action=action)
        if queued_run is not None:
            params.queued_run_id = queued_run
        if text is not None:
            params.text = text
        if before_run is not None:
            params.before_run_id = before_run
        if limit is not None:
            params.limit = limit
        result = await t3.call(QUEUE, params)
        if as_json:
            echo_json(result)
        else:
            echo_json(result.root)
        return EXIT_OK

    run_mcp(ctx, go)


@thread_app.command("transfer")
def thread_transfer(
    ctx: typer.Context,
    thread: Annotated[str, typer.Argument(help="Thread id.")],
    action: Annotated[
        Literal["fork", "merge_back", "status"],
        typer.Argument(help="Transfer action: fork, merge_back, or status."),
    ],
    target: Annotated[
        str | None, typer.Option("--target", help="Target thread id (for `merge_back`).")
    ] = None,
    title: Annotated[str | None, typer.Option(help="Title for a forked thread.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Fork a thread, merge a fork back, or inspect transfer status."""

    async def go(t3: T3Client) -> int:
        params = ThreadTransferInput(thread_id=thread, action=action)
        if target is not None:
            params.target_thread_id = target
        if title is not None:
            params.title = title
        result = await t3.call(THREAD_TRANSFER, params)
        echo_json(result if as_json else result.root)
        return EXIT_OK

    run_mcp(ctx, go)


# --- Top-level thread commands (shortcuts + native watch/approve) ----------------


def register(app: typer.Typer) -> None:
    """Register top-level thread commands and the `thread` subcommand group."""
    app.add_typer(thread_app, name="thread", rich_help_panel="Subcommand Groups")

    @app.command(rich_help_panel="Threads")
    def threads(
        ctx: typer.Context,
        project: Annotated[
            str | None, typer.Option(help="Project id or folder (default: all projects).")
        ] = None,
        all_threads: Annotated[
            bool, typer.Option("--all", help="Include subagent threads.")
        ] = False,
        status: Annotated[
            list[ThreadStatus] | None,
            typer.Option(help="Only threads in this status (repeatable)."),
        ] = None,
        search: Annotated[
            str | None, typer.Option(help="Search titles, branches, PRs and messages instead.")
        ] = None,
        limit: Annotated[int, typer.Option(min=1, max=100)] = 50,
        as_json: JsonFlag = False,
    ) -> None:
        """List threads, newest first, or search them."""

        async def go(t3: T3Client) -> int:
            project_id = await resolve_project(t3, project) if project else None
            if search is not None:
                found = await t3.call(
                    THREAD_SEARCH,
                    ThreadSearchInput(query=search, limit=min(limit, 50))
                    if project_id is None
                    else ThreadSearchInput(
                        query=search, limit=min(limit, 50), project_id=project_id
                    ),
                )
                if as_json:
                    echo_json(found)
                    return EXIT_OK
                for match in found.matches:
                    snippet = f"  {match.snippet.root}" if match.snippet else ""
                    typer.echo(f"{match.thread_id}\t{match.title}\t[{match.source}]{snippet}")
                return EXIT_OK
            params = ThreadListInput(limit=limit)
            if project_id is None:
                params.all_projects = True
            else:
                params.project_id = project_id
            if all_threads:
                params.include_subagents = True
            if status:
                params.statuses = list(status)
            listed = await t3.call(THREAD_LIST, params)
            if as_json:
                echo_json(listed)
                return EXIT_OK
            for thread in listed.threads:
                typer.echo(
                    f"{thread.thread_id}\t{thread.status}\t{thread.title}"
                    f"\t{thread.provider_instance_id}/{thread.model}"
                )
            if listed.total > len(listed.threads):
                typer.echo(f"… {listed.total - len(listed.threads)} more (raise --limit)", err=True)
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Threads")
    def show(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id.")],
        activity: Annotated[
            bool, typer.Option(help="Include tool calls, reasoning and runtime requests.")
        ] = False,
        limit: Annotated[int, typer.Option(min=1, max=100, help="Latest items to show.")] = 10,
        as_json: JsonFlag = False,
    ) -> None:
        """Show a thread's state and its latest messages."""

        async def go(t3: T3Client) -> int:
            read = await read_newest(t3, thread, limit=limit, activity=activity)
            if as_json:
                echo_json(read)
                return EXIT_OK
            state = read.thread
            typer.echo(
                f"{state.title}  [{state.status}]  {state.provider_instance_id}/{state.model}"
            )
            typer.echo(f"{state.thread_id}  {state.runtime_mode}/{state.interaction_mode}")
            if state.link:
                typer.echo(state.link)
            typer.echo("")
            for item in read.items:
                typer.echo(item_line(item))
            if read.note:
                typer.echo(f"\nNote: {read.note}", err=True)
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Threads")
    def start(
        ctx: typer.Context,
        project: Annotated[str, typer.Argument(help="Project id, or a folder inside a project.")],
        message: Annotated[str, typer.Argument(help="First prompt; `-` reads stdin.")],
        title: Annotated[
            str | None, typer.Option(help="Thread title (default: the message's first line).")
        ] = None,
        provider: Annotated[
            str | None, typer.Option(help="Provider instance id (see `pyt3 models`).")
        ] = None,
        model: Annotated[str | None, typer.Option(help="Model slug of that provider.")] = None,
        option: Annotated[
            list[str] | None, typer.Option(help="Model option id=value (repeatable).")
        ] = None,
        mode: Annotated[
            Literal["approval-required", "auto-accept-edits", "auto", "full-access"] | None,
            typer.Option(help="Runtime mode (default: the project's)."),
        ] = None,
        plan: Annotated[bool, typer.Option(help="Start in plan mode.")] = False,
        worktree: Annotated[
            str | None,
            typer.Option(help="Run in a new worktree from this branch, tag or commit."),
        ] = None,
        branch: Annotated[
            str | None, typer.Option(help="Branch name for the new worktree.")
        ] = None,
        output_schema: Annotated[
            str | None,
            typer.Option(
                "--output-schema",
                help="JSON Schema (inline JSON or `@file.json`) for a typed turn result.",
            ),
        ] = None,
        wait: Annotated[bool, typer.Option(help="Wait for the run and print the reply.")] = False,
        timeout: TimeoutOption = None,
        as_json: JsonFlag = False,
    ) -> None:
        """Start a thread and print its id (or, with --wait, the agent's reply)."""
        selection = build_model_selection(provider, model, option)
        if branch is not None and worktree is None:
            fail("--branch needs --worktree")
        schema = (
            read_json_object(output_schema, label="output schema")
            if output_schema is not None
            else None
        )
        text = read_message(message)
        runtime_mode: RuntimeMode | None = mode
        interaction: InteractionMode | None = "plan" if plan else None

        async def go(t3: T3Client) -> int:
            params = ThreadLaunchInput(
                project_id=await resolve_project(t3, project),
                title=title or text.strip().splitlines()[0][:120],
                message=text,
            )
            if selection is not None:
                params.model_selection = selection
            if runtime_mode is not None:
                params.runtime_mode = runtime_mode
            if interaction is not None:
                params.interaction_mode = interaction
            if worktree is not None:
                strategy = WorkspaceStrategy(type="worktree", base_ref=worktree)
                if branch is not None:
                    strategy.branch = branch
                params.workspace_strategy = strategy
            if schema is not None:
                params.output_schema = schema
            launched = await t3.call(THREAD_LAUNCH, params)
            if wait:
                return await wait_and_report(
                    t3,
                    launched.thread_id,
                    launched.run_id,
                    timeout=timeout,
                    as_json=as_json,
                    launched=launched,
                    until_output=schema is not None,
                )
            if as_json:
                echo_json(launched)
            else:
                typer.echo(launched.thread_id)
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Threads")
    def send(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id.")],
        message: Annotated[str, typer.Argument(help="Message; `-` reads stdin.")],
        mode: Annotated[
            Literal["auto", "queue", "steer", "restart"] | None,
            typer.Option(
                help="auto (default): start an idle thread, steer or queue a busy one;"
                " queue: run after active work; steer: into the running turn;"
                " restart: interrupt and restart with this message."
            ),
        ] = None,
        fresh: Annotated[
            bool, typer.Option("--fresh", help="Start a fresh provider session (like /clear).")
        ] = False,
        output_schema: Annotated[
            str | None,
            typer.Option(
                "--output-schema",
                help="JSON Schema (inline JSON or `@file.json`) for a typed turn result.",
            ),
        ] = None,
        wait: Annotated[bool, typer.Option(help="Wait for the run and print the reply.")] = False,
        timeout: TimeoutOption = None,
        as_json: JsonFlag = False,
    ) -> None:
        """Send a message to a thread."""
        schema = (
            read_json_object(output_schema, label="output schema")
            if output_schema is not None
            else None
        )
        text = read_message(message)

        async def go(t3: T3Client) -> int:
            params = ThreadSendInput(thread_id=thread, message=text)
            if mode is not None:
                params.mode = mode
            if fresh:
                params.fresh_context = True
            if schema is not None:
                params.output_schema = schema
            sent = await t3.call(THREAD_SEND, params)
            if wait:
                return await wait_and_report(
                    t3,
                    thread,
                    sent.run_id,
                    timeout=timeout,
                    as_json=as_json,
                    launched=sent,
                    until_output=schema is not None,
                )
            if as_json:
                echo_json(sent)
            else:
                typer.echo(f"{sent.run_id}\t{sent.status}")
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(name="wait", rich_help_panel="Threads")
    def wait_command(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id.")],
        run: Annotated[
            str | None, typer.Option(help="Run to wait for (default: the latest).")
        ] = None,
        until_output: Annotated[
            bool,
            typer.Option("--until-output", help="Also wait for typed output from outputSchema."),
        ] = False,
        timeout: TimeoutOption = None,
        as_json: JsonFlag = False,
    ) -> None:
        """Wait until a thread's run ends; the exit code tells how it ended."""

        async def go(t3: T3Client) -> int:
            result = await t3.wait_for_thread(
                thread, run_id=run, until_output=until_output, timeout=timeout
            )
            if as_json:
                echo_json(result)
            else:
                state = "timed out" if result.timed_out else result.status
                typer.echo(f"{result.run_id or '-'}\t{state}")
            return wait_exit_code(result)

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Threads")
    def interrupt(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id.")],
        run: Annotated[
            str | None, typer.Option(help="Run to interrupt (default: the newest running).")
        ] = None,
        reason: Annotated[str | None, typer.Option(help="Why; shown in the thread.")] = None,
        as_json: JsonFlag = False,
    ) -> None:
        """Interrupt a thread's running turn."""

        async def go(t3: T3Client) -> int:
            params = ThreadInterruptInput(thread_id=thread)
            if run is not None:
                params.run_id = run
            if reason is not None:
                params.reason = reason
            result = await t3.call(THREAD_INTERRUPT, params)
            if as_json:
                echo_json(result)
            else:
                typer.echo(f"{result.run_id or '-'}\t{result.status}")
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Threads")
    def pending(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id.")],
        as_json: JsonFlag = False,
    ) -> None:
        """List the questions a thread's agent waits on (approvals use `pyt3 watch`/`approve`)."""

        async def go(t3: T3Client) -> int:
            listed = await t3.call(
                PENDING_REQUEST, PendingRequestInput(action="list", thread_id=thread)
            )
            request_ids = _string_list(listed.root, "requestIds")
            reads = await asyncio.gather(
                *(
                    t3.call(
                        PENDING_REQUEST,
                        PendingRequestInput(action="read", thread_id=thread, request_id=request_id),
                    )
                    for request_id in request_ids
                )
            )
            requests: list[JsonValue] = [read.root for read in reads]
            if as_json:
                echo_json(requests)
                return EXIT_OK
            if not requests:
                typer.echo("No pending questions.")
            for request in requests:
                _print_request(request)
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Threads")
    def answer(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id.")],
        request_id: Annotated[str, typer.Argument(help="Request id from `pyt3 pending`.")],
        answers: Annotated[
            list[str],
            typer.Argument(
                help="question-id=answer, where the answer is an option value or label, or free"
                " text. Repeat a question id to select several options."
            ),
        ],
        as_json: JsonFlag = False,
    ) -> None:
        """Answer an agent's pending question. For permission approvals use `pyt3 approve`."""
        parsed: dict[str, JsonValue] = {}
        for raw in answers:
            question_id, sep, value = raw.partition("=")
            if not sep or not question_id.strip():
                fail(f"answers take question-id=answer, got {raw!r}")
            key = question_id.strip()
            match parsed.get(key):
                case None:
                    parsed[key] = value
                case list() as values:
                    values.append(value)
                case previous:
                    parsed[key] = [previous, value]

        async def go(t3: T3Client) -> int:
            result = await t3.call(
                PENDING_REQUEST,
                PendingRequestInput(
                    action="respond", thread_id=thread, request_id=request_id, answers=parsed
                ),
            )
            if as_json:
                echo_json(result)
            else:
                typer.echo("Answered.")
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Live Native RPC")
    def watch(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id to stream live.")],
        after_sequence: Annotated[
            int | None, typer.Option("--after", help="Resume after this event sequence.")
        ] = None,
        as_json: Annotated[
            bool, typer.Option("--json", help="Print each stream item as one NDJSON line.")
        ] = False,
    ) -> None:
        """Stream a thread's events live over native WebSocket RPC (requires `login-native`)."""
        from pyt3client.native.models import ThreadEvent, ThreadSnapshot

        async def go(t3: T3NativeClient) -> int:
            seen_lengths: dict[str, int] = {}
            async for item in t3.subscribe_thread(thread, after_sequence=after_sequence):
                if as_json:
                    typer.echo(json.dumps(dump_model(item), ensure_ascii=False))
                    continue
                if isinstance(item, ThreadSnapshot):
                    typer.echo(f"[snapshot seq={item.snapshot_sequence}]")
                    continue
                if not isinstance(item, ThreadEvent):
                    continue
                if turn_item := item.event.turn_item():
                    if turn_item.type == "approval_request":
                        typer.echo(
                            f"[approval {turn_item.status}] id={turn_item.request_id}"
                            f" kind={turn_item.request_kind} {turn_item.prompt or ''}"
                        )
                    elif turn_item.text is not None:
                        prev = seen_lengths.get(turn_item.id, 0)
                        delta = turn_item.text[prev:]
                        seen_lengths[turn_item.id] = len(turn_item.text)
                        if prev == 0:
                            role = turn_item.type.removesuffix("_message")
                            typer.echo(f"[{role}] {delta}", nl=not turn_item.streaming)
                        elif delta:
                            typer.echo(delta, nl=not turn_item.streaming)
                    else:
                        typer.echo(f"[{turn_item.type} {turn_item.status}] {turn_item.title or ''}")
                elif run := item.event.run():
                    typer.echo(f"[run {run.id}] {run.status}")
            return EXIT_OK

        run_native(ctx, go)

    @app.command(rich_help_panel="Live Native RPC")
    def approve(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id.")],
        request_id: Annotated[str, typer.Argument(help="Approval request id (from `pyt3 watch`).")],
        decision: Annotated[
            Literal["accept", "accept-session", "accept-always", "decline", "cancel"],
            typer.Argument(help="Decision to send."),
        ] = "accept",
        feedback: Annotated[
            str | None, typer.Option(help="Optional feedback text sent with the decision.")
        ] = None,
        as_json: JsonFlag = False,
    ) -> None:
        """Approve or decline a pending permission request over native RPC (`login-native`)."""
        wire_decision = _APPROVAL_DECISIONS[decision]

        async def go(t3: T3NativeClient) -> int:
            seq = await t3.respond_to_request(
                thread, request_id, decision=wire_decision, feedback=feedback
            )
            if as_json:
                echo_json({
                    "threadId": thread,
                    "requestId": request_id,
                    "decision": wire_decision,
                    "sequence": seq,
                })
            else:
                typer.echo(f"Sent {wire_decision} for {request_id} (seq {seq}).")
            return EXIT_OK

        run_native(ctx, go)

    @app.command(rich_help_panel="Live Native RPC")
    def links(ctx: typer.Context, as_json: JsonFlag = False) -> None:
        """List the linked environments (your other machines) over native RPC (`login-native`)."""

        async def go(t3: T3NativeClient) -> int:
            linked = await t3.linked_environments()
            if as_json:
                echo_json([dump_model(link) for link in linked])
            elif not linked:
                typer.echo("No linked environments (Settings -> Labs -> Linked environments).")
            for link in linked:
                typer.echo(f"{link.environment_id}\t{link.label}")
            return EXIT_OK

        run_native(ctx, go)

    @app.command(rich_help_panel="Live Native RPC")
    def move(
        ctx: typer.Context,
        thread: Annotated[str, typer.Argument(help="Thread id; it has to be idle.")],
        machine: Annotated[
            str | None,
            typer.Argument(help="Destination environment id or label; omit to list the choices."),
        ] = None,
        project: Annotated[
            str | None, typer.Option(help="Destination project id, when the machine asks for one.")
        ] = None,
        wait: Annotated[
            bool, typer.Option("--wait", help="Follow the move until it departed or failed.")
        ] = False,
        timeout: TimeoutOption = None,
        as_json: JsonFlag = False,
    ) -> None:
        """Move a thread with its conversation and code to a linked machine (`login-native`).

        Unpushed commits, uncommitted edits and new files travel with it; ignored files
        (`.env`) stay. The thread continues there in a new worktree, the copy here turns
        read-only.
        """

        def describe(option: HandoffOption) -> str:
            line = f"{option.environment_id}\t{option.label}"
            if option.reason:
                return f"{line}\tunavailable: {option.reason}"
            if option.project_selection_required and option.project_choices:
                choices = ", ".join(f"{c.id} ({c.workspace_root})" for c in option.project_choices)
                return f"{line}\tneeds --project: {choices}"
            return line

        async def go(t3: T3NativeClient) -> int:
            options = await t3.handoff_options(thread)
            if machine is None:
                if as_json:
                    echo_json([dump_model(option) for option in options])
                elif not options:
                    typer.echo("No machine can take this thread (no linked environments).")
                for option in options:
                    typer.echo(describe(option))
                return EXIT_OK
            wanted = machine.casefold()
            chosen = next(
                (o for o in options if wanted in (o.environment_id.casefold(), o.label.casefold())),
                None,
            )
            if chosen is None:
                names = ", ".join(f"{o.label} ({o.environment_id})" for o in options) or "none"
                fail(f"no machine {machine!r} for this thread; choices: {names}")
            if chosen.reason:
                fail(f"{chosen.label} cannot take the thread: {chosen.reason}")
            project_id = project or chosen.project_id
            if project_id is None and chosen.project_selection_required:
                fail(f"{chosen.label} needs a project", hint=f"pass --project: {describe(chosen)}")
            handoff = await t3.start_handoff(thread, chosen.environment_id, project_id=project_id)
            if wait and handoff.state not in ("departed", "failed"):
                handoff = await _follow_handoff(t3, thread, handoff, timeout, quiet=as_json)
            if as_json:
                echo_json(dump_model(handoff))
            elif handoff.state == "departed":
                typer.echo(f"Moved to {handoff.label}: thread {handoff.thread_id}.")
            elif handoff.state == "failed":
                typer.echo(f"Move to {handoff.label} failed: {handoff.last_error}")
            else:
                typer.echo(
                    f"Move to {handoff.label} {handoff.state} (handoff {handoff.handoff_id})."
                )
            if handoff.state == "failed":
                return EXIT_FAILED
            return EXIT_OK if handoff.state == "departed" or not wait else EXIT_TIMEOUT

        run_native(ctx, go)


async def _follow_handoff(
    t3: T3NativeClient,
    thread_id: str,
    handoff: ThreadHandoff,
    timeout: float | None,
    *,
    quiet: bool,
) -> ThreadHandoff:
    """Follow the shell stream until the thread's move departed or failed, or `timeout`."""
    from pyt3client.native.models import ShellSnapshot, ShellThreadUpdated

    def report(update: ThreadHandoff) -> ThreadHandoff:
        if not quiet and update.state != handoff.state:
            typer.echo(f"[{update.state}] {update.label}", err=True)
        return update

    try:
        async with asyncio.timeout(timeout):
            async for item in t3.subscribe_shell():
                threads = (
                    item.snapshot.threads
                    if isinstance(item, ShellSnapshot)
                    else [item.thread]
                    if isinstance(item, ShellThreadUpdated)
                    else []
                )
                for shell in threads:
                    if shell.id == thread_id and shell.handoff is not None:
                        handoff = report(shell.handoff)
                if handoff.state in ("departed", "failed"):
                    break
    except TimeoutError:
        pass
    return handoff
