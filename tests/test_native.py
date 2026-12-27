"""The native surface: sign-in over HTTP, Effect RPC over a (fake) WebSocket server."""

import asyncio
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
import json
import socket
from typing import TYPE_CHECKING, Any
from urllib.parse import parse_qs

import httpx2
import pytest


# The `native` extra; the free-threaded CI job may run without extras.
pytest.importorskip("websockets")

from websockets.asyncio.server import serve
from websockets.exceptions import ConnectionClosed

from pyt3client import T3AuthError, T3ConnectionError, T3RpcError
from pyt3client.native import (
    RpcSocket,
    ShellSnapshot,
    ShellSynchronized,
    T3NativeClient,
    ThreadEvent,
    ThreadSnapshot,
    ThreadSynchronized,
    UnknownStreamItem,
    sign_in_native,
    websocket_url,
)

from .conftest import descriptor


if TYPE_CHECKING:
    from collections.abc import AsyncGenerator, Awaitable, Callable

    from websockets.asyncio.server import ServerConnection


type Script = Callable[[ServerConnection, Callable[[], Awaitable[dict[str, Any]]]], Awaitable[None]]


@dataclass
class FakeRpcServer:
    """A WebSocket server that runs `script` per connection and records what it got."""

    received: list[dict[str, Any]] = field(default_factory=list)
    path: str = ""


@asynccontextmanager
async def rpc_server(script: Script) -> AsyncGenerator[tuple[str, FakeRpcServer]]:
    state = FakeRpcServer()

    async def handler(connection: ServerConnection) -> None:
        assert connection.request is not None
        state.path = connection.request.path

        async def receive() -> dict[str, Any]:
            frame = json.loads(await connection.recv())
            state.received.append(frame)
            return frame

        await script(connection, receive)

    async with serve(handler, "127.0.0.1", 0) as server:
        port = next(iter(server.sockets)).getsockname()[1]
        yield f"ws://127.0.0.1:{port}/ws", state


def frame(**fields: Any) -> str:
    return json.dumps(fields)


SNAPSHOT = {"kind": "snapshot", "snapshotSequence": 7, "projection": {"thread": {"id": "t1"}}}
ITEM_EVENT = {
    "kind": "event",
    "sequence": 8,
    "event": {
        "type": "turn-item.updated",
        "threadId": "t1",
        "payload": {
            "id": "turn-item:a",
            "threadId": "t1",
            "runId": "r1",
            "type": "assistant_message",
            "status": "running",
            "text": "Hel",
            "streaming": True,
            "ordinal": 3,
        },
    },
}


async def test_stream_acks_chunks_and_parses_items() -> None:
    async def script(connection: ServerConnection, receive: Any) -> None:
        request = await receive()
        rid = request["id"]
        await connection.send(frame(_tag="Chunk", requestId=rid, values=[SNAPSHOT]))
        assert (await receive()) == {"_tag": "Ack", "requestId": rid}
        await connection.send(
            frame(_tag="Chunk", requestId=rid, values=[ITEM_EVENT, {"kind": "x"}])
        )
        await receive()
        await connection.send(frame(_tag="Exit", requestId=rid, exit={"_tag": "Success"}))
        await connection.wait_closed()

    async with rpc_server(script) as (url, state), RpcSocket.connect(url) as socket:
        values = [
            v async for v in socket.stream("orchestration.subscribeThread", {"threadId": "t1"})
        ]
    request = state.received[0]
    assert (request["_tag"], request["tag"], request["payload"]) == (
        "Request",
        "orchestration.subscribeThread",
        {"threadId": "t1"},
    )
    assert values == [SNAPSHOT, ITEM_EVENT, {"kind": "x"}]


async def test_call_returns_value_or_raises_typed_failure() -> None:
    async def script(connection: ServerConnection, receive: Any) -> None:
        ok = await receive()
        await connection.send(
            frame(
                _tag="Exit", requestId=ok["id"], exit={"_tag": "Success", "value": {"sequence": 5}}
            )
        )
        bad = await receive()
        error = {"_tag": "OrchestrationV2DispatchCommandError", "message": "thread is busy"}
        exit_ = {"_tag": "Failure", "cause": [{"_tag": "Fail", "error": error}]}
        await connection.send(frame(_tag="Exit", requestId=bad["id"], exit=exit_))
        await connection.wait_closed()

    async with rpc_server(script) as (url, _), RpcSocket.connect(url) as socket:
        assert await socket.call("orchestration.dispatchCommand", {"type": "x"}) == {"sequence": 5}
        with pytest.raises(T3RpcError, match="OrchestrationV2DispatchCommandError: thread is busy"):
            await socket.call("orchestration.dispatchCommand", {"type": "y"})


async def test_leaving_a_stream_early_interrupts_it() -> None:
    interrupted = asyncio.Event()

    async def script(connection: ServerConnection, receive: Any) -> None:
        request = await receive()
        await connection.send(frame(_tag="Chunk", requestId=request["id"], values=[SNAPSHOT]))
        while (got := await receive())["_tag"] != "Interrupt":
            pass
        assert got["requestId"] == request["id"]
        interrupted.set()
        await connection.wait_closed()

    async with rpc_server(script) as (url, _), RpcSocket.connect(url) as socket:
        stream = socket.stream("orchestration.subscribeThread", {"threadId": "t1"})
        async for _value in stream:
            break
        await stream.aclose()
        await asyncio.wait_for(interrupted.wait(), 5)


async def test_server_ping_is_answered_and_closing_fails_open_requests() -> None:
    async def script(connection: ServerConnection, receive: Any) -> None:
        await receive()  # The request, left unanswered
        await connection.send(frame(_tag="Ping"))
        assert (await receive()) == {"_tag": "Pong"}
        await connection.close()

    async with rpc_server(script) as (url, _), RpcSocket.connect(url) as socket:
        with pytest.raises(T3RpcError, match="closed"):
            await socket.call("orchestration.getThreadProjection", {"threadId": "t1"})
        with pytest.raises(T3RpcError):  # Later requests fail at once
            await socket.call("orchestration.getThreadProjection", {"threadId": "t1"})


async def test_ping_during_close_does_not_leak_rpc_error_on_exit(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A Ping whose Pong hits a closed socket must not crash RpcSocket.__aexit__."""
    pong_started = asyncio.Event()
    server_closed = asyncio.Event()

    async def script(connection: ServerConnection, receive: Any) -> None:
        await receive()  # Ready signal from client
        await connection.send(frame(_tag="Ping"))
        await connection.close()
        server_closed.set()

    async with rpc_server(script) as (url, _), RpcSocket.connect(url) as socket:
        orig_send = socket._connection.send

        async def delayed_pong(message: Any) -> None:
            if isinstance(message, str) and '"Pong"' in message and not pong_started.is_set():
                pong_started.set()
                await server_closed.wait()
                await socket._connection.wait_closed()
            await orig_send(message)

        monkeypatch.setattr(socket._connection, "send", delayed_pong)
        reader_done = asyncio.Event()
        socket._tasks[0].add_done_callback(lambda _task: reader_done.set())
        await socket._send({"_tag": "Ready"})
        await asyncio.wait_for(pong_started.wait(), 5)
        await asyncio.wait_for(reader_done.wait(), 5)
        assert socket._closed is not None
        assert "1000" in str(socket._closed)


async def test_a_socket_closing_under_a_stream_raises_rpc_error_after_its_items() -> None:
    """The ack of a chunk that came just before the close raised websockets' own error."""

    async def script(connection: ServerConnection, receive: Any) -> None:
        request = await receive()
        rid = request["id"]
        await connection.send(frame(_tag="Chunk", requestId=rid, values=[SNAPSHOT]))
        await receive()  # The ack
        await connection.send(frame(_tag="Chunk", requestId=rid, values=[ITEM_EVENT]))
        await connection.close()

    values: list[object] = []

    async def consume(socket: RpcSocket) -> None:
        async for value in socket.stream("orchestration.subscribeThread", {"threadId": "t1"}):
            values.append(value)
            await asyncio.sleep(0.3)  # The second chunk and the close arrive meanwhile

    async with rpc_server(script) as (url, _), RpcSocket.connect(url) as socket:
        with pytest.raises(T3RpcError, match="closed"):
            await consume(socket)
    assert values == [SNAPSHOT, ITEM_EVENT]


def _auth_transport(
    seen: list[httpx2.Request], *, ticket_status: int = 200
) -> httpx2.MockTransport:
    def handle(request: httpx2.Request) -> httpx2.Response:
        if request.url.path == "/.well-known/t3/environment":
            return httpx2.Response(200, json=descriptor())
        seen.append(request)
        match request.url.path:
            case "/oauth/token":
                form = parse_qs(request.content.decode())
                if form["subject_token"] != ["GOOD"]:
                    return httpx2.Response(400, json={"error": "invalid_grant"})
                token = {"access_token": "bearer-1", "expires_in": 3600, "scope": "a b"}
                return httpx2.Response(200, json=token)
            case "/api/auth/websocket-ticket":
                if ticket_status != httpx2.codes.OK:
                    return httpx2.Response(ticket_status, json={"error": "unauthorized"})
                return httpx2.Response(200, json={"ticket": "t/1+", "expiresAt": "x"})
            case _:
                return httpx2.Response(404)

    return httpx2.MockTransport(handle)


async def test_sign_in_exchanges_the_pairing_token() -> None:
    seen: list[httpx2.Request] = []
    async with httpx2.AsyncClient(transport=_auth_transport(seen)) as http:
        credentials = await sign_in_native(
            "http://t3.test/", " GOOD ", label="me", http_client=http
        )
        with pytest.raises(T3AuthError, match="refused"):
            await sign_in_native("http://t3.test", "USED", http_client=http)
    form = parse_qs(seen[0].content.decode())
    assert form["subject_token_type"] == ["urn:t3:params:oauth:token-type:environment-bootstrap"]
    assert form["client_label"] == ["me"]
    assert credentials.base_url == "http://t3.test"
    assert credentials.access_token.get_secret_value() == "bearer-1"
    assert credentials.scopes == ("a", "b")
    assert credentials.environment_id == "env-1"


async def test_websocket_url_carries_a_fresh_ticket() -> None:
    seen: list[httpx2.Request] = []
    async with httpx2.AsyncClient(transport=_auth_transport(seen)) as http:
        url = await websocket_url("https://t3.test", "bearer-1", http_client=http)
    assert url == "wss://t3.test/ws?orchestrationProtocol=2&wsTicket=t%2F1%2B"
    assert seen[0].headers["authorization"] == "Bearer bearer-1"
    async with httpx2.AsyncClient(transport=_auth_transport([], ticket_status=401)) as http:
        with pytest.raises(T3AuthError, match="native credential"):
            await websocket_url("http://t3.test", "mcp-token", http_client=http)


async def test_scheme_of_the_address_in_any_case() -> None:
    async with httpx2.AsyncClient(transport=_auth_transport([])) as http:
        credentials = await sign_in_native("HTTPS://t3.test/", "GOOD", http_client=http)
        url = await websocket_url("Https://t3.test", "bearer-1", http_client=http)
    assert credentials.base_url == "https://t3.test"
    assert url.startswith("wss://t3.test/ws?")
    assert T3NativeClient("HTTP://t3.test/mcp", "token").base_url == "http://t3.test"


async def test_client_subscribes_and_answers_approvals() -> None:
    async def script(connection: ServerConnection, receive: Any) -> None:
        subscribe = await receive()
        sid = subscribe["id"]
        await connection.send(frame(_tag="Chunk", requestId=sid, values=[SNAPSHOT, ITEM_EVENT]))
        respond = await receive()
        while respond["_tag"] != "Request":
            respond = await receive()
        value = {"_tag": "Success", "value": {"sequence": 9}}
        await connection.send(frame(_tag="Exit", requestId=respond["id"], exit=value))
        await connection.wait_closed()

    async with rpc_server(script) as (url, state):
        host = url.removeprefix("ws://").removesuffix("/ws")
        async with (
            httpx2.AsyncClient(transport=_auth_transport([])) as http,
            T3NativeClient(f"http://{host}", "bearer-1", http_client=http) as t3,
        ):
            items = []
            async for item in t3.subscribe_thread("t1"):
                items.append(item)
                if len(items) == 2:
                    break
            sequence = await t3.respond_to_request("t1", "req-1", decision="accept")
    assert state.path == "/ws?orchestrationProtocol=2&wsTicket=t%2F1%2B"
    snapshot, event = items
    assert isinstance(snapshot, ThreadSnapshot)
    assert snapshot.snapshot_sequence == 7
    assert isinstance(event, ThreadEvent)
    item = event.event.turn_item()
    assert item is not None
    assert (item.item_id, item.text, item.streaming, item.model_extra) == (
        "turn-item:a",
        "Hel",
        True,
        {"ordinal": 3},
    )
    assert sequence == 9
    command = next(f for f in state.received if f.get("tag") == "orchestration.dispatchCommand")
    payload = command["payload"]
    assert payload.pop("commandId")
    assert payload == {
        "type": "runtime-request.respond",
        "threadId": "t1",
        "requestId": "req-1",
        "decision": "accept",
    }


async def test_resume_names_the_event_log_and_asks_for_the_marker() -> None:
    async def script(
        connection: ServerConnection, receive: Callable[[], Awaitable[dict[str, Any]]]
    ) -> None:
        thread = await receive()
        marker = {"kind": "synchronized", "eventLogId": "log-2"}
        await connection.send(frame(_tag="Chunk", requestId=thread["id"], values=[marker]))
        while (shell := await receive()).get("tag") != "orchestration.subscribeShell":
            pass
        snapshot = {
            "kind": "snapshot",
            "snapshot": {"snapshotSequence": 8, "eventLogId": "log-2", "projects": []},
        }
        marker = {"kind": "synchronized", "throughSequence": 8}
        values = [snapshot, marker]
        await connection.send(frame(_tag="Chunk", requestId=shell["id"], values=values))
        await connection.wait_closed()

    async with rpc_server(script) as (url, state):
        host = url.removeprefix("ws://").removesuffix("/ws")
        async with (
            httpx2.AsyncClient(transport=_auth_transport([])) as http,
            T3NativeClient(f"http://{host}", "bearer-1", http_client=http) as t3,
        ):
            thread = t3.subscribe_thread(
                "t1", after_sequence=7, event_log_id="log-1", completion_marker=True
            )
            synced = await anext(thread)
            shell = t3.subscribe_shell(event_log_id="log-2", completion_marker=True)
            snapshot, shell_synced = await anext(shell), await anext(shell)
            await thread.aclose()
            await shell.aclose()

    assert isinstance(synced, ThreadSynchronized)
    assert synced.event_log_id == "log-2"
    assert isinstance(snapshot, ShellSnapshot)
    assert snapshot.snapshot.event_log_id == "log-2"
    assert isinstance(shell_synced, ShellSynchronized)
    assert (shell_synced.through_sequence, shell_synced.event_log_id) == (8, None)
    payloads = [f["payload"] for f in state.received if "subscribe" in f.get("tag", "")]
    assert payloads == [
        {
            "threadId": "t1",
            "afterSequence": 7,
            "eventLogId": "log-1",
            "requestCompletionMarker": True,
        },
        {"eventLogId": "log-2", "requestCompletionMarker": True},
    ]


def test_shell_tells_deleted_threads_and_blocked_runs_apart() -> None:
    from pyt3client.native import ShellThreadRemoved, ShellThreadUpdated, parse_shell_stream_item

    removed = {"kind": "thread.removed", "sequence": 3, "location": "active", "threadId": "t1"}
    archived = parse_shell_stream_item(removed)
    assert isinstance(archived, ShellThreadRemoved)
    assert archived.deleted is None
    deleted = parse_shell_stream_item({**removed, "deleted": True})
    assert isinstance(deleted, ShellThreadRemoved)
    assert deleted.deleted is True

    updated = parse_shell_stream_item({
        "kind": "thread.updated",
        "sequence": 4,
        "location": "active",
        "thread": {
            "id": "t1",
            "projectId": "p1",
            "title": "x",
            "latestRunPermissionDenied": True,
            "latestRunQuiet": True,
            "lastResultAt": "2026-12-27T00:00:00.000Z",
        },
    })
    assert isinstance(updated, ShellThreadUpdated)
    assert updated.thread.latest_run_permission_denied is True
    assert updated.thread.latest_run_quiet is True
    assert updated.thread.last_result_at == "2026-12-27T00:00:00.000Z"


def test_unknown_stream_kinds_are_kept() -> None:
    from pyt3client.native import parse_shell_stream_item, parse_stream_item

    item = parse_stream_item({"kind": "bounded-snapshot", "x": 1})
    assert isinstance(item, UnknownStreamItem)
    assert item.model_extra == {"x": 1}

    shell_item = parse_shell_stream_item({"kind": "future-shell-event", "y": 2})
    assert isinstance(shell_item, UnknownStreamItem)
    assert shell_item.model_extra == {"y": 2}


async def test_client_subscribes_shell_and_dispatches_thread_commands() -> None:
    from pyt3client.native import (
        ShellSnapshot,
        ShellSynchronized,
        ShellThreadUpdated,
    )

    shell_snapshot = {
        "kind": "snapshot",
        "snapshot": {
            "schemaVersion": 2,
            "snapshotSequence": 10,
            "projects": [{"id": "p1", "title": "acptui", "workspaceRoot": "/srv/acptui"}],
            "threads": [
                {
                    "id": "t1",
                    "projectId": "p1",
                    "title": "Fix bug",
                    "status": "running",
                    "latestVisibleMessage": {"text": "Working on it", "role": "assistant"},
                }
            ],
            "archivedThreads": [],
        },
    }
    shell_update = {
        "kind": "thread.updated",
        "sequence": 11,
        "location": "active",
        "thread": {
            "id": "t1",
            "projectId": "p1",
            "title": "Fix bug",
            "status": "waiting",
            "pendingRuntimeRequest": {"requestId": "req-9", "kind": "command", "prompt": "rm -rf"},
        },
    }

    async def script(connection: ServerConnection, receive: Any) -> None:
        sub = await receive()
        await connection.send(
            frame(
                _tag="Chunk",
                requestId=sub["id"],
                values=[shell_snapshot, shell_update, {"kind": "synchronized"}],
            )
        )
        for seq in (12, 13, 14):
            req = await receive()
            while req["_tag"] != "Request":
                req = await receive()
            await connection.send(
                frame(
                    _tag="Exit",
                    requestId=req["id"],
                    exit={"_tag": "Success", "value": {"sequence": seq}},
                )
            )
        await connection.wait_closed()

    async with rpc_server(script) as (url, state):
        host = url.removeprefix("ws://").removesuffix("/ws")
        async with (
            httpx2.AsyncClient(transport=_auth_transport([])) as http,
            T3NativeClient(f"http://{host}", "bearer-1", http_client=http) as t3,
        ):
            items = []
            async for item in t3.subscribe_shell():
                items.append(item)
                if len(items) == 3:
                    break
            seq_msg = await t3.send_message("t1", "Hello!")
            seq_stop = await t3.stop_thread("t1", reason="user")
            seq_visit = await t3.visit_thread("t1")

    snap, upd, synced = items
    assert isinstance(snap, ShellSnapshot)
    assert snap.snapshot.projects[0].title == "acptui"
    assert snap.snapshot.threads[0].status == "running"
    assert isinstance(upd, ShellThreadUpdated)
    assert upd.thread.status == "waiting"
    assert upd.thread.pending_runtime_request is not None
    assert upd.thread.pending_runtime_request.request_id == "req-9"
    assert isinstance(synced, ShellSynchronized)
    assert (seq_msg, seq_stop, seq_visit) == (12, 13, 14)

    dispatches = [
        f["payload"] for f in state.received if f.get("tag") == "orchestration.dispatchCommand"
    ]
    assert [d["type"] for d in dispatches] == ["message.dispatch", "thread.stop", "thread.visit"]
    assert dispatches[0]["text"] == "Hello!"
    assert dispatches[0]["dispatchMode"] == {"type": "start_immediately"}


async def test_client_moves_threads_and_sets_groups() -> None:
    from pyt3client.native import LinkedEnvironment, ThreadGroup, ThreadShell

    answers: dict[str, Any] = {
        "peerLinks.names": {"links": [{"environmentId": "env-vps", "label": "VPS"}]},
        "threadHandoff.options": {
            "options": [
                {
                    "environmentId": "env-vps",
                    "label": "VPS",
                    "projectId": None,
                    "reason": None,
                    "projectSelectionRequired": True,
                    "projectChoices": [{"id": "p9", "title": "app", "workspaceRoot": "/srv/app"}],
                }
            ]
        },
        "threadHandoff.start": {
            "state": "pending",
            "handoffId": "h1",
            "environmentId": "env-vps",
            "label": "VPS",
            "projectId": "p9",
        },
        "threadHandoff.cancel": {},
        "threadHandoff.adopt": {},
        "orchestration.dispatchCommand": {"sequence": 21},
        "peerLinks.link": {
            "environmentId": "env-vps",
            "label": "VPS",
            "urls": ["https://vps.example"],
            "access": "auto",
            "linkedAt": "2026-12-08T00:00:00Z",
            "expiresAt": "2027-01-07T00:00:00Z",
            "lastReachedAt": None,
            "lastError": None,
        },
        "peerLinks.unlink": {"removed": True, "endedThere": True},
    }

    async def script(connection: ServerConnection, receive: Any) -> None:
        while True:
            try:
                req = await receive()
            except ConnectionClosed:
                return
            if req["_tag"] != "Request":
                continue
            value = {"_tag": "Success", "value": answers[req["tag"]]}
            await connection.send(frame(_tag="Exit", requestId=req["id"], exit=value))

    group = ThreadGroup(id="g-1", name="release")
    async with rpc_server(script) as (url, state):
        host = url.removeprefix("ws://").removesuffix("/ws")
        async with (
            httpx2.AsyncClient(transport=_auth_transport([])) as http,
            T3NativeClient(f"http://{host}", "bearer-1", http_client=http) as t3,
        ):
            links = await t3.linked_environments()
            options = await t3.handoff_options("t1")
            handoff = await t3.start_handoff("t1", "env-vps", project_id="p9")
            await t3.cancel_handoff("t1", turn_item_id="item-3")
            await t3.cancel_handoff("t1", handoff_id="h1")
            await t3.adopt_handoff("t1")
            seq_join = await t3.set_thread_group("t1", group, expected_group=None)
            seq_leave = await t3.set_thread_group("t1", None)
            linked = await t3.link_environment(
                "https://vps.example", "CODE", access="auto", expected_label="VPS"
            )
            removed = await t3.unlink_environment("env-vps")

    assert links == [LinkedEnvironment(environment_id="env-vps", label="VPS")]
    (option,) = options
    assert option.project_selection_required
    assert option.project_choices is not None
    assert option.project_choices[0].workspace_root == "/srv/app"
    assert (handoff.state, handoff.handoff_id, handoff.project_id) == ("pending", "h1", "p9")
    assert (seq_join, seq_leave) == (21, 21)
    assert (linked.environment_id, linked.urls, linked.status) == (
        "env-vps",
        ["https://vps.example"],
        None,
    )
    assert removed.removed

    requests = [(f["tag"], f["payload"]) for f in state.received if f["_tag"] == "Request"]
    sent = [
        (tag, {k: v for k, v in payload.items() if k != "commandId"}) for tag, payload in requests
    ]
    assert sent == [
        ("peerLinks.names", {}),
        ("threadHandoff.options", {"threadId": "t1"}),
        ("threadHandoff.start", {"threadId": "t1", "environmentId": "env-vps", "projectId": "p9"}),
        ("threadHandoff.cancel", {"threadId": "t1", "turnItemId": "item-3"}),
        ("threadHandoff.cancel", {"threadId": "t1", "handoffId": "h1"}),
        ("threadHandoff.adopt", {"threadId": "t1"}),
        (
            "orchestration.dispatchCommand",
            {
                "type": "thread.group.set",
                "threadId": "t1",
                "group": {"id": "g-1", "name": "release"},
                "expectedGroup": None,
            },
        ),
        (
            "orchestration.dispatchCommand",
            {"type": "thread.group.set", "threadId": "t1", "group": None},
        ),
        (
            "peerLinks.link",
            {
                "url": "https://vps.example",
                "pairingCode": "CODE",
                "access": "auto",
                "expectedLabel": "VPS",
            },
        ),
        ("peerLinks.unlink", {"environmentId": "env-vps"}),
    ]

    shell = ThreadShell.model_validate({
        "id": "t1",
        "projectId": "p1",
        "title": "Moved",
        "group": {"id": "g-1", "name": "release"},
        "handoff": {
            "state": "departed",
            "handoffId": "h1",
            "environmentId": "env-vps",
            "label": "VPS",
            "threadId": "t7",
        },
    })
    assert shell.group == group
    assert shell.handoff is not None
    assert (shell.handoff.state, shell.handoff.thread_id) == ("departed", "t7")


async def test_socket_that_cannot_connect_raises_a_connection_error() -> None:
    with socket.socket() as probe:  # a port nothing listens on
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with pytest.raises(T3ConnectionError) as caught:
        async with RpcSocket.connect(f"ws://127.0.0.1:{port}/ws?wsTicket=secret-ticket"):
            pass
    assert "secret-ticket" not in str(caught.value)


async def test_create_thread_and_send_message_include_creation_fields() -> None:
    """#24: thread.create and message.dispatch require createdBy and creationSource."""

    async def script(connection: ServerConnection, receive: Any) -> None:
        for seq in (1, 2):
            req = await receive()
            await connection.send(
                frame(
                    _tag="Exit",
                    requestId=req["id"],
                    exit={"_tag": "Success", "value": {"sequence": seq}},
                )
            )
        await connection.wait_closed()

    async with rpc_server(script) as (url, state):
        host = url.removeprefix("ws://").removesuffix("/ws")
        async with (
            httpx2.AsyncClient(transport=_auth_transport([])) as http,
            T3NativeClient(f"http://{host}", "bearer-1", http_client=http) as t3,
        ):
            tid, seq1 = await t3.create_thread(
                "p1",
                "Fix bug",
                model_selection={"instanceId": "claudeAgent", "model": "claude-sonnet-4-5"},
                thread_id="t1",
            )
            seq2 = await t3.send_message(tid, "Hello")

    assert (tid, seq1, seq2) == ("t1", 1, 2)
    dispatches = [
        f["payload"] for f in state.received if f.get("tag") == "orchestration.dispatchCommand"
    ]
    assert dispatches[0]["type"] == "thread.create"
    assert (dispatches[0]["createdBy"], dispatches[0]["creationSource"]) == ("user", "web")
    assert dispatches[1]["type"] == "message.dispatch"
    assert (dispatches[1]["createdBy"], dispatches[1]["creationSource"]) == ("user", "web")


async def test_lone_surrogate_in_stream_and_unreadable_frame_for_request() -> None:
    """#28: half an emoji does not stall a subscription; unreadable frames fail their request."""
    half_emoji_event = {
        "kind": "event",
        "sequence": 9,
        "event": {
            "type": "turn-item.updated",
            "threadId": "t1",
            "payload": {
                "id": "turn-item:b",
                "threadId": "t1",
                "runId": "r1",
                "type": "assistant_message",
                "status": "completed",
                "text": "done \ud83c",
            },
        },
    }

    async def script(connection: ServerConnection, receive: Any) -> None:
        sub = await receive()
        rid = sub["id"]
        await connection.send(frame(_tag="Chunk", requestId=rid, values=[half_emoji_event]))
        assert (await receive()) == {"_tag": "Ack", "requestId": rid}
        await connection.send(frame(_tag="Exit", requestId=rid, exit={"_tag": "Success"}))

        call_req = await receive()
        # A malformed frame that names this requestId must fail the call instead of hanging.
        await connection.send(
            json.dumps({"_tag": "Exit", "requestId": call_req["id"], "exit": "not-a-valid-exit"})
        )
        await connection.wait_closed()

    async with rpc_server(script) as (url, _):
        host = url.removeprefix("ws://").removesuffix("/ws")
        async with (
            httpx2.AsyncClient(transport=_auth_transport([])) as http,
            T3NativeClient(f"http://{host}", "bearer-1", http_client=http) as t3,
        ):
            items = [item async for item in t3.subscribe_thread("t1")]
            with pytest.raises(T3RpcError, match="unreadable"):
                await asyncio.wait_for(t3.get_server_config(), timeout=2)

    assert len(items) == 1
    assert isinstance(items[0], ThreadEvent)
    turn_item = items[0].event.turn_item()
    assert turn_item is not None
    assert turn_item.text == "done ?"
    # Ensure scrubbed text is UTF-8 encodable (never blows up print()).
    turn_item.text.encode("utf-8")


async def test_native_models_and_auth_raise_t3_protocol_error_and_accept_forward_compat() -> None:
    """#30: nativeId=None, unknown decision/status, and T3ProtocolError wrapping without leaking."""
    from pyt3client import T3ProtocolError
    from pyt3client.native import parse_shell_stream_item, parse_stream_item

    item = parse_stream_item({
        "kind": "event",
        "sequence": 1,
        "event": {
            "type": "turn-item.updated",
            "threadId": "t1",
            "payload": {
                "id": "i1",
                "threadId": "t1",
                "type": "approval_request",
                "status": "waiting",
                "nativeItemRef": {"driver": "codex", "nativeId": None},
                "options": [{"decision": "acceptForProject", "label": "Allow in project"}],
            },
        },
    })
    assert isinstance(item, ThreadEvent)
    turn_item = item.event.turn_item()
    assert turn_item is not None
    assert turn_item.native_item_ref is not None
    assert turn_item.native_item_ref.native_id is None
    assert turn_item.options is not None
    assert turn_item.options[0].decision == "acceptForProject"

    req_event = parse_stream_item({
        "kind": "event",
        "sequence": 2,
        "event": {
            "type": "runtime-request.updated",
            "threadId": "t1",
            "payload": {"id": "req-1", "kind": "command", "status": "deferred", "decision": "once"},
        },
    })
    assert isinstance(req_event, ThreadEvent)
    rt_req = req_event.event.runtime_request()
    assert rt_req is not None
    assert (rt_req.status, rt_req.decision) == ("deferred", "once")

    with pytest.raises(T3ProtocolError):
        parse_stream_item({"kind": "snapshot"})
    with pytest.raises(T3ProtocolError):
        parse_shell_stream_item({"kind": "thread.updated"})
    bad_event = parse_stream_item({
        "kind": "event",
        "sequence": 3,
        "event": {"type": "turn-item.updated", "payload": {}},
    })
    assert isinstance(bad_event, ThreadEvent)
    with pytest.raises(T3ProtocolError):
        bad_event.event.turn_item()

    html_page = httpx2.MockTransport(lambda _req: httpx2.Response(200, html="<html>secret</html>"))
    bad_token = httpx2.MockTransport(
        lambda _req: httpx2.Response(
            200, json={"access_token": "SUPER-SECRET-TOKEN", "expires_in": "not-an-int"}
        )
    )
    async with httpx2.AsyncClient(transport=html_page) as http:
        with pytest.raises(T3ProtocolError):
            await sign_in_native("http://t3.test", "CODE", http_client=http)
        with pytest.raises(T3ProtocolError):
            await websocket_url("http://t3.test", "token", http_client=http)
    async with httpx2.AsyncClient(transport=bad_token) as http:
        with pytest.raises(T3ProtocolError) as caught:
            await sign_in_native("http://t3.test", "CODE", http_client=http)
        assert "SUPER-SECRET-TOKEN" not in str(caught.value)


async def test_unreadable_chunk_interrupts_its_stream_on_the_server() -> None:
    interrupted: list[dict[str, Any]] = []

    async def script(connection: ServerConnection, receive: Any) -> None:
        request = await receive()
        await connection.send(frame(_tag="Chunk", requestId=request["id"], values="no list"))
        interrupted.append(await receive())

    async with rpc_server(script) as (url, _), RpcSocket.connect(url) as rpc, asyncio.timeout(5):
        with pytest.raises(T3RpcError, match="unreadable"):
            async for _item in rpc.stream("s", {}):
                pass
        while not interrupted:
            await asyncio.sleep(0.01)
    assert interrupted[0]["_tag"] == "Interrupt"


async def test_another_environment_at_the_address_is_refused() -> None:
    seen: list[httpx2.Request] = []
    async with httpx2.AsyncClient(transport=_auth_transport(seen)) as http:
        t3 = T3NativeClient("http://t3.test", "token", http_client=http, environment_id="env-2")
        with pytest.raises(T3AuthError, match="expected 'env-2'"):
            await t3.__aenter__()
    assert seen == []
