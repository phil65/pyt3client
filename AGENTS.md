# AGENTS.md

Thin, typed Python client for [T3 Code](https://github.com/pingdotgg/t3code)
environments. It talks to an environment's MCP endpoint (`/mcp`), the interface T3
Code offers outside agents and scripts.

This file maps the parts of upstream that matter here, so you don't have to
rediscover them. Paths below are relative to the t3code repository. To read
upstream: `git clone --depth 1 https://github.com/pingdotgg/t3code`. The upstream
code is TypeScript built on Effect.

## Layout

| Path | What |
|---|---|
| `src/pyt3client/auth.py` | `pair()`: headless OAuth sign-in with a pairing code. `revoke()`: RFC 7009 token revocation. `fetch_descriptor()`. |
| `src/pyt3client/mcp.py` | Minimal MCP Streamable HTTP JSON-RPC client (`McpHttpSession`). |
| `src/pyt3client/client.py` | `T3Client`: typed `call(spec, params)`, `call_raw`, `wait_for_thread`, `list_tools`. |
| `src/pyt3client/tool.py` | `ToolSpec[In, Out]` and `JsonOutput`. |
| `src/pyt3client/cli/` | `pyt3` CLI (typer, `cli` extra; never imported by the library), split by domain (`_common`, `app`, `auth`, `threads`, `projects`, `env`, `automation`, `forge`, `tools`). Tests inject a transport via `Runtime` as `obj=`. |
| `src/pyt3client/credentials.py` | Saved sign-ins (`pyt3 login`): `load()`, `select()`, `save()`, `is_expired()`; native ones (`pyt3 login-native`) in `load_native()` / `save_native()` under the same aliases. No typer, so library users such as agentpool can read them. |
| `src/pyt3client/native/` | Native WebSocket RPC (`native` extra): `sign_in_native()`, `websocket_url()`, `RpcSocket` (Effect RPC framing), `T3NativeClient` (`subscribe_thread` / `subscribe_shell`, `dispatch`, `respond_to_request`, links: `link_environment` / `list_links` / `unlink_environment`, moves: `handoff_options` / `start_handoff` / `cancel_handoff` / `adopt_handoff`, `set_thread_group`), hand-written models. |
| `src/pyt3client/models/tools.py` | **Generated.** Input/output models + one `ToolSpec` constant per tool. Do not edit. |
| `src/pyt3client/models/{auth,environment}.py` | Hand-written mirrors of upstream contracts. |
| `schemas/mcp_tools.json` | Snapshot of a real server's `tools/list` (input + output JSON Schemas). |
| `scripts/generate_models.py` | Snapshot (`fetch`) and codegen (`generate`). Holds schema patches. |

## Commands

```bash
uv sync --all-groups
uv run pytest                                   # unit tests; integration tests skip
uv run ruff check . && uv run ruff format --check . && uv run ty check
uv run --group codegen scripts/generate_models.py generate              # from snapshot
uv run --group codegen scripts/generate_models.py fetch --url URL --token TOKEN  # re-snapshot
```

## Testing against a real server

**Never touch the user's live install** (`~/.t3/userdata`): don't start a server
against it and don't write to it. Run an isolated server with its own data
directory and port:

```bash
# Strip inherited Claude env vars (see below), then serve on a scratch dir + port.
env $(env | grep -oE '^(ANTHROPIC_[A-Z_]*|CLAUDECODE|CLAUDE_[A-Z_]*)' | sed 's/^/-u /') \
  t3 serve --base-dir /tmp/t3home --port 39731 --host 127.0.0.1 --no-browser /tmp/t3proj
t3 auth pairing create --base-dir /tmp/t3home --ttl 10m --json   # "credential" is the code
T3_URL=http://127.0.0.1:39731 T3_PAIRING_CODE=<code> uv run pytest -m integration
```

The `serverInstallation.baseDir` in the descriptor names the launcher install, not
the data directory. The data lands under `--base-dir`/userdata. A first start runs
migrations there, which is how you can tell it's isolated.

**Start the server without `ANTHROPIC_API_KEY` and `CLAUDECODE` / `CLAUDE_*`.**
When you launch it from inside a Claude Code session, it inherits them, and the
`claudeAgent` provider then runs on that API key ("Credit balance is too low")
instead of the user's subscription login in `~/.claude/.credentials.json`. With
the subscription, agent turns cost nothing extra, so tests may run real turns.
`test_agent_turn_and_follow_up` does: Haiku, about 8 s. The server also finds a
signed-in `claude` outside its `PATH`. To rule out agent turns, start it with
`"providerInstances": {"claudeAgent": {"driver": "claudeAgent", "enabled": false}}` in
`<base-dir>/userdata/settings.json`; that test is then skipped. To run it without a
model, let that id start a fake agent instead: `{"driver": "acpRegistry", "enabled": true,
"config": {"source": "local", "agentId": "echo", "commandPath": "<script>"}}`, where the
script speaks ACP v1 over stdio (`initialize`, `session/new` with a model whose id contains
`haiku`, `session/prompt`) and answers with the word it is asked for.

## How the client fits T3 Code

### Two client surfaces upstream; this package uses the MCP one

1. **`/mcp` (used here).** MCP over Streamable HTTP plus OAuth 2.1. It's the
   supported route for outside agents. User docs: `docs/user/outside-agents.md`.
   Tool reference: `docs/orchestration-v2/orchestrator-mcp-server.md`.
2. **Native RPC (`pyt3client.native`).** This is what web, desktop and mobile use.
   REST lives under `/api` (`packages/contracts/src/environmentHttp.ts`). The
   WebSocket is Effect RPC at `/ws?orchestrationProtocol=2&wsTicket=…` with JSON
   frames:
   `{"_tag":"Request","id","tag","payload","headers":[]}` →
   `{"_tag":"Chunk","requestId","values"}` /
   `{"_tag":"Exit","requestId","exit":{"_tag":"Success"|"Failure",...}}`, plus
   `Ack`, `Interrupt`, `Ping`/`Pong` (vendored at
   `.repos/effect/packages/effect/src/rpc/RpcMessage.ts`). Methods are in
   `packages/contracts/src/rpc.ts` and `orchestrationV2.ts`
   (`ORCHESTRATION_V2_WS_METHODS`). Auth goes: pairing code →
   `POST /oauth/token` (token exchange with
   `subject_token_type=urn:t3:params:oauth:token-type:environment-bootstrap`) →
   bearer → `POST /api/auth/websocket-ticket` → socket. A working end-to-end
   example is `apps/server/scripts/verify-background-live.ts`. **An MCP token
   (subject `mcp-client`) is rejected on this surface, and a native bearer on
   `/mcp`**, so a client of both holds two sign-ins.

   Remote clients exchange a one-time pairing *token* (`t3 auth pairing create`;
   not the MCP pairing code) the same way (upstream
   `packages/client-runtime/src/authorization/remote.ts`,
   `bootstrapRemoteBearerSession`). Found live (2026-11-22):
   - The stream is `snapshot`, then `event`s; `turn-item.updated` carries whole
     items. Long assistant and reasoning texts grow in place (`streaming: true`,
     updates about 0.5 s apart). Over `/mcp` the same message only shows once done.
   - Approvals: an `approval_request` item (`status: waiting`, `requestId`,
     `requestKind`, `prompt`) plus `runtime-request.updated`. Answer with the
     `runtime-request.respond` command (`decision`) via `dispatchCommand`.
   - Read-only commands (`ls`) need no approval even in `approval-required`.
   - Ack every `Chunk`; the server waits for it before sending more.
   - A resume cursor is a sequence plus its `eventLogId` (since 0.1.18-nightly.20261223.6670):
     a server restored from a backup reuses sequences, and answers a pair it does not hold
     with a snapshot. The shell snapshot has the id; for a thread only the `synchronized`
     marker does, which is sent only with `requestCompletionMarker: true`.

### Sign-in (`auth.py`)

This ports upstream `PeerLinks.signIn` (`apps/server/src/peer/PeerLinks.ts`): register →
`POST /oauth/mcp/decision` with `{"_tag":"pairing-code", access, code}` → read
`code` from the returned `redirectTo` → `POST /oauth/mcp/token` with the PKCE verifier.
Nothing listens on the loopback redirect URI. Server side:
`apps/server/src/auth/mcpOAuthHttp.ts` and `apps/server/src/auth/McpOAuth.ts`.
Schemas: `packages/contracts/src/auth.ts`.

- Access levels (`AuthMcpClientAccess`) map to scopes through `mcpClientScopes`. A
  plain pairing code must carry those scopes. App approval codes (`AUTO-…`,
  `FULL-…`, …) fix their own level (`parseMcpApprovalCode`).
- Tokens last 30 days and don't renew. Revoke them with `revoke()` (`POST /oauth/mcp/revoke`, RFC 7009) or in Settings → Sharing & access.
- The server derives the issuer and resource from Host and `X-Forwarded-Proto`, so a
  proxy that rewrites them breaks sign-in.
- Don't register with `software_id: t3code-peer-link`. That marks a *linked
  environment* and fences its work (`apps/server/src/mcp/linkOrigin.ts`).

### MCP transport (`mcp.py`)

This mirrors `apps/server/src/peer/PeerMcpClient.ts`. Protocol `2025-06-18`. The
session comes from the `mcp-session-id` header; after that, every request needs
`mcp-protocol-version` (or the server answers 400). Sessions live in server memory:
a 404 means re-initialize. A request with an `Origin` header gets 403
(`apps/server/src/mcp/McpHttpServer.ts`). The optional `t3-mode-limit:
<runtime>/<interaction>` header only ever narrows access
(`MODE_LIMIT_HEADER` in `apps/server/src/mcp/McpInvocationContext.ts`).

### Tool results and errors (`client.py`)

- Success: one JSON text block, plus `structuredContent` for tools with an
  `outputSchema`.
- Refusal: `isError: true` with the text
  `{"_tag":"OrchestratorMcpFailure","code","message"}` → `T3ToolError`. Codes come
  from `OrchestratorMcpFailure` in `packages/contracts/src/orchestratorMcp.ts`.
- A JSON-RPC `error` (unknown tool, bad arguments) → `T3McpError`.
- `t3_thread_read` leaves fields out for a thread's own agent (a missing item `status`
  means `completed`; later pages only identify the thread), so most of its model is
  optional. Outside clients still get every field (`threadReadPageFor` in
  `apps/server/src/mcp/OrchestratorMcpService.ts`).
- `t3_thread_wait` is split into ≤45 s calls (matching upstream `MAX_WAIT_TIMEOUT_MS`). The server sends nothing during a
  wait, and T3 Connect drops idle requests after about 100 s (see "Peer links" in
  `docs/internals/remote.md`).

### Server policy we've observed (useful when a call is refused)

- Project tools (`t3_project_create/update/delete`) need a **full-access** client:
  `capability_denied` otherwise.
- `t3_thread_launch` in a project with no default model needs `model_selection`.
  Pick one from `orchestrator_capabilities`.
- Tools that act *as the calling thread* (`delegate_task`, `task_status`,
  `create_threads`, `request_secret`, …) aren't offered to outside clients. Calling
  them returns `thread_credential_required`. Use `t3_thread_launch` and
  `t3_thread_wait` instead.
- A thread a client starts or steers can never run above the client's approved
  level, or above its `t3-mode-limit`.
- Linking and moving are thread-only over `/mcp`: `t3_environment_link` answers
  `thread_credential_required`, `t3_thread_handoff` answers `invalid_request` ("Only
  an agent running in a T3 thread can ask to move it"; it only proposes a move to
  the user). `t3_environment_links`, `t3_environment_unlink`, `t3_thread_group`
  and `t3_thread_force_stop` work for outside clients. Clients link and move over
  native RPC (`peerLinks.link`, `threadHandoff.*`).

### Linked environments and moves (found live, 2026-12-08, 0.1.16-nightly.5927)

Two isolated servers (A on 39731, B on 39732, Linked environments on in both),
B with a project whose git remote matches A's:

- `peerLinks.link` with a pairing code from B (`t3 auth pairing create` there)
  returns the `PeerLink`; `peerLinks.list` shows it `reachable`.
- `threadHandoff.options` for a thread on A lists B with B's matching project
  (repository identity from the git remote) as `projectId`.
- `threadHandoff.start` on an idle thread returned `departed` at once, with
  `threadId: thread:import:<hex>` on B. The thread's group moved with it. The copy
  on A stays listed (read-only), so the shell keeps `handoff` on it; a
  `thread.removed` shell item only means archived or deleted.

## Generated models: how and why

The tools are defined in `apps/server/src/mcp/toolkits/*/tools.ts` (Effect Schema)
and advertised as JSON Schema after `apps/server/src/mcp/advertisedJsonSchema.ts`
simplifies them. Rather than port TypeScript by hand, we snapshot the advertised
schemas and generate Pydantic models with
[oxmodel](https://github.com/phil65/oxmodel):

- **Schema patches.** Where the advertised schema is `{}` but the contract is
  precise, the canonical form is restored. The `ModelSelection` advertised is the
  lenient decode side (`ModelSelectionSource` in
  `packages/contracts/src/modelSelection.ts`). We use the wire form
  `{instanceId, model, options?: [{id, value}]}`. Re-check the patches whenever you
  re-snapshot.
- **Aliases.** Models subclass `models/_base.T3Model` (`alias_generator=to_camel`), so
  only names the generator can't produce (`_tag`, `async`) have an alias of their own
  (`camel_aliases=True`). With one on every field, pyright flags every
  `Model(snake_name=...)` call.
- **Names.** Nested objects are named after their place
  (`ThreadLaunchInputWorkspaceStrategy`), identical ones share the first name
  (`merge_classes=True`). To give one a name of its own, add it to `defs` in
  `generate()`, as for `ModelSelection`.
- `tests/test_models.py` checks every model's wire names, and the registry's
  `read_only` flags, against the snapshot. If it fails after regeneration, the
  generator is wrong.

To see what changed upstream, diff the watched paths of `.repodeck.toml` in a clone
(`git clone --filter=blob:none`, then `git diff <pin>..v<version> -- <paths>`): GitHub's
compare API stops at 300 files, so "0 watched files changed" can be wrong. Pin the
native contracts to the commit of the release you snapshot.

To bump to a newer T3 Code: start an isolated server on the new version, run
`fetch`, review the diff of `schemas/mcp_tools.json` and `models/tools.py`, then run
the tests and the integration tests. The installed `t3` stays untouched if you run
the release's self-contained build instead: download
`t3-<version>-linux-x64.tar.gz` and `SHA256SUMS` from the GitHub release
`v<version>`, check the sum, unpack it to a scratch folder and run its `t3 serve`
with a scratch `HOME` and `--base-dir`.

**Switch the betas on before `fetch`**: tools behind Labs settings are only
advertised while they are on (`McpSchema.EnabledWhen` in
`apps/server/src/mcp/McpInvocationContext.ts`). Before the first start, write
`<base-dir>/userdata/settings.json`:

```json
{"threadGroupsEnabled": true, "workflowsEnabled": true, "guestSharingEnabled": true,
 "reviewGuidesEnabled": true, "agentFeedback": {"mode": "on-request"}}
```

Without it the snapshot misses `t3_thread_group` and `t3_feedback`. Linked
environments stopped being a Labs beta in 0.1.16-nightly.6030 (on unless a managed
policy turns them off); servers before that also need `"linkedEnvironmentsEnabled":
true`, or `t3_environment_link(s)`, `t3_environment_unlink` and `t3_thread_handoff`
are missing. Sign in with
`access="full-access"` and give the project folder a GitHub remote, or the forge
tools are left out too.

## Specs

| Spec | URL | Targets | Code | Update check |
|---|---|---|---|---|
| T3 Code MCP tools (orchestrator MCP) | https://github.com/pingdotgg/t3code/blob/e642c1fa8fc2a4ee34376427185afc6b5859538d/packages/contracts/src/orchestratorMcp.ts | T3 Code `0.1.19-nightly.20261227.6859` (tag `v0.1.19-nightly.20261227.6859` = commit `e642c1fa8fc2a4ee34376427185afc6b5859538d`; `serverInfo` in `schemas/mcp_tools.json`) | `src/pyt3client/models/tools.py` (generated), `schemas/mcp_tools.json`, `scripts/generate_models.py` | https://github.com/pingdotgg/t3code/releases; re-snapshot with `scripts/generate_models.py fetch` |
| T3 Code native WebSocket RPC | https://github.com/pingdotgg/t3code/blob/e642c1fa8fc2a4ee34376427185afc6b5859538d/packages/contracts/src/environment.ts | `ORCHESTRATION_PROTOCOL_VERSION` 2 (`ORCHESTRATION_PROTOCOL` in `src/pyt3client/native/client.py`) | `src/pyt3client/native/` | upstream `packages/contracts/src/environment.ts`, `rpc.ts` (`threadHandoff.*`, `peerLinks.*`), `orchestrationV2.ts`, `peerLink.ts` |
| Model Context Protocol (Streamable HTTP) | https://modelcontextprotocol.io/specification/2025-06-18 | 2025-06-18 (`PROTOCOL_VERSION` in `src/pyt3client/mcp.py`, same as upstream `apps/server/src/peer/PeerMcpClient.ts`) | `src/pyt3client/mcp.py` | upstream `PeerMcpClient.ts` |
