"""Environment, provider/model, theme, and agent MCP server commands."""

from typing import TYPE_CHECKING, Annotated, Literal

from pydantic import ValidationError
from pydantic.alias_generators import to_camel
import typer

from pyt3client.cli._common import (
    EXIT_OK,
    JsonFlag,
    echo_json,
    fail,
    fail_validation,
    option_value,
    read_json_object,
    resolve_project,
    run_mcp,
)
from pyt3client.models.tools import (
    ENVIRONMENT_PREFERENCES_UPDATE,
    ENVIRONMENT_READ,
    MCP_SERVER_UPDATE,
    MCP_SERVERS_READ,
    ORCHESTRATOR_CAPABILITIES,
    THEME_READ,
    THEME_SET,
    EnvironmentPreferencesUpdateInput,
    McpServersReadInput,
    McpServerUpdateInput,
    McpServerUpdateInputServer,
    ThemeReadInput,
    ThemeSetInput,
)


if TYPE_CHECKING:
    from pyt3client.client import T3Client


env_app = typer.Typer(
    name="env",
    help="Inspect environment status/pressure, preferences, and themes.",
    no_args_is_help=True,
)

mcp_app = typer.Typer(
    name="mcp",
    help="List or configure MCP servers that T3 Code provides to agents.",
    no_args_is_help=True,
)


@env_app.command("info")
def env_info(ctx: typer.Context, as_json: JsonFlag = False) -> None:
    """Show environment version, platform, preferences, and host load/pressure."""

    async def go(t3: T3Client) -> int:
        info = await t3.call(ENVIRONMENT_READ)
        if as_json:
            echo_json(info)
            return EXIT_OK
        plat = info.platform
        machine_kind = f" ({plat.machine})" if plat.machine else ""
        typer.echo(f"{info.label}  ({info.environment_id})")
        typer.echo(f"version:  {info.server_version}")
        typer.echo(f"platform: {plat.os}/{plat.arch}{machine_kind}")
        if info.preferences.default_thread_env_mode:
            typer.echo(f"env mode: {info.preferences.default_thread_env_mode}")
        if m := info.machine:
            p = m.pressure
            typer.echo(
                f"pressure: cpu={p.cpu} mem={p.memory} io={p.io} disk={p.disk}"
                f"  (cpus={m.cpu_count}, mem={m.memory_available_gb}/{m.memory_total_gb} GiB)"
            )
        return EXIT_OK

    run_mcp(ctx, go)


@env_app.command("prefs")
def env_prefs(
    ctx: typer.Context,
    default_env_mode: Annotated[
        Literal["local", "worktree"] | None,
        typer.Option("--default-env-mode", help="Default thread environment mode."),
    ] = None,
    worktrees_from_origin: Annotated[
        bool | None,
        typer.Option(
            "--worktrees-from-origin/--worktrees-from-local",
            help="Start new worktrees from origin.",
        ),
    ] = None,
    provider_update_checks: Annotated[
        bool | None,
        typer.Option(
            "--provider-update-checks/--no-provider-update-checks",
            help="Enable provider update checks.",
        ),
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Update environment preferences."""

    async def go(t3: T3Client) -> int:
        params = EnvironmentPreferencesUpdateInput()
        if default_env_mode is not None:
            params.default_thread_env_mode = default_env_mode
        if worktrees_from_origin is not None:
            params.new_worktrees_start_from_origin = worktrees_from_origin
        if provider_update_checks is not None:
            params.enable_provider_update_checks = provider_update_checks
        updated = await t3.call(ENVIRONMENT_PREFERENCES_UPDATE, params)
        echo_json(updated)
        return EXIT_OK

    run_mcp(ctx, go)


@env_app.command("theme")
def env_theme(
    ctx: typer.Context,
    set_theme: Annotated[
        str | None, typer.Option("--set", help="Switch active theme by id.")
    ] = None,
    appearance: Annotated[
        Literal["light", "dark", "system"] | None,
        typer.Option(help="Switch appearance mode (light/dark/system)."),
    ] = None,
    theme_id: Annotated[
        str | None, typer.Option("--inspect", help="Inspect one theme's full definition.")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Show current/available themes or switch theme/appearance."""
    if theme_id is not None and (set_theme is not None or appearance is not None):
        fail("--inspect cannot be combined with --set or --appearance")

    async def go(t3: T3Client) -> int:
        if set_theme is not None or appearance is not None:
            params = ThemeSetInput()
            if set_theme is not None:
                params.theme_id = set_theme
            if appearance is not None:
                params.appearance = appearance
            updated = await t3.call(THEME_SET, params)
            if as_json:
                echo_json(updated)
            else:
                typer.echo(f"theme={updated.theme_id}  appearance={updated.appearance}")
            return EXIT_OK
        read_params = (
            ThemeReadInput(theme_id=theme_id) if theme_id is not None else ThemeReadInput()
        )
        read = await t3.call(THEME_READ, read_params)
        if as_json:
            echo_json(read)
            return EXIT_OK
        if theme_id is not None:
            if read.theme is None:
                fail(f"no theme definition returned for {theme_id!r}")
            echo_json(read.theme)
            return EXIT_OK
        typer.echo(f"current:  {read.current}")
        typer.echo(f"built-in: {', '.join(read.built_in)}")
        if read.published:
            typer.echo(f"custom:   {', '.join(item.id for item in read.published)}")
        return EXIT_OK

    run_mcp(ctx, go)


@mcp_app.command("list")
def mcp_list(
    ctx: typer.Context,
    project: Annotated[
        str | None, typer.Option(help="Project id or folder (default: environment-wide servers).")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """List MCP servers configured for agents."""

    async def go(t3: T3Client) -> int:
        params = McpServersReadInput()
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        listed = await t3.call(MCP_SERVERS_READ, params)
        if as_json:
            echo_json(listed)
            return EXIT_OK
        if not listed.servers:
            typer.echo("No MCP servers configured.")
            return EXIT_OK
        for name, cfg in sorted(listed.servers.items()):
            state = "disabled" if cfg.enabled is False else "enabled"
            target = cfg.url or (f"{cfg.command} {' '.join(cfg.args or [])}".strip())
            typer.echo(f"{name}\t[{state}]\t{target}")
        return EXIT_OK

    run_mcp(ctx, go)


@mcp_app.command("set")
def mcp_set(
    ctx: typer.Context,
    name: Annotated[str, typer.Argument(help="Server name.")],
    spec: Annotated[
        str | None,
        typer.Argument(help="Server config as JSON, `@file.json`, or `-` (stdin)."),
    ] = None,
    url: Annotated[str | None, typer.Option(help="HTTP/SSE server URL (shorthand).")] = None,
    command: Annotated[str | None, typer.Option(help="Stdio command (shorthand).")] = None,
    arg: Annotated[list[str] | None, typer.Option("--arg", help="Stdio arg (repeatable).")] = None,
    disabled: Annotated[bool, typer.Option("--disabled", help="Save server as disabled.")] = False,
    project: Annotated[
        str | None, typer.Option(help="Project id or folder (default: environment-wide).")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Add or update an agent MCP server (requires a full-access sign-in)."""
    if spec is not None:
        if url is not None or command is not None or arg:
            fail("do not pass --url, --command or --arg together with a JSON spec")
        raw = read_json_object(spec, label="MCP server config")
        allowed_keys = {
            key
            for field in McpServerUpdateInputServer.model_fields
            for key in (field, to_camel(field))
        }
        if unknown := sorted(set(raw) - allowed_keys):
            fail(f"unknown key(s) in MCP server config: {', '.join(unknown)}")
        try:
            server = McpServerUpdateInputServer.model_validate(raw)
        except ValidationError as error:
            fail_validation(error)
        if disabled:
            server.enabled = False
    elif url is not None or command is not None:
        if url is not None and (command is not None or arg):
            fail("pass either --url or --command/--arg, not both")
        server = McpServerUpdateInputServer()
        if url is not None:
            server.url = url
        if command is not None:
            server.command = command
        if arg:
            server.args = list(arg)
        if disabled:
            server.enabled = False
    else:
        fail("pass a JSON spec, --url, or --command")

    async def go(t3: T3Client) -> int:
        params = McpServerUpdateInput(name=name, server=server)
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        updated = await t3.call(MCP_SERVER_UPDATE, params)
        if as_json:
            echo_json(updated)
        else:
            typer.echo(f"Saved MCP server {name!r} ({len(updated.servers)} total).")
        return EXIT_OK

    run_mcp(ctx, go)


@mcp_app.command("remove")
def mcp_remove(
    ctx: typer.Context,
    name: Annotated[str, typer.Argument(help="Server name to remove.")],
    project: Annotated[
        str | None, typer.Option(help="Project id or folder (default: environment-wide).")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Remove an agent MCP server (requires a full-access sign-in)."""

    async def go(t3: T3Client) -> int:
        params = McpServerUpdateInput(name=name, server=None)
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        updated = await t3.call(MCP_SERVER_UPDATE, params)
        if as_json:
            echo_json(updated)
        else:
            typer.echo(f"Removed MCP server {name!r} ({len(updated.servers)} remaining).")
        return EXIT_OK

    run_mcp(ctx, go)


def register(app: typer.Typer) -> None:
    """Register `models`, `env`, and `mcp` commands."""
    app.add_typer(env_app, name="env", rich_help_panel="Subcommand Groups")
    app.add_typer(mcp_app, name="mcp", rich_help_panel="Subcommand Groups")

    @app.command(rich_help_panel="Inspect")
    def models(ctx: typer.Context, as_json: JsonFlag = False) -> None:
        """List providers and their models."""

        async def go(t3: T3Client) -> int:
            capabilities = await t3.call(ORCHESTRATOR_CAPABILITIES)
            if as_json:
                echo_json(capabilities)
                return EXIT_OK
            for provider in capabilities.providers:
                state = "can run" if provider.can_run_child_task else "unavailable"
                label = f" ({provider.display_name})" if provider.display_name else ""
                typer.echo(f"{provider.provider_instance_id}{label}  [{state}]")
                for constraint in provider.constraints:
                    typer.echo(f"    ! {constraint}")
                for model in provider.models:
                    star = " ★" if model.favorite else ""
                    options = ", ".join(
                        f"{opt.id}={'|'.join(option_value(v) for v in opt.values)}"
                        for opt in model.options or []
                    )
                    typer.echo(f"  {model.id}{star}" + (f"  ({options})" if options else ""))
                if provider.omitted_models:
                    typer.echo(f"  … {provider.omitted_models} more")
            return EXIT_OK

        run_mcp(ctx, go)
