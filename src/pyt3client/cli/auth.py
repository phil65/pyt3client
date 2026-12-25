"""Auth and saved environment commands: login, login-native, logout, envs."""

import asyncio
from contextlib import suppress
from itertools import chain, count
import re
from typing import TYPE_CHECKING, Annotated, Literal

import httpx2
import typer

from pyt3client import credentials as store
from pyt3client.auth import fetch_descriptor, pair, revoke
from pyt3client.cli._common import JsonFlag, echo_json, fail, get_runtime
from pyt3client.errors import T3AuthError, T3Error


if TYPE_CHECKING:
    from collections.abc import Mapping

    from pydantic import JsonValue

    from pyt3client.models.auth import McpAccess, T3Credentials, T3NativeCredentials


NATIVE_TOKEN_STAYS = "The native token stays valid until revoked in T3 Code."


def _matches_environment(
    entry: T3Credentials | T3NativeCredentials,
    environment_id: str | None,
    base_url: str,
) -> bool:
    """True when `entry` belongs to the same environment."""
    entry_env = entry.environment_id
    if environment_id is not None and entry_env is not None:
        return entry_env == environment_id
    return entry.base_url == base_url


def _alias_conflict(
    alias: str,
    environment_id: str | None,
    base_url: str,
    mcp_saved: Mapping[str, T3Credentials],
    native_saved: Mapping[str, T3NativeCredentials],
) -> T3Credentials | T3NativeCredentials | None:
    """Existing sign-in at `alias` belonging to a different environment, or None."""
    for table in (mcp_saved, native_saved):
        existing = table.get(alias)
        if existing is not None and not _matches_environment(existing, environment_id, base_url):
            return existing
    return None


def _pick_default_alias(
    base_alias: str,
    environment_id: str | None,
    base_url: str,
    mcp_saved: Mapping[str, T3Credentials],
    native_saved: Mapping[str, T3NativeCredentials],
    *,
    keep_named: bool = False,
) -> str:
    """Reuse an existing alias for this environment, else pick a free suffixed alias.

    With `keep_named`, an MCP sign-in saved with `--name` is not replaced: it can be a second
    one for the same environment, with another access level.
    """

    def is_free(alias: str) -> bool:
        found = _alias_conflict(alias, environment_id, base_url, mcp_saved, native_saved)
        return found is None

    default = re.compile(rf"{re.escape(base_alias)}(-\d+)?")
    same = [
        alias
        for alias, saved in [*mcp_saved.items(), *native_saved.items()]
        if _matches_environment(saved, environment_id, base_url) and is_free(alias)
    ]
    same.sort(key=lambda alias: default.fullmatch(alias) is None)  # Default aliases first
    for alias in same:
        if not keep_named or alias not in mcp_saved or default.fullmatch(alias):
            return alias
    suffixed = (f"{base_alias}-{number}" for number in count(2))
    return next(alias for alias in chain([base_alias], suffixed) if is_free(alias))


def _env_summary(credentials: T3Credentials) -> dict[str, JsonValue]:
    return {
        "url": credentials.base_url,
        "environmentId": credentials.environment_id,
        "access": credentials.access,
        "expiresAt": credentials.expires_at.isoformat(),
        "expired": store.is_expired(credentials),
    }


def register(app: typer.Typer) -> None:
    """Register auth and environment-store commands on the root app."""

    @app.command(rich_help_panel="Auth & Environments")
    def login(
        ctx: typer.Context,
        url: Annotated[str, typer.Argument(help="Environment address, e.g. https://host:3773.")],
        pairing_code: Annotated[str, typer.Argument(help="Code from `t3 auth pairing create`.")],
        access: Annotated[
            Literal["read-only", "approval-required", "auto-accept-edits", "auto", "full-access"],
            typer.Option(help="What this CLI may do. App approval codes (AUTO-…) set their own."),
        ] = "auto",
        name: Annotated[
            str | None, typer.Option("--name", help="Alias to save it as (default: its label).")
        ] = None,
        client_name: Annotated[
            str, typer.Option(help="Label the environment shows for this sign-in.")
        ] = "pyt3",
        as_json: JsonFlag = False,
    ) -> None:
        """Sign in with a one-time pairing code and save the token."""
        runtime = get_runtime(ctx)
        level: McpAccess = access

        async def go() -> tuple[str, T3Credentials]:
            async with runtime.http_client() as http:
                credentials = await pair(
                    url, pairing_code, access=level, client_name=client_name, http_client=http
                )
                descriptor = await fetch_descriptor(credentials.base_url, http_client=http)
            return descriptor.label, credentials

        try:
            label, credentials = asyncio.run(go())
            mcp_saved = store.load()
            native_saved = store.load_native()
            replaced = None
            if name is not None:
                alias = name
                replaced = _alias_conflict(
                    alias, credentials.environment_id, credentials.base_url, mcp_saved, native_saved
                )
            else:
                base_alias = store.default_alias(label, credentials.base_url)
                alias = _pick_default_alias(
                    base_alias,
                    credentials.environment_id,
                    credentials.base_url,
                    mcp_saved,
                    native_saved,
                    keep_named=True,
                )
            path = store.update(alias, credentials)
        except T3AuthError as error:
            fail(f"auth: {error}")
        except (T3Error, httpx2.HTTPError) as error:
            fail(f"cannot sign in at {url}: {error}")
        except store.StoreError as error:
            fail(str(error))
        if replaced is not None:
            typer.echo(
                f"note: replaced saved sign-in for {alias!r} ({replaced.base_url}).",
                err=True,
            )
        if as_json:
            echo_json({"alias": alias, "path": str(path)} | _env_summary(credentials))
            return
        typer.echo(
            f"Signed in to {alias} ({credentials.base_url}) as {credentials.access},"
            f" valid until {credentials.expires_at:%Y-%m-%d}."
        )

    @app.command("login-native", rich_help_panel="Auth & Environments")
    def login_native(
        ctx: typer.Context,
        url: Annotated[str, typer.Argument(help="Environment address, e.g. https://host:3773.")],
        pairing_token: Annotated[
            str, typer.Argument(help="Token from `t3 auth pairing create` (not an MCP code).")
        ],
        name: Annotated[
            str | None,
            typer.Option(
                "--name",
                help="Alias to save it as (default: the MCP sign-in of this URL, or its label).",
            ),
        ] = None,
        client_name: Annotated[
            str, typer.Option(help="Label the environment shows for this sign-in.")
        ] = "pyt3",
        as_json: JsonFlag = False,
    ) -> None:
        """Sign in to the native WebSocket RPC (live streaming, approvals) and save the token.

        The native surface rejects MCP tokens, so this is a second sign-in, kept under the
        same alias as the environment's MCP one.
        """
        from pyt3client.native import sign_in_native

        runtime = get_runtime(ctx)

        async def go() -> tuple[str | None, T3NativeCredentials]:
            async with runtime.http_client() as http:
                credentials = await sign_in_native(
                    url, pairing_token, label=client_name, http_client=http
                )
                label: str | None = None
                with suppress(T3Error, httpx2.HTTPError):
                    descriptor = await fetch_descriptor(credentials.base_url, http_client=http)
                    label = descriptor.label
                    credentials = credentials.model_copy(
                        update={"environment_id": descriptor.environment_id}
                    )
            return label, credentials

        try:
            label, credentials = asyncio.run(go())
            mcp_saved = store.load()
            native_saved = store.load_native()
            replaced = None
            if name is not None:
                alias = name
                replaced = _alias_conflict(
                    alias, credentials.environment_id, credentials.base_url, mcp_saved, native_saved
                )
            else:
                base_alias = store.default_alias(label or "", credentials.base_url)
                alias = _pick_default_alias(
                    base_alias,
                    credentials.environment_id,
                    credentials.base_url,
                    mcp_saved,
                    native_saved,
                )
            path = store.update_native(alias, credentials)
        except T3AuthError as error:
            fail(f"auth: {error}")
        except (T3Error, httpx2.HTTPError) as error:
            fail(f"cannot sign in at {url}: {error}")
        except store.StoreError as error:
            fail(str(error))
        if replaced is not None:
            typer.echo(
                f"note: replaced saved sign-in for {alias!r} ({replaced.base_url}).",
                err=True,
            )
        if as_json:
            summary: dict[str, JsonValue] = {
                "alias": alias,
                "path": str(path),
                "url": credentials.base_url,
                "scopes": list(credentials.scopes),
                "expiresAt": credentials.expires_at.isoformat(),
            }
            echo_json(summary)
            return
        typer.echo(
            f"Signed in natively to {alias} ({credentials.base_url}),"
            f" valid until {credentials.expires_at:%Y-%m-%d}."
        )

    @app.command(rich_help_panel="Auth & Environments")
    def logout(
        ctx: typer.Context,
        alias: Annotated[
            str | None,
            typer.Argument(help="Environment to forget (default: --env or the only one)."),
        ] = None,
    ) -> None:
        """Revoke the MCP token (when supported and reachable) and forget a saved sign-in.

        Forgets the native sign-in too; its token stays valid until you revoke it in T3 Code.
        """
        runtime = get_runtime(ctx)
        try:
            environments = store.load()
            native = store.load_native()
            chosen, _ = store.select({**native, **environments}, alias or runtime.env)
            store.update(chosen, None)
            store.update_native(chosen, None)
        except store.StoreError as error:
            fail(str(error))

        credentials = environments.get(chosen)
        if credentials is None:
            typer.echo(f"Forgot {chosen}. {NATIVE_TOKEN_STAYS}")
            return

        async def revoke_remote() -> bool:
            async with runtime.http_client() as http:
                return await revoke(
                    credentials.base_url,
                    credentials.access_token,
                    environment_id=credentials.environment_id,
                    http_client=http,
                )

        try:
            revoked = asyncio.run(revoke_remote())
        except T3Error, httpx2.HTTPError:
            revoked = False
        if revoked and chosen in native:
            typer.echo(f"Revoked the MCP token and forgot {chosen}. {NATIVE_TOKEN_STAYS}")
        elif revoked:
            typer.echo(f"Revoked and forgot {chosen}.")
        elif chosen in native:
            typer.echo(f"Forgot {chosen}. Its tokens stay valid until revoked in T3 Code.")
        else:
            typer.echo(f"Forgot {chosen}. The token stays valid until revoked in T3 Code.")

    @app.command(rich_help_panel="Auth & Environments")
    def envs(as_json: JsonFlag = False) -> None:
        """List saved environments (never prints tokens)."""
        try:
            environments = store.load()
            native = store.load_native()
        except store.StoreError as error:
            fail(str(error))
        if as_json:
            listed: dict[str, JsonValue] = {}
            for alias, saved in sorted({**native, **environments}.items()):
                creds = environments.get(alias)
                summary = {"url": saved.base_url} if creds is None else _env_summary(creds)
                if (signed_in := native.get(alias)) is not None:
                    summary["native"] = {
                        "expiresAt": signed_in.expires_at.isoformat(),
                        "expired": store.is_expired(signed_in),
                    }
                listed[alias] = summary
            echo_json(listed)
            return
        if not environments and not native:
            typer.echo("No environment saved. Run `pyt3 login <url> <pairing-code>`.")
            return
        for alias, saved in sorted({**native, **environments}.items()):
            state = "EXPIRED" if store.is_expired(saved) else f"until {saved.expires_at:%Y-%m-%d}"
            credentials = environments.get(alias)
            access = credentials.access if credentials is not None else "-"
            environment_id = credentials.environment_id if credentials is not None else "-"
            native_state = "native" if alias in native else "-"
            typer.echo(
                f"{alias}\t{saved.base_url}\t{access}\t{state}\t{environment_id}\t{native_state}"
            )
