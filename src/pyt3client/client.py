"""High-level async client for a T3 Code environment."""

# The generated `models.tools` (about 4k lines) is the bulk of `import pyt3client` and
# is only needed once a tool is called: imported lazily on 3.15+ (PEP 810; no-op on 3.14).
__lazy_modules__ = ["pyt3client.models.tools", "pyt3client.models.wait"]

import asyncio
from functools import partial
import json
import time
from typing import TYPE_CHECKING, Self

import httpx2
from pydantic import JsonValue, SecretStr, ValidationError

from pyt3client.auth import check_environment, fetch_descriptor
from pyt3client.errors import T3ConnectionError, T3HttpError, T3ProtocolError, T3ToolError
from pyt3client.mcp import McpHttpSession, scrub_surrogates
from pyt3client.models.tools import THREAD_READ, THREAD_WAIT, ThreadReadInput, ThreadWaitInput
from pyt3client.models.wait import ThreadWaitResult


if TYPE_CHECKING:
    from collections.abc import Mapping
    from types import TracebackType

    from pydantic import BaseModel

    from pyt3client.mcp import CallToolResult, ToolInfo
    from pyt3client.models.auth import InteractionMode, RuntimeMode, T3Credentials
    from pyt3client.models.environment import EnvironmentDescriptor
    from pyt3client.models.tools import ThreadWaitOutput
    from pyt3client.tool import ToolSpec


MAX_WAIT_CHUNK_SECONDS = 15.0
"""Longest single `t3_thread_wait` call `wait_for_thread` makes.

Matches upstream CLI's 15 s slice (`WAIT_SLICE_MS` in `apps/server/src/cli/thread.ts`)
so pending approvals and questions are noticed promptly while staying well under the
45 s server limit and T3 Connect's ~100 s idle timeout.
"""

_WAIT_SLACK_SECONDS = 30.0
"""Extra HTTP read time beyond a wait's own timeout, for server-side overhead."""

WAIT_RETRY_WINDOW_SECONDS = 120.0
"""How long `wait_for_thread` retries transient drops / 502 / 503 once connected."""

WAIT_RETRY_DELAY_SECONDS = 2.0
"""Pause between transient retries inside `wait_for_thread`."""

_TRANSIENT_HTTP_STATUSES = frozenset({502, 503})


class T3Client:
    """Typed client for one T3 Code environment, over its `/mcp` endpoint.

    Every tool the environment offers is reachable through `call`, typed by the
    `ToolSpec` constants in `pyt3client.models.tools`:

    ```python
    from pyt3client import T3Client, pair
    from pyt3client.models.tools import THREAD_LAUNCH, ThreadLaunchInput

    credentials = await pair("http://127.0.0.1:3773", "PAIRING-CODE")
    async with T3Client.from_credentials(credentials) as t3:
        launched = await t3.call(
            THREAD_LAUNCH,
            ThreadLaunchInput(project_id="...", title="Fix tests", message="Fix the tests"),
        )
        done = await t3.wait_for_thread(launched.thread_id, run_id=launched.run_id)
    ```

    Get credentials with `pyt3client.pair()`; T3 Code's server reference for the
    tools is docs/orchestration-v2/orchestrator-mcp-server.md upstream.
    """

    def __init__(
        self,
        base_url: str,
        token: str | SecretStr,
        *,
        mode_limit: tuple[RuntimeMode, InteractionMode] | None = None,
        client_name: str = "pyt3client",
        timeout: float = 60.0,
        http_client: httpx2.AsyncClient | None = None,
        environment_id: str | None = None,
    ) -> None:
        """Create a client; the MCP session opens on first use.

        Args:
            base_url: Environment origin, such as `http://127.0.0.1:3773`.
            token: MCP bearer token, as returned by `pair()`.
            mode_limit: Narrow this client below its approved level for every call:
                threads it starts or steers run with at most this runtime and
                interaction mode. Sent as the `t3-mode-limit` header, which the
                server only ever uses to narrow (upstream `MODE_LIMIT_HEADER` in
                apps/server/src/mcp/McpInvocationContext.ts).
            client_name: Name reported in the MCP `initialize` handshake.
            timeout: Default HTTP timeout in seconds.
            http_client: Client to use; created and owned by this instance otherwise.
            environment_id: The environment `token` belongs to. If given, every session
                starts with a check that it answers at `base_url`.
        """
        self.base_url = base_url.rstrip("/").removesuffix("/mcp")
        self._owns_http = http_client is None
        self._http = http_client or httpx2.AsyncClient(timeout=timeout)
        headers = (
            {} if mode_limit is None else {"t3-mode-limit": f"{mode_limit[0]}/{mode_limit[1]}"}
        )
        self._session = McpHttpSession(
            f"{self.base_url}/mcp",
            token if isinstance(token, SecretStr) else SecretStr(token),
            http_client=self._http,
            headers=headers,
            client_name=client_name,
            before_open=None
            if environment_id is None
            else partial(check_environment, self.base_url, environment_id, http_client=self._http),
        )

    @classmethod
    def from_credentials(
        cls,
        credentials: T3Credentials,
        *,
        mode_limit: tuple[RuntimeMode, InteractionMode] | None = None,
        client_name: str = "pyt3client",
        timeout: float = 60.0,
        http_client: httpx2.AsyncClient | None = None,
    ) -> Self:
        """Create a client from the result of `pair()`.

        Args:
            credentials: Credentials from `pair()`.
            mode_limit: See `T3Client`.
            client_name: See `T3Client`.
            timeout: See `T3Client`.
            http_client: See `T3Client`.
        """
        return cls(
            credentials.base_url,
            credentials.access_token,
            mode_limit=mode_limit,
            client_name=client_name,
            timeout=timeout,
            http_client=http_client,
            environment_id=credentials.environment_id,
        )

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        await self.aclose()

    async def aclose(self) -> None:
        """End the MCP session and close the HTTP client if this instance owns it."""
        try:
            await self._session.close()
        finally:
            if self._owns_http:
                await self._http.aclose()

    @property
    def server_info(self) -> dict[str, JsonValue] | None:
        """`serverInfo` from the MCP handshake, once a request has been made."""
        return self._session.server_info

    async def descriptor(self) -> EnvironmentDescriptor:
        """The environment's public descriptor (id, version, capability flags)."""
        return await fetch_descriptor(self.base_url, http_client=self._http)

    async def list_tools(self) -> list[ToolInfo]:
        """Tools the server offers this credential, with their JSON Schemas.

        Useful to detect drift against the generated models: a newer server
        may offer tools `pyt3client.models.tools` does not know yet.
        """
        return await self._session.list_tools()

    async def call[InputT: BaseModel, OutputT: BaseModel](
        self,
        tool: ToolSpec[InputT, OutputT],
        params: InputT | None = None,
        *,
        timeout: float | httpx2.Timeout | None = None,
    ) -> OutputT:
        """Call a tool with typed arguments and return its typed result.

        Args:
            tool: The tool, such as `pyt3client.models.tools.THREAD_LIST`.
            params: Its arguments; `tool.input_type()` (all defaults) when omitted.
            timeout: HTTP read timeout in seconds for this call.

        Raises:
            T3ToolError: The tool refused, such as `thread_not_found` or
                `capability_denied` (a read-only sign-in calling a write tool).
            T3McpError: The request was rejected, such as invalid arguments.
            T3ProtocolError: The result does not match the generated model.
        """
        arguments = (params if params is not None else tool.input_type()).model_dump(
            mode="json", by_alias=True, exclude_unset=True
        )
        result = await self._session.call_tool(tool.name, arguments, timeout=timeout)
        payload = _payload(tool.name, result)
        try:
            return tool.output_type.model_validate(payload)
        except ValidationError as error:
            msg = (
                f"{tool.name}: result does not match the generated model; the server may be"
                f" newer than the snapshot (regenerate with scripts/generate_models.py): {error}"
            )
            raise T3ProtocolError(msg) from error

    async def call_raw(
        self,
        name: str,
        arguments: Mapping[str, JsonValue] | None = None,
        *,
        timeout: float | httpx2.Timeout | None = None,
    ) -> JsonValue:
        """Call any tool by name with untyped arguments; for tools newer than the models.

        Raises:
            T3ToolError: The tool refused.
            T3McpError: The request was rejected.
        """
        result = await self._session.call_tool(name, arguments or {}, timeout=timeout)
        return _payload(name, result)

    async def wait_for_thread(
        self,
        thread_id: str,
        *,
        run_id: str | None = None,
        timeout: float | None = None,
        until_delegated_work_settled: bool = False,
        until_output: bool = False,
        environment_id: str | None = None,
    ) -> ThreadWaitResult:
        """Wait until a thread's run ends, for longer than one HTTP request may stay idle.

        Repeats `t3_thread_wait` in chunks of at most `MAX_WAIT_CHUNK_SECONDS`.
        A run ends as `completed`, `failed`, `cancelled`, `interrupted` or
        `rolled_back`; an idle thread returns at once. If a slice times out while
        the thread has a pending approval or question, returns with
        `needs_input=True`. Timing out does not stop the run: the result then has
        `timed_out=True` and the latest status.

        Args:
            thread_id: Thread to wait on.
            run_id: Run to wait for. Without it the server pins the thread's latest
                run on the first call, and later chunks keep waiting on that run.
            timeout: Overall limit in seconds; waits until the run ends otherwise.
            until_delegated_work_settled: Also wait for the run's subagents and
                background tasks; `result_run` then names the run with the answer.
            until_output: Also wait for the typed `output` requested via
                `output_schema`, which a later turn may submit; stops once the run
                and any delegated work have settled even if no output was submitted.
            environment_id: Linked environment the thread lives in, if not this one.
        """
        deadline = None if timeout is None else time.monotonic() + timeout
        retry_deadline: float | None = None

        async def call_resilient[InputT: BaseModel, OutputT: BaseModel](
            tool: ToolSpec[InputT, OutputT], params: InputT, call_timeout: float | None
        ) -> OutputT:
            nonlocal retry_deadline
            while True:
                try:
                    value = await self.call(tool, params, timeout=call_timeout)
                except (T3ConnectionError, T3HttpError) as error:
                    if (
                        isinstance(error, T3HttpError)
                        and error.status not in _TRANSIENT_HTTP_STATUSES
                    ):
                        raise
                    if self.server_info is None:  # This address has never answered
                        raise
                    now = time.monotonic()
                    if deadline is not None and now >= deadline:
                        raise
                    if retry_deadline is None:
                        retry_deadline = now + WAIT_RETRY_WINDOW_SECONDS
                    limit = (
                        min(retry_deadline, deadline) if deadline is not None else retry_deadline
                    )
                    if now >= limit:
                        raise
                    await asyncio.sleep(min(WAIT_RETRY_DELAY_SECONDS, limit - now))
                    if deadline is not None and isinstance(params, ThreadWaitInput):
                        left_ms = max(1, (deadline - time.monotonic()) * 1000)
                        params.timeout_ms = min(params.timeout_ms or left_ms, left_ms)
                    continue
                retry_deadline = None
                return value

        async def wait_once(
            chunk_seconds: float,
            *,
            wait_until_output: bool,
            wait_until_delegated: bool,
        ) -> ThreadWaitOutput:
            # The server requires 1..45000 ms; a zero or sub-ms remainder still checks once.
            params = ThreadWaitInput(thread_id=thread_id, timeout_ms=max(1, chunk_seconds * 1000))
            if run_id is not None:
                params.run_id = run_id
            if wait_until_delegated:
                params.until_delegated_work_settled = True
            if wait_until_output:
                params.until_output = True
            if environment_id is not None:
                params.environment_id = environment_id
            return await call_resilient(
                THREAD_WAIT, params, call_timeout=chunk_seconds + _WAIT_SLACK_SECONDS
            )

        async def has_pending_requests() -> bool:
            read_params = ThreadReadInput(thread_id=thread_id, limit=1, run_limit=1)
            if environment_id is not None:
                read_params.environment_id = environment_id
            read = await call_resilient(THREAD_READ, read_params, call_timeout=None)
            return bool(read.thread.pending_request_count)

        waiting_for_output = False
        while True:
            chunk = MAX_WAIT_CHUNK_SECONDS
            if deadline is not None:
                chunk = min(chunk, max(deadline - time.monotonic(), 0.0))
            result = await wait_once(
                chunk,
                wait_until_output=waiting_for_output,
                wait_until_delegated=until_delegated_work_settled,
            )
            run_id = run_id or result.run_id

            if result.timed_out:
                if await has_pending_requests():
                    recheck = await wait_once(
                        0.001,
                        wait_until_output=waiting_for_output,
                        wait_until_delegated=until_delegated_work_settled,
                    )
                    if recheck.timed_out:
                        return ThreadWaitResult.from_wait(recheck, needs_input=True)
                    result = recheck
                elif waiting_for_output:
                    probe = await wait_once(
                        0.001, wait_until_output=False, wait_until_delegated=True
                    )
                    if not probe.timed_out:
                        return ThreadWaitResult.from_wait(probe)
                    if deadline is not None and time.monotonic() >= deadline:
                        return ThreadWaitResult.from_wait(result)
                    continue
                elif deadline is not None and time.monotonic() >= deadline:
                    return ThreadWaitResult.from_wait(result)
                else:
                    continue

            if until_output and result.status == "completed" and result.output is None:
                probe = await wait_once(0.001, wait_until_output=False, wait_until_delegated=True)
                if not probe.timed_out:
                    result = probe if probe.output is not None else result
                elif deadline is not None and time.monotonic() >= deadline:
                    result = probe
                else:
                    waiting_for_output = True
                    continue

            return ThreadWaitResult.from_wait(result)


def _payload(tool: str, result: CallToolResult) -> JsonValue:
    """The JSON a tool returned, or its refusal raised as `T3ToolError`.

    T3 Code puts the result JSON in a single text block and, for tools with an
    `outputSchema`, also in `structuredContent`. Refusals are `isError: true`
    with `{"_tag": "OrchestratorMcpFailure", "code", "message"}` as text
    (upstream `OrchestratorMcpFailure`, packages/contracts/src/orchestratorMcp.ts).
    """
    text = result.text
    if result.is_error:
        try:
            failure = json.loads(text)
        except ValueError:
            failure = None
        if isinstance(failure, dict):
            code = failure.get("code")
            message = failure.get("message")
            if isinstance(code, str) and isinstance(message, str):
                raise T3ToolError(tool, code, message)
        raise T3ToolError(tool, "orchestration_error", text or "the tool refused the call")
    if result.structured_content is not None:
        return result.structured_content
    if not text:
        return None
    try:
        payload: JsonValue = scrub_surrogates(json.loads(text))
    except ValueError:
        # A few tools answer plain prose; hand it back unchanged.
        return text
    return payload
