"""T3Client against the in-memory fake `/mcp` server from conftest."""

from typing import TYPE_CHECKING, Any

import pytest

from pyt3client import T3AuthError, T3Client, T3McpError, T3ProtocolError, T3ToolError
from pyt3client.models.tools import (
    PENDING_REQUEST,
    THREAD_LIST,
    THREAD_READ,
    PendingRequestInput,
    ThreadListInput,
    ThreadReadInput,
)

from .conftest import BASE_URL, TOKEN, FakeMcpServer, tool_failure, tool_result


if TYPE_CHECKING:
    import httpx2


THREAD_LIST_RESULT = {
    "projectId": None,
    "currentThreadId": None,
    "threads": [],
    "nextCursor": None,
    "total": 0,
}


def make_client(http_client: httpx2.AsyncClient, **kwargs: Any) -> T3Client:
    return T3Client(BASE_URL, TOKEN, http_client=http_client, **kwargs)


async def test_typed_call(fake_server: FakeMcpServer, http_client: httpx2.AsyncClient) -> None:
    fake_server.tools["t3_thread_list"] = lambda _args: tool_result(THREAD_LIST_RESULT)
    async with make_client(http_client) as t3:
        result = await t3.call(THREAD_LIST, ThreadListInput(all_projects=True, limit=5))
        assert t3.server_info == {"name": "T3 Code", "version": "test"}
    assert result.total == 0
    assert result.threads == []
    # snake_case in Python, camelCase on the wire; unset fields are not sent
    assert fake_server.calls == [("t3_thread_list", {"allProjects": True, "limit": 5})]
    assert fake_server.sessions_opened == 1


async def test_sse_responses(fake_server: FakeMcpServer, http_client: httpx2.AsyncClient) -> None:
    fake_server.sse = True
    fake_server.tools["t3_thread_list"] = lambda _args: tool_result(THREAD_LIST_RESULT)
    async with make_client(http_client) as t3:
        result = await t3.call(THREAD_LIST, ThreadListInput())
    assert result.total == 0


async def test_text_only_result(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    """Tools without an outputSchema answer with a JSON text block only."""
    fake_server.tools["t3_pending_request"] = lambda _args: tool_result(
        {"requests": []}, structured=False
    )
    async with make_client(http_client) as t3:
        result = await t3.call(PENDING_REQUEST, PendingRequestInput(action="list"))
    assert result.root == {"requests": []}


async def test_tool_refusal_raises_with_code(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    fake_server.tools["t3_thread_read"] = lambda _args: tool_failure(
        "thread_not_found", "Thread nope is no longer available."
    )
    async with make_client(http_client) as t3:
        with pytest.raises(T3ToolError) as caught:
            await t3.call(THREAD_READ, ThreadReadInput(thread_id="nope"))
    assert caught.value.code == "thread_not_found"
    assert caught.value.tool == "t3_thread_read"


async def test_unknown_tool_is_a_jsonrpc_error(http_client: httpx2.AsyncClient) -> None:
    async with make_client(http_client) as t3:
        with pytest.raises(T3McpError) as caught:
            await t3.call_raw("t3_does_not_exist")
    assert caught.value.code == -32602


async def test_result_not_matching_model(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    fake_server.tools["t3_thread_list"] = lambda _args: tool_result({"unexpected": True})
    async with make_client(http_client) as t3:
        with pytest.raises(T3ProtocolError, match="regenerate"):
            await t3.call(THREAD_LIST, ThreadListInput())


async def test_reopens_session_after_server_restart(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    fake_server.tools["t3_thread_list"] = lambda _args: tool_result(THREAD_LIST_RESULT)
    async with make_client(http_client) as t3:
        await t3.call(THREAD_LIST, ThreadListInput())
        fake_server.drop_session_once = True
        await t3.call(THREAD_LIST, ThreadListInput())
    assert fake_server.sessions_opened == 2
    assert len(fake_server.calls) == 2


async def test_rejected_token(http_client: httpx2.AsyncClient) -> None:
    async with T3Client(BASE_URL, "revoked", http_client=http_client) as t3:
        with pytest.raises(T3AuthError, match="no longer accepts"):
            await t3.call(THREAD_LIST, ThreadListInput())


async def test_mode_limit_header(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    fake_server.tools["t3_thread_list"] = lambda _args: tool_result(THREAD_LIST_RESULT)
    async with make_client(http_client, mode_limit=("approval-required", "plan")) as t3:
        await t3.call(THREAD_LIST, ThreadListInput())
    assert all(
        request.headers["t3-mode-limit"] == "approval-required/plan"
        for request in fake_server.requests
    )


async def test_no_origin_header(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    """`/mcp` refuses requests that look like they come from a browser."""
    fake_server.tools["t3_thread_list"] = lambda _args: tool_result(THREAD_LIST_RESULT)
    async with make_client(http_client) as t3:
        await t3.call(THREAD_LIST, ThreadListInput())
    assert all("origin" not in request.headers for request in fake_server.requests)


async def test_wait_for_thread_chunks_and_pins_run(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    answers = iter([
        {"threadId": "t1", "runId": "r1", "status": "running", "timedOut": True},
        {"threadId": "t1", "runId": "r1", "status": "running", "timedOut": True},
        {"threadId": "t1", "runId": "r1", "status": "completed", "timedOut": False},
    ])
    fake_server.tools["t3_thread_wait"] = lambda _args: tool_result(next(answers))
    fake_server.tools["t3_thread_read"] = lambda _args: _thread_read_result()
    async with make_client(http_client) as t3:
        result = await t3.wait_for_thread("t1")
    assert result.status == "completed"
    sent = [arguments for name, arguments in fake_server.calls if name == "t3_thread_wait"]
    assert len(sent) == 3
    # The first chunk lets the server pin the latest run; later chunks keep that run.
    assert "runId" not in sent[0]
    assert [arguments.get("runId") for arguments in sent[1:]] == ["r1", "r1"]
    assert all(arguments["timeoutMs"] <= 45_000 for arguments in sent)


async def test_wait_for_thread_until_output(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    def wait_handler(args: dict[str, Any]) -> dict[str, Any]:
        if args.get("untilOutput"):
            return tool_result({
                "threadId": "t1",
                "runId": "r1",
                "status": "completed",
                "timedOut": False,
                "output": {"ok": True},
            })
        if args.get("untilDelegatedWorkSettled"):
            return tool_result({
                "threadId": "t1",
                "runId": "r1",
                "status": "completed",
                "timedOut": True,
            })
        return tool_result({
            "threadId": "t1",
            "runId": "r1",
            "status": "completed",
            "timedOut": False,
        })

    fake_server.tools["t3_thread_wait"] = wait_handler
    async with make_client(http_client) as t3:
        result = await t3.wait_for_thread("t1", until_output=True)
    assert result.output == {"ok": True}
    assert fake_server.calls[-1][1]["untilOutput"] is True


async def test_wait_for_thread_overall_timeout(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    fake_server.tools["t3_thread_wait"] = lambda _args: tool_result({
        "threadId": "t1",
        "runId": "r1",
        "status": "running",
        "timedOut": True,
    })
    fake_server.tools["t3_thread_read"] = lambda _args: _thread_read_result()
    async with make_client(http_client) as t3:
        result = await t3.wait_for_thread("t1", run_id="r1", timeout=0)
    assert result.timed_out
    wait_calls = [args for name, args in fake_server.calls if name == "t3_thread_wait"]
    assert [args["timeoutMs"] for args in wait_calls] == [1]


async def test_list_tools_follows_pagination(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    names = [f"t3_tool_{index}" for index in range(5)]
    for name in names:
        fake_server.tools[name] = lambda _args: tool_result({})
    fake_server.tools_page_size = 2
    async with make_client(http_client) as t3:
        listed = await t3.list_tools()
    assert [tool.name for tool in listed] == names


async def test_refusal_without_failure_json_is_an_orchestration_error(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    fake_server.tools["t3_thread_list"] = lambda _args: {
        "content": [{"type": "text", "text": "Something broke"}],
        "isError": True,
    }
    async with make_client(http_client) as t3:
        with pytest.raises(T3ToolError) as caught:
            await t3.call_raw("t3_thread_list", {})
    assert (caught.value.code, caught.value.message) == ("orchestration_error", "Something broke")


async def test_plain_text_result_is_returned_unchanged(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    """A few tools answer prose rather than JSON."""
    fake_server.tools["t3_html_render"] = lambda _args: {
        "content": [{"type": "text", "text": "Rendered."}]
    }
    async with make_client(http_client) as t3:
        assert await t3.call_raw("t3_html_render", {}) == "Rendered."


@pytest.mark.parametrize(("sse", "structured"), [(False, True), (True, True), (False, False)])
async def test_mcp_result_with_lone_surrogate_is_scrubbed(sse: bool, structured: bool) -> None:
    """#28: half an emoji in an MCP response does not fail decoding or UTF-8 encoding."""
    import json

    import httpx2

    payload = {
        "projectId": "done \ud83c",
        "currentThreadId": None,
        "threads": [],
        "nextCursor": None,
        "total": 0,
    }

    def handle(request: httpx2.Request) -> httpx2.Response:
        if request.method == "DELETE":
            return httpx2.Response(200)
        body = json.loads(request.content)
        if "id" not in body:
            return httpx2.Response(202)
        if body["method"] == "initialize":
            result: dict[str, Any] = {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "serverInfo": {"name": "T3 Code", "version": "test"},
            }
        else:
            result = tool_result(payload, structured=structured)
        message = {"jsonrpc": "2.0", "id": body["id"], "result": result}
        # Node's JSON.stringify emits lone surrogates as ASCII \uXXXX escapes.
        encoded = json.dumps(message, ensure_ascii=True)
        headers = {"mcp-session-id": "s1"}
        if sse:
            return httpx2.Response(
                200,
                content=f"event: message\ndata: {encoded}\n\n".encode("ascii"),
                headers={**headers, "content-type": "text/event-stream"},
            )
        return httpx2.Response(
            200,
            content=encoded.encode("ascii"),
            headers={**headers, "content-type": "application/json"},
        )

    async with (
        httpx2.AsyncClient(transport=httpx2.MockTransport(handle)) as http,
        make_client(http) as t3,
    ):
        result = await t3.call(THREAD_LIST, ThreadListInput())
    assert result.project_id == "done ?"
    result.project_id.encode("utf-8")


def _thread_read_result(*, pending_requests: int = 0) -> dict[str, Any]:
    return tool_result({
        "thread": {
            "threadId": "t1",
            "projectId": "p1",
            "title": "t",
            "createdBy": "agent",
            "creationSource": "mcp",
            "status": "running",
            "latestRunId": "r1",
            "activeRunId": "r1",
            "providerInstanceId": "claudeAgent",
            "model": "claude-haiku-5-5",
            "runtimeMode": "auto",
            "interactionMode": "default",
            "linkedPullRequest": None,
            "titleRegeneration": None,
            "branch": None,
            "worktreePath": None,
            "parentThreadId": None,
            "relationshipToParent": None,
            "runCount": 1,
            "itemCount": 1,
            "pendingRequestCount": pending_requests,
            "archived": False,
            "settled": False,
            "settledAt": None,
            "snoozed": False,
            "snoozedUntil": None,
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
        },
        "recentRuns": [],
        "items": [],
        "nextPosition": None,
        "hasMore": False,
    })


async def test_wait_for_thread_stops_when_pending_request_blocks_run(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    """#8: a timed-out wait with pendingRequestCount > 0 returns needs_input=True."""
    fake_server.tools["t3_thread_wait"] = lambda _args: tool_result({
        "threadId": "t1",
        "runId": "r1",
        "status": "running",
        "timedOut": True,
    })
    fake_server.tools["t3_thread_read"] = lambda _args: _thread_read_result(pending_requests=1)
    async with make_client(http_client) as t3:
        result = await t3.wait_for_thread("t1", run_id="r1")
    assert result.needs_input is True
    wait_calls = [args for name, args in fake_server.calls if name == "t3_thread_wait"]
    # Initial wait slice + 1ms recheck after seeing pendingRequestCount > 0.
    assert len(wait_calls) == 2
    assert wait_calls[-1]["timeoutMs"] == 1


async def test_wait_for_thread_until_output_stops_when_run_finishes_without_output(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    """#26: until_output stops once run and delegated work are settled even without output."""
    calls = 0

    def wait_handler(args: dict[str, Any]) -> dict[str, Any]:
        nonlocal calls
        calls += 1
        assert calls <= 5, "polled forever when agent answered without typed output"
        if args.get("untilOutput"):
            return tool_result({
                "threadId": "t1",
                "runId": "r1",
                "status": "completed",
                "timedOut": True,
            })
        return tool_result({
            "threadId": "t1",
            "runId": "r1",
            "status": "completed",
            "timedOut": False,
        })

    fake_server.tools["t3_thread_wait"] = wait_handler
    fake_server.tools["t3_thread_read"] = lambda _args: _thread_read_result(pending_requests=0)
    async with make_client(http_client) as t3:
        result = await t3.wait_for_thread("t1", run_id="r1", until_output=True)
    assert result.status == "completed"
    assert not result.timed_out
    assert result.output is None


async def test_wait_for_thread_keeps_caller_run_id_across_chunks(
    fake_server: FakeMcpServer, http_client: httpx2.AsyncClient
) -> None:
    """#27: caller-supplied run_id is not overwritten by a different runId reported mid-wait."""
    answers = iter([
        {"threadId": "t1", "runId": "r-earlier", "status": "running", "timedOut": True},
        {"threadId": "t1", "runId": "r-mine", "status": "completed", "timedOut": False},
    ])
    fake_server.tools["t3_thread_wait"] = lambda _args: tool_result(next(answers))
    fake_server.tools["t3_thread_read"] = lambda _args: _thread_read_result(pending_requests=0)
    async with make_client(http_client) as t3:
        result = await t3.wait_for_thread("t1", run_id="r-mine")
    assert result.run_id == "r-mine"
    wait_calls = [args for name, args in fake_server.calls if name == "t3_thread_wait"]
    assert [c["runId"] for c in wait_calls] == ["r-mine", "r-mine"]


async def test_wait_for_thread_retries_its_first_request_within_the_timeout(
    fake_server: FakeMcpServer, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The session is open, so the server is there; the repeated wait ends with the timeout."""
    import httpx2

    monkeypatch.setattr("pyt3client.client.WAIT_RETRY_DELAY_SECONDS", 0.3)
    lost = False

    def handle(request: httpx2.Request) -> httpx2.Response:
        nonlocal lost
        if b"tools/call" in request.content and not lost:
            lost = True
            raise httpx2.RemoteProtocolError("server restarted", request=request)
        return fake_server.handle(request)

    fake_server.tools["t3_thread_wait"] = lambda _args: tool_result({
        "threadId": "t1",
        "runId": "r1",
        "status": "completed",
        "timedOut": False,
    })
    async with make_client(httpx2.AsyncClient(transport=httpx2.MockTransport(handle))) as t3:
        result = await t3.wait_for_thread("t1", timeout=1)
    assert result.status == "completed"
    assert fake_server.calls[-1][1]["timeoutMs"] <= 700


async def test_wait_for_thread_retries_transient_drop_after_answering(
    fake_server: FakeMcpServer, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#33: a connection drop or 502/503 mid-wait is retried; an unreachable host fails at once."""
    import httpx2

    import pyt3client.client as client_module

    monkeypatch.setattr(client_module, "WAIT_RETRY_DELAY_SECONDS", 0.01)
    step = 0

    def handle(request: httpx2.Request) -> httpx2.Response:
        nonlocal step
        if request.method == "POST":
            import json

            body = json.loads(request.content)
            if body.get("method") == "tools/call" and body["params"]["name"] == "t3_thread_wait":
                step += 1
                if step == 2:
                    raise httpx2.RemoteProtocolError("server restarted", request=request)
                if step == 3:
                    return httpx2.Response(503, text="restarting")
        return fake_server.handle(request)

    answers = iter([
        {"threadId": "t1", "runId": "r1", "status": "running", "timedOut": True},
        {"threadId": "t1", "runId": "r1", "status": "completed", "timedOut": False},
    ])
    fake_server.tools["t3_thread_wait"] = lambda _args: tool_result(next(answers))
    fake_server.tools["t3_thread_read"] = lambda _args: _thread_read_result(pending_requests=0)
    http = httpx2.AsyncClient(transport=httpx2.MockTransport(handle))
    async with make_client(http) as t3:
        result = await t3.wait_for_thread("t1", run_id="r1")
    assert result.status == "completed"
    assert step == 4

    # An address that has never answered still fails immediately without retrying.
    attempts = 0

    def always_refuse(request: httpx2.Request) -> httpx2.Response:
        nonlocal attempts
        attempts += 1
        raise httpx2.ConnectError("refused", request=request)

    from pyt3client import T3ConnectionError

    bad_http = httpx2.AsyncClient(transport=httpx2.MockTransport(always_refuse))
    async with make_client(bad_http) as t3:
        with pytest.raises(T3ConnectionError):
            await t3.wait_for_thread("t1", run_id="r1")
    assert attempts == 1
