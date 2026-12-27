"""Check the library and `t3b` against a real T3 Code server, which this starts and stops.

    python3 -I tools/live.py T3 [--port 39731]

`T3` is the program of an unpacked release (`t3-<version>-linux-x64.tar.gz`); see AGENTS.md. The server gets a new home,
data folder and project, and an agent without a model (`tools/echo_agent.py`), so nothing of yours is touched.
Needs `build/live` and `build/t3b`.
"""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request

ROOT = Path(__file__).resolve().parent.parent
# Labs settings, without which the server leaves tools out, and the agent.
SETTINGS = {
    "threadGroupsEnabled": True, "workflowsEnabled": True, "guestSharingEnabled": True, "reviewGuidesEnabled": True, "agentFeedback": {"mode": "on-request"},
    "providerInstances": {"claudeAgent": {"driver": "acpRegistry", "enabled": True, "config": {"source": "local", "agentId": "echo", "commandPath": str(ROOT / "tools/echo_agent.py")}}},
}


def main() -> int:
    t3 = str(Path(sys.argv[1]).resolve())
    port = int(sys.argv[sys.argv.index("--port") + 1]) if "--port" in sys.argv else 39731
    url = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="t3b-live-", ignore_cleanup_errors=True) as tmp:
        home, base, project = Path(tmp, "home"), Path(tmp, "base"), Path(tmp, "project")
        # Nothing of the caller's environment: with ANTHROPIC_* or CLAUDE* in it an agent could run on that account.
        env = {"PATH": os.environ["PATH"], "HOME": str(home), "XDG_CONFIG_HOME": str(home / "config"), "LANG": "C.UTF-8"}
        for folder in (home, base / "userdata", project):
            folder.mkdir(parents=True)
        (base / "userdata/settings.json").write_text(json.dumps(SETTINGS))
        for args in (["init", "-q"], ["remote", "add", "origin", "https://github.com/example/example.git"],
                     ["-c", "user.name=x", "-c", "user.email=x@example.invalid", "commit", "-q", "--allow-empty", "-m", "x"]):
            subprocess.run(["git", "-C", str(project), *args], check=True, env=env)

        def code() -> str:
            made = subprocess.run([t3, "auth", "pairing", "create", "--base-dir", str(base), "--ttl", "10m", "--json"], check=True, env=env, capture_output=True, text=True)
            return json.loads(made.stdout)["credential"]

        def t3b(*args: str, want: int = 0) -> str:
            r = subprocess.run([ROOT / "build/t3b", *args], env=env, capture_output=True, text=True, timeout=120)
            assert r.returncode == want, f"t3b {args[0]}: exit {r.returncode}, not {want}: {r.stdout}{r.stderr}"
            return r.stdout

        with (Path(tmp) / "log").open("w") as log:
            server = subprocess.Popen([t3, "serve", "--base-dir", str(base), "--port", str(port), "--host", "127.0.0.1", "--no-browser"], env=env, cwd=home, stdout=log, stderr=log, start_new_session=True)
            try:
                for _ in range(120):
                    try:
                        urllib.request.urlopen(f"{url}/.well-known/t3/environment", timeout=2).read()
                        break
                    except OSError:
                        assert server.poll() is None, "the server ended: " + Path(log.name).read_text()[-500:]
                        time.sleep(0.5)
                live = env | {"T3_URL": url, "T3_PAIRING_CODE": code(), "T3_PAIRING_TOKEN": code(), "T3_PROJECT": str(project)}
                if subprocess.run([ROOT / "build/live"], env=live, timeout=600).returncode:
                    return 1

                t3b("login", url, code(), "--access", "full-access", "--name", "live")
                t3b("login-native", url, code(), "--name", "live")
                t3b("project", "create", "Live", str(project))
                start = ["start", str(project), "--provider", "claudeAgent", "--model", "fake-haiku", "--mode", "approval-required"]
                assert t3b(*start, "Say the word HELLO", "--wait", "--timeout", "60") == "HELLO\n"
                thread = t3b(*start, "APPROVE this").strip()
                t3b("wait", thread, "--timeout", "60", want=2)
                watch = subprocess.Popen([ROOT / "build/t3b", "watch", thread], env=env, stdout=subprocess.PIPE, text=True)
                line = next(x for x in watch.stdout if x.startswith("[approval waiting]"))
                t3b("approve", thread, line.split("id=")[1].split()[0])
                t3b("wait", thread, "--timeout", "60")
                assert any(x == "[assistant] ALLOWED\n" for x in iter(watch.stdout.readline, ""))
                watch.send_signal(signal.SIGINT)
                assert watch.wait(10) == 0
                assert "[assistant] ALLOWED" in t3b("show", thread)
                t3b("wait", t3b(*start, "SLOW").strip(), "--timeout", "1", want=3)
                assert "Revoked" in t3b("logout")
                print("ok: t3b", file=sys.stderr)
                return 0
            finally:
                os.killpg(server.pid, signal.SIGTERM)
                try:
                    server.wait(20)
                except subprocess.TimeoutExpired:
                    os.killpg(server.pid, signal.SIGKILL)


if __name__ == "__main__":
    raise SystemExit(main())
