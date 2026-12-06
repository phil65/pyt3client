"""Generic MCP escape-hatch commands: `tools` (discover) and `call` (invoke any tool)."""

import json
from typing import TYPE_CHECKING, Annotated

import typer

from pyt3client.cli._common import (
    EXIT_OK,
    JsonFlag,
    dump_model,
    echo_json,
    fail,
    read_json_object,
    run_mcp,
)


if TYPE_CHECKING:
    from pydantic import JsonValue

    from pyt3client.client import T3Client


def _parse_kv(raw: str) -> tuple[str, JsonValue]:
    """Parse `key=value`, decoding JSON literals (bool/int/object/array/null) when valid."""
    key, sep, value = raw.partition("=")
    if not sep or not key.strip():
        fail(f"expected key=value or a JSON object, got {raw!r}")
    text = value.strip()
    try:
        parsed: JsonValue = json.loads(text)
    except json.JSONDecodeError:
        parsed = text
    return key.strip(), parsed


def _parse_call_arguments(args_json: str | None, params: list[str] | None) -> dict[str, JsonValue]:
    arguments: dict[str, JsonValue] = {}
    if args_json is not None:
        if args_json == "-" or args_json.startswith(("@", "{")):
            arguments.update(read_json_object(args_json, label="arguments"))
        else:
            key, val = _parse_kv(args_json)
            arguments[key] = val
    for raw in params or []:
        key, val = _parse_kv(raw)
        arguments[key] = val
    return arguments


def register(app: typer.Typer) -> None:
    """Register `tools` and `call` on the root app."""

    @app.command(rich_help_panel="Raw MCP")
    def tools(
        ctx: typer.Context,
        search: Annotated[
            str | None, typer.Option("--search", help="Filter by name or description substring.")
        ] = None,
        read_only: Annotated[
            bool, typer.Option("--read-only", help="Only list read-only tools.")
        ] = False,
        schema: Annotated[
            str | None, typer.Option("--schema", help="Print input/output JSON Schema of one tool.")
        ] = None,
        as_json: JsonFlag = False,
    ) -> None:
        """List MCP tools the server offers this sign-in, or inspect one tool's schema."""

        async def go(t3: T3Client) -> int:
            listed = sorted(await t3.list_tools(), key=lambda tool: tool.name)
            if schema is not None:
                found = next((tool for tool in listed if tool.name == schema), None)
                if found is None:
                    fail(f"unknown tool {schema!r}")
                echo_json(found)
                return EXIT_OK
            if read_only:
                listed = [
                    tool
                    for tool in listed
                    if tool.annotations is not None and tool.annotations.read_only_hint is True
                ]
            if search:
                needle = search.lower()
                listed = [
                    tool
                    for tool in listed
                    if needle in tool.name.lower() or needle in (tool.description or "").lower()
                ]
            if as_json:
                echo_json([dump_model(tool) for tool in listed])
                return EXIT_OK
            for tool in listed:
                mode = (
                    "RO"
                    if tool.annotations is not None and tool.annotations.read_only_hint is True
                    else "RW"
                )
                first_line = (tool.description or "").splitlines()[0] if tool.description else ""
                typer.echo(f"{mode}\t{tool.name}\t{first_line}")
            return EXIT_OK

        run_mcp(ctx, go)

    @app.command(rich_help_panel="Raw MCP")
    def call(
        ctx: typer.Context,
        tool: Annotated[str, typer.Argument(help="MCP tool name, e.g. t3_environment_read.")],
        arguments: Annotated[
            str | None,
            typer.Argument(
                help="JSON object, `@file.json`, `-` (stdin), or `key=value`. Omit for `{}`."
            ),
        ] = None,
        param: Annotated[
            list[str] | None,
            typer.Option(
                "-p",
                "--param",
                help="Argument as `key=value` (repeatable; values are JSON-decoded if valid).",
            ),
        ] = None,
        timeout: Annotated[
            float | None, typer.Option("--timeout", help="HTTP timeout in seconds.")
        ] = None,
    ) -> None:
        """Call any MCP tool directly and print its JSON result."""
        payload = _parse_call_arguments(arguments, param)

        async def go(t3: T3Client) -> int:
            result = await t3.call_raw(tool, payload, timeout=timeout)
            echo_json(result)
            return EXIT_OK

        run_mcp(ctx, go)
