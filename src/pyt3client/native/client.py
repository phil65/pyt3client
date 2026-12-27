"""Sign-in and client for T3 Code's native surface (WebSocket RPC).

Sign-in (upstream `packages/client-runtime/src/authorization/remote.ts`,
`bootstrapRemoteBearerSession`): a one-time pairing token is exchanged at
`/oauth/token` (`grant_type` token exchange, `subject_token_type`
`urn:t3:params:oauth:token-type:environment-bootstrap`) for a bearer. Each socket
then needs a short-lived ticket from `POST /api/auth/websocket-ticket` and opens
`/ws?orchestrationProtocol=2&wsTicket=...`. Pairing tokens come from
`t3 auth pairing create` or Settings -> Sharing & access in T3 Code.
"""

from datetime import UTC, datetime, timedelta
from enum import Enum
from typing import TYPE_CHECKING, Literal, Self
from urllib.parse import quote
from uuid import uuid4

import httpx2
from pydantic import BaseModel, JsonValue, SecretStr, ValidationError

from pyt3client.auth import check_environment, fetch_descriptor
from pyt3client.errors import T3AuthError, T3HttpError, T3ProtocolError, transport_errors
from pyt3client.models.auth import T3NativeCredentials
from pyt3client.native.models import (
    HandoffOption,
    LinkedEnvironment,
    PeerLink,
    PeerLinkRemoved,
    ThreadHandoff,
    parse_shell_stream_item,
    parse_stream_item,
)
from pyt3client.native.rpc import RpcSocket


if TYPE_CHECKING:
    from collections.abc import AsyncGenerator, Mapping, Sequence
    from contextlib import AbstractAsyncContextManager
    from types import TracebackType

    from pyt3client.models.auth import McpAccess
    from pyt3client.native.models import (
        Actor,
        ApprovalDecision,
        CreationSource,
        ShellStreamItem,
        ThreadGroup,
        ThreadStreamItem,
    )


ORCHESTRATION_PROTOCOL = 2
"""`ORCHESTRATION_PROTOCOL_VERSION` (upstream `packages/contracts/src/environment.ts`)."""

_TOKEN_EXCHANGE = "urn:ietf:params:oauth:grant-type:token-exchange"
_BOOTSTRAP_TOKEN = "urn:t3:params:oauth:token-type:environment-bootstrap"
_ACCESS_TOKEN = "urn:ietf:params:oauth:token-type:access_token"


class _TokenResponse(BaseModel):
    access_token: str
    expires_in: int
    scope: str = ""


class _Ticket(BaseModel):
    ticket: str


class _Dispatched(BaseModel):
    sequence: int


class _Links(BaseModel):
    links: list[LinkedEnvironment]


class _PeerLinks(BaseModel):
    links: list[PeerLink]


class _HandoffOptions(BaseModel):
    options: list[HandoffOption]


class _Unset(Enum):
    TOKEN = 0


_UNSET: Literal[_Unset.TOKEN] = _Unset.TOKEN


def _origin(base_url: str) -> str:
    scheme, separator, rest = base_url.rstrip("/").removesuffix("/mcp").partition("://")
    return f"{scheme.lower()}{separator}{rest}"


async def sign_in_native(
    base_url: str,
    pairing_token: str,
    *,
    label: str = "pyt3client",
    scopes: Sequence[str] | None = None,
    http_client: httpx2.AsyncClient | None = None,
) -> T3NativeCredentials:
    """Exchange a one-time pairing token for a native bearer.

    Args:
        base_url: Environment origin, such as `http://127.0.0.1:3773`.
        pairing_token: The pairing token's credential (it can be used once).
        label: Client name shown in T3 Code under Settings -> Sharing & access.
        scopes: Scopes to ask for, at most those of the pairing token; all of them
            when omitted.
        http_client: Client to reuse; a short-lived one is created otherwise.

    Raises:
        T3AuthError: The pairing token was refused (used, expired or revoked).
        T3ConnectionError: The environment could not be reached.
    """
    origin = _origin(base_url)
    form = {
        "grant_type": _TOKEN_EXCHANGE,
        "subject_token": pairing_token.strip(),
        "subject_token_type": _BOOTSTRAP_TOKEN,
        "requested_token_type": _ACCESS_TOKEN,
        "client_label": label,
        "client_device_type": "bot",
    }
    if scopes:
        form["scope"] = " ".join(scopes)
    with transport_errors("native sign-in"):
        async with _client(http_client) as client:
            environment = await fetch_descriptor(origin, http_client=client)
            response = await client.post(f"{origin}/oauth/token", data=form)
    if response.status_code in (httpx2.codes.BAD_REQUEST, httpx2.codes.UNAUTHORIZED):
        msg = f"the pairing token was refused: {response.text[:300]}"
        raise T3AuthError(msg)
    if response.status_code != httpx2.codes.OK:
        msg = "native sign-in failed"
        raise T3HttpError(msg, status=response.status_code, body=response.text)
    token = _decode_auth(_TokenResponse, response, "native sign-in")
    return T3NativeCredentials(
        base_url=origin,
        access_token=SecretStr(token.access_token),
        expires_at=datetime.now(UTC) + timedelta(seconds=token.expires_in),
        scopes=tuple(token.scope.split()),
        environment_id=environment.environment_id,
    )


async def websocket_url(
    base_url: str, access_token: str, *, http_client: httpx2.AsyncClient | None = None
) -> str:
    """The URL of a new socket, with a fresh one-time ticket.

    Raises:
        T3AuthError: The bearer was refused (revoked, expired, or an MCP token).
        T3ConnectionError: The environment could not be reached.
    """
    origin = _origin(base_url)
    headers = {
        "authorization": f"Bearer {access_token}",
        "x-t3-orchestration-protocol": str(ORCHESTRATION_PROTOCOL),
    }
    with transport_errors("websocket ticket"):
        async with _client(http_client) as client:
            response = await client.post(f"{origin}/api/auth/websocket-ticket", headers=headers)
    if response.status_code == httpx2.codes.UNAUTHORIZED:
        msg = (
            "the environment refused the native credential: it may be revoked or expired,"
            " or be an MCP token (the native surface needs its own sign-in)"
        )
        raise T3AuthError(msg)
    if response.status_code != httpx2.codes.OK:
        msg = "websocket ticket"
        raise T3HttpError(msg, status=response.status_code, body=response.text)
    ticket = _decode_auth(_Ticket, response, "websocket ticket").ticket
    scheme = "wss" if origin.startswith("https:") else "ws"
    host = origin.split("://", 1)[1]
    return (
        f"{scheme}://{host}/ws?orchestrationProtocol={ORCHESTRATION_PROTOCOL}"
        f"&wsTicket={quote(ticket, safe='')}"
    )


class T3NativeClient:
    """One socket to an environment's native RPC; subscriptions and commands share it.

    ```python
    async with T3NativeClient.from_credentials(credentials) as t3:
        async for item in t3.subscribe_thread(thread_id):
            ...
    ```
    """

    def __init__(
        self,
        base_url: str,
        access_token: str,
        *,
        http_client: httpx2.AsyncClient | None = None,
        environment_id: str | None = None,
    ) -> None:
        """Create a client; `async with` connects it.

        Args:
            base_url: Environment origin, such as `http://127.0.0.1:3773`.
            access_token: Native bearer, as returned by `sign_in_native()`.
            http_client: Client to reuse; a short-lived one is created otherwise.
            environment_id: The environment the token belongs to. If given, connecting
                starts with a check that it answers at `base_url`.
        """
        self.base_url = _origin(base_url)
        self._environment_id = environment_id
        self._access_token = access_token
        self._http_client = http_client
        self._socket: RpcSocket | None = None
        self._connection: AbstractAsyncContextManager[RpcSocket] | None = None

    @classmethod
    def from_credentials(
        cls, credentials: T3NativeCredentials, *, http_client: httpx2.AsyncClient | None = None
    ) -> Self:
        return cls(
            credentials.base_url,
            credentials.access_token.get_secret_value(),
            http_client=http_client,
            environment_id=credentials.environment_id,
        )

    async def __aenter__(self) -> Self:
        if self._environment_id is not None:
            await check_environment(
                self.base_url, self._environment_id, http_client=self._http_client
            )
        url = await websocket_url(self.base_url, self._access_token, http_client=self._http_client)
        connection = RpcSocket.connect(url)
        self._socket = await connection.__aenter__()
        self._connection = connection
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc_val: BaseException | None,
        exc_tb: TracebackType | None,
    ) -> None:
        if self._connection is not None:
            await self._connection.__aexit__(exc_type, exc_val, exc_tb)
        self._connection = self._socket = None

    @property
    def socket(self) -> RpcSocket:
        """The open socket, for methods this client has no wrapper for."""
        if self._socket is None:
            msg = "T3NativeClient is not connected; use `async with`"
            raise RuntimeError(msg)
        return self._socket

    async def subscribe_shell(
        self,
        *,
        after_sequence: int | None = None,
        event_log_id: str | None = None,
        completion_marker: bool = False,
    ) -> AsyncGenerator[ShellStreamItem]:
        """Workspace shell snapshot (projects and threads), then live updates (`subscribeShell`).

        Args:
            after_sequence: Resume after this sequence, as in `subscribe_thread`.
            event_log_id: The log it belongs to (`ShellSnapshotData.event_log_id`).
            completion_marker: Also yield a `ShellSynchronized` once caught up.
        """
        payload = _cursor(after_sequence, event_log_id, completion_marker)
        async for value in self.socket.stream("orchestration.subscribeShell", payload):
            yield parse_shell_stream_item(value)

    async def subscribe_thread(
        self,
        thread_id: str,
        *,
        after_sequence: int | None = None,
        event_log_id: str | None = None,
        completion_marker: bool = False,
    ) -> AsyncGenerator[ThreadStreamItem]:
        """The thread's snapshot, then its events as they happen (`subscribeThread`).

        Args:
            thread_id: The thread to follow.
            after_sequence: Resume after this event (a snapshot's `snapshot_sequence`
                or an event's `sequence`) instead of starting with a snapshot.
            event_log_id: The log `after_sequence` belongs to
                (`ThreadSynchronized.event_log_id`). A server restored from a backup
                reuses sequences: with the id it answers a cursor it does not hold with
                a snapshot, without it later events may be missing. Older servers
                ignore it.
            completion_marker: Also yield a `ThreadSynchronized` once caught up.
        """
        payload: dict[str, JsonValue] = {
            "threadId": thread_id,
            **_cursor(after_sequence, event_log_id, completion_marker),
        }
        async for value in self.socket.stream("orchestration.subscribeThread", payload):
            yield parse_stream_item(value)

    async def get_server_config(self) -> JsonValue:
        """Fetch server configuration (providers, models, capabilities) via `server.getConfig`."""
        return await self.socket.call("server.getConfig", {})

    async def dispatch(self, command: Mapping[str, JsonValue]) -> int:
        """Run an orchestration command (`dispatchCommand`); returns its event sequence.

        `command` is an `OrchestrationV2Command` (upstream `orchestrationV2.ts`), such
        as `{"type": "thread.stop", "threadId": ...}`; a `commandId` is added
        when missing.

        Raises:
            T3RpcError: The command was refused.
        """
        payload = {"commandId": str(uuid4()), **command}
        result = await self.socket.call("orchestration.dispatchCommand", payload)
        return _parse(_Dispatched, result, "dispatchCommand").sequence

    async def send_message(
        self,
        thread_id: str,
        text: str,
        *,
        dispatch_mode: Mapping[str, JsonValue] | None = None,
        model_selection: Mapping[str, JsonValue] | None = None,
        created_by: Actor = "user",
        creation_source: CreationSource = "web",
    ) -> int:
        """Dispatch a user message to a thread (`message.dispatch`)."""
        mode: dict[str, JsonValue] = (
            dict(dispatch_mode) if dispatch_mode is not None else {"type": "start_immediately"}
        )
        command: dict[str, JsonValue] = {
            "type": "message.dispatch",
            "threadId": thread_id,
            "messageId": str(uuid4()),
            "text": text,
            "attachments": [],
            "dispatchMode": mode,
            "createdBy": created_by,
            "creationSource": creation_source,
        }
        if model_selection is not None:
            command["modelSelection"] = dict(model_selection)
        return await self.dispatch(command)

    async def stop_thread(self, thread_id: str, *, reason: str | None = None) -> int:
        """Stop the active run on a thread (`thread.stop`)."""
        command: dict[str, JsonValue] = {"type": "thread.stop", "threadId": thread_id}
        if reason is not None:
            command["reason"] = reason
        return await self.dispatch(command)

    async def visit_thread(self, thread_id: str, *, opened: bool = True) -> int:
        """Record that the user viewed a thread (`thread.visit`)."""
        return await self.dispatch({
            "type": "thread.visit",
            "threadId": thread_id,
            "visitedAt": datetime.now(UTC).isoformat(),
            "opened": opened,
        })

    async def create_thread(
        self,
        project_id: str,
        title: str,
        *,
        model_selection: Mapping[str, JsonValue],
        runtime_mode: str = "approval-required",
        interaction_mode: str = "default",
        thread_id: str | None = None,
        branch: str | None = None,
        worktree_path: str | None = None,
        tool_overrides: Mapping[str, JsonValue] | None = None,
        group: ThreadGroup | None = None,
        created_by: Actor = "user",
        creation_source: CreationSource = "web",
    ) -> tuple[str, int]:
        """Create a new thread in `project_id` (`thread.create`).

        `group` is ignored while the server's Thread groups beta is off.

        Returns `(thread_id, sequence)`.
        """
        tid = thread_id or str(uuid4())
        command: dict[str, JsonValue] = {
            "type": "thread.create",
            "threadId": tid,
            "projectId": project_id,
            "title": title,
            "modelSelection": dict(model_selection),
            "runtimeMode": runtime_mode,
            "interactionMode": interaction_mode,
            "branch": branch,
            "worktreePath": worktree_path,
            "createdBy": created_by,
            "creationSource": creation_source,
        }
        if tool_overrides is not None:
            command["toolOverrides"] = dict(tool_overrides)
        if group is not None:
            command["group"] = group.model_dump(mode="json", exclude_none=True)
        seq = await self.dispatch(command)
        return tid, seq

    async def set_thread_group(
        self,
        thread_id: str,
        group: ThreadGroup | None,
        *,
        expected_group: ThreadGroup | Literal[_Unset.TOKEN] | None = _UNSET,
    ) -> int:
        """Put a thread in `group`, or take it out with `None` (`thread.group.set`).

        Args:
            thread_id: The thread.
            group: The group to join; threads sharing its `id` form one group across
                projects and machines.
            expected_group: Refuse unless the thread is in this group now (`None`: in
                none), to not overwrite a concurrent change.

        Raises:
            T3RpcError: Refused, for example while the Thread groups beta is off.
        """
        command: dict[str, JsonValue] = {
            "type": "thread.group.set",
            "threadId": thread_id,
            "group": group.model_dump(mode="json", exclude_none=True)
            if group is not None
            else None,
        }
        if not isinstance(expected_group, _Unset):
            command["expectedGroup"] = (
                expected_group.model_dump(mode="json", exclude_none=True)
                if expected_group is not None
                else None
            )
        return await self.dispatch(command)

    async def linked_environments(self) -> list[LinkedEnvironment]:
        """The unexpired linked environments' ids and names (`peerLinks.names`).

        Needs only thread read access. Links exist unless a managed policy turns them off
        (before T3 Code 0.1.16-nightly.6030: while the Linked environments beta is on).
        """
        result = await self.socket.call("peerLinks.names", {})
        return _parse(_Links, result, "peerLinks.names").links

    async def list_links(self) -> list[PeerLink]:
        """The links with addresses, access and health (`peerLinks.list`; needs `access:read`)."""
        result = await self.socket.call("peerLinks.list", {})
        return _parse(_PeerLinks, result, "peerLinks.list").links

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

        Calls `peerLinks.link`: this environment signs in to the peer's `/mcp` with a
        pairing code made there (`t3 auth pairing create` or its Sharing & access
        settings). The peer enforces `access`. Refused while a managed policy turns links
        off (before T3 Code 0.1.16-nightly.6030: unless the Linked environments beta is on).

        Args:
            url: Where the peer answers: an https, Tailscale or loopback base URL, or plain
                http at a private IPv4 address (10.x, 172.16-31.x, 192.168.x; not a host
                name). Plain http sends the pairing code and the link's token unencrypted.
            pairing_code: The one-time pairing code from the peer.
            access: The most the link may do there.
            alternate_urls: More addresses of the same peer. If any address is encrypted,
                T3 Code leaves out the plain http ones, `url` included (0.1.19-nightly or
                later: don't mix them for an older one).
            expected_environment_id: Skip addresses that answer as another environment.
            expected_label: What to call the peer while it cannot be reached.

        Raises:
            T3RpcError: `PeerLinkError` (`unreachable`, `pairing_rejected`, `self`, ...).
        """
        payload: dict[str, JsonValue] = {
            "url": url,
            "pairingCode": pairing_code,
            "access": access,
        }
        if alternate_urls:
            payload["alternateUrls"] = list(alternate_urls)
        if expected_environment_id is not None:
            payload["expectedEnvironmentId"] = expected_environment_id
        if expected_label is not None:
            payload["expectedLabel"] = expected_label
        result = await self.socket.call("peerLinks.link", payload)
        return _parse(PeerLink, result, "peerLinks.link")

    async def unlink_environment(self, environment_id: str) -> PeerLinkRemoved:
        """Remove the link to `environment_id` (`peerLinks.unlink`)."""
        result = await self.socket.call("peerLinks.unlink", {"environmentId": environment_id})
        return _parse(PeerLinkRemoved, result, "peerLinks.unlink")

    async def handoff_options(self, thread_id: str) -> list[HandoffOption]:
        """The machines `thread_id` can move to (`threadHandoff.options`).

        An option with a `reason` cannot take the thread now; one with
        `project_selection_required` needs a `project_id` from its `project_choices`.

        Raises:
            T3RpcError: `ThreadHandoffError` (`not_found`, `refused`, ...).
        """
        result = await self.socket.call("threadHandoff.options", {"threadId": thread_id})
        return _parse(_HandoffOptions, result, "threadHandoff.options").options

    async def start_handoff(
        self,
        thread_id: str,
        environment_id: str,
        *,
        project_id: str | None = None,
        turn_item_id: str | None = None,
    ) -> ThreadHandoff:
        """Move an idle thread, with its conversation and code, to a linked machine.

        Calls `threadHandoff.start`. The move sends unpushed commits, uncommitted
        edits and new files as a git bundle (ignored files such as `.env` stay; over
        50 MB is refused); the thread continues there in a new worktree and the copy
        here turns read-only. Follow the returned `state` through the shell stream
        (`ThreadShell.handoff`) until it is `departed` or `failed`.

        Args:
            thread_id: The thread to move; it has to be idle.
            environment_id: The destination, from `handoff_options`.
            project_id: The destination project, when the option needs one.
            turn_item_id: The agent's `handoff_request` item this accepts, if any.

        Raises:
            T3RpcError: `ThreadHandoffError` (`refused`, `project_required`, ...).
        """
        payload: dict[str, JsonValue] = {"threadId": thread_id, "environmentId": environment_id}
        if project_id is not None:
            payload["projectId"] = project_id
        if turn_item_id is not None:
            payload["turnItemId"] = turn_item_id
        result = await self.socket.call("threadHandoff.start", payload)
        return _parse(ThreadHandoff, result, "threadHandoff.start")

    async def cancel_handoff(
        self,
        thread_id: str,
        *,
        turn_item_id: str | None = None,
        handoff_id: str | None = None,
    ) -> None:
        """Cancel a move still waiting on its turn, clear a failed one, or decline a request.

        Calls `threadHandoff.cancel`; with `turn_item_id` it declines that
        `handoff_request`. With `handoff_id` (`ThreadHandoff.handoff_id`) it only
        ends that move, so a stale cancel can't end a newer one; servers before
        0.1.16-nightly.6030 ignore it.
        """
        payload: dict[str, JsonValue] = {"threadId": thread_id}
        if turn_item_id is not None:
            payload["turnItemId"] = turn_item_id
        if handoff_id is not None:
            payload["handoffId"] = handoff_id
        await self.socket.call("threadHandoff.cancel", payload)

    async def adopt_handoff(self, thread_id: str) -> None:
        """Make a thread moved here over a limited link an ordinary thread (`threadHandoff.adopt`).

        Call it on the destination environment.
        """
        await self.socket.call("threadHandoff.adopt", {"threadId": thread_id})

    async def respond_to_request(
        self,
        thread_id: str,
        request_id: str,
        *,
        decision: ApprovalDecision | None = None,
        answers: Mapping[str, JsonValue] | None = None,
        feedback: str | None = None,
    ) -> int:
        """Answer an approval (`decision`) or a question (`answers`) a thread waits on.

        Args:
            thread_id: The thread.
            request_id: The runtime request (`TurnItem.request_id`).
            decision: For approvals.
            answers: For questions: question id -> answer.
            feedback: Text sent along with the decision, where the provider takes it.
        """
        command: dict[str, JsonValue] = {
            "type": "runtime-request.respond",
            "threadId": thread_id,
            "requestId": request_id,
        }
        if decision is not None:
            command["decision"] = decision
        if answers is not None:
            command["answers"] = dict(answers)
        if feedback is not None:
            command["feedback"] = feedback
        return await self.dispatch(command)


def _cursor(
    after_sequence: int | None, event_log_id: str | None, completion_marker: bool
) -> dict[str, JsonValue]:
    payload: dict[str, JsonValue] = {}
    if after_sequence is not None:
        payload["afterSequence"] = after_sequence
    if event_log_id is not None:
        payload["eventLogId"] = event_log_id
    if completion_marker:
        payload["requestCompletionMarker"] = True
    return payload


def _decode_auth[ModelT: BaseModel](
    model: type[ModelT], response: httpx2.Response, what: str
) -> ModelT:
    """Validate an auth response without echoing received values (which may contain tokens)."""
    try:
        return model.model_validate_json(response.content)
    except ValidationError as error:
        details = "; ".join(
            f"{'.'.join(str(part) for part in item['loc']) or 'body'}: {item['msg']}"
            for item in error.errors(include_input=False, include_url=False)
        )
        msg = f"Unexpected {what} response from {response.url}: {details}"
        raise T3ProtocolError(msg) from error


def _parse[ModelT: BaseModel](model: type[ModelT], result: JsonValue, method: str) -> ModelT:
    try:
        return model.model_validate(result)
    except ValueError as error:
        msg = f"{method}: unexpected result {result!r}"
        raise T3ProtocolError(msg) from error


def _client(client: httpx2.AsyncClient | None) -> AbstractAsyncContextManager[httpx2.AsyncClient]:
    from contextlib import nullcontext

    return nullcontext(client) if client is not None else httpx2.AsyncClient(timeout=30)
