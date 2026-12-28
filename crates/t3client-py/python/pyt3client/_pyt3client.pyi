from collections.abc import AsyncIterator, Mapping, Sequence
from datetime import datetime
from os import PathLike
from pathlib import Path
from types import EllipsisType, TracebackType
from typing import Any, Self, final

from pyt3client._tool import ToolSpec
from pyt3client.models import (
    ApprovalDecision,
    DomainEvent,
    EnvironmentDescriptor,
    HandoffOption,
    LinkedEnvironment,
    ModeLimit,
    PeerLink,
    PeerLinkRemoved,
    Run,
    RuntimeRequest,
    ShellStreamItem,
    ThreadGroup,
    ThreadHandoff,
    ThreadStreamItem,
    ThreadWaitResult,
    ToolInfo,
    TurnItem,
)
from pyt3client.tools import (
    Actor,
    CreationSource,
    InteractionMode,
    McpAccess,
    ModelSelection,
    RuntimeMode,
)

__version__: str

def run_cli(arguments: Sequence[str]) -> int:
    """Run the `pyt3` command line (the program's name first) to its exit code."""

class T3Error(Exception):
    """Base class of this package's errors.

    Values that don't fit a parameter or a tool's input raise `ValueError` or `TypeError` before
    anything is sent.
    """

class T3HttpError(T3Error):
    """The server answered with an unexpected HTTP status."""

    status: int
    body: str

class T3ConnectionError(T3Error):
    """The server could not be reached, or the connection failed or timed out."""

class T3AuthError(T3Error):
    """Signing in failed, or the server no longer accepts the credential."""

class T3ProtocolError(T3Error):
    """The server answered in a shape this client does not understand; usually it is newer."""

class T3McpError(T3Error):
    """The server answered a request with a JSON-RPC error.

    Unlike `T3ToolError` (a tool that ran and refused), the request itself was rejected: an
    unknown tool, or arguments that fail the tool's input schema.
    """

    method: str
    code: int
    message: str

class T3ToolError(T3Error):
    """A tool call was refused, with a code such as `thread_not_found` or `capability_denied`."""

    tool: str
    code: str
    message: str

class T3RpcError(T3Error):
    """A native RPC failed: the server ended the request with a failure, or the socket closed."""

    tag: str
    message: str
    cause: Any
    """The failure as the server encoded it, if any."""

class StoreError(T3Error):
    """The credentials file cannot be read or written, or no saved environment matches."""

@final
class T3Credentials:
    """A sign-in for `/mcp`, from `pair`. Its `repr` leaves out the token."""

    def __new__(
        cls,
        *,
        base_url: str,
        environment_id: str,
        access_token: str,
        expires_at: datetime,
        scopes: Sequence[str],
        access: McpAccess,
        client_id: str,
    ) -> Self: ...
    @property
    def base_url(self) -> str:
        """Environment origin without a trailing slash, such as `http://127.0.0.1:3773`."""
    @property
    def environment_id(self) -> str:
        """The environment the token belongs to; every session starts by checking it."""
    @property
    def access_token(self) -> str:
        """The bearer token, in the clear: don't log it."""
    @property
    def expires_at(self) -> datetime: ...
    @property
    def is_expired(self) -> bool: ...
    @property
    def scopes(self) -> list[str]: ...
    @property
    def access(self) -> McpAccess: ...
    @property
    def client_id(self) -> str: ...

@final
class T3NativeCredentials:
    """A sign-in for the native surface, from `sign_in_native`. Its `repr` leaves out the token.

    That surface is what T3 Code's own apps use. It streams a thread's events as they happen and
    can answer approvals, which `/mcp` cannot. Neither accepts the other's token.
    """

    def __new__(
        cls,
        *,
        base_url: str,
        access_token: str,
        expires_at: datetime,
        scopes: Sequence[str],
        environment_id: str | None = None,
    ) -> Self: ...
    @property
    def base_url(self) -> str: ...
    @property
    def environment_id(self) -> str | None:
        """The environment the token belongs to; None in sign-ins saved by older versions."""
    @property
    def access_token(self) -> str:
        """The bearer token, in the clear: don't log it."""
    @property
    def expires_at(self) -> datetime: ...
    @property
    def is_expired(self) -> bool: ...
    @property
    def scopes(self) -> list[str]: ...

@final
class CredentialStore:
    """Saved sign-ins, one per environment alias, readable by the owner only.

    Without a path it is the file that `pyt3` and pyt3client use:
    `$XDG_CONFIG_HOME/pyt3client/credentials.json`, else in `~/.config`. The methods are not
    coroutines: they read and write the file at once, and wait while another process holds its
    lock. All raise `StoreError`.
    """

    def __new__(cls, path: str | PathLike[str] | None = None) -> Self: ...
    @property
    def path(self) -> Path: ...
    def load(self) -> dict[str, T3Credentials]:
        """The saved MCP sign-ins by alias."""
    def load_native(self) -> dict[str, T3NativeCredentials]:
        """The saved native sign-ins by alias."""
    def save(self, environments: Mapping[str, T3Credentials]) -> None:
        """Replace all MCP sign-ins; native ones stay."""
    def save_native(self, native: Mapping[str, T3NativeCredentials]) -> None:
        """Replace all native sign-ins; MCP ones stay."""
    def update(self, alias: str, credentials: T3Credentials | None) -> None:
        """Set one MCP sign-in, or forget it with None."""
    def update_native(self, alias: str, credentials: T3NativeCredentials | None) -> None:
        """Set one native sign-in, or forget it with None."""

def select_sign_in[T](saved: Mapping[str, T], alias: str | None = None) -> tuple[str, T]:
    """The saved sign-in named `alias`, or the only one. Raises `StoreError` if there is none."""

def default_alias(label: str, base_url: str) -> str:
    """An alias for an environment, from its label or else its address."""

async def pair(
    base_url: str,
    pairing_code: str,
    *,
    access: McpAccess = "auto",
    client_name: str = "pyt3client",
) -> T3Credentials:
    """Sign in to an environment's `/mcp` with a one-time pairing code.

    `access` is what the client may do; an app approval code (`AUTO-...`) sets its own.
    `client_name` is shown in T3 Code under Settings -> Sharing & access.

    Raises `T3AuthError` when the code is refused.
    """

async def revoke(base_url: str, token: str, *, environment_id: str | None = None) -> bool:
    """Revoke an MCP token. False when the server cannot do that (T3 Code before 0.1.14).

    With `environment_id`, the token is only sent to that environment.
    """

async def fetch_descriptor(base_url: str) -> EnvironmentDescriptor:
    """The environment's public descriptor (id, version, capability flags)."""

async def sign_in_native(
    base_url: str,
    pairing_token: str,
    *,
    label: str = "pyt3client",
    scopes: Sequence[str] | None = None,
) -> T3NativeCredentials:
    """Exchange a one-time pairing token (`t3 auth pairing create`) for a native bearer.

    `scopes` are at most those of the pairing token; all of them when None. Raises `T3AuthError`
    when the token is refused.
    """

@final
class T3Client:
    """Typed client for one T3 Code environment, over its `/mcp` endpoint.

    The MCP session opens on first use and is renewed when the server restarted. Use it as async
    context manager, or call `aclose` when done.

    `environment_id`: the environment the token belongs to; if given, every session starts with a
    check that it answers there, before the token is sent. `mode_limit` narrows this client below
    its approved level: threads it starts or steers run with at most this runtime and interaction
    mode. `client_name` is reported in the MCP handshake. `timeout` (seconds) is for a whole
    request, `close_timeout` for the farewell of `aclose`.
    """

    def __new__(
        cls,
        base_url: str,
        token: str,
        *,
        environment_id: str | None = None,
        mode_limit: ModeLimit | None = None,
        client_name: str = "pyt3client",
        timeout: float = 60.0,
        close_timeout: float = 2.0,
    ) -> Self: ...
    @staticmethod
    def from_credentials(
        credentials: T3Credentials,
        *,
        mode_limit: ModeLimit | None = None,
        client_name: str = "pyt3client",
        timeout: float = 60.0,
        close_timeout: float = 2.0,
    ) -> T3Client:
        """A client from the result of `pair`, which checks the environment first."""
    @property
    def base_url(self) -> str: ...
    @property
    def server_info(self) -> dict[str, Any] | None:
        """`serverInfo` from the MCP handshake, once a request has been made."""
    async def call[InputT, OutputT](
        self,
        tool: ToolSpec[InputT, OutputT],
        params: InputT | None = None,
        *,
        timeout: float | None = None,
    ) -> OutputT:
        """Call a tool from `pyt3client.tools`.

        `params` may be left out for a tool that requires none. They are checked against the
        tool's type and its limits (such as lengths) before anything is sent, and the result
        against its output type.

        Raises:
            ValueError: `params` don't fit the tool.
            T3ToolError: The tool refused.
            T3McpError: The server rejected the request.
            T3AuthError: The token is revoked or expired.
            T3ProtocolError: The result does not have the tool's type.
        """
    async def call_raw(
        self,
        name: str,
        arguments: Mapping[str, Any] | None = None,
        *,
        timeout: float | None = None,
    ) -> Any:
        """Call any tool by name, unchecked; for tools newer than the models.

        Returns the result's JSON, or a string when the tool answers prose.
        """
    async def list_tools(self) -> list[ToolInfo]:
        """Tools the server offers this credential, with their JSON Schemas."""
    async def descriptor(self) -> EnvironmentDescriptor:
        """The environment's public descriptor (id, version, capability flags)."""
    async def wait_for_thread(
        self,
        thread_id: str,
        *,
        run_id: str | None = None,
        timeout: float | None = None,
        until_delegated_work_settled: bool = False,
        until_output: bool = False,
        environment_id: str | None = None,
    ) -> ThreadWaitResult:
        """Wait until a thread's run ends, for longer than one HTTP request may stay idle.

        Without `run_id` it is the thread's latest run. A run ends as `completed`, `failed`,
        `cancelled`, `interrupted` or `rolled_back`; an idle thread returns at once. If an
        approval or question blocks the thread, returns with `needsInput`. Running into `timeout`
        does not stop the run: the result then has `timedOut` and the latest status.

        `until_delegated_work_settled` also waits for the run's subagents and background tasks,
        `until_output` for the typed `output` requested with `outputSchema`. `environment_id` is
        the linked environment the thread lives in, if not this one.
        """
    async def aclose(self) -> None:
        """End the MCP session on the server (best effort). A later call opens a new one."""
    async def __aenter__(self) -> Self: ...
    async def __aexit__(
        self,
        error_type: type[BaseException] | None,
        error: BaseException | None,
        traceback: TracebackType | None,
        /,
    ) -> None: ...

@final
class Subscription[T](AsyncIterator[T]):
    """Items of a native subscription, as they come.

    Ends when the server ends it, on `aclose`, or when it is dropped (which a `break` out of
    `async for` does unless a variable holds it). Also an async context manager. After an error
    it is over: subscribe again, with the last `sequence` as `after_sequence`.
    """

    def __aiter__(self) -> Self: ...
    async def __anext__(self) -> T: ...
    async def aclose(self) -> None:
        """End the subscription; an iteration that waits for an item ends too."""
    async def __aenter__(self) -> Self: ...
    async def __aexit__(
        self,
        error_type: type[BaseException] | None,
        error: BaseException | None,
        traceback: TracebackType | None,
        /,
    ) -> None: ...

@final
class T3NativeClient:
    """One socket to an environment's native RPC; subscriptions and commands share it.

    `async with` opens and closes it. Requests raise `T3RpcError` when the server refuses them or
    the socket closed. Commands return the sequence of their event.
    """

    def __new__(
        cls, base_url: str, access_token: str, *, environment_id: str | None = None
    ) -> Self: ...
    @staticmethod
    def from_credentials(credentials: T3NativeCredentials) -> T3NativeClient: ...
    @property
    def base_url(self) -> str: ...
    async def __aenter__(self) -> Self: ...
    async def __aexit__(
        self,
        error_type: type[BaseException] | None,
        error: BaseException | None,
        traceback: TracebackType | None,
        /,
    ) -> None: ...
    async def aclose(self) -> None:
        """Close the socket; open requests and subscriptions fail."""
    def subscribe_shell(
        self,
        *,
        after_sequence: int | None = None,
        event_log_id: str | None = None,
        completion_marker: bool = False,
    ) -> Subscription[ShellStreamItem]:
        """Workspace shell snapshot (projects and threads), then live updates.

        `after_sequence` (a snapshot's `snapshotSequence` or an event's `sequence`) resumes after
        that event instead of starting with a snapshot, `event_log_id` names the log it belongs to
        (a server restored from a backup reuses sequences). `completion_marker` also asks for a
        `synchronized` item once caught up.
        """
    def subscribe_thread(
        self,
        thread_id: str,
        *,
        after_sequence: int | None = None,
        event_log_id: str | None = None,
        completion_marker: bool = False,
    ) -> Subscription[ThreadStreamItem]:
        """The thread's snapshot, then its events; the parameters are as in `subscribe_shell`."""
    async def call_raw(self, method: str, payload: Mapping[str, Any] | None = None) -> Any:
        """Call an RPC method that has no wrapper here."""
    def subscribe_raw(
        self, method: str, payload: Mapping[str, Any] | None = None
    ) -> Subscription[Any]:
        """Subscribe to a streaming RPC method that has no wrapper here."""
    async def get_server_config(self) -> Any:
        """Server configuration (providers, models, capabilities)."""
    async def dispatch(self, command: Mapping[str, Any]) -> int:
        """Run an `OrchestrationV2Command` (upstream `orchestrationV2.ts`).

        Such as `{"type": "thread.stop", "threadId": ...}`; a `commandId` is added when missing.
        """
    async def send_message(
        self,
        thread_id: str,
        text: str,
        *,
        dispatch_mode: Mapping[str, Any] | None = None,
        model_selection: ModelSelection | None = None,
        created_by: Actor = "user",
        creation_source: CreationSource = "web",
    ) -> int:
        """Send a user message to a thread.

        `dispatch_mode` is an `OrchestrationV2MessageDispatchMode`, `{"type":
        "start_immediately"}` by default.
        """
    async def stop_thread(self, thread_id: str, *, reason: str | None = None) -> int:
        """Stop the active run on a thread."""
    async def visit_thread(self, thread_id: str, *, opened: bool = True) -> int:
        """Record that the user viewed a thread."""
    async def create_thread(
        self,
        project_id: str,
        title: str,
        *,
        model_selection: ModelSelection,
        runtime_mode: RuntimeMode = "approval-required",
        interaction_mode: InteractionMode = "default",
        thread_id: str | None = None,
        branch: str | None = None,
        worktree_path: str | None = None,
        tool_overrides: Mapping[str, Any] | None = None,
        group: ThreadGroup | None = None,
        created_by: Actor = "user",
        creation_source: CreationSource = "web",
    ) -> tuple[str, int]:
        """Create a new thread; returns its id and the event sequence.

        `group` is ignored while the server's Thread groups beta is off.
        """
    async def set_thread_group(
        self,
        thread_id: str,
        group: ThreadGroup | None,
        *,
        expected_group: ThreadGroup | EllipsisType | None = ...,
    ) -> int:
        """Put a thread in `group`, or take it out with None.

        With `expected_group`, refuse unless the thread is in that group now (None: in none), to
        not overwrite a concurrent change.
        """
    async def linked_environments(self) -> list[LinkedEnvironment]:
        """The unexpired linked environments' ids and names."""
    async def list_links(self) -> list[PeerLink]:
        """The links with addresses, access and health (needs the scope `access:read`)."""
    async def link_environment(
        self,
        url: str,
        pairing_code: str,
        *,
        access: McpAccess = "approval-required",
        alternate_urls: Sequence[str] | None = None,
        expected_environment_id: str | None = None,
        expected_label: str | None = None,
    ) -> PeerLink:
        """Link this environment to another machine, so threads can move and run there.

        This environment signs in to the peer's `/mcp` with a pairing code made there. `url` is an
        https, Tailscale or loopback address, or plain http at a private IPv4 address, which sends
        the code and the link's token unencrypted. `alternate_urls` are more addresses of the same
        peer; those that answer as another environment than `expected_environment_id` are skipped.
        """
    async def unlink_environment(self, environment_id: str) -> PeerLinkRemoved:
        """Remove the link to an environment."""
    async def handoff_options(self, thread_id: str) -> list[HandoffOption]:
        """The machines a thread can move to."""
    async def start_handoff(
        self,
        thread_id: str,
        environment_id: str,
        *,
        project_id: str | None = None,
        turn_item_id: str | None = None,
    ) -> ThreadHandoff:
        """Move an idle thread, with its conversation and code, to a linked machine.

        Sends unpushed commits, uncommitted edits and new files (ignored files stay; over 50 MB is
        refused); the thread continues there in a new worktree and the copy here turns read-only.
        Follow the `handoff` of the thread's row in the shell stream until its state is `departed`
        or `failed`. `turn_item_id` is the agent's `handoff_request` item this accepts, if any.
        """
    async def cancel_handoff(
        self, thread_id: str, *, turn_item_id: str | None = None, handoff_id: str | None = None
    ) -> None:
        """Cancel a move still waiting on its turn, clear a failed one, or decline a request.

        With `turn_item_id` it declines that `handoff_request`. With `handoff_id` it only ends
        that move, so a stale cancel can't end a newer one.
        """
    async def adopt_handoff(self, thread_id: str) -> None:
        """Make a thread moved here over a limited link an ordinary thread."""
    async def respond_to_request(
        self,
        thread_id: str,
        request_id: str,
        *,
        decision: ApprovalDecision | None = None,
        answers: Mapping[str, Any] | None = None,
        feedback: str | None = None,
    ) -> int:
        """Answer an approval (`decision`) or a question (`answers`) a thread waits on."""

def turn_item_of(event: DomainEvent) -> TurnItem | None:
    """The item of a `turn-item.updated` event, else None."""

def run_of(event: DomainEvent) -> Run | None:
    """The run of a `run.created` or `run.updated` event, else None."""

def runtime_request_of(event: DomainEvent) -> RuntimeRequest | None:
    """The request of a `runtime-request.updated` event, else None."""
