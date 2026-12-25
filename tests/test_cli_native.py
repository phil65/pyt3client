"""`pyt3` commands over native RPC, against a fake `T3NativeClient`."""

import asyncio
from datetime import UTC, datetime, timedelta
import json
from typing import TYPE_CHECKING, Any, ClassVar, Self

from pydantic import SecretStr
import pytest
from typer.testing import CliRunner

from pyt3client import T3NativeCredentials, T3RpcError, credentials as store
from pyt3client.cli import app
import pyt3client.native as native_module
from pyt3client.native import (
    HandoffOption,
    LinkedEnvironment,
    PeerLink,
    PeerLinkRemoved,
    ThreadHandoff,
    parse_shell_stream_item,
    parse_stream_item,
)

from .conftest import BASE_URL


if TYPE_CHECKING:
    from collections.abc import AsyncGenerator
    from pathlib import Path

    from pyt3client.native import ShellStreamItem, ThreadStreamItem


OPTIONS = [
    {"environmentId": "env-vps", "label": "VPS", "projectId": "p9", "reason": None},
    {"environmentId": "env-mac", "label": "Laptop", "projectId": None, "reason": "offline"},
    {
        "environmentId": "env-box",
        "label": "Box",
        "projectId": None,
        "reason": None,
        "projectSelectionRequired": True,
        "projectChoices": [{"id": "p3", "title": "app", "workspaceRoot": "/srv/app"}],
    },
]


LINK = {
    "environmentId": "env-vps",
    "label": "VPS",
    "urls": ["https://vps.example"],
    "access": "auto",
    "linkedAt": "2026-12-08T00:00:00Z",
    "expiresAt": "2027-01-07T00:00:00Z",
}
PENDING = {"state": "pending", "handoffId": "h1", "environmentId": "env-vps", "label": "VPS"}


def _shell_thread(handoff: dict[str, Any] | None) -> dict[str, Any]:
    return {"id": "t1", "projectId": "p1", "title": "Fix", "handoff": handoff}


def _updated(handoff: dict[str, Any] | None) -> dict[str, Any]:
    return {
        "kind": "thread.updated",
        "sequence": 2,
        "location": "active",
        "thread": _shell_thread(handoff),
    }


DEPARTED_STREAM = [
    {"kind": "snapshot", "snapshot": {"threads": [_shell_thread(PENDING)]}},
    _updated({**PENDING, "state": "departing"}),
    _updated({**PENDING, "state": "departed", "threadId": "t7"}),
]


class FakeNativeClient:
    started: ClassVar[list[tuple[str, str, str | None]]] = []  # moves and links
    shell: ClassVar[list[dict[str, Any]]] = []
    thread: ClassVar[list[dict[str, Any]]] = []
    options: ClassVar[list[dict[str, Any]]] = []
    names_only: ClassVar[bool] = False

    @classmethod
    def from_credentials(cls, credentials: T3NativeCredentials, **_: Any) -> Self:
        assert credentials.access_token.get_secret_value() == "native-1"
        return cls()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        pass

    async def list_links(self) -> list[PeerLink]:
        if self.names_only:
            raise T3RpcError("peerLinks.list", "EnvironmentAuthorizationError: needs access:read")
        return [PeerLink.model_validate({**LINK, "status": "reachable"})]

    async def linked_environments(self) -> list[LinkedEnvironment]:
        return [LinkedEnvironment(environment_id="env-vps", label="VPS")]

    async def link_environment(self, url: str, pairing_code: str, *, access: str) -> PeerLink:
        self.started.append(("link", url, f"{pairing_code}/{access}"))
        return PeerLink.model_validate(LINK)

    async def unlink_environment(self, environment_id: str) -> PeerLinkRemoved:
        return PeerLinkRemoved(
            removed=environment_id.startswith("env-vps"), ended_there=environment_id == "env-vps"
        )

    async def handoff_options(self, thread_id: str) -> list[HandoffOption]:
        assert thread_id == "t1"
        return [HandoffOption.model_validate(o) for o in self.options]

    async def start_handoff(
        self, thread_id: str, environment_id: str, *, project_id: str | None = None
    ) -> ThreadHandoff:
        self.started.append((thread_id, environment_id, project_id))
        return ThreadHandoff(
            state="pending", handoff_id="h1", environment_id=environment_id, label="VPS"
        )

    async def subscribe_thread(
        self, thread_id: str, *, after_sequence: int | None = None
    ) -> AsyncGenerator[ThreadStreamItem]:
        assert thread_id == "t1"
        for value in self.thread:
            yield parse_stream_item(value)

    async def subscribe_shell(self) -> AsyncGenerator[ShellStreamItem]:
        for value in self.shell:
            yield parse_shell_stream_item(value)
        await asyncio.sleep(10)  # a live stream stays open


@pytest.fixture
def native(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> type[FakeNativeClient]:
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.delenv("PYT3_ENV", raising=False)
    monkeypatch.setattr(native_module, "T3NativeClient", FakeNativeClient)
    store.save_native({
        "home": T3NativeCredentials(
            base_url=BASE_URL,
            access_token=SecretStr("native-1"),
            expires_at=datetime.now(UTC) + timedelta(days=1),
            scopes=(),
        )
    })
    FakeNativeClient.started = []
    FakeNativeClient.shell = DEPARTED_STREAM
    FakeNativeClient.options = OPTIONS
    FakeNativeClient.names_only = False
    return FakeNativeClient


def test_links_lists_linked_environments(native: type[FakeNativeClient]) -> None:
    result = CliRunner().invoke(app, ["links"])
    assert result.exit_code == 0, result.output
    assert result.output == "env-vps\tVPS\treachable\tauto\thttps://vps.example\n"


def test_link_and_unlink(native: type[FakeNativeClient]) -> None:
    linked = CliRunner().invoke(app, ["link", "https://vps.example", "CODE", "--access", "auto"])
    assert linked.exit_code == 0, linked.output
    assert linked.output == "Linked VPS (env-vps), auto.\n"
    assert native.started == [("link", "https://vps.example", "CODE/auto")]
    assert CliRunner().invoke(app, ["unlink", "env-vps"]).output == "Unlinked env-vps.\n"
    assert CliRunner().invoke(app, ["unlink", "env-x"]).output == "No link to env-x.\n"
    half = CliRunner().invoke(app, ["unlink", "env-vps-old"])
    assert half.exit_code == 0
    assert "did not end the link's session" in half.output


def test_links_fall_back_to_names_without_access_read(native: type[FakeNativeClient]) -> None:
    native.names_only = True
    result = CliRunner().invoke(app, ["links"])
    assert result.exit_code == 0, result.output
    assert result.output == "env-vps\tVPS\n"


def test_move_without_machine_lists_choices(native: type[FakeNativeClient]) -> None:
    result = CliRunner().invoke(app, ["move", "t1"])
    assert result.exit_code == 0, result.output
    assert result.output.splitlines() == [
        "env-vps\tVPS",
        "env-mac\tLaptop\tunavailable: offline",
        "env-box\tBox\tneeds --project: p3 (/srv/app)",
    ]
    assert native.started == []


def test_move_by_label_and_wait_until_departed(native: type[FakeNativeClient]) -> None:
    result = CliRunner().invoke(app, ["move", "t1", "vps", "--wait"])
    assert result.exit_code == 0, result.output
    assert native.started == [("t1", "env-vps", "p9")]
    assert "[departing] VPS" in result.output
    assert result.output.endswith("Moved to VPS: thread t7.\n")


def test_move_refuses_unavailable_or_unprojected_machines(
    native: type[FakeNativeClient],
) -> None:
    offline = CliRunner().invoke(app, ["move", "t1", "Laptop"])
    assert offline.exit_code == 1
    assert "Laptop cannot take the thread: offline" in offline.output
    unknown = CliRunner().invoke(app, ["move", "t1", "nowhere"])
    assert unknown.exit_code == 1
    assert "no machine 'nowhere'" in unknown.output
    needs_project = CliRunner().invoke(app, ["move", "t1", "env-box"])
    assert needs_project.exit_code == 1
    assert "Box needs a project" in needs_project.output
    assert native.started == []
    moved = CliRunner().invoke(app, ["move", "t1", "env-box", "--project", "p3", "--json"])
    assert moved.exit_code == 0, moved.output
    assert json.loads(moved.output)["state"] == "pending"
    assert native.started == [("t1", "env-box", "p3")]


def test_json_output_is_only_json(native: type[FakeNativeClient]) -> None:
    links = CliRunner().invoke(app, ["links", "--json"])
    assert json.loads(links.output)[0]["urls"] == ["https://vps.example"]
    listed = CliRunner().invoke(app, ["move", "t1", "--json"])
    assert [o["environmentId"] for o in json.loads(listed.output)] == [
        "env-vps",
        "env-mac",
        "env-box",
    ]
    moved = CliRunner().invoke(app, ["move", "t1", "env-vps", "--wait", "--json"])
    assert moved.exit_code == 0, moved.output
    result = json.loads(moved.output)
    assert (result["state"], result["threadId"], result["outcome"]) == ("departed", "t7", "done")


def test_move_needs_an_unambiguous_machine(native: type[FakeNativeClient]) -> None:
    native.options = [
        {"environmentId": "env-1", "label": "MacBook", "projectId": "p1", "reason": None},
        {"environmentId": "env-2", "label": "macbook", "projectId": "p1", "reason": None},
    ]
    ambiguous = CliRunner().invoke(app, ["move", "t1", "MacBook"])
    assert ambiguous.exit_code == 1
    assert "names several machines; pass one environment id: env-1, env-2" in ambiguous.output
    by_id = CliRunner().invoke(app, ["move", "t1", "env-2"])
    assert by_id.exit_code == 0, by_id.output
    assert native.started == [("t1", "env-2", "p1")]


@pytest.mark.parametrize(
    ("stream", "message"),
    [
        pytest.param([_updated(PENDING), _updated(None)], "Move to VPS cancelled.", id="cancelled"),
        pytest.param(
            [{"kind": "thread.removed", "sequence": 3, "location": "active", "threadId": "t1"}],
            "Move to VPS removed.",
            id="archived",
        ),
    ],
)
def test_move_wait_ends_when_the_move_goes_away(
    native: type[FakeNativeClient], stream: list[dict[str, Any]], message: str
) -> None:
    native.shell = stream
    result = CliRunner().invoke(app, ["move", "t1", "env-vps", "--wait"])
    assert result.exit_code == 1
    assert result.output.endswith(f"{message}\n")


@pytest.mark.parametrize(
    ("last", "message"),
    [
        pytest.param(_updated(None), "Move to VPS cancelled.", id="cancelled"),
        pytest.param(
            {"kind": "thread.removed", "sequence": 3, "location": "active", "threadId": "t1"},
            "Move to VPS removed.",
            id="removed",
        ),
    ],
)
@pytest.mark.parametrize("starts_after", [1, 2])
def test_move_wait_uses_updates_from_before_the_start_response(
    native: type[FakeNativeClient],
    monkeypatch: pytest.MonkeyPatch,
    last: dict[str, Any],
    message: str,
    starts_after: int,
) -> None:
    """The server can publish the move before it answers the request that started it."""
    updates = [_updated(PENDING), last]
    sent = 0

    async def shell(self: FakeNativeClient) -> AsyncGenerator[ShellStreamItem]:
        nonlocal sent
        for value in updates:
            yield parse_shell_stream_item(value)
            sent += 1
            await asyncio.sleep(0.02)
        await asyncio.sleep(10)

    async def start(
        self: FakeNativeClient,
        thread_id: str,
        environment_id: str,
        *,
        project_id: str | None = None,
    ) -> ThreadHandoff:
        while sent < starts_after:
            await asyncio.sleep(0)
        return ThreadHandoff(
            state="pending", handoff_id="h1", environment_id=environment_id, label="VPS"
        )

    monkeypatch.setattr(FakeNativeClient, "subscribe_shell", shell)
    monkeypatch.setattr(FakeNativeClient, "start_handoff", start)
    result = CliRunner().invoke(app, ["move", "t1", "env-vps", "--wait", "--timeout", "1"])
    assert result.exit_code == 1, result.output
    assert result.output.endswith(f"{message}\n")


def test_move_wait_ignores_an_older_handoff_and_times_out(native: type[FakeNativeClient]) -> None:
    old = {**PENDING, "handoffId": "h0", "state": "failed", "lastError": "offline"}
    native.shell = [_updated(old)]
    result = CliRunner().invoke(app, ["move", "t1", "env-vps", "--wait", "--timeout", "0.2"])
    assert result.exit_code == 3
    assert "Move to VPS pending (handoff h1)." in result.output


def _assistant(text: str, *, streaming: bool) -> dict[str, Any]:
    item = {
        "id": "turn-item:a",
        "threadId": "t1",
        "runId": "r1",
        "type": "assistant_message",
        "status": "running" if streaming else "completed",
        "text": text,
        "streaming": streaming,
    }
    return {"kind": "event", "sequence": 1, "event": {"type": "turn-item.updated", "payload": item}}


def test_watch_prints_each_message_once_and_ends_its_line(native: type[FakeNativeClient]) -> None:
    """An empty first text repeated the role; a final update without new text kept the line."""
    run = {"id": "r1", "threadId": "t1", "status": "completed"}
    native.thread = [
        _assistant("", streaming=True),
        _assistant("Hel", streaming=True),
        _assistant("Hello", streaming=True),
        _assistant("Hello", streaming=False),
        {"kind": "event", "sequence": 2, "event": {"type": "run.updated", "payload": run}},
    ]
    result = CliRunner().invoke(app, ["watch", "t1"])
    assert result.exit_code == 0, result.output
    assert result.output == "[assistant] Hello\n[run r1] completed\n"


def test_watch_prints_pending_approval_from_initial_snapshot(
    native: type[FakeNativeClient],
) -> None:
    """#13: already-pending approvals in the snapshot are printed with their request id."""
    native.thread = [
        {
            "kind": "snapshot",
            "snapshotSequence": 4,
            "projection": {
                "runtimeRequests": [
                    {"id": "req-old", "kind": "command", "status": "resolved"},
                    {"id": "req-42", "kind": "command", "status": "pending"},
                    {"id": "req-tool", "kind": "dynamic_tool_call", "status": "pending"},
                ],
                "turnItems": [
                    {
                        "id": "i1",
                        "threadId": "t1",
                        "type": "approval_request",
                        "status": "waiting",
                        "requestId": "req-old",
                        "requestKind": "command",
                        "prompt": "old",
                    },
                    {
                        "id": "i2",
                        "threadId": "t1",
                        "type": "approval_request",
                        "status": "waiting",
                        "requestId": "req-42",
                        "requestKind": "command",
                        "prompt": "git push",
                    },
                ],
            },
        }
    ]
    result = CliRunner().invoke(app, ["watch", "t1"])
    assert result.exit_code == 0, result.output
    assert "[snapshot seq=4]" in result.stdout
    assert "[approval waiting] id=req-42 kind=command git push" in result.stdout
    assert "req-old" not in result.stdout
    assert "req-tool" not in result.stdout  # nothing `pyt3 approve` could answer


def test_sigint_exits_130_for_move_and_0_for_watch(
    native: type[FakeNativeClient], monkeypatch: pytest.MonkeyPatch
) -> None:
    """#18: Ctrl-C exits 0 for watch, but 130 for move and other native commands."""

    async def interrupt_move(
        self: FakeNativeClient,
        thread_id: str,
        environment_id: str,
        *,
        project_id: str | None = None,
    ) -> ThreadHandoff:
        raise KeyboardInterrupt

    async def interrupt_watch(
        self: FakeNativeClient, thread_id: str, *, after_sequence: int | None = None
    ) -> AsyncGenerator[ThreadStreamItem]:
        raise KeyboardInterrupt
        yield  # pragma: no cover

    monkeypatch.setattr(FakeNativeClient, "start_handoff", interrupt_move)
    monkeypatch.setattr(FakeNativeClient, "subscribe_thread", interrupt_watch)

    moved = CliRunner().invoke(app, ["move", "t1", "env-vps", "--wait"])
    assert moved.exit_code == 130
    assert "continues on the server" in moved.stderr

    watched = CliRunner().invoke(app, ["watch", "t1"])
    assert watched.exit_code == 0


def test_move_timeout_bounds_blocking_start_handoff_and_streams_progress(
    native: type[FakeNativeClient], monkeypatch: pytest.MonkeyPatch
) -> None:
    """#20: --timeout bounds blocking start_handoff (exit 3) and --wait shows departing progress."""

    async def slow_start(
        self: FakeNativeClient,
        thread_id: str,
        environment_id: str,
        *,
        project_id: str | None = None,
    ) -> ThreadHandoff:
        await asyncio.sleep(5)
        return ThreadHandoff(
            state="departed",
            handoff_id="h1",
            environment_id=environment_id,
            label="VPS",
            thread_id="t9",
        )

    monkeypatch.setattr(FakeNativeClient, "start_handoff", slow_start)
    native.shell = [_updated({**PENDING, "state": "departing"})]

    timed_out = CliRunner().invoke(app, ["move", "t1", "env-vps", "--wait", "--timeout", "0.15"])
    assert timed_out.exit_code == 3, timed_out.output
    assert "[departing] VPS" in timed_out.stderr
    assert "continues on the server" in timed_out.stderr

    no_wait_timeout = CliRunner().invoke(app, ["move", "t1", "env-vps", "--timeout", "0.1"])
    assert no_wait_timeout.exit_code == 3, no_wait_timeout.output
