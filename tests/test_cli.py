"""The `pyt3` CLI against the in-memory fake `/mcp` server from conftest."""

from datetime import UTC, datetime, timedelta
import json
import os
import stat
from typing import TYPE_CHECKING, Any

import httpx2
from pydantic import SecretStr
import pytest
from typer.testing import CliRunner

from pyt3client import T3NativeCredentials, credentials as store
from pyt3client.cli import app
from pyt3client.cli.app import Runtime
from pyt3client.models.auth import T3Credentials

from .conftest import BASE_URL, TOKEN, FakeMcpServer, descriptor, tool_failure, tool_result
from .test_auth import FakeOAuthServer


if TYPE_CHECKING:
    from pathlib import Path


NOW = "2026-01-01T00:00:00Z"


def credentials(*, expires_in: timedelta = timedelta(days=30)) -> T3Credentials:
    return T3Credentials(
        base_url=BASE_URL,
        environment_id="env-1",
        access_token=SecretStr(TOKEN),
        expires_at=datetime.now(UTC) + expires_in,
        scopes=("orchestration:read", "orchestration:operate"),
        access="auto",
        client_id="client-1",
    )


def project(project_id: str, root: str) -> dict[str, Any]:
    return {
        "id": project_id,
        "title": project_id,
        "workspaceRoot": root,
        "defaultModelSelection": None,
        "scripts": [],
        "createdAt": NOW,
        "updatedAt": NOW,
        "deletedAt": None,
    }


def thread_state(status: str = "completed") -> dict[str, Any]:
    return {
        "threadId": "t1",
        "projectId": "p1",
        "title": "ping",
        "createdBy": "agent",
        "creationSource": "mcp",
        "status": status,
        "latestRunId": "r1",
        "activeRunId": None,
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
        "itemCount": 2,
        "pendingRequestCount": 0,
        "archived": False,
        "settled": False,
        "settledAt": None,
        "snoozed": False,
        "snoozedUntil": None,
        "createdAt": NOW,
        "updatedAt": NOW,
    }


def item(position: int, kind: str, text: str, run_id: str = "r1") -> dict[str, Any]:
    return {
        "position": position,
        "visibility": "local",
        "sourceThreadId": "t1",
        "itemId": f"i{position}",
        "runId": run_id,
        "messageId": None,
        "createdBy": "agent",
        "creationSource": "provider",
        "type": kind,
        "status": "completed",
        "title": None,
        "text": text,
        "textTruncated": False,
        "updatedAt": NOW,
    }


def thread_read(_arguments: dict[str, Any]) -> dict[str, Any]:
    return tool_result({
        "thread": thread_state(),
        "recentRuns": [],
        "items": [item(0, "user_message", "Say PONG"), item(1, "assistant_message", "PONG")],
        "nextPosition": None,
        "hasMore": False,
    })


def launched(_arguments: dict[str, Any]) -> dict[str, Any]:
    return tool_result({
        "threadId": "t1",
        "projectId": "p1",
        "modelSelection": {"instanceId": "claudeAgent", "model": "claude-haiku-5-5"},
        "runId": "r1",
        "status": "starting",
    })


def waited(status: str, *, timed_out: bool = False) -> Any:
    return lambda _arguments: tool_result({
        "threadId": "t1",
        "runId": "r1",
        "status": status,
        "timedOut": timed_out,
    })


@pytest.fixture
def config_home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.delenv("PYT3_ENV", raising=False)
    return tmp_path


@pytest.fixture
def logged_in(config_home: Path) -> Path:
    store.save({"home": credentials()})
    return config_home


@pytest.fixture
def server(fake_server: FakeMcpServer) -> FakeMcpServer:
    fake_server.tools["t3_project_list"] = lambda _args: tool_result({
        "projects": [project("p1", "/srv/app"), project("p2", "/srv/app/packages/lib")],
        "nextCursor": None,
    })
    fake_server.tools["t3_thread_launch"] = launched
    fake_server.tools["t3_thread_read"] = thread_read
    fake_server.tools["t3_thread_wait"] = waited("completed")
    return fake_server


def invoke(server: FakeMcpServer | FakeOAuthServer, *args: str, stdin: str | None = None) -> Any:
    runtime = Runtime(transport=httpx2.MockTransport(server.handle))
    return CliRunner().invoke(app, list(args), obj=runtime, input=stdin)


@pytest.mark.parametrize("args", [("pr", "show", "--include"), ("threads", "--status")])
def test_repeatable_choices_are_known_to_typer(args: tuple[str, ...]) -> None:
    result = CliRunner().invoke(app, [*args, "bogus"])
    assert result.exit_code == 2
    assert "is not one of" in result.output  # typer's own message for choices


def test_login_saves_owner_only_credentials(config_home: Path) -> None:
    result = invoke(FakeOAuthServer(), "login", "http://t3.test", "PLAINCODE", "--access", "auto")
    assert result.exit_code == 0, result.output
    assert "Signed in to test" in result.output  # alias from the descriptor label
    path = config_home / "pyt3client" / "credentials.json"
    if os.name == "posix":  # Windows has no owner-only mode bits; ACLs apply there
        assert stat.S_IMODE(path.stat().st_mode) == 0o600
    saved = store.load()["test"]
    assert saved.access_token.get_secret_value() == "mcp-token"
    assert saved.environment_id == "env-1"


def test_envs_never_prints_tokens(logged_in: Path, server: FakeMcpServer) -> None:
    result = invoke(server, "envs", "--json")
    assert result.exit_code == 0
    listed = json.loads(result.output)
    assert listed["home"]["url"] == BASE_URL
    assert TOKEN not in result.output


def test_env_selection(
    config_home: Path, server: FakeMcpServer, monkeypatch: pytest.MonkeyPatch
) -> None:
    store.save({"home": credentials(), "work": credentials()})
    ambiguous = invoke(server, "projects")
    assert ambiguous.exit_code == 1
    assert "home, work" in ambiguous.stderr
    assert invoke(server, "--env", "work", "projects").exit_code == 0
    monkeypatch.setenv("PYT3_ENV", "home")
    assert invoke(server, "projects").exit_code == 0
    assert invoke(server, "--env", "nope", "projects").exit_code == 1


def test_expired_credentials_refused_offline(config_home: Path, server: FakeMcpServer) -> None:
    store.save({"home": credentials(expires_in=timedelta(days=-1))})
    result = invoke(server, "projects")
    assert result.exit_code == 1
    assert "expired" in result.stderr
    assert "pyt3 login" in result.stderr
    assert server.requests == []


def test_json_output(logged_in: Path, server: FakeMcpServer) -> None:
    result = invoke(server, "projects", "--json")
    assert result.exit_code == 0
    assert [entry["workspaceRoot"] for entry in json.loads(result.output)] == [
        "/srv/app",
        "/srv/app/packages/lib",
    ]


def test_start_from_stdin_waits_and_prints_reply(logged_in: Path, server: FakeMcpServer) -> None:
    result = invoke(
        server,
        "start",
        "/srv/app/packages/lib/src",
        "-",
        "--provider",
        "claudeAgent",
        "--model",
        "claude-haiku-5-5",
        "--option",
        "effort=high",
        "--option",
        "fast=true",
        "--wait",
        stdin="Say PONG\nplease",
    )
    assert result.exit_code == 0, result.output
    assert result.stdout.strip() == "PONG"
    name, arguments = next(call for call in server.calls if call[0] == "t3_thread_launch")
    assert name == "t3_thread_launch"
    # The deepest project containing the path wins; title is the first line.
    assert arguments["projectId"] == "p2"
    assert arguments["title"] == "Say PONG"
    assert arguments["message"] == "Say PONG\nplease"
    assert arguments["modelSelection"] == {
        "instanceId": "claudeAgent",
        "model": "claude-haiku-5-5",
        "options": [{"id": "effort", "value": "high"}, {"id": "fast", "value": True}],
    }


@pytest.mark.parametrize(
    ("status", "timed_out", "exit_code"),
    [
        ("completed", False, 0),
        ("failed", False, 1),
        ("cancelled", False, 1),
        ("interrupted", False, 1),
        ("waiting", False, 2),
        ("running", True, 3),
    ],
)
def test_wait_exit_codes(
    logged_in: Path, server: FakeMcpServer, status: str, timed_out: bool, exit_code: int
) -> None:
    server.tools["t3_thread_wait"] = waited(status, timed_out=timed_out)
    result = invoke(server, "wait", "t1", "--run", "r1", "--timeout", "0")
    assert result.exit_code == exit_code, result.output
    started = invoke(server, "start", "p1", "hi", "--wait", "--timeout", "0", "--json")
    assert started.exit_code == exit_code
    assert json.loads(started.stdout)["wait"]["status"] == status


def test_tool_refusal(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["t3_thread_read"] = lambda _args: tool_failure(
        "thread_not_found", "Thread nope is no longer available."
    )
    result = invoke(server, "show", "nope")
    assert result.exit_code == 1
    assert result.stderr.strip() == "error: thread_not_found: Thread nope is no longer available."


def test_revoked_token_hints_login(config_home: Path, server: FakeMcpServer) -> None:
    revoked = credentials().model_copy(update={"access_token": SecretStr("revoked")})
    store.save({"home": revoked})
    result = invoke(server, "projects")
    assert result.exit_code == 1
    assert "pyt3 login" in result.stderr


def test_unknown_project(logged_in: Path, server: FakeMcpServer) -> None:
    result = invoke(server, "start", "/elsewhere", "hi")
    assert result.exit_code == 1
    assert "no project" in result.stderr


def test_show_reads_newest_items(logged_in: Path, server: FakeMcpServer) -> None:
    result = invoke(server, "show", "t1", "--limit", "5")
    assert result.exit_code == 0
    assert "[assistant] PONG" in result.stdout
    _, arguments = next(call for call in server.calls if call[0] == "t3_thread_read")
    assert arguments["limit"] == 5
    assert arguments["beforePosition"] > 0


def test_show_without_optional_fields(logged_in: Path, server: FakeMcpServer) -> None:
    read = json.loads(thread_read({})["content"][0]["text"])
    server.tools["t3_thread_read"] = lambda _args: tool_result(
        read | {"thread": {"threadId": "t1", "title": "Fix bug"}}
    )
    shown = invoke(server, "show", "t1")
    assert shown.exit_code == 0, shown.output
    assert "Fix bug  [?]  ?/?\nt1  ?/?\n" in shown.stdout


def test_show_names_the_last_error(logged_in: Path, server: FakeMcpServer) -> None:
    read = json.loads(thread_read({})["content"][0]["text"])
    server.tools["t3_thread_read"] = lambda _args: tool_result(
        read
        | {
            "thread": thread_state("failed")
            | {"lastErrorClass": "usage_limit", "usageLimitResetAt": NOW}
        }
    )
    limited = invoke(server, "show", "t1")
    assert limited.exit_code == 0, limited.output
    assert f"error: usage_limit, resets at {NOW}\n" in limited.stdout


@pytest.mark.parametrize(
    ("flags", "strategy"),
    [
        ([], None),
        (["--local"], {"type": "root"}),
        (["--worktree", "main"], {"type": "worktree", "baseRef": "main"}),
    ],
)
def test_start_workspace(
    logged_in: Path, server: FakeMcpServer, flags: list[str], strategy: dict[str, str] | None
) -> None:
    """Without a flag the server applies the project's default for new threads."""
    result = invoke(server, "start", "p1", "hi", *flags)
    assert result.exit_code == 0, result.output
    name, arguments = server.calls[-1]
    assert name == "t3_thread_launch"
    assert arguments.get("workspaceStrategy") == strategy


@pytest.mark.parametrize("flags", [["--worktree", "main"], ["--branch", "x"]])
def test_start_local_excludes_worktree(
    logged_in: Path, server: FakeMcpServer, flags: list[str]
) -> None:
    result = invoke(server, "start", "p1", "hi", "--local", *flags)
    assert result.exit_code == 1
    assert "--local" in result.stderr
    assert not server.calls


def test_answer_collects_repeated_ids(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["t3_pending_request"] = lambda _args: tool_result(
        {"sequence": 7}, structured=False
    )
    result = invoke(server, "answer", "t1", "req-1", "color=red", "toppings=a", "toppings=b")
    assert result.exit_code == 0, result.output
    _, arguments = server.calls[-1]
    assert arguments == {
        "action": "respond",
        "threadId": "t1",
        "requestId": "req-1",
        "answers": {"color": "red", "toppings": ["a", "b"]},
    }


def test_pending_lists_questions(logged_in: Path, server: FakeMcpServer) -> None:
    def pending(arguments: dict[str, Any]) -> dict[str, Any]:
        if arguments["action"] == "list":
            return tool_result({"requestIds": ["req-1"]}, structured=False)
        question = {
            "id": "color",
            "header": "Color",
            "question": "Which color?",
            "options": [{"label": "Red", "description": "warm", "value": "red"}],
        }
        return tool_result({"requestId": "req-1", "questions": [question]}, structured=False)

    server.tools["t3_pending_request"] = pending
    result = invoke(server, "pending", "t1")
    assert result.exit_code == 0, result.output
    assert "request req-1" in result.stdout
    assert "color: Which color?" in result.stdout
    assert "- Red = red: warm" in result.stdout


def test_logout(logged_in: Path, server: FakeMcpServer) -> None:
    result = invoke(server, "logout")
    assert result.exit_code == 0
    assert "Forgot home." in result.stdout
    assert store.load() == {}


def test_logout_revokes_when_supported(logged_in: Path) -> None:
    oauth = FakeOAuthServer()
    result = invoke(oauth, "logout")
    assert result.exit_code == 0, result.output
    assert "Revoked and forgot home." in result.stdout
    assert oauth.revoked_tokens == [TOKEN]
    assert store.load() == {}


def test_wait_until_output(logged_in: Path, server: FakeMcpServer) -> None:
    def wait_handler(args: dict[str, Any]) -> dict[str, Any]:
        if args.get("untilOutput"):
            return tool_result({
                "threadId": "t1",
                "runId": "r1",
                "status": "completed",
                "timedOut": False,
                "output": {"answer": 42},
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

    server.tools["t3_thread_wait"] = wait_handler
    result = invoke(server, "wait", "t1", "--until-output", "--json")
    assert result.exit_code == 0, result.output
    assert json.loads(result.stdout)["output"] == {"answer": 42}
    _, arguments = server.calls[-1]
    assert arguments["untilOutput"] is True


@pytest.mark.parametrize(
    ("reference", "expected"),
    [
        ("c:\\src\\app\\lib", "win"),  # Windows paths compare case-insensitively
        ("C:\\src\\app", "win"),
        ("/srv/app/lib", "posix"),
        ("/src/app", None),  # A POSIX path is never inside a Windows folder
    ],
)
def test_project_paths_are_server_paths(
    logged_in: Path, server: FakeMcpServer, reference: str, expected: str | None
) -> None:
    server.tools["t3_project_list"] = lambda _args: tool_result({
        "projects": [project("win", "C:\\src\\app"), project("posix", "/srv/app")],
        "nextCursor": None,
    })
    result = invoke(server, "start", reference, "hi")
    launches = [arguments for name, arguments in server.calls if name == "t3_thread_launch"]
    if expected is None:
        assert result.exit_code == 1
        assert "no project" in result.stderr
        assert launches == []
    else:
        assert result.exit_code == 0, result.output
        assert launches[0]["projectId"] == expected


class _NativeTokenServer:
    """Answers the native token exchange: `NATIVE` is a valid pairing token."""

    def handle(self, request: httpx2.Request) -> httpx2.Response:
        if request.url.path == "/oauth/token":
            if b"subject_token=NATIVE" not in request.content:
                return httpx2.Response(400, json={"error": "invalid_grant"})
            token = {"access_token": "native-1", "expires_in": 3600, "scope": "orchestration:read"}
            return httpx2.Response(200, json=token)
        if request.url.path == "/.well-known/t3/environment":
            return httpx2.Response(200, json=descriptor())
        return httpx2.Response(404)


def test_login_native_joins_the_mcp_sign_in_and_logout_forgets_both(logged_in: Path) -> None:
    server = _NativeTokenServer()
    runtime = Runtime(transport=httpx2.MockTransport(server.handle))
    result = CliRunner().invoke(app, ["login-native", BASE_URL, "NATIVE"], obj=runtime)
    assert result.exit_code == 0, result.output
    assert "Signed in natively to home" in result.output
    saved = store.load_native()["home"]
    assert saved.access_token.get_secret_value() == "native-1"
    assert store.load()["home"].access_token.get_secret_value() == TOKEN  # Kept
    listed = json.loads(CliRunner().invoke(app, ["envs", "--json"], obj=runtime).output)
    assert listed["home"]["native"]["expired"] is False
    assert "native-1" not in json.dumps(listed)
    refused = CliRunner().invoke(app, ["login-native", BASE_URL, "USED"], obj=runtime)
    assert refused.exit_code == 1
    assert "refused" in refused.stderr
    assert CliRunner().invoke(app, ["logout", "home"], obj=runtime).exit_code == 0
    assert store.load() == {}
    assert store.load_native() == {}


def _native_credentials() -> T3NativeCredentials:
    return T3NativeCredentials(
        base_url=BASE_URL,
        access_token=SecretStr("n"),
        expires_at=datetime.now(UTC) + timedelta(days=1),
        scopes=(),
    )


@pytest.mark.parametrize("arguments", [["logout", "box"], ["--env", "box", "logout"], ["logout"]])
def test_logout_forgets_a_native_only_sign_in(config_home: Path, arguments: list[str]) -> None:
    oauth = FakeOAuthServer()
    store.save_native({"box": _native_credentials()})
    result = invoke(oauth, *arguments)
    assert result.exit_code == 0, result.output
    assert "Forgot box. The native token stays valid" in result.stdout
    assert store.load_native() == {}
    assert oauth.revoked_tokens == []  # /oauth/mcp/revoke is for MCP tokens only


def test_logout_asks_when_mcp_and_native_aliases_differ(logged_in: Path) -> None:
    store.save_native({"box": _native_credentials()})
    result = invoke(FakeOAuthServer(), "logout")
    assert result.exit_code == 1
    assert "box, home" in result.stderr
    assert set(store.load()) == {"home"}
    assert set(store.load_native()) == {"box"}


def test_logout_says_that_the_native_token_is_not_revoked(logged_in: Path) -> None:
    oauth = FakeOAuthServer()
    store.save_native({"home": _native_credentials()})
    result = invoke(oauth, "logout")
    assert result.exit_code == 0, result.output
    assert "Revoked the MCP token and forgot home. The native token stays valid" in result.stdout
    assert oauth.revoked_tokens == [TOKEN]


def test_envs_lists_native_only_sign_ins(logged_in: Path, server: FakeMcpServer) -> None:
    store.save_native({"box": _native_credentials()})
    listed = json.loads(invoke(server, "envs", "--json").stdout)
    assert list(listed) == ["box", "home"]
    assert listed["box"]["url"] == BASE_URL
    assert listed["box"]["native"]["expired"] is False
    assert "native" not in listed["home"]
    box, home = invoke(server, "envs").stdout.splitlines()
    assert box.startswith(f"box\t{BASE_URL}\t-\tuntil ")
    assert box.endswith("\t-\tnative")
    assert home.endswith("\t-")


def test_saving_mcp_sign_ins_keeps_native_ones(config_home: Path) -> None:
    store.save_native({"home": _native_credentials()})
    store.save({"home": credentials()})
    assert store.load_native()["home"].access_token.get_secret_value() == "n"


def test_tools_and_raw_call(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["custom_echo"] = lambda args: tool_result({"echo": args}, structured=False)
    listed = invoke(server, "tools", "--search", "custom")
    assert listed.exit_code == 0, listed.output
    assert "custom_echo" in listed.stdout

    schema = invoke(server, "tools", "--schema", "custom_echo")
    assert schema.exit_code == 0, schema.output
    assert json.loads(schema.stdout)["name"] == "custom_echo"

    called = invoke(server, "call", "custom_echo", '{"a": 1}', "-p", "flag=true", "-p", "name=bob")
    assert called.exit_code == 0, called.output
    assert json.loads(called.stdout) == {"echo": {"a": 1, "flag": True, "name": "bob"}}

    from_stdin = invoke(server, "call", "custom_echo", "-", stdin='{"fromStdin": 42}')
    assert from_stdin.exit_code == 0, from_stdin.output
    assert json.loads(from_stdin.stdout) == {"echo": {"fromStdin": 42}}


def test_thread_management_subcommands(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["t3_thread_configure"] = lambda _args: tool_result({"ok": True}, structured=False)
    server.tools["t3_thread_update"] = lambda args: tool_result({
        "threadId": args["threadId"],
        "action": args["action"],
        "commandId": "c1",
        "sequence": 1,
        "title": args.get("title") or "Auto Title",
        "titleRegeneration": None,
        "linkedPullRequest": None,
        "updatedAt": NOW,
    })
    server.tools["t3_thread_organize"] = lambda _args: tool_result({"ok": True}, structured=False)
    server.tools["t3_queue"] = lambda _args: tool_result({"items": []}, structured=False)
    server.tools["t3_thread_transfer"] = lambda _args: tool_result(
        {"threadId": "t2"}, structured=False
    )

    cfg = invoke(
        server,
        "thread",
        "configure",
        "t1",
        "--provider",
        "claudeAgent",
        "--model",
        "claude-sonnet-4-5",
    )
    assert cfg.exit_code == 0, cfg.output
    assert server.calls[-1] == (
        "t3_thread_configure",
        {
            "threadId": "t1",
            "modelSelection": {"instanceId": "claudeAgent", "model": "claude-sonnet-4-5"},
        },
    )

    renamed = invoke(server, "thread", "rename", "t1", "Better title")
    assert renamed.exit_code == 0, renamed.output
    assert "Better title" in renamed.stdout

    org = invoke(server, "thread", "organize", "t1", "archive")
    assert org.exit_code == 0, org.output
    assert server.calls[-1] == ("t3_thread_organize", {"threadId": "t1", "action": "archive"})

    queued = invoke(server, "thread", "queue", "t1", "list")
    assert queued.exit_code == 0, queued.output
    assert json.loads(queued.stdout) == {"items": []}

    forked = invoke(server, "thread", "transfer", "t1", "fork", "--title", "Forked")
    assert forked.exit_code == 0, forked.output
    assert server.calls[-1] == (
        "t3_thread_transfer",
        {"threadId": "t1", "action": "fork", "title": "Forked"},
    )


def test_thread_group_force_stop_and_queue_reorder(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["t3_thread_group"] = lambda _args: tool_result({"sequence": 4})
    server.tools["t3_thread_force_stop"] = lambda _args: tool_result({
        "outcome": "shared",
        "sharedWithThreadIds": ["t9"],
    })
    server.tools["t3_queue"] = lambda _args: tool_result({"ok": True}, structured=False)

    grouped = invoke(server, "thread", "group", "t1", "--name", "release", "--id", "g-1")
    assert grouped.exit_code == 0, grouped.output
    assert server.calls[-1] == (
        "t3_thread_group",
        {"threadId": "t1", "action": "group", "group": {"id": "g-1", "name": "release"}},
    )
    fresh = invoke(server, "thread", "group", "t1", "--name", "new")
    assert fresh.exit_code == 0, fresh.output
    assert server.calls[-1][1]["group"]["id"]  # a new UUID
    ungrouped = invoke(server, "thread", "group", "t1", "--ungroup")
    assert ungrouped.exit_code == 0, ungrouped.output
    assert server.calls[-1] == ("t3_thread_group", {"threadId": "t1", "action": "ungroup"})
    both = invoke(server, "thread", "group", "t1", "--ungroup", "--name", "x")
    assert both.exit_code == 1
    assert "--ungroup" in both.output
    blank_id = invoke(server, "thread", "group", "t1", "--name", "x", "--id", "")
    assert blank_id.exit_code == 1
    assert "is not a group id" in blank_id.output
    blank_name = invoke(server, "thread", "group", "t1", "--name", " ")
    assert blank_name.exit_code == 1
    assert "non-empty --name" in blank_name.output

    stopped = invoke(server, "thread", "force-stop", "t1", "r1")
    assert stopped.exit_code == 0, stopped.output
    assert stopped.stdout == "shared (process shared with t9)\n"
    assert server.calls[-1] == ("t3_thread_force_stop", {"threadId": "t1", "runId": "r1"})

    to_end = invoke(server, "thread", "queue", "t1", "reorder", "--run", "q1")
    assert to_end.exit_code == 0, to_end.output
    assert server.calls[-1] == (
        "t3_queue",
        {"threadId": "t1", "action": "reorder", "queuedRunId": "q1", "beforeRunId": None},
    )

    server.tools["t3_queue"] = lambda _args: tool_result({"delivery": "steered"}, structured=False)
    promoted = invoke(server, "thread", "queue", "t1", "promote_to_steer", "--run", "q1")
    assert promoted.exit_code == 0, promoted.output
    assert json.loads(promoted.stdout) == {"delivery": "steered"}
    assert server.calls[-1] == (
        "t3_queue",
        {"threadId": "t1", "action": "promote_to_steer", "queuedRunId": "q1"},
    )


def test_project_subcommands(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["t3_project_read"] = lambda args: tool_result(project(args["projectId"], "/srv/a"))
    server.tools["t3_project_create"] = lambda args: tool_result(
        project("p3", args.get("workspaceRoot") or "/srv/new") | {"title": args["title"]}
    )
    server.tools["t3_project_update"] = lambda args: tool_result(
        project(args["projectId"], "/srv/app") | {"title": args.get("title") or "p1"}
    )
    server.tools["t3_project_delete"] = lambda args: tool_result(
        project(args["projectId"], "/srv/app")
    )
    server.tools["t3_project_clone"] = lambda args: tool_result({
        "cwd": args["destinationPath"],
        "remoteUrl": args.get("remoteUrl") or "https://example.com/repo.git",
        "repository": None,
    })
    server.tools["t3_worktree_list"] = lambda _args: tool_result({
        "isAtRepositoryRoot": True,
        "refs": [
            {
                "name": "main",
                "current": True,
                "isDefault": True,
                "worktreePath": "/srv/app",
            }
        ],
        "isRepo": True,
        "hasPrimaryRemote": True,
        "nextCursor": None,
        "totalCount": 1,
    })

    shown = invoke(server, "project", "show", "p1")
    assert shown.exit_code == 0, shown.output
    assert "/srv/a" in shown.stdout

    created = invoke(server, "project", "create", "Demo", "/srv/demo", "--create-dir")
    assert created.exit_code == 0, created.output
    assert "Demo" in created.stdout
    assert server.calls[-1][1]["createWorkspaceRootIfMissing"] is True

    updated = invoke(server, "project", "update", "p1", "--title", "Renamed", "--pin")
    assert updated.exit_code == 0, updated.output
    assert server.calls[-1][1]["pinned"] is True

    deleted = invoke(server, "project", "delete", "p1", "--force")
    assert deleted.exit_code == 0, deleted.output
    assert server.calls[-1][1]["force"] is True

    cloned = invoke(server, "project", "clone", "/srv/cloned", "--url", "https://git.test/a/b.git")
    assert cloned.exit_code == 0, cloned.output
    assert "/srv/cloned" in cloned.stdout

    wts = invoke(server, "project", "worktrees")
    assert wts.exit_code == 0, wts.output
    assert "* main" in wts.stdout


def test_env_and_mcp_subcommands(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["t3_environment_read"] = lambda _args: tool_result({
        "environmentId": "env-1",
        "label": "box",
        "serverVersion": "0.1.15",
        "platform": {"os": "linux", "arch": "x64", "machine": "laptop"},
        "preferences": {
            "defaultThreadEnvMode": "local",
            "backgroundActivity": {"profile": "balanced"},
            "sourceControlWritingStyle": {
                "mode": "default",
                "followChangeRequestTemplates": True,
                "customInstructions": "",
                "truncated": False,
            },
        },
        "machine": {
            "pressure": {"cpu": "none", "memory": "none", "io": "none", "disk": "none"},
            "cpuCount": 8,
            "cpuUsedPercent": 12.5,
            "memoryAvailableGb": 16,
            "memoryTotalGb": 32,
            "diskFreeGb": 100,
        },
    })
    server.tools["t3_mcp_servers_read"] = lambda _args: tool_result({
        "servers": {"docs": {"url": "https://docs.example/mcp"}}
    })
    server.tools["t3_mcp_server_update"] = lambda args: tool_result({
        "servers": {} if args["server"] is None else {args["name"]: args["server"]}
    })

    info = invoke(server, "env", "info")
    assert info.exit_code == 0, info.output
    assert "box" in info.stdout
    assert "pressure: cpu=none" in info.stdout

    listed = invoke(server, "mcp", "list")
    assert listed.exit_code == 0, listed.output
    assert "docs" in listed.stdout

    added = invoke(server, "mcp", "set", "local", "--command", "npx", "--arg", "server")
    assert added.exit_code == 0, added.output
    assert server.calls[-1][1]["server"] == {"command": "npx", "args": ["server"]}

    removed = invoke(server, "mcp", "remove", "local")
    assert removed.exit_code == 0, removed.output
    assert server.calls[-1][1]["server"] is None


def test_env_theme_inspect_and_conflicts(logged_in: Path, server: FakeMcpServer) -> None:
    theme_def = {
        "version": 1,
        "name": "My Custom",
        "appearance": "dark",
        "canvas": "#111111",
        "accent": "#ff00aa",
        "css": "body { color: red; }",
    }
    server.tools["t3_theme_read"] = lambda args: tool_result({
        "current": "default",
        "sidebarRowLayout": {},
        "builtIn": ["default", "nord"],
        "published": [
            {"id": "my-custom", "name": "My Custom", "hasCss": True, "hasBackground": False}
        ],
        "theme": theme_def if args.get("themeId") == "my-custom" else None,
        "themesDir": "/tmp/themes",
        "guide": "Theme guide",
    })

    summary = invoke(server, "env", "theme")
    assert summary.exit_code == 0, summary.output
    assert "current:  default" in summary.stdout
    assert "built-in: default, nord" in summary.stdout
    assert "custom:   my-custom" in summary.stdout

    inspected = invoke(server, "env", "theme", "--inspect", "my-custom")
    assert inspected.exit_code == 0, inspected.output
    assert server.calls[-1] == ("t3_theme_read", {"themeId": "my-custom"})
    parsed = json.loads(inspected.stdout)
    assert parsed["name"] == "My Custom"
    assert parsed["accent"] == "#ff00aa"
    assert parsed["css"] == "body { color: red; }"

    inspected_json = invoke(server, "env", "theme", "--inspect", "my-custom", "--json")
    assert inspected_json.exit_code == 0, inspected_json.output
    assert json.loads(inspected_json.stdout)["theme"]["name"] == "My Custom"

    missing = invoke(server, "env", "theme", "--inspect", "unknown")
    assert missing.exit_code == 1
    assert "unknown" in missing.stderr

    server.calls.clear()
    for conflict in (["--set", "default"], ["--appearance", "dark"]):
        bad = invoke(server, "env", "theme", "--inspect", "my-custom", *conflict)
        assert bad.exit_code == 1
        assert "--inspect" in bad.stderr
    assert not server.calls


def test_schedule_and_workflow_subcommands(logged_in: Path, server: FakeMcpServer) -> None:
    task = {
        "scheduledTaskId": "st-1",
        "title": "Nightly",
        "prompt": "Check CI",
        "enabled": True,
        "projectId": "p1",
        "boundThreadId": None,
        "freshSession": False,
        "schedule": {"type": "interval", "everyMs": 3600000},
        "nextRunAt": NOW,
        "lastRunStatus": "never",
    }
    server.tools["list_scheduled_tasks"] = lambda _args: tool_result({"tasks": [task]})
    server.tools["schedule_task"] = lambda _args: tool_result(task)
    server.tools["run_scheduled_task_now"] = lambda _args: tool_result({
        "taskId": "st-1",
        "threadId": "t1",
        "link": None,
        "lastRunStatus": "running",
        "lastRunError": None,
        "runCount": 1,
        "nextRunAt": NOW,
    })
    server.tools["delete_scheduled_task"] = lambda _args: tool_result({
        "scheduledTaskId": "st-1",
        "deleted": True,
    })
    wf_run = {
        "runId": "wf-1",
        "workflow": "deploy",
        "version": 1,
        "title": "Deploy",
        "status": "running",
        "detail": None,
        "result": None,
        "pauses": 0,
        "retired": False,
        "resumesAt": None,
        "parentRunId": None,
        "parentStep": None,
        "startedAt": NOW,
        "updatedAt": NOW,
        "endedAt": None,
    }
    server.tools["t3_workflow"] = lambda args: tool_result(
        {"runs": [wf_run]} if args["action"] == "list" else {"run": wf_run, "steps": []}
    )

    listed = invoke(server, "schedule", "list").stdout
    assert "Nightly" in listed
    assert "Check CI" not in listed
    assert "Check CI" in invoke(server, "schedule", "list", "--id", "st-1").stdout
    created = invoke(server, "schedule", "create", "p1", "Check CI", "--every", "3600")
    assert created.exit_code == 0, created.output
    assert server.calls[-1][1]["schedule"] == {"type": "interval", "everyMs": 3600000}
    assert invoke(server, "schedule", "run", "st-1").exit_code == 0
    assert invoke(server, "schedule", "delete", "st-1").exit_code == 0

    wf_list = invoke(server, "workflow", "list")
    assert wf_list.exit_code == 0, wf_list.output
    assert "wf-1" in wf_list.stdout
    assert (
        invoke(
            server, "workflow", "start", "deploy", "--key", "k1", "--input", '{"env": "prod"}'
        ).exit_code
        == 0
    )
    assert server.calls[-1][1]["input"] == {"env": "prod"}
    assert server.calls[-1][1]["idempotencyKey"] == "k1"


def test_pr_ci_and_issue_subcommands(logged_in: Path, server: FakeMcpServer) -> None:
    server.tools["pull_request_list"] = lambda _args: tool_result({
        "pullRequests": [
            {
                "host": "github.com",
                "repository": "o/r",
                "number": 7,
                "url": "https://github.com/o/r/pull/7",
                "title": "Fix bug",
                "state": "open",
                "isDraft": False,
                "author": "alice",
                "headBranch": "fix",
                "baseBranch": "main",
                "reviewDecision": "approved",
                "checksState": "passing",
                "updatedAt": NOW,
            }
        ],
        "truncated": False,
        "nextCursor": None,
    })
    server.tools["pull_request_read"] = lambda _args: tool_result({
        "host": "github.com",
        "repository": "o/r",
        "number": 7,
        "url": "https://github.com/o/r/pull/7",
        "title": "Fix bug",
        "state": "open",
        "isDraft": False,
        "visibility": "public",
        "author": "alice",
        "headBranch": "fix",
        "baseBranch": "main",
        "headSha": "abc123",
        "mergeability": "mergeable",
        "behindBy": 0,
        "autoMergeEnabled": False,
        "checks": {
            "total": 1,
            "passed": 1,
            "failed": [],
            "pending": 0,
            "skipped": 0,
            "failingNames": [],
            "pendingNames": [],
        },
        "unresolvedThreads": 0,
    })
    server.tools["ci_logs"] = lambda _args: tool_result({
        "host": "github.com",
        "repository": "o/r",
        "number": 7,
        "url": "https://github.com/o/r/pull/7",
        "checks": [
            {
                "name": "pytest",
                "url": None,
                "log": "FAILED test_x",
                "truncated": False,
                "detail": None,
            }
        ],
    })
    server.tools["list_issues"] = lambda _args: tool_result({
        "issues": [
            {
                "projectId": "p1",
                "tracker": "github",
                "host": "github.com",
                "scope": "o/r",
                "key": "42",
                "url": "https://github.com/o/r/issues/42",
                "displayKey": "#42",
                "title": "Crash on start",
                "state": {"name": "open", "category": "open"},
                "author": "bob",
                "assignees": [],
                "labels": [],
                "updatedAt": NOW,
                "commentCount": 0,
            }
        ],
        "nextCursors": {},
        "errors": [],
    })

    prs = invoke(server, "pr", "list")
    assert prs.exit_code == 0, prs.output
    assert "#7" in prs.stdout

    pr = invoke(server, "pr", "show", "7", "--include", "checks")
    assert pr.exit_code == 0, pr.output
    assert "abc123" in pr.stdout
    assert server.calls[-1][1]["include"] == ["checks"]

    logs = invoke(server, "ci", "logs", "--number", "7")
    assert logs.exit_code == 0, logs.output
    assert "FAILED test_x" in logs.stdout

    issues = invoke(server, "issue", "list")
    assert issues.exit_code == 0, issues.output
    assert "#42" in issues.stdout


def test_start_with_output_schema(logged_in: Path, server: FakeMcpServer) -> None:
    result = invoke(
        server,
        "start",
        "p1",
        "Return JSON",
        "--output-schema",
        '{"type": "object", "properties": {"ok": {"type": "boolean"}}}',
    )
    assert result.exit_code == 0, result.output
    _, arguments = next(call for call in server.calls if call[0] == "t3_thread_launch")
    assert arguments["outputSchema"] == {
        "type": "object",
        "properties": {"ok": {"type": "boolean"}},
    }


def test_unknown_project_id_inside_checkout_does_not_resolve_to_cwd(
    logged_in: Path, server: FakeMcpServer, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#9: mistyped ids don't resolve to cwd; `..` is normalized; delete/update need root."""
    checkout = tmp_path / "repo"
    sub = checkout / "sub"
    sub.mkdir(parents=True)
    monkeypatch.chdir(checkout)

    server.tools["t3_project_list"] = lambda _args: tool_result({
        "projects": [project("p1", str(checkout)), project("p2", "/srv/app")],
        "nextCursor": None,
    })
    server.tools["t3_project_delete"] = lambda args: tool_result(
        project(args["projectId"], str(checkout))
    )
    server.tools["t3_project_update"] = lambda args: tool_result(
        project(args["projectId"], str(checkout))
    )

    # Typo / stale id inside a project checkout must fail, NOT delete or launch in cwd.
    deleted_typo = invoke(server, "project", "delete", "p-typo", "--force")
    assert deleted_typo.exit_code == 1
    assert "no project" in deleted_typo.stderr
    assert not any(name == "t3_project_delete" for name, _ in server.calls)

    started_typo = invoke(server, "start", "p-stale", "hi")
    assert started_typo.exit_code == 1
    assert not any(name == "t3_thread_launch" for name, _ in server.calls)

    # Explicit relative path `.` or existing subfolder still works for `start`.
    started_dot = invoke(server, "start", ".", "hi")
    assert started_dot.exit_code == 0, started_dot.output
    assert server.calls[-1][1]["projectId"] == "p1"

    # Absolute path with `..` escaping `/srv/app` must NOT match `/srv/app`.
    escaped = invoke(server, "start", "/srv/app/../other", "hi")
    assert escaped.exit_code == 1
    assert "no project" in escaped.stderr

    # `project delete` and `project update` require exact id or workspace root, not a subfolder.
    delete_sub = invoke(server, "project", "delete", str(sub), "--force")
    assert delete_sub.exit_code == 1
    update_sub = invoke(server, "project", "update", str(sub), "--title", "x")
    assert update_sub.exit_code == 1
    # Exact workspace root is accepted.
    delete_root = invoke(server, "project", "delete", str(checkout), "--force")
    assert delete_root.exit_code == 0, delete_root.output


def test_project_clone_uses_long_read_timeout_and_accepts_override(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#12: project clone uses a long read timeout by default and supports --timeout."""
    server.tools["t3_project_clone"] = lambda args: tool_result({
        "cwd": args["destinationPath"],
        "remoteUrl": args.get("remoteUrl") or "https://example.com/repo.git",
        "repository": None,
    })
    res = invoke(server, "project", "clone", "/srv/cloned", "--url", "https://git.test/a/b.git")
    assert res.exit_code == 0, res.output
    clone_req = server.requests[-2]  # last request is DELETE /mcp
    timeout = clone_req.extensions["timeout"]
    assert timeout["read"] == 3600.0
    assert timeout["connect"] == 60.0

    custom = invoke(
        server,
        "project",
        "clone",
        "/srv/cloned",
        "--url",
        "https://git.test/a/b.git",
        "--timeout",
        "900",
    )
    assert custom.exit_code == 0, custom.output
    custom_req = server.requests[-2]
    assert custom_req.extensions["timeout"]["read"] == 900.0


def test_wait_exits_2_when_pending_request_blocks_running_run(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#8: exit code 2 is returned when pendingRequestCount > 0 even while status is running."""
    server.tools["t3_thread_wait"] = waited("running", timed_out=True)
    server.tools["t3_thread_read"] = lambda _args: tool_result({
        "thread": thread_state("running") | {"pendingRequestCount": 1},
        "recentRuns": [],
        "items": [],
        "nextPosition": None,
        "hasMore": False,
    })
    res = invoke(server, "wait", "t1", "--timeout", "0.1")
    assert res.exit_code == 2, res.output
    started = invoke(server, "start", "p1", "hi", "--wait", "--timeout", "0.1", "--json")
    assert started.exit_code == 2, started.output
    assert json.loads(started.stdout)["reply"] is None


def test_send_wait_does_not_print_earlier_reply_on_failure_or_timeout(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#15: send --wait must not return an earlier run's reply when the new run fails/times out."""
    server.tools["t3_thread_send"] = lambda _args: tool_result({
        "threadId": "t1",
        "messageId": "m2",
        "runId": "r2",
        "status": "starting",
        "delivery": "started",
    })
    server.tools["t3_thread_wait"] = lambda _args: tool_result({
        "threadId": "t1",
        "runId": "r2",
        "status": "failed",
        "timedOut": False,
    })
    server.tools["t3_thread_read"] = lambda _args: tool_result({
        "thread": thread_state("failed"),
        "recentRuns": [],
        "items": [item(0, "assistant_message", "OLD ANSWER", run_id="r1")],
        "nextPosition": None,
        "hasMore": False,
    })
    res = invoke(server, "send", "t1", "new question", "--wait")
    assert res.exit_code == 1
    assert "OLD ANSWER" not in res.stdout
    as_json = invoke(server, "send", "t1", "new question", "--wait", "--json")
    assert as_json.exit_code == 1
    assert json.loads(as_json.stdout)["reply"] is None


def test_long_messages_are_fetched_in_full_for_wait_and_show(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#25: truncated assistant/user messages follow nextTextOffset to full length."""
    full_text = "A" * 500 + "B" * 700

    def read_long(arguments: dict[str, Any]) -> dict[str, Any]:
        if arguments.get("itemId") == "i1":
            offset = arguments.get("textOffset", 0)
            chunk = full_text[offset : offset + 400]
            next_off = offset + len(chunk)
            truncated = next_off < len(full_text)
            return tool_result({
                "thread": thread_state(),
                "recentRuns": [],
                "items": [
                    item(1, "assistant_message", chunk)
                    | {
                        "textTruncated": truncated,
                        "nextTextOffset": next_off if truncated else None,
                    }
                ],
                "nextPosition": None,
                "hasMore": False,
            })
        return tool_result({
            "thread": thread_state(),
            "recentRuns": [],
            "items": [
                item(1, "assistant_message", full_text[:500])
                | {"textTruncated": True, "nextTextOffset": 500}
            ],
            "nextPosition": None,
            "hasMore": False,
            "note": "Text was cut off.",
        })

    server.tools["t3_thread_read"] = read_long
    waited_res = invoke(server, "start", "p1", "hi", "--wait")
    assert waited_res.exit_code == 0, waited_res.output
    assert waited_res.stdout.strip() == full_text

    shown = invoke(server, "show", "t1")
    assert shown.exit_code == 0, shown.output
    assert f"[assistant] {full_text}" in shown.stdout
    assert " …" not in shown.stdout
    assert shown.stderr == ""


def test_wait_with_output_schema_exits_1_when_completed_without_output(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#26: --wait --output-schema prints reply, reports missing output on stderr, and exits 1."""
    server.tools["t3_thread_wait"] = lambda _args: tool_result({
        "threadId": "t1",
        "runId": "r1",
        "status": "completed",
        "timedOut": False,
    })
    res = invoke(
        server,
        "start",
        "p1",
        "Count TODOs",
        "--wait",
        "--output-schema",
        '{"type": "object"}',
    )
    assert res.exit_code == 1, res.output
    assert "PONG" in res.stdout
    assert "completed without the requested output" in res.stderr


def test_threads_follows_pagination_and_accepts_limit_above_100(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#29: `pyt3 threads` follows nextCursor across byte-capped pages and allows --limit > 100."""
    all_rows = [
        thread_state("idle") | {"threadId": f"t{i}", "title": f"Thread {i}"} for i in range(130)
    ]

    def list_paged(args: dict[str, Any]) -> dict[str, Any]:
        # Simulate the server's 30 KB byte cap (~32 rows per page) regardless of limit.
        assert args["limit"] <= 100
        start = args.get("cursor") or 0
        page_size = min(args["limit"], 32)
        chunk = all_rows[start : start + page_size]
        next_cursor = start + len(chunk) if start + len(chunk) < len(all_rows) else None
        return tool_result({
            "projectId": None,
            "currentThreadId": None,
            "threads": chunk,
            "nextCursor": next_cursor,
            "total": len(all_rows),
        })

    server.tools["t3_thread_list"] = list_paged

    default_res = invoke(server, "threads")
    assert default_res.exit_code == 0, default_res.output
    assert len(default_res.stdout.splitlines()) == 50
    assert "80 more" in default_res.stderr

    all_res = invoke(server, "threads", "--limit", "200", "--json")
    assert all_res.exit_code == 0, all_res.output
    parsed = json.loads(all_res.stdout)
    assert len(parsed["threads"]) == 130
    assert parsed["nextCursor"] is None


def test_pending_mentions_non_question_pending_requests(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#13: when no questions are pending but pendingRequestCount > 0, hint at approvals."""
    server.tools["t3_pending_request"] = lambda _args: tool_result(
        {"requestIds": []}, structured=False
    )
    server.tools["t3_thread_read"] = lambda _args: tool_result({
        "thread": thread_state("running") | {"pendingRequestCount": 1},
        "recentRuns": [],
        "items": [],
        "nextPosition": None,
        "hasMore": False,
    })
    res = invoke(server, "pending", "t1")
    assert res.exit_code == 0, res.output
    assert "approval" in res.stdout.lower()
    assert "pyt3 watch" in res.stdout


def test_workflow_signal_and_start_key_validation(logged_in: Path, server: FakeMcpServer) -> None:
    """#11: workflow signal uses runId+wait or workflow+channel (--value); start needs --key."""
    server.tools["t3_workflow"] = lambda _args: tool_result({"delivery": "delivered"})

    # start without --key must fail before calling server
    no_key = invoke(server, "workflow", "start", "deploy")
    assert no_key.exit_code != 0
    assert not any(name == "t3_workflow" for name, _ in server.calls)

    # signal by RUN_ID WAIT sends `wait`, not `channel`
    by_run = invoke(server, "workflow", "signal", "wf-1", "approval", "--value", '{"ok": true}')
    assert by_run.exit_code == 0, by_run.output
    assert server.calls[-1] == (
        "t3_workflow",
        {"action": "signal", "runId": "wf-1", "wait": "approval", "value": {"ok": True}},
    )

    # signal by --workflow and --channel
    by_channel = invoke(
        server,
        "workflow",
        "signal",
        "--workflow",
        "deploy",
        "--channel",
        "release",
        "--value",
        '"v1"',
    )
    assert by_channel.exit_code == 0, by_channel.output
    assert server.calls[-1] == (
        "t3_workflow",
        {"action": "signal", "workflow": "deploy", "channel": "release", "value": "v1"},
    )

    # mixed addressing or missing --value is rejected
    mixed = invoke(
        server,
        "workflow",
        "signal",
        "wf-1",
        "approval",
        "--workflow",
        "deploy",
        "--channel",
        "release",
        "--value",
        "true",
    )
    assert mixed.exit_code != 0
    missing_val = invoke(server, "workflow", "signal", "wf-1", "approval")
    assert missing_val.exit_code != 0


def test_mcp_set_validates_keys_disabled_and_flag_combinations(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#16: mcp set applies --disabled on JSON, rejects unknown keys and conflicting flags."""
    server.tools["t3_mcp_server_update"] = lambda args: tool_result({
        "servers": {} if args["server"] is None else {args["name"]: args["server"]}
    })

    # --disabled applies on top of JSON spec
    res = invoke(server, "mcp", "set", "docs", '{"command": "npx"}', "--disabled")
    assert res.exit_code == 0, res.output
    assert server.calls[-1][1]["server"] == {"command": "npx", "enabled": False}

    # unknown keys like "disabled" or "cwd" are rejected
    bad_key = invoke(server, "mcp", "set", "docs", '{"command": "npx", "disabled": true}')
    assert bad_key.exit_code == 1
    assert "disabled" in bad_key.stderr

    # conflicting flags with JSON or --url + --command are rejected
    conflict_json = invoke(
        server, "mcp", "set", "docs", '{"command": "npx"}', "--url", "https://example.com"
    )
    assert conflict_json.exit_code == 1
    conflict_flags = invoke(
        server, "mcp", "set", "docs", "--url", "https://example.com", "--command", "npx"
    )
    assert conflict_flags.exit_code == 1


def test_invalid_values_report_clean_error_not_traceback(
    logged_in: Path, server: FakeMcpServer
) -> None:
    """#17: out-of-range options and pydantic ValidationError never show a Python traceback."""
    for args in (
        ("schedule", "create", "p1", "check", "--every", "30"),
        ("schedule", "create", "p1", "check", "--at", "09:00", "--weekday", "7"),
        ("mcp", "set", "docs", '{"command": "npx", "args": "not-a-list"}'),
        ("start", "p1", "x" * 120_001),
    ):
        res = invoke(server, *args)
        assert res.exit_code != 0
        assert res.exception is None or isinstance(res.exception, SystemExit)


def test_threads_search_and_workflow_filters(logged_in: Path, server: FakeMcpServer) -> None:
    """#19: refuse --search with unsupported flags; filter workflow list and questions in CLI."""
    for flag in (("--status", "failed"), ("--archived",), ("--all",)):
        bad = invoke(server, "threads", "--search", "foo", *flag)
        assert bad.exit_code == 1
        assert "--search" in bad.stderr

    wf_a = {
        "runId": "wf-1",
        "workflow": "deploy",
        "version": 1,
        "title": "Deploy",
        "status": "running",
        "detail": None,
        "result": None,
        "pauses": 0,
        "retired": False,
        "resumesAt": None,
        "parentRunId": None,
        "parentStep": None,
        "startedAt": NOW,
        "updatedAt": NOW,
        "endedAt": None,
    }
    wf_b = wf_a | {"runId": "wf-2", "workflow": "triage", "title": "Triage"}
    q1 = {"runId": "wf-1", "name": "approve", "request": {}, "askedAt": NOW, "thread": None}
    q2 = {"runId": "wf-2", "name": "confirm", "request": {}, "askedAt": NOW, "thread": None}
    server.tools["t3_workflow"] = lambda args: tool_result(
        {"runs": [wf_a, wf_b]} if args["action"] == "list" else {"questions": [q1, q2]}
    )

    listed = invoke(server, "workflow", "list", "--workflow", "deploy", "--json")
    assert listed.exit_code == 0, listed.output
    assert [r["runId"] for r in json.loads(listed.stdout)["runs"]] == ["wf-1"]

    questions = invoke(server, "workflow", "questions", "--run", "wf-2", "--json")
    assert questions.exit_code == 0, questions.output
    assert [q["runId"] for q in json.loads(questions.stdout)["questions"]] == ["wf-2"]


def test_piped_cp1252_streams_reconfigure_to_utf8(
    logged_in: Path, server: FakeMcpServer, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#31: non-tty cp1252 streams are switched to UTF-8 so emoji output and UTF-8 stdin work."""
    import io
    import sys

    from pyt3client.cli.app import _ensure_utf8_streams

    in_buf = io.BytesIO("Prüfe das 🚀".encode())
    out_buf = io.BytesIO()
    err_buf = io.BytesIO()
    fake_in = io.TextIOWrapper(in_buf, encoding="cp1252")
    fake_out = io.TextIOWrapper(out_buf, encoding="cp1252", newline="\n")
    fake_err = io.TextIOWrapper(err_buf, encoding="cp1252")
    monkeypatch.setattr(sys, "stdin", fake_in)
    monkeypatch.setattr(sys, "stdout", fake_out)
    monkeypatch.setattr(sys, "stderr", fake_err)

    _ensure_utf8_streams()

    assert fake_in.read() == "Prüfe das 🚀"
    fake_out.write("Done ✅ → 🚀\n")
    fake_out.flush()
    assert out_buf.getvalue().decode("utf-8") == "Done ✅ → 🚀\n"


def test_login_and_login_native_do_not_silently_overwrite_other_environment(
    config_home: Path,
) -> None:
    """#14: two servers with the same label keep separate aliases and don't mix MCP/native."""

    class _MultiEnvServer:
        def __init__(self) -> None:
            self.servers = {
                "a.test": FakeOAuthServer(
                    base_url="http://a.test", environment_id="env-a", label="box"
                ),
                "b.test": FakeOAuthServer(
                    base_url="http://b.test", environment_id="env-b", label="box"
                ),
                "b-alt.test": FakeOAuthServer(
                    base_url="http://b-alt.test", environment_id="env-b", label="box"
                ),
                "c.test": FakeOAuthServer(
                    base_url="http://c.test", environment_id="env-c", label="box"
                ),
            }

        def handle(self, request: httpx2.Request) -> httpx2.Response:
            oauth = self.servers[request.url.host]
            if request.url.path == "/oauth/token":
                return httpx2.Response(
                    200,
                    json={
                        "access_token": f"native-{oauth.environment_id}",
                        "expires_in": 3600,
                        "scope": "orchestration:read",
                    },
                )
            return oauth.handle(request)

    multi = _MultiEnvServer()
    runtime = Runtime(transport=httpx2.MockTransport(multi.handle))

    # Sign in to server A -> gets alias "box"
    r1 = CliRunner().invoke(app, ["login", "http://a.test", "PLAINCODE"], obj=runtime)
    assert r1.exit_code == 0, r1.output
    assert "Signed in to box " in r1.stdout

    # Sign in to server B (same label "box", different environmentId) -> must NOT overwrite "box"
    r2 = CliRunner().invoke(app, ["login", "http://b.test", "PLAINCODE"], obj=runtime)
    assert r2.exit_code == 0, r2.output
    assert "Signed in to box-2 " in r2.stdout
    saved = store.load()
    assert saved["box"].environment_id == "env-a"
    assert saved["box-2"].environment_id == "env-b"

    # Re-signing in to server A updates "box" in place
    r3 = CliRunner().invoke(app, ["login", "http://a.test", "PLAINCODE"], obj=runtime)
    assert r3.exit_code == 0, r3.output
    assert "Signed in to box " in r3.stdout
    assert set(store.load()) == {"box", "box-2"}

    # login-native for server B via a different URL still matches "box-2" by environment_id
    rn_b = CliRunner().invoke(app, ["login-native", "http://b-alt.test", "TOK"], obj=runtime)
    assert rn_b.exit_code == 0, rn_b.output
    assert "Signed in natively to box-2 " in rn_b.stdout
    assert store.load_native()["box-2"].environment_id == "env-b"

    # login-native for server C (same label "box", no MCP sign-in) must NOT land on "box"
    rn_c = CliRunner().invoke(app, ["login-native", "http://c.test", "TOK"], obj=runtime)
    assert rn_c.exit_code == 0, rn_c.output
    assert "Signed in natively to box-3 " in rn_c.stdout
    assert "box" not in store.load_native()
    assert store.load_native()["box-3"].environment_id == "env-c"

    # Explicit --name on a different environment warns on stderr about replacing
    r_overwrite = CliRunner().invoke(
        app, ["login", "http://c.test", "PLAINCODE", "--name", "box"], obj=runtime
    )
    assert r_overwrite.exit_code == 0, r_overwrite.output
    assert "replaced" in r_overwrite.stderr.lower()
    assert store.load()["box"].environment_id == "env-c"


def test_login_without_name_keeps_named_and_other_sign_ins(config_home: Path) -> None:
    def login(host: str, *options: str) -> str:
        url = f"http://{host}.test"
        oauth = FakeOAuthServer(base_url=url, environment_id=f"env-{host}", label="box")
        runtime = Runtime(transport=httpx2.MockTransport(oauth.handle))
        result = CliRunner().invoke(
            app, ["login", url, "PLAINCODE", "--json", *options], obj=runtime
        )
        assert result.exit_code == 0, result.output
        alias: str = json.loads(result.stdout)["alias"]
        return alias

    # A second sign-in for the same environment, with less access.
    assert login("a", "--name", "a-readonly", "--access", "read-only") == "a-readonly"
    assert login("a") == "box"
    assert login("a") == "box"
    assert store.load()["a-readonly"].access == "read-only"

    # An older version could save the native token of b under the alias of a.
    store.update_native(
        "box",
        T3NativeCredentials(
            base_url="http://b.test",
            access_token=SecretStr("native-b"),
            expires_at=datetime.now(UTC) + timedelta(days=1),
            scopes=(),
        ),
    )
    assert login("b") == "box-2"
    assert store.load()["box"].environment_id == "env-a"


def test_another_environment_at_the_address_is_refused(
    logged_in: Path, server: FakeMcpServer
) -> None:
    server.environment_id = "env-other"
    result = invoke(server, "projects")
    assert result.exit_code == 1
    assert "env-other" in result.stderr
    assert server.requests == []
