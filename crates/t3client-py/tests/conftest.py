"""An in-process T3 Code environment: descriptor, OAuth, `/mcp`, and the native WebSocket."""

import asyncio
import base64
from collections.abc import AsyncIterator, Awaitable, Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
import hashlib
import json
from typing import TYPE_CHECKING, Any
from urllib.parse import urlencode

from aiohttp import WSMsgType, web
from aiohttp.test_utils import TestServer
from pyt3client import T3Client, T3NativeClient
import pytest


if TYPE_CHECKING:
    from pathlib import Path


type Json = dict[str, Any]
type Script = Callable[["Rpc"], Awaitable[None]]

TOKEN = "test-token"
NATIVE_TOKEN = "native-token"
EXPIRES = datetime.now(UTC).replace(microsecond=0) + timedelta(days=30)


def tool_result(payload: Any) -> Json:
    """A successful tool result: JSON text block plus `structuredContent`."""
    content = [{"type": "text", "text": json.dumps(payload)}]
    return {"content": content, "structuredContent": payload}


def tool_text(text: str) -> Json:
    """The result of a tool without an output schema."""
    return {"content": [{"type": "text", "text": text}]}


def tool_failure(code: str, message: str) -> Json:
    failure = {"_tag": "OrchestratorMcpFailure", "code": code, "message": message}
    return {"content": [{"type": "text", "text": json.dumps(failure)}], "isError": True}


class Rpc:
    """The server's end of a native socket."""

    def __init__(self, socket: web.WebSocketResponse, received: list[Json]) -> None:
        self.socket = socket
        self.received = received

    async def receive(self) -> Json | None:
        """The client's next frame; None once it closed the socket."""
        async for message in self.socket:
            if message.type is WSMsgType.TEXT:
                frame: Json = json.loads(message.data)
                self.received.append(frame)
                return frame
        return None

    async def request(self) -> Json:
        while (frame := await self.receive()) is not None:
            if frame["_tag"] == "Request":
                return frame
        msg = "the client closed the socket"
        raise AssertionError(msg)

    async def chunk(self, request: Json, *values: Json) -> None:
        await self.socket.send_json({
            "_tag": "Chunk",
            "requestId": request["id"],
            "values": values,
        })

    async def succeed(self, request: Json, value: Any = None) -> None:
        exit_ = {"_tag": "Success", "value": value}
        await self.socket.send_json({"_tag": "Exit", "requestId": request["id"], "exit": exit_})

    async def fail(self, request: Json, tag: str, message: str) -> None:
        cause = [{"_tag": "Fail", "error": {"_tag": tag, "message": message}}]
        exit_ = {"_tag": "Failure", "cause": cause}
        await self.socket.send_json({"_tag": "Exit", "requestId": request["id"], "exit": exit_})

    async def drain(self) -> None:
        """Read until the client closes the socket."""
        while await self.receive() is not None:
            pass


@dataclass
class Environment:
    """What the fake environment offers, and what it got."""

    url: str = ""
    environment_id: str = "env-1"
    tools: dict[str, Callable[[Json], Json]] = field(default_factory=dict[str, Any])
    script: Script = Rpc.drain
    """Runs on each native socket."""
    intercept: Callable[[web.Request], web.StreamResponse | None] = lambda _: None
    """Asked first on `/mcp`."""
    delay: float = 0
    sessions: int = 0
    calls: list[tuple[str, Json]] = field(default_factory=list[tuple[str, Json]])
    headers: list[dict[str, str]] = field(default_factory=list[dict[str, str]])
    revoked: list[str] = field(default_factory=list[str])
    received: list[Json] = field(default_factory=list[Json])
    """Frames from native sockets."""
    challenge: str = ""

    @property
    def rpc_requests(self) -> list[tuple[str, Json]]:
        return [(f["tag"], f["payload"]) for f in self.received if f["_tag"] == "Request"]

    def client(self) -> T3Client:
        return T3Client(self.url, TOKEN)

    def native(self) -> T3NativeClient:
        return T3NativeClient(self.url, NATIVE_TOKEN)

    async def descriptor(self, _: web.Request) -> web.Response:
        return web.json_response({
            "environmentId": self.environment_id,
            "label": "Test Box",
            "platform": {"os": "linux", "arch": "x64"},
            "serverVersion": "test",
            "capabilities": {"mcpApprovalCodes": True},
            "somethingNew": 1,
        })

    async def mcp(self, request: web.Request) -> web.StreamResponse:
        self.headers.append(dict(request.headers))
        if (response := self.intercept(request)) is not None:
            return response
        if request.headers.get("authorization") != f"Bearer {TOKEN}":
            return web.json_response({"error": "invalid_token"}, status=401)
        if request.method == "DELETE":
            return web.Response()
        body: Json = await request.json()
        if body["method"] == "initialize":
            self.sessions += 1
            result: Json = {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "serverInfo": {"name": "T3 Code", "version": "test"},
            }
            headers = {"mcp-session-id": f"session-{self.sessions}"}
            return web.json_response(
                {"jsonrpc": "2.0", "id": body["id"], "result": result}, headers=headers
            )
        if request.headers.get("mcp-session-id") != f"session-{self.sessions}":
            return web.Response(status=404)
        await asyncio.sleep(self.delay)
        match body["method"]:
            case "notifications/initialized":
                return web.Response(status=202)
            case "tools/list":
                tools = [{"name": name, "inputSchema": {"type": "object"}} for name in self.tools]
                return self.answer(body, result={"tools": tools})
            case _:
                name, arguments = body["params"]["name"], body["params"]["arguments"]
                self.calls.append((name, arguments))
                if name not in self.tools:
                    return self.answer(
                        body, error={"code": -32602, "message": f"Tool {name} not found"}
                    )
                return self.answer(body, result=self.tools[name](arguments))

    def answer(self, body: Json, **answer: Json) -> web.Response:
        return web.json_response({"jsonrpc": "2.0", "id": body["id"], **answer})

    async def oauth(self, request: web.Request) -> web.Response:
        endpoint = f"{self.url}/oauth/mcp"
        match request.path:
            case "/.well-known/oauth-authorization-server":
                return web.json_response({
                    "issuer": self.url,
                    "authorization_endpoint": f"{endpoint}/authorize",
                    "token_endpoint": f"{endpoint}/token",
                    "registration_endpoint": f"{endpoint}/register",
                    "revocation_endpoint": f"{endpoint}/revoke",
                })
            case "/oauth/mcp/register":
                return web.json_response({"client_id": "client-1"}, status=201)
            case "/oauth/mcp/decision":
                body = await request.json()
                if body["decision"]["code"] != "GOOD":
                    error = {"_tag": "AuthMcpApprovalError", "message": "That code is not valid."}
                    return web.json_response(error, status=400)
                authorization = body["authorization"]
                self.challenge = authorization["code_challenge"]
                query = urlencode({"code": "auth-code", "state": authorization["state"]})
                return web.json_response({"redirectTo": f"{authorization['redirect_uri']}?{query}"})
            case "/oauth/mcp/token":
                form = await request.post()
                digest = hashlib.sha256(str(form["code_verifier"]).encode()).digest()
                assert base64.urlsafe_b64encode(digest).rstrip(b"=").decode() == self.challenge
                return web.json_response({
                    "access_token": TOKEN,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "scope": "orchestration:read",
                })
            case "/oauth/mcp/revoke":
                self.revoked.append(str((await request.post())["token"]))
                return web.Response()
            case _:
                form = await request.post()
                if form["subject_token"] != "GOOD":
                    return web.json_response({"error": "invalid_grant"}, status=400)
                scope = form.get("scope", "a b")
                token = {"access_token": NATIVE_TOKEN, "expires_in": 3600, "scope": scope}
                return web.json_response(token)

    async def ticket(self, request: web.Request) -> web.Response:
        if request.headers.get("authorization") != f"Bearer {NATIVE_TOKEN}":
            return web.json_response({"error": "unauthorized"}, status=401)
        return web.json_response({"ticket": "t/1+"})

    async def socket(self, request: web.Request) -> web.WebSocketResponse:
        assert request.query["wsTicket"] == "t/1+"
        socket = web.WebSocketResponse()
        await socket.prepare(request)
        rpc = Rpc(socket, self.received)
        await self.script(rpc)
        await rpc.drain()
        return socket


@pytest.fixture
async def environment() -> AsyncIterator[Environment]:
    environment = Environment()
    app = web.Application()
    app.router.add_get("/.well-known/t3/environment", environment.descriptor)
    app.router.add_route("*", "/mcp", environment.mcp)
    app.router.add_get("/.well-known/oauth-authorization-server", environment.oauth)
    app.router.add_post("/oauth/{path:.*}", environment.oauth)
    app.router.add_post("/api/auth/websocket-ticket", environment.ticket)
    app.router.add_get("/ws", environment.socket)
    async with TestServer(app) as server:
        environment.url = str(server.make_url("")).rstrip("/")
        yield environment


@pytest.fixture
def config_home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    return tmp_path
