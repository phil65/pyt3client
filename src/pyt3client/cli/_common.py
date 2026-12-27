"""Shared helpers, runtime state, and runners for the `pyt3` CLI modules."""

import asyncio
from dataclasses import dataclass
import json
import ntpath
import os
from pathlib import Path, PurePath, PurePosixPath, PureWindowsPath
import posixpath
import sys
from typing import TYPE_CHECKING, Annotated, Literal, NoReturn, Protocol

import httpx2
from pydantic import BaseModel, JsonValue, ValidationError
import typer

from pyt3client import credentials as store
from pyt3client.client import T3Client
from pyt3client.errors import (
    T3AuthError,
    T3Error,
    T3HttpError,
    T3McpError,
    T3ProtocolError,
    T3RpcError,
    T3ToolError,
)
from pyt3client.models.tools import (
    PROJECT_LIST,
    THREAD_LAUNCH,
    THREAD_READ,
    ModelSelection,
    ProjectListInput,
    ProviderOptionSelection,
    ThreadReadInput,
)


if TYPE_CHECKING:
    from collections.abc import Awaitable, Callable

    from pyt3client.models.auth import T3Credentials, T3NativeCredentials
    from pyt3client.models.tools import (
        ProjectListOutputProjectsItem,
        ThreadReadOutput,
        ThreadReadOutputItemsItem,
        ThreadWaitOutput,
    )
    from pyt3client.native import T3NativeClient


class _ThreadItem(Protocol):
    type: str
    text: str | None
    title: str | None
    text_truncated: bool | None


EXIT_OK = 0
EXIT_FAILED = 1
EXIT_WAITING = 2
EXIT_TIMEOUT = 3
EXIT_INTERRUPTED = 130

LOGIN_HINT = "Run `pyt3 login <url> <pairing-code>` again."
LOGIN_NATIVE_HINT = "Run `pyt3 login-native <url> <pairing-token>` first."
NATIVE_EXTRA_HINT = 'Install native support with `pip install "pyt3client[native]"`.'

# Older T3 servers paged `t3_thread_read` from the oldest item for outside clients;
# passing the largest JS safe integer as `beforePosition` asks for the newest page on all versions.
NEWEST_POSITION = 9_007_199_254_740_991

READ_ITEM_MAX_CHARS = 20_000
_MESSAGE_ITEM_TYPES = frozenset({"user_message", "assistant_message"})

# No `type` alias: typer only shows the choices in `--help` for a plain `Literal`.
ThreadStatus = Literal[
    "idle",
    "preparing",
    "queued",
    "starting",
    "running",
    "waiting",
    "completed",
    "interrupted",
    "failed",
    "cancelled",
    "rolled_back",
]

JsonFlag = Annotated[bool, typer.Option("--json", help="Print JSON instead of text.")]
TimeoutOption = Annotated[
    float | None, typer.Option("--timeout", help="Stop waiting after this many seconds (exit 3).")
]


@dataclass
class Runtime:
    """Per-invocation state; tests pass one as `obj=` to inject an httpx2 transport."""

    transport: httpx2.AsyncBaseTransport | None = None
    env: str | None = None

    def http_client(self) -> httpx2.AsyncClient:
        return httpx2.AsyncClient(transport=self.transport, timeout=60)


def get_runtime(ctx: typer.Context) -> Runtime:
    root = ctx.find_root()
    if isinstance(root.obj, Runtime):
        return root.obj
    runtime = Runtime()
    root.obj = runtime
    return runtime


# --- output & parsing helpers ----------------------------------------------------


def echo_json(value: BaseModel | JsonValue) -> None:
    data = value.model_dump(mode="json", by_alias=True) if isinstance(value, BaseModel) else value
    typer.echo(json.dumps(data, indent=2, ensure_ascii=False))


def dump_model(model: BaseModel) -> JsonValue:
    return model.model_dump(mode="json", by_alias=True)


def fail(message: str, *, hint: str | None = None, code: int = EXIT_FAILED) -> NoReturn:
    typer.echo(f"error: {message}", err=True)
    if hint:
        typer.echo(f"hint: {hint}", err=True)
    raise typer.Exit(code)


def fail_validation(error: ValidationError) -> NoReturn:
    """Turn a pydantic `ValidationError` from CLI inputs into a single-line error."""
    details = "; ".join(
        f"{'.'.join(str(part) for part in item['loc']) or 'input'}: {item['msg']}"
        for item in error.errors(include_url=False)
    )
    fail(f"invalid value: {details}")


def read_message(message: str) -> str:
    """The message argument, or stdin when it is `-`."""
    text = sys.stdin.read() if message == "-" else message
    if not text.strip():
        fail("the message is empty")
    return text


def read_json_value(raw: str, *, label: str = "JSON") -> JsonValue:
    """Parse inline JSON, `-` (stdin), or `@path/to/file.json`."""
    if raw == "-":
        source = sys.stdin.read()
    elif raw.startswith("@"):
        path = Path(raw[1:])
        try:
            source = path.read_text(encoding="utf-8")
        except OSError as error:
            fail(f"cannot read {label} from {path}: {error}")
    else:
        source = raw
    try:
        return json.loads(source)
    except json.JSONDecodeError as error:
        fail(f"invalid {label}: {error}")


def read_json_object(raw: str, *, label: str = "JSON object") -> dict[str, JsonValue]:
    value = read_json_value(raw, label=label)
    if not isinstance(value, dict):
        fail(f"{label} must be a JSON object, got {type(value).__name__}")
    return value


def option_value(value: str | bool) -> str:
    """An option value as `--option` takes it (`true` / `false` for switches)."""
    match value:
        case bool():
            return "true" if value else "false"
        case str():
            return value


def parse_option(raw: str) -> ProviderOptionSelection:
    key, sep, value = raw.partition("=")
    if not sep or not key.strip():
        msg = f"--option takes id=value, got {raw!r}"
        raise typer.BadParameter(msg)
    match value.strip().lower():
        case "true":
            return ProviderOptionSelection(id=key.strip(), value=True)
        case "false":
            return ProviderOptionSelection(id=key.strip(), value=False)
        case _:
            return ProviderOptionSelection(id=key.strip(), value=value.strip())


def build_model_selection(
    provider: str | None, model: str | None, options: list[str] | None
) -> ModelSelection | None:
    """Validate and construct a `ModelSelection` from CLI flags."""
    if (provider is None) != (model is None):
        fail("pass --provider and --model together")
    if options and provider is None:
        fail("--option needs --provider and --model")
    if provider is None or model is None:
        return None
    selection = ModelSelection(instance_id=provider, model=model)
    if options:
        selection.options = [parse_option(raw) for raw in options]
    return selection


def wait_exit_code(result: ThreadWaitOutput, *, require_output: bool = False) -> int:
    if getattr(result, "needs_input", False):
        return EXIT_WAITING
    if result.timed_out:
        return EXIT_TIMEOUT
    code = status_exit_code(result.status)
    if code == EXIT_OK and require_output and result.output is None:
        return EXIT_FAILED
    return code


def wait_state_label(result: ThreadWaitOutput, *, require_output: bool = False) -> str:
    if getattr(result, "needs_input", False):
        return "waiting"
    if result.timed_out:
        return "timed out"
    if require_output and result.status == "completed" and result.output is None:
        return "completed without the requested output"
    return result.status


def status_exit_code(status: ThreadStatus) -> int:
    match status:
        case "completed" | "idle":
            return EXIT_OK
        case "waiting":
            return EXIT_WAITING
        case "failed" | "cancelled" | "interrupted" | "rolled_back":
            return EXIT_FAILED
        case "preparing" | "queued" | "starting" | "running":
            return EXIT_TIMEOUT


def item_line(item: _ThreadItem) -> str:
    role = item.type.removesuffix("_message")
    text = item.text if item.text is not None else (item.title or "")
    suffix = " …" if item.text_truncated else ""
    return f"[{role}] {text.strip()}{suffix}"


# --- credential selection & runners ----------------------------------------------


def select_credentials(runtime: Runtime) -> tuple[str, T3Credentials]:
    try:
        alias, credentials = store.select(store.load(), runtime.env)
    except store.StoreError as error:
        fail(str(error))
    if store.is_expired(credentials):
        fail(
            f"the sign-in for {alias!r} expired on {credentials.expires_at:%Y-%m-%d}",
            hint=LOGIN_HINT,
        )
    return alias, credentials


def select_native_credentials(runtime: Runtime) -> tuple[str, T3NativeCredentials]:
    try:
        native = store.load_native()
    except store.StoreError as error:
        fail(str(error))
    if not native:
        fail("No native sign-in saved.", hint=LOGIN_NATIVE_HINT)
    alias = runtime.env
    if alias is None:
        if len(native) == 1:
            alias, creds = next(iter(native.items()))
        else:
            # Disambiguate using the default MCP alias if unambiguous, else ask for --env.
            names = ", ".join(sorted(native))
            fail(f"Several native sign-ins are saved; choose one with --env or PYT3_ENV: {names}")
    else:
        creds = native.get(alias)
        if creds is None:
            names = ", ".join(sorted(native))
            fail(
                f"No native sign-in for {alias!r}. Saved native sign-ins: {names}",
                hint=LOGIN_NATIVE_HINT,
            )
    if store.is_expired(creds):
        fail(
            f"the native sign-in for {alias!r} expired on {creds.expires_at:%Y-%m-%d}",
            hint=LOGIN_NATIVE_HINT,
        )
    return alias, creds


def run_mcp(ctx: typer.Context, operation: Callable[[T3Client], Awaitable[int]]) -> NoReturn:
    """Run `operation` against the selected environment's `/mcp` and exit with its code."""
    runtime = get_runtime(ctx)
    alias, credentials = select_credentials(runtime)

    async def go() -> int:
        async with (
            runtime.http_client() as http,
            T3Client.from_credentials(credentials, http_client=http) as t3,
        ):
            return await operation(t3)

    try:
        code = asyncio.run(go())
    except T3ToolError as error:
        hint = LOGIN_HINT if error.code == "capability_denied" else None
        fail(f"{error.code}: {error.message}", hint=hint)
    except T3AuthError as error:
        fail(f"auth: {error}", hint=LOGIN_HINT)
    except T3McpError as error:
        fail(f"request: {error.message}")
    except T3HttpError as error:
        fail(f"http {error.status}: {error}")
    except T3ProtocolError as error:
        fail(f"protocol: {error}")
    except T3Error as error:
        fail(str(error))
    except ValidationError as error:
        fail_validation(error)
    except httpx2.HTTPError as error:
        fail(f"cannot reach {alias!r} at {credentials.base_url}: {error}")
    raise typer.Exit(code)


def run_native(
    ctx: typer.Context,
    operation: Callable[[T3NativeClient], Awaitable[int]],
    *,
    interrupt_exit_code: int = EXIT_INTERRUPTED,
    interrupt_note: str | None = None,
) -> NoReturn:
    """Run `operation` against the selected environment's native WebSocket RPC."""
    try:
        import websockets  # noqa: F401
    except ImportError:
        fail("the `websockets` package is required for native RPC commands", hint=NATIVE_EXTRA_HINT)
    from pyt3client.native import T3NativeClient

    runtime = get_runtime(ctx)
    alias, credentials = select_native_credentials(runtime)

    async def go() -> int:
        async with (
            runtime.http_client() as http,
            T3NativeClient.from_credentials(credentials, http_client=http) as t3,
        ):
            return await operation(t3)

    try:
        code = asyncio.run(go())
    except T3AuthError as error:
        fail(f"auth: {error}", hint=LOGIN_NATIVE_HINT)
    except T3RpcError as error:
        fail(f"rpc: {error}")
    except T3HttpError as error:
        fail(f"http {error.status}: {error}")
    except T3ProtocolError as error:
        fail(f"protocol: {error}")
    except T3Error as error:
        fail(str(error))
    except ValidationError as error:
        fail_validation(error)
    except httpx2.HTTPError as error:
        fail(f"cannot reach {alias!r} at {credentials.base_url}: {error}")
    except KeyboardInterrupt:
        if interrupt_note:
            typer.echo(interrupt_note, err=True)
        raise typer.Exit(interrupt_exit_code) from None
    raise typer.Exit(code)


# --- shared MCP query helpers ----------------------------------------------------


async def all_projects(t3: T3Client) -> list[ProjectListOutputProjectsItem]:
    projects: list[ProjectListOutputProjectsItem] = []
    cursor: int | None = None
    while True:
        params = ProjectListInput(limit=100) if cursor is None else ProjectListInput(cursor=cursor)
        page = await t3.call(PROJECT_LIST, params)
        projects.extend(page.projects)
        if page.next_cursor is None:
            return projects
        cursor = page.next_cursor


def server_path(text: str) -> PurePath | None:
    r"""`text` as a normalized absolute path of its flavor, or None if relative.

    `/srv/app` is POSIX; `C:\src\app` and `\\host\share` are Windows paths.
    """
    if text.startswith("/"):
        return PurePosixPath(posixpath.normpath(text))
    windows = PureWindowsPath(text)
    if windows.is_absolute():
        return PureWindowsPath(ntpath.normpath(text))
    return None


def _looks_like_relative_path(reference: str) -> bool:
    """True when `reference` is explicitly path-like or exists locally."""
    return (
        reference.startswith(".")
        or "/" in reference
        or "\\" in reference
        or Path(reference).exists()
    )


async def resolve_project(t3: T3Client, reference: str, *, exact_root: bool = False) -> str:
    r"""A project id, or the project matching the path `reference`.

    Absolute paths are paths on the server's filesystem and are compared as
    given (after resolving `..`), POSIX or Windows by their form, whatever this
    machine runs. Relative paths are accepted only when path-like (`.`, `/` or
    `\`) or existing locally, so an unknown or mistyped project id never
    silently resolves to the current directory's project.

    When `exact_root` is True (used by destructive commands such as `project
    delete`), a path must equal the project's workspace root rather than any
    subfolder inside it.
    """
    projects = await all_projects(t3)
    if any(project.id == reference for project in projects):
        return reference
    path = server_path(reference)
    if path is None:
        if not _looks_like_relative_path(reference):
            msg = f"no project with id {reference!r}"
            raise T3ToolError(THREAD_LAUNCH.name, "invalid_request", msg)
        local = os.path.abspath(reference)  # noqa: PTH100 - must not follow symlinks
        path = server_path(local) or PurePosixPath(posixpath.normpath(local))
    containing = [
        project
        for project in projects
        if (root := server_path(project.workspace_root)) is not None
        and type(root) is type(path)
        and (path == root if exact_root else (path == root or root in path.parents))
    ]
    if not containing:
        relation = "workspace root" if exact_root else "containing"
        msg = f"no project with id {reference!r} or {relation} {path}"
        raise T3ToolError(THREAD_LAUNCH.name, "invalid_request", msg)
    return max(containing, key=lambda project: len(project.workspace_root)).id


async def read_full_text(
    t3: T3Client, thread_id: str, item: ThreadReadOutputItemsItem
) -> ThreadReadOutputItemsItem:
    """Follow `next_text_offset` until a truncated item's full text has been read."""
    if not item.text_truncated or item.next_text_offset is None:
        return item
    parts = [item.text or ""]
    offset: int | None = item.next_text_offset
    while offset is not None:
        page = await t3.call(
            THREAD_READ,
            ThreadReadInput(
                thread_id=thread_id,
                item_id=item.item_id,
                text_offset=offset,
                run_limit=1,
                max_chars_per_item=READ_ITEM_MAX_CHARS,
            ),
        )
        chunk = next(
            (candidate for candidate in page.items if candidate.item_id == item.item_id), None
        )
        if chunk is None:
            return item.model_copy(update={"text": "".join(parts)})
        parts.append(chunk.text or "")
        next_offset = chunk.next_text_offset if chunk.text_truncated else None
        if next_offset is not None and next_offset <= offset:
            break
        offset = next_offset
    return item.model_copy(
        update={"text": "".join(parts), "text_truncated": False, "next_text_offset": None}
    )


async def read_newest(
    t3: T3Client,
    thread_id: str,
    *,
    limit: int,
    activity: bool = False,
    complete_messages: bool = True,
) -> ThreadReadOutput:
    view: Literal["messages", "activity"] = "activity" if activity else "messages"
    read = await t3.call(
        THREAD_READ,
        ThreadReadInput(
            thread_id=thread_id, view=view, before_position=NEWEST_POSITION, limit=limit
        ),
    )
    if not complete_messages:
        return read
    items = [
        await read_full_text(t3, thread_id, item)
        if item.type in _MESSAGE_ITEM_TYPES and item.text_truncated
        else item
        for item in read.items
    ]
    # The note says that text was cut off and how to read it.
    note = read.note if any(item.text_truncated for item in items) else None
    return read.model_copy(update={"items": items, "note": note})


async def latest_reply(t3: T3Client, thread_id: str, run_id: str | None) -> str | None:
    """The run's last assistant message, or the thread's last one when `run_id` is None."""
    read = await read_newest(t3, thread_id, limit=20, complete_messages=False)
    replies = [item for item in read.items if item.type == "assistant_message" and item.text]
    if run_id is not None:
        replies = [item for item in replies if item.run_id == run_id]
    if not replies:
        return None
    full = await read_full_text(t3, thread_id, replies[-1])
    return full.text


async def wait_and_report(
    t3: T3Client,
    thread_id: str,
    run_id: str | None,
    *,
    timeout: float | None,
    as_json: bool,
    launched: BaseModel,
    until_output: bool = False,
) -> int:
    result = await t3.wait_for_thread(
        thread_id, run_id=run_id, timeout=timeout, until_output=until_output
    )
    reply: str | None = None
    if not result.timed_out and not result.needs_input and result.status == "completed":
        target_run = (result.result_run.run_id if result.result_run else None) or result.run_id
        reply = await latest_reply(t3, thread_id, target_run)
    code = wait_exit_code(result, require_output=until_output)
    if as_json:
        echo_json({"thread": dump_model(launched), "wait": dump_model(result), "reply": reply})
        return code
    if result.output is not None:
        echo_json(result.output)
    elif reply:
        typer.echo(reply.strip())
    if code != EXIT_OK:
        state = wait_state_label(result, require_output=until_output)
        typer.echo(f"{thread_id}: {state}", err=True)
    return code
