"""`pyt3` commands over native RPC, against a fake `T3NativeClient`."""

from datetime import UTC, datetime, timedelta
import json
from typing import TYPE_CHECKING, Any, ClassVar, Self

from pydantic import SecretStr
import pytest
from typer.testing import CliRunner

from pyt3client import T3NativeCredentials, credentials as store
from pyt3client.cli import app
import pyt3client.native as native_module
from pyt3client.native import (
    HandoffOption,
    LinkedEnvironment,
    ShellSnapshot,
    ShellThreadUpdated,
    ThreadHandoff,
)

from .conftest import BASE_URL


if TYPE_CHECKING:
    from collections.abc import AsyncIterator
    from pathlib import Path

    from pyt3client.native import ShellStreamItem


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


def _shell_thread(handoff: dict[str, Any]) -> dict[str, Any]:
    return {"id": "t1", "projectId": "p1", "title": "Fix", "handoff": handoff}


class FakeNativeClient:
    started: ClassVar[list[tuple[str, str, str | None]]] = []

    @classmethod
    def from_credentials(cls, credentials: T3NativeCredentials, **_: Any) -> Self:
        assert credentials.access_token.get_secret_value() == "native-1"
        return cls()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        pass

    async def linked_environments(self) -> list[LinkedEnvironment]:
        return [LinkedEnvironment(environment_id="env-vps", label="VPS")]

    async def handoff_options(self, thread_id: str) -> list[HandoffOption]:
        assert thread_id == "t1"
        return [HandoffOption.model_validate(o) for o in OPTIONS]

    async def start_handoff(
        self, thread_id: str, environment_id: str, *, project_id: str | None = None
    ) -> ThreadHandoff:
        self.started.append((thread_id, environment_id, project_id))
        return ThreadHandoff(
            state="pending", handoff_id="h1", environment_id=environment_id, label="VPS"
        )

    async def subscribe_shell(self) -> AsyncIterator[ShellStreamItem]:
        pending = {
            "state": "pending",
            "handoffId": "h1",
            "environmentId": "env-vps",
            "label": "VPS",
        }
        yield ShellSnapshot.model_validate({
            "kind": "snapshot",
            "snapshot": {"threads": [_shell_thread(pending)]},
        })
        for state in ("departing", "departed"):
            handoff = {**pending, "state": state}
            if state == "departed":
                handoff["threadId"] = "t7"
            yield ShellThreadUpdated.model_validate({
                "kind": "thread.updated",
                "sequence": 2,
                "location": "active",
                "thread": _shell_thread(handoff),
            })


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
    return FakeNativeClient


def test_links_lists_linked_environments(native: type[FakeNativeClient]) -> None:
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
