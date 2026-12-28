import asyncio
import itertools
import math
import time
from typing import Any

from aiohttp import web
from pyt3client import (
    T3AuthError,
    T3Client,
    T3ConnectionError,
    T3Credentials,
    T3Error,
    T3HttpError,
    T3McpError,
    T3ProtocolError,
    T3ToolError,
    ToolSpec,
)
from pyt3client.tools import (
    ALL_TOOLS,
    PENDING_REQUEST,
    PROJECT_LIST,
    QUEUE,
    THREAD_LAUNCH,
    THREAD_SEND,
    THREAD_WAIT,
)
import pytest

from .conftest import EXPIRES, TOKEN, Environment, tool_failure, tool_result, tool_text


PROJECT: dict[str, Any] = {
    "id": "p1",
    "title": "app",
    "workspaceRoot": "/srv/app",
    "defaultModelSelection": None,
    "scripts": [],
    "createdAt": "2026-01-01T00:00:00Z",
    "updatedAt": "2026-01-01T00:00:00Z",
    "deletedAt": None,
}


async def test_a_typed_call(environment: Environment) -> None:
    project = PROJECT | {"addedByANewerServer": {"x": [1, 2.5]}}
    environment.tools["t3_project_list"] = lambda _: tool_result({
        "projects": [project],
        "nextCursor": None,
    })
    async with environment.client() as t3:
        assert t3.server_info is None
        page = await t3.call(PROJECT_LIST, {"limit": 5})
        assert t3.server_info == {"name": "T3 Code", "version": "test"}
        await t3.call(PROJECT_LIST)
    assert page == {"projects": [project], "nextCursor": None}
    assert environment.calls == [("t3_project_list", {"limit": 5}), ("t3_project_list", {})]
    assert environment.sessions == 1


async def test_inputs_are_checked_before_sending(environment: Environment) -> None:
    async with environment.client() as t3:
        with pytest.raises(ValueError, match="limt"):
            await t3.call(PROJECT_LIST, {"limt": 5})  # ty: ignore[invalid-argument-type]
        with pytest.raises(ValueError, match="title"):
            await t3.call(THREAD_LAUNCH, {"message": "x"})  # ty: ignore[invalid-argument-type]
        with pytest.raises(ValueError, match="title"):
            await t3.call(THREAD_LAUNCH)
        with pytest.raises(ValueError, match="mode"):
            await t3.call(THREAD_SEND, {"threadId": "t", "message": "m", "mode": "x"})  # ty: ignore[invalid-argument-type]
        with pytest.raises(ValueError, match="message"):
            await t3.call(THREAD_LAUNCH, {"title": "x", "message": "x" * 120_001})
    assert environment.sessions == 0


@pytest.mark.parametrize("tool", ALL_TOOLS, ids=lambda tool: tool.name)
async def test_every_tool_is_known_to_the_extension(tool: ToolSpec[Any, Any]) -> None:
    """Else its inputs would go unchecked."""
    with pytest.raises(ValueError, match="noSuchField"):
        await T3Client("http://127.0.0.1:1", TOKEN).call(tool, {"noSuchField": 1})


async def test_an_explicit_null_is_sent(environment: Environment) -> None:
    environment.tools["t3_queue"] = lambda _: tool_text('{"ok": true}')
    async with environment.client() as t3:
        result = await t3.call(
            QUEUE, {"action": "reorder", "queuedRunId": "q", "beforeRunId": None}
        )
    assert result == {"ok": True}
    assert environment.calls[0][1]["beforeRunId"] is None


async def test_a_tool_of_a_newer_server(environment: Environment) -> None:
    environment.tools["new_tool"] = lambda arguments: tool_result({"echo": arguments})
    environment.tools["prose"] = lambda _: tool_text("Done.")
    new_tool: ToolSpec[dict[str, int], dict[str, Any]] = ToolSpec("new_tool")
    async with environment.client() as t3:
        assert await t3.call(new_tool, {"a": 1}) == {"echo": {"a": 1}}
        assert await t3.call_raw("prose") == "Done."
        assert [tool["name"] for tool in await t3.list_tools()] == ["new_tool", "prose"]


async def test_a_result_of_another_shape_raises(environment: Environment) -> None:
    environment.tools["t3_project_list"] = lambda _: tool_result({"projects": [{"id": 1}]})
    async with environment.client() as t3:
        with pytest.raises(T3ProtocolError, match=r"projects\[0\]"):
            await t3.call(PROJECT_LIST)


async def test_errors_carry_their_details(environment: Environment) -> None:
    environment.tools["t3_pending_request"] = lambda _: tool_failure("thread_not_found", "Gone.")
    async with environment.client() as t3:
        with pytest.raises(T3ToolError) as refused:
            await t3.call(PENDING_REQUEST, {"action": "list"})
        assert (refused.value.tool, refused.value.code) == (
            "t3_pending_request",
            "thread_not_found",
        )
        assert refused.value.message == "Gone."

        with pytest.raises(T3McpError) as rejected:
            await t3.call_raw("nope")
        assert (rejected.value.method, rejected.value.code) == ("tools/call", -32602)
        assert "nope" in rejected.value.message

        environment.intercept = lambda _: web.Response(status=500, text="boom")
        with pytest.raises(T3HttpError) as failed:
            await t3.call_raw("nope")
        assert (failed.value.status, failed.value.body) == (500, "boom")
    environment.intercept = lambda _: None
    with pytest.raises(T3AuthError):
        await T3Client(environment.url, "revoked").call_raw("nope")
    for error in (T3ToolError, T3McpError, T3HttpError, T3AuthError):
        assert issubclass(error, T3Error)


async def test_a_lost_session_is_renewed(environment: Environment) -> None:
    environment.tools["t3_queue"] = lambda _: tool_text("{}")
    async with environment.client() as t3:
        await t3.call(QUEUE, {"action": "list"})
        environment.sessions += 1  # the server restarted
        await t3.call(QUEUE, {"action": "list"})
    assert len(environment.calls) == 2
    assert environment.sessions == 3


async def test_the_mode_limit_is_sent(environment: Environment) -> None:
    environment.tools["t3_queue"] = lambda _: tool_text("{}")
    limit = ("approval-required", "plan")
    async with T3Client(environment.url, TOKEN, mode_limit=limit) as t3:
        await t3.call(QUEUE, {"action": "list"})
    assert {headers["t3-mode-limit"] for headers in environment.headers} == {
        "approval-required/plan"
    }


async def test_the_token_only_goes_to_its_environment(environment: Environment) -> None:
    credentials = T3Credentials(
        base_url=environment.url,
        environment_id="env-other",
        access_token=TOKEN,
        expires_at=EXPIRES,
        scopes=[],
        access="auto",
        client_id="c",
    )
    async with T3Client.from_credentials(credentials) as t3:
        with pytest.raises(T3AuthError, match="env-1"):
            await t3.list_tools()
    assert environment.headers == []


async def test_waiting_for_a_run(environment: Environment) -> None:
    turns = itertools.chain([True], itertools.repeat(False))
    environment.tools["t3_thread_wait"] = lambda _: tool_result({
        "threadId": "t1",
        "runId": "r1",
        "status": "running" if (timed_out := next(turns)) else "completed",
        "timedOut": timed_out,
    })
    environment.tools["t3_thread_read"] = lambda _: tool_result({
        "thread": {"threadId": "t1", "title": "x", "pendingRequestCount": 0},
        "recentRuns": [],
        "items": [],
        "nextPosition": None,
        "hasMore": False,
    })
    async with environment.client() as t3:
        done = await t3.wait_for_thread("t1", run_id="r1", timeout=60)
    assert (done["status"], done["timedOut"], done["needsInput"]) == ("completed", False, False)
    waits = [arguments for name, arguments in environment.calls if name == THREAD_WAIT.name]
    assert [wait["runId"] for wait in waits] == ["r1", "r1"]


async def test_timeouts_and_cancellation(environment: Environment) -> None:
    environment.tools["t3_queue"] = lambda _: tool_text("{}")
    async with T3Client(environment.url, TOKEN) as t3:
        await t3.call(QUEUE, {"action": "list"})
        environment.delay = 5
        started = time.monotonic()
        with pytest.raises(T3ConnectionError):
            await t3.call(QUEUE, {"action": "list"}, timeout=0.2)
        with pytest.raises(TimeoutError):
            async with asyncio.timeout(0.2):
                await t3.call(QUEUE, {"action": "list"})
    assert time.monotonic() - started < 3


async def test_what_is_no_json_is_refused(environment: Environment) -> None:
    environment.tools["echo"] = tool_result
    cycle: list[Any] = []
    cycle.append(cycle)
    async with environment.client() as t3:
        for value in (math.nan, math.inf, 2**64, cycle):
            with pytest.raises((ValueError, OverflowError)):
                await t3.call_raw("echo", {"value": value})
        for value in ({1: 2}, {1, 2}, b"x", object()):
            with pytest.raises(TypeError):
                await t3.call_raw("echo", {"value": value})
        fine = {"a": (1, -(2**63), 2**64 - 1, 1.5, True, None), "ü": {"🚀": "\n"}}
        assert await t3.call_raw("echo", fine) == fine | {"a": list(fine["a"])}
    assert len(environment.calls) == 1


def test_a_call_needs_a_running_loop() -> None:
    with pytest.raises(RuntimeError, match="event loop"):
        T3Client("http://127.0.0.1:1", TOKEN).list_tools()  # ty: ignore[unused-coroutine]


def test_seconds_are_checked() -> None:
    for timeout in (-1.0, math.nan, math.inf):
        with pytest.raises(ValueError, match="seconds"):
            T3Client("http://127.0.0.1:1", TOKEN, timeout=timeout)
