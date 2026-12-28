"""End-to-end against a real T3 Code server; skipped unless `T3_URL` is set.

As in `crates/t3client/tests/integration.rs`: an isolated server (see AGENTS.md) with a fake agent
as `claudeAgent`, and a code for each sign-in in `T3_PAIRING_CODE` and `T3_NATIVE_TOKEN`.
"""

import asyncio
import os
from typing import TYPE_CHECKING, Any

from pyt3client import (
    T3Client,
    T3NativeClient,
    T3ToolError,
    fetch_descriptor,
    pair,
    revoke,
    sign_in_native,
    turn_item_of,
)
from pyt3client.tools import (
    ALL_TOOLS,
    ORCHESTRATOR_CAPABILITIES,
    PROJECT_CREATE,
    PROJECT_DELETE,
    THREAD_LAUNCH,
    THREAD_LIST,
    THREAD_READ,
    THREAD_SEND,
    ModelSelection,
)
import pytest


if TYPE_CHECKING:
    from collections.abc import AsyncIterator
    from pathlib import Path


URL = os.environ.get("T3_URL", "")
pytestmark = pytest.mark.skipif(not URL, reason="T3_URL is not set")


@pytest.fixture
async def t3() -> AsyncIterator[T3Client]:
    credentials = await pair(URL, os.environ["T3_PAIRING_CODE"], access="full-access")
    async with T3Client.from_credentials(credentials) as client:
        yield client
    assert await revoke(URL, credentials.access_token)


async def ask(t3: T3Client, thread_id: str, message: str) -> str:
    """Send `message` and return the agent's answer."""
    sent = await t3.call(THREAD_SEND, {"threadId": thread_id, "message": message})
    done = await t3.wait_for_thread(thread_id, run_id=sent["runId"], timeout=60)
    assert done["status"] == "completed"
    read = await t3.call(THREAD_READ, {"threadId": thread_id, "view": "messages"})
    last = read["items"][-1]
    assert last["runId"] == sent["runId"]
    return last.get("text") or ""


async def test_a_thread_over_both_surfaces(t3: T3Client, tmp_path: Path) -> None:
    descriptor = await fetch_descriptor(URL)
    assert (await t3.descriptor())["environmentId"] == descriptor["environmentId"]
    offered = {tool["name"] for tool in await t3.list_tools()}
    assert {tool.name for tool in ALL_TOOLS} <= offered
    with pytest.raises(T3ToolError) as error:
        await t3.call(THREAD_READ, {"threadId": "nope"})
    assert error.value.code == "thread_not_found"

    providers = (await t3.call(ORCHESTRATOR_CAPABILITIES))["providers"]
    agent = next(p for p in providers if p["providerInstanceId"] == "claudeAgent")
    model: ModelSelection = {"instanceId": "claudeAgent", "model": agent["models"][0]["id"]}
    project = await t3.call(
        PROJECT_CREATE, {"title": "python bindings", "workspaceRoot": str(tmp_path)}
    )
    try:
        launched = await t3.call(
            THREAD_LAUNCH,
            {
                "projectId": project["id"],
                "title": "bindings",
                "message": "Reply with exactly the word PONG",
                "modelSelection": model,
                "runtimeMode": "approval-required",
                "workspaceStrategy": {"type": "root"},
            },
        )
        thread_id = launched["threadId"]
        done = await t3.wait_for_thread(thread_id, run_id=launched.get("runId"), timeout=60)
        assert (done["status"], done["needsInput"]) == ("completed", False)
        listed = await t3.call(THREAD_LIST, {"projectId": project["id"]})
        assert [thread["threadId"] for thread in listed["threads"]] == [thread_id]
        assert await ask(t3, thread_id, "Reply with exactly the word AGAIN") == "AGAIN"
        await approve_over_native(thread_id)
    finally:
        await t3.call(PROJECT_DELETE, {"projectId": project["id"], "force": True})


async def approve_over_native(thread_id: str) -> None:
    credentials = await sign_in_native(URL, os.environ["T3_NATIVE_TOKEN"])
    async with T3NativeClient.from_credentials(credentials) as native, asyncio.timeout(60):
        kinds: list[str] = []
        final: Any = None
        async for item in native.subscribe_thread(thread_id):
            kinds.append(item["kind"])
            if item["kind"] == "snapshot":
                await native.send_message(thread_id, "APPROVE please")
                continue
            turn = turn_item_of(item["event"]) if item["kind"] == "event" else None
            if turn is None:
                continue
            if turn["type"] == "approval_request" and turn["status"] == "waiting":
                request_id = turn.get("requestId")
                assert request_id
                await native.respond_to_request(thread_id, request_id, decision="accept")
            is_reply = turn["type"] == "assistant_message" and not turn.get("streaming")
            if is_reply and "ANSWERED" in (turn.get("text") or ""):
                final = turn
                break
        assert kinds[0] == "snapshot"
        assert "allow" in (final.get("text") or "")
