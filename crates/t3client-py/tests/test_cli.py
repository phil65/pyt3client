"""The `pyt3` script. The commands themselves are tested in `crates/t3client-cli`."""

import subprocess
import sys

import pyt3client
import pytest


@pytest.mark.parametrize(
    ("arguments", "code", "output"),
    [
        (["--version"], 0, f"pyt3 {pyt3client.__version__}"),
        (["envs"], 0, ""),
        (["projects"], 1, "error: "),
        (["no-such-command"], 2, "no-such-command"),
    ],
)
def test_the_exit_code_is_passed_on(
    tmp_path, monkeypatch, arguments: list[str], code: int, output: str
) -> None:
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    command = [sys.executable, "-m", "pyt3client", *arguments]
    run = subprocess.run(command, capture_output=True, text=True, check=False)
    assert run.returncode == code, run
    assert output in run.stdout + run.stderr
