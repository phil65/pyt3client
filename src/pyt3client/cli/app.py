"""The `pyt3` command: drive a (possibly remote) T3 Code environment from a shell.

T3 Code's own `t3` CLI only works on the machine that runs the server (it
reads the local data directory). `pyt3` signs in to any environment's `/mcp`
once (`pyt3 login`) and then works from anywhere that can reach it.

Exit codes follow upstream `t3 thread ... --wait`: 0 when the run completed,
1 when it failed, was cancelled or interrupted (or on any error), 2 when the
agent waits for an answer or approval, and 3 when `--timeout` ran out first.
"""

from contextlib import suppress
import io
import sys
from typing import Annotated

import typer

from pyt3client.cli import auth, automation, env, forge, projects, threads, tools
from pyt3client.cli._common import Runtime


def _ensure_utf8_streams() -> None:
    """Use UTF-8 on non-interactive streams so piped emoji/Unicode works on Windows <3.15."""
    for stream in (sys.stdin, sys.stdout, sys.stderr):
        if isinstance(stream, io.TextIOWrapper) and not stream.isatty():
            with suppress(AttributeError, OSError, ValueError):
                stream.reconfigure(encoding="utf-8", errors="replace")


app = typer.Typer(
    name="pyt3",
    help="Drive T3 Code environments (local or remote) over MCP and native WebSocket RPC.",
    no_args_is_help=True,
    add_completion=False,
)


@app.callback()
def main(
    ctx: typer.Context,
    env_alias: Annotated[
        str | None,
        typer.Option("--env", envvar="PYT3_ENV", help="Saved environment alias (see `pyt3 envs`)."),
    ] = None,
) -> None:
    """Drive T3 Code environments (local or remote) over MCP and native WebSocket RPC."""
    _ensure_utf8_streams()
    runtime = ctx.obj if isinstance(ctx.obj, Runtime) else Runtime()
    runtime.env = env_alias
    ctx.obj = runtime


auth.register(app)
threads.register(app)
projects.register(app)
env.register(app)
automation.register(app)
forge.register(app)
tools.register(app)

__all__ = ["Runtime", "app"]
