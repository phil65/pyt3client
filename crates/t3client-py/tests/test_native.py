import asyncio
import gc
from typing import TYPE_CHECKING, Any

from pyt3client import (
    Subscription,
    T3AuthError,
    T3NativeClient,
    T3ProtocolError,
    T3RpcError,
    run_of,
    runtime_request_of,
    turn_item_of,
)
import pytest

from .conftest import NATIVE_TOKEN, Environment, Rpc


if TYPE_CHECKING:
    from pyt3client.models import DomainEvent, ThreadStreamItem


SNAPSHOT: Any = {"kind": "snapshot", "snapshotSequence": 7, "projection": {"thread": {"id": "t1"}}}
TURN_ITEM: Any = {
    "id": "i1",
    "threadId": "t1",
    "type": "assistant_message",
    "status": "running",
    "text": "Hel",
    "streaming": True,
    "ordinal": 3,
}
EVENT: Any = {
    "kind": "event",
    "sequence": 8,
    "event": {"type": "turn-item.updated", "threadId": "t1", "payload": TURN_ITEM},
}


def answers(result: Any) -> Any:
    """Answer every request with `result`."""

    async def script(rpc: Rpc) -> None:
        while (frame := await rpc.receive()) is not None:
            if frame["_tag"] == "Request":
                await rpc.succeed(frame, result)

    return script


async def test_a_thread_is_streamed(environment: Environment) -> None:
    newer = {"kind": "added-later", "x": 1}

    async def script(rpc: Rpc) -> None:
        request = await rpc.request()
        for value in (SNAPSHOT, EVENT, newer):
            await rpc.chunk(request, value)
            ack = await rpc.receive()
            assert ack == {"_tag": "Ack", "requestId": request["id"]}
        await rpc.succeed(request)

    environment.script = script
    async with environment.native() as t3:
        items = t3.subscribe_thread("t1", after_sequence=3, completion_marker=True)
        assert [item async for item in items] == [SNAPSHOT, EVENT, newer]
        with pytest.raises(StopAsyncIteration):
            await anext(items)
    payload = {"threadId": "t1", "afterSequence": 3, "requestCompletionMarker": True}
    assert environment.rpc_requests == [("orchestration.subscribeThread", payload)]


async def test_leaving_a_loop_ends_the_subscription(environment: Environment) -> None:
    async def script(rpc: Rpc) -> None:
        await rpc.chunk(await rpc.request(), {"kind": "snapshot", "snapshot": {}})

    environment.script = script
    async with environment.native() as t3:
        async for _ in t3.subscribe_shell(event_log_id="log"):
            break
        gc.collect()
        await asyncio.wait_for(_received(environment, "Interrupt"), 5)
    assert environment.rpc_requests[0][1] == {"eventLogId": "log"}


async def _received(environment: Environment, tag: str) -> None:
    while all(frame["_tag"] != tag for frame in environment.received):
        await asyncio.sleep(0.01)


async def test_closing_ends_a_waiting_iteration(environment: Environment) -> None:
    async def collect(items: Subscription[ThreadStreamItem]) -> list[ThreadStreamItem]:
        return [item async for item in items]

    async with environment.native() as t3:
        async with t3.subscribe_thread("t1") as items:
            waiting = asyncio.create_task(collect(items))
            await asyncio.wait_for(_received(environment, "Request"), 5)
        assert await asyncio.wait_for(waiting, 5) == []
        await asyncio.wait_for(_received(environment, "Interrupt"), 5)


async def test_an_iteration_survives_a_timeout(environment: Environment) -> None:
    async def script(rpc: Rpc) -> None:
        request = await rpc.request()
        await asyncio.sleep(0.3)
        await rpc.chunk(request, SNAPSHOT)

    environment.script = script
    async with environment.native() as t3:
        items = t3.subscribe_thread("t1")
        with pytest.raises(TimeoutError):
            await asyncio.wait_for(anext(items), 0.05)
        assert await asyncio.wait_for(anext(items), 5) == SNAPSHOT


async def test_a_failure_is_raised_with_its_cause(environment: Environment) -> None:
    async def script(rpc: Rpc) -> None:
        for _ in range(2):
            await rpc.fail(await rpc.request(), "NotFound", "no such thread")

    environment.script = script
    async with environment.native() as t3:
        with pytest.raises(T3RpcError) as error:
            await t3.dispatch({"type": "thread.stop", "threadId": "t1"})
        assert error.value.tag == "orchestration.dispatchCommand"
        assert "no such thread" in error.value.message
        assert error.value.cause["cause"][0]["error"]["_tag"] == "NotFound"
        with pytest.raises(T3RpcError):
            await anext(t3.subscribe_thread("t1"))


async def test_a_closed_socket_fails_requests(environment: Environment) -> None:
    async def script(rpc: Rpc) -> None:
        await rpc.request()
        await rpc.socket.close()

    environment.script = script
    async with environment.native() as t3:
        with pytest.raises(T3RpcError):
            await t3.get_server_config()
        with pytest.raises(T3RpcError):
            t3.subscribe_shell()


async def test_commands(environment: Environment) -> None:
    environment.script = answers({"sequence": 21})
    group: Any = {"id": "g1", "name": "release"}
    options = [{"id": "x", "value": True}]
    model: Any = {"instanceId": "claudeAgent", "model": "m", "options": options}
    async with environment.native() as t3:
        assert await t3.send_message("t1", "Hi", model_selection=model) == 21
        assert await t3.stop_thread("t1", reason="user") == 21
        assert await t3.visit_thread("t1", opened=False) == 21
        created = await t3.create_thread(
            "p1", "New", model_selection=model, thread_id="t2", group=group
        )
        assert created == ("t2", 21)
        assert await t3.respond_to_request("t1", "r1", decision="acceptForSession") == 21
        assert await t3.respond_to_request("t1", "r2", answers={"color": ["red"]}) == 21
        assert await t3.set_thread_group("t1", group) == 21
        assert await t3.set_thread_group("t1", None, expected_group=group) == 21
        assert await t3.set_thread_group("t1", group, expected_group=None) == 21
        with pytest.raises(ValueError, match="maybe"):
            await t3.respond_to_request("t1", "r1", decision="maybe")  # ty: ignore[invalid-argument-type]
        newer = {**model, "later": 1}  # A field that this version does not know
        assert await t3.send_message("t1", "Hi", model_selection=newer) == 21  # ty: ignore[invalid-argument-type]
        with pytest.raises(ValueError, match="instanceId"):
            await t3.send_message("t1", "Hi", model_selection={"model": "m"})  # ty: ignore[invalid-argument-type, missing-typed-dict-key]
    sent = [command for _, command in environment.rpc_requests]
    assert [command["type"] for command in sent] == [
        "message.dispatch",
        "thread.stop",
        "thread.visit",
        "thread.create",
        "runtime-request.respond",
        "runtime-request.respond",
        "thread.group.set",
        "thread.group.set",
        "thread.group.set",
        "message.dispatch",
    ]
    assert sent[0]["modelSelection"] == model
    assert sent[-1]["modelSelection"] == newer
    assert sent[3]["group"] == group
    assert (sent[4]["decision"], sent[5]["answers"]) == ("acceptForSession", {"color": ["red"]})
    assert "expectedGroup" not in sent[6]
    assert (sent[7]["group"], sent[7]["expectedGroup"]) == (None, group)
    assert sent[8]["expectedGroup"] is None


async def test_links_and_moves(environment: Environment) -> None:
    link = {
        "environmentId": "env-vps",
        "label": "VPS",
        "urls": ["https://vps.example"],
        "access": "auto",
        "linkedAt": "2026-12-08T00:00:00Z",
        "expiresAt": "2027-01-07T00:00:00Z",
    }
    option = {"environmentId": "env-vps", "label": "VPS", "projectId": "p9", "reason": None}
    handoff = {"state": "pending", "handoffId": "h1", "environmentId": "env-vps", "label": "VPS"}
    results = {
        "peerLinks.names": {"links": [{"environmentId": "env-vps", "label": "VPS"}]},
        "peerLinks.list": {"links": [link | {"status": "reachable"}]},
        "peerLinks.link": link,
        "peerLinks.unlink": {"removed": True, "endedThere": False},
        "threadHandoff.options": {"options": [option]},
        "threadHandoff.start": handoff,
        "threadHandoff.cancel": {},
        "threadHandoff.adopt": {},
        "custom.method": [1, 2],
    }

    async def script(rpc: Rpc) -> None:
        while (frame := await rpc.receive()) is not None:
            await rpc.succeed(frame, results[frame["tag"]])

    environment.script = script
    async with environment.native() as t3:
        assert (await t3.linked_environments())[0]["label"] == "VPS"
        assert (await t3.list_links())[0].get("status") == "reachable"
        linked = await t3.link_environment("https://vps.example", "CODE", alternate_urls=["u"])
        assert linked["environmentId"] == "env-vps"
        assert (await t3.unlink_environment("env-vps")).get("endedThere") is False
        assert (await t3.handoff_options("t1"))[0].get("projectId") == "p9"
        moved = await t3.start_handoff("t1", "env-vps", project_id="p9")
        assert moved["state"] == "pending"
        await t3.cancel_handoff("t1", handoff_id="h1")
        await t3.adopt_handoff("t1")
        assert await t3.call_raw("custom.method", {"a": 1}) == [1, 2]
    requests = dict(environment.rpc_requests)
    assert requests["peerLinks.link"] == {
        "url": "https://vps.example",
        "pairingCode": "CODE",
        "access": "approval-required",
        "alternateUrls": ["u"],
    }
    assert requests["threadHandoff.start"]["projectId"] == "p9"
    assert requests["threadHandoff.cancel"] == {"threadId": "t1", "handoffId": "h1"}


async def test_a_client_has_to_be_entered(environment: Environment) -> None:
    t3 = environment.native()
    with pytest.raises(RuntimeError, match="async with"):
        t3.subscribe_shell()
    with pytest.raises(T3AuthError):
        await T3NativeClient(environment.url, "mcp-token").__aenter__()
    with pytest.raises(T3AuthError, match="env-1"):
        await T3NativeClient(environment.url, NATIVE_TOKEN, environment_id="other").__aenter__()
    environment.script = answers({"ok": True})
    for _ in range(2):  # it can be entered again
        async with t3:
            assert await t3.get_server_config() == {"ok": True}


def test_event_payloads() -> None:
    event: DomainEvent = EVENT["event"]
    assert turn_item_of(event) == TURN_ITEM
    assert run_of(event) is None
    run = {"id": "r1", "threadId": "t1", "status": "completed"}
    assert run_of({"type": "run.created", "payload": run}) == run
    request = {"id": "q1", "kind": "command", "status": "a-newer-one"}
    assert runtime_request_of({"type": "runtime-request.updated", "payload": request}) == request
    with pytest.raises(T3ProtocolError):
        turn_item_of({"type": "turn-item.updated", "payload": {"id": "x"}})
