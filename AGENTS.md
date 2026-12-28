# AGENTS.md

Thin, typed Rust client for [T3 Code](https://github.com/pingdotgg/t3code) environments, with Python
bindings and a CLI. It talks to an environment's MCP endpoint (`/mcp`), the interface T3 Code offers
outside agents and scripts, and to the native WebSocket RPC of its own apps.

Before 1.0 this was pure Python (tag `v0.12.0`) in `phil65/pyt3client`, as this repository was
called. The crates are called `t3client*`, the Python package and its command `pyt3client` and
`pyt3`. [t3client-blood](https://github.com/phil65/t3client-blood) is a port to Blood that follows
this repository.

This file maps the parts of upstream that matter here, so you don't have to rediscover them.
Upstream paths below (`apps/…`, `packages/…`, `docs/…`) are relative to the t3code repository. To
read upstream: `git clone --depth 1 https://github.com/pingdotgg/t3code`. The upstream code is
TypeScript built on Effect.

## Layout

| Path | What |
|---|---|
| `crates/t3client/` | The library. |
| `… src/auth.rs` | `pair()`: headless OAuth sign-in with a pairing code. `revoke()`: RFC 7009. `fetch_descriptor()`. |
| `… src/mcp.rs` | Minimal MCP Streamable HTTP JSON-RPC client (`McpHttpSession`, private). |
| `… src/client.rs` | `T3Client`: typed `call(&SPEC, &params)`, `call_raw`, `wait_for_thread`, `list_tools`. |
| `… src/tool.rs`, `src/rules.rs` | `ToolSpec<In, Out>`, `AnyTool` (one whose types are only known at run time), and the check of advertised limits. |
| `… src/json.rs` | Decoding with paths in errors; unpaired surrogates; auth answers without their values. |
| `… src/credentials.rs` | `CredentialStore`: saved sign-ins, MCP and native (`~/.config/pyt3client/credentials.json`). |
| `… src/native/` | Native WebSocket RPC: `rpc.rs` (Effect RPC framing), `client.rs` (`sign_in_native`, `T3NativeClient`), `models.rs` (hand-written). |
| `… src/models/tools.rs` | **Generated.** Input/output types + one `ToolSpec` constant per tool. Do not edit. |
| `… src/models/{auth,environment,wait}.rs` | Hand-written mirrors of upstream contracts. `common.rs` has the macros of the generated enums and unions. |
| `crates/t3client-cli/` | The `pyt3` command, split by domain: a library (`main_with`) for the binary and the Python package's script. |
| `crates/t3client-py/` | Async-only PyO3 bindings: `src/` (`_pyt3client`), `python/pyt3client/` (typed wrapper, stub, **generated** `tools.py`). |
| `crates/t3client-codegen/` | Snapshot (`fetch`) and codegen (`generate`, `check`). `patch.rs` holds the schema patches, `names.rs` the names of types. |
| `crates/t3client-testing/` | Fake environments on loopback ports for the tests of the library and the CLI. Not published. |
| `schemas/mcp_tools.json` | Snapshot of a real server's `tools/list` (input + output JSON Schemas). |

## Commands

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                                 # integration tests are ignored
cargo run -p t3client-codegen -- generate              # from the snapshot
cargo run -p t3client-codegen -- check                 # are the generated files current?
T3_TOKEN=… cargo run -p t3client-codegen -- fetch --url URL   # re-snapshot, then generate
```

Building the bindings needs Python 3.14. Cargo takes the first `python3` it finds; if that is an
older one: `export PYO3_PYTHON=$(uv python find 3.14)`.

```bash
cd crates/t3client-py
uv sync && uv run pytest
uv sync --reinstall-package pyt3client                # after Rust changes
uv run ruff check && uv run ruff format --check && uv run ty check   # rules: ../../ruff.toml
```

If `mbx` is installed, build through it as in githarbor-rs, and don't mix it with plain `cargo` in
one checkout.

## Conventions

- Rust edition 2024, `resolver = "3"`, MSRV 1.95.
- **Tokens never show up in `Debug` output, logs or errors.** They are `secrecy::SecretString`s;
  `Serialize` of the credentials writes them out, for the store only. Answers to sign-in requests are
  decoded with `json::decode_auth`, whose errors leave out the values. `Error::request` drops the
  request's URL, because the socket's has a one-time ticket. In Python, `repr` leaves tokens out, and
  only `access_token` returns one.
- **A newer server must not break decoding.** Output types keep unknown fields in `extra`, enums
  have `Unrecognized(String)` and tagged unions `Unrecognized(Map)`; all are written back as they
  came. Input types refuse unknown fields: there a typo is ours.
- Limits that the schemas advertise (lengths, item counts, ranges) are checked before a call is
  sent (`Error::Arguments`).
- `reqwest` is built without `http2`: the WebSocket is an HTTP/1.1 upgrade of a `reqwest` request,
  so that proxies and TLS roots work the same on both surfaces.

## The Python API: why plain dicts

The ~70 tools have some 340 types. The choice was between a Python class for each and plain data:

- Data is `TypedDict`s with the **wire names** (`{"threadId": …}`), generated into `tools.py` next to
  the Rust types. `ToolSpec[In, Out]` ties a tool's name to its two types, so that type checkers know
  the keys, required ones and literals of `t3.call(THREAD_LAUNCH, {…})` and of its result.
- Rust checks both ways at run time, with the same types it uses itself (`AnyTool`), and hands on
  the payload unchanged. So the binding of all tools is a single function (`T3Client.call`), a new
  tool needs no binding code, and nothing a newer server sends gets lost.
- The names are the server's, so its schemas and docs, `call_raw` and `pyt3 call` all read the same.
- What has behaviour, identity or a secret is a class: clients, subscriptions, sign-ins, the store,
  errors.

What it costs: keys instead of attributes, and `.get()` for optional ones. Native models are
hand-written on both sides: when you change `native/models.rs`, change `models.py` too.

Parameters that don't fit raise `ValueError` or `TypeError` (as Pydantic's `ValidationError` is a
`ValueError`); everything the server or the network does raises a `T3Error`. All I/O is async except
for `CredentialStore`, which is a small local file. Cancelling a call drops the request here; what the
server already does goes on.

## Testing against a real server

**Never touch the user's live install** (`~/.t3/userdata`): don't start a server against it and don't
write to it. Run an isolated server with its own data directory and port. The installed `t3` stays
untouched if you run the release's self-contained build: download `t3-<version>-linux-x64.tar.gz` and
`SHA256SUMS` from the GitHub release `v<version>`, check the sum, unpack it to a scratch folder and
run its `t3 serve` with a scratch `HOME` and `--base-dir`:

```bash
# Strip inherited Claude env vars (see below), then serve on a scratch dir + port.
env $(env | grep -oE '^(ANTHROPIC_[A-Z_]*|CLAUDECODE|CLAUDE_[A-Z_]*)' | sed 's/^/-u /') \
  HOME=/tmp/t3home t3 serve --base-dir /tmp/t3base --port 39741 --host 127.0.0.1 --no-browser /tmp/t3proj
t3 auth pairing create --base-dir /tmp/t3base --ttl 10m --json   # "credential" is the code

export T3_URL=http://127.0.0.1:39741 T3_PAIRING_CODE=<code> T3_NATIVE_TOKEN=<another code>
cargo test -p t3client --test integration -- --ignored
cd crates/t3client-py && uv run pytest tests/test_integration.py     # needs two fresh codes
```

Codes are single use. The test that links and moves needs a second server with a project whose git
remote is the same: `T3_PEER_URL`, `T3_PEER_CODE`, and the first one's project folder in
`T3_PROJECT` (add it with `t3 project add --base-dir … <folder>`). Without them it is skipped.

A first start runs migrations under `--base-dir`, which is how you can tell it's isolated. The
`serverInstallation.baseDir` in the descriptor names the launcher install, not the data directory.

**Start the server without `ANTHROPIC_API_KEY` and `CLAUDECODE` / `CLAUDE_*`.** When you launch it
from inside a Claude Code session, it inherits them, and the `claudeAgent` provider then runs on that
API key instead of the user's subscription login. The server also finds a signed-in `claude` outside
its `PATH`. The tests that run agent turns use the provider id `claudeAgent` and prefer a model whose
name contains `haiku`. To run them without a model, let that id start a fake agent, in
`<base-dir>/userdata/settings.json`:

```json
{"providerInstances": {"claudeAgent": {"driver": "acpRegistry", "enabled": true,
  "config": {"source": "local", "agentId": "echo", "commandPath": "<script>"}}}}
```

The script speaks ACP v1 over stdio (`initialize`, `session/new` with a model whose id contains
`haiku`, `session/prompt`). It answers "Reply with exactly the word X" with X; for a prompt with
`APPROVE` it sends `session/request_permission` for a command first, and answers `ANSWERED` plus the
JSON of the outcome.

## How the client fits T3 Code

### Two client surfaces upstream

1. **`/mcp`.** MCP over Streamable HTTP plus OAuth 2.1. It's the supported route for outside agents.
   User docs: `docs/user/outside-agents.md`. Tool reference:
   `docs/orchestration-v2/orchestrator-mcp-server.md`.
2. **Native RPC (`t3client::native`).** This is what web, desktop and mobile use. REST lives under
   `/api` (`packages/contracts/src/environmentHttp.ts`). The WebSocket is Effect RPC at
   `/ws?orchestrationProtocol=2&wsTicket=…` with JSON frames:
   `{"_tag":"Request","id","tag","payload","headers":[]}` →
   `{"_tag":"Chunk","requestId","values"}` /
   `{"_tag":"Exit","requestId","exit":{"_tag":"Success"|"Failure",...}}`, plus `Ack`, `Interrupt`,
   `Ping`/`Pong` (vendored at `.repos/effect/packages/effect/src/rpc/RpcMessage.ts`). Methods are in
   `packages/contracts/src/rpc.ts` and `orchestrationV2.ts` (`ORCHESTRATION_V2_WS_METHODS`). Auth
   goes: pairing token → `POST /oauth/token` (token exchange with
   `subject_token_type=urn:t3:params:oauth:token-type:environment-bootstrap`) → bearer →
   `POST /api/auth/websocket-ticket` → socket. A working end-to-end example is
   `apps/server/scripts/verify-background-live.ts`, the remote clients' sign-in
   `packages/client-runtime/src/authorization/remote.ts` (`bootstrapRemoteBearerSession`).

**An MCP token (subject `mcp-client`) is rejected on the native surface, and a native bearer on
`/mcp`**, so a client of both holds two sign-ins.

Found live on the native surface (since 2026-11-22):

- The stream is `snapshot`, then `event`s; `turn-item.updated` carries whole items. Long assistant
  and reasoning texts grow in place (`streaming: true`, updates about 0.5 s apart). Over `/mcp` the
  same message only shows once done.
- Approvals: an `approval_request` item (`status: waiting`, `requestId`, `requestKind`, `prompt`)
  plus `runtime-request.updated`. Answer with the `runtime-request.respond` command (`decision`) via
  `dispatchCommand`.
- Read-only commands (`ls`) need no approval even in `approval-required`.
- Ack every `Chunk`; the server waits for it before sending more. The client acks a chunk when its
  reader comes to it, so a slow reader slows the server instead of filling memory.
- A resume cursor is a sequence plus its `eventLogId` (since 0.1.18-nightly.20261223.6670): a server
  restored from a backup reuses sequences, and answers a pair it does not hold with a snapshot. The
  shell snapshot has the id; for a thread only the `synchronized` marker does, which is sent only
  with `requestCompletionMarker: true`.

### Sign-in (`auth.rs`)

This ports upstream `PeerLinks.signIn` (`apps/server/src/peer/PeerLinks.ts`): register →
`POST /oauth/mcp/decision` with `{"_tag":"pairing-code", access, code}` → read `code` from the
returned `redirectTo` → `POST /oauth/mcp/token` with the PKCE verifier. Nothing listens on the
loopback redirect URI. Server side: `apps/server/src/auth/mcpOAuthHttp.ts` and
`apps/server/src/auth/McpOAuth.ts`. Schemas: `packages/contracts/src/auth.ts`.

- Access levels (`AuthMcpClientAccess`) map to scopes through `mcpClientScopes`. A plain pairing code
  must carry those scopes. App approval codes (`AUTO-…`, `FULL-…`, …) fix their own level
  (`parseMcpApprovalCode`).
- Tokens last 30 days and don't renew. Revoke them with `revoke()` (`POST /oauth/mcp/revoke`,
  RFC 7009) or in Settings → Sharing & access.
- The server derives the issuer and resource from Host and `X-Forwarded-Proto`, so a proxy that
  rewrites them breaks sign-in.
- Don't register with `software_id: t3code-peer-link`. That marks a *linked environment* and fences
  its work (`apps/server/src/mcp/linkOrigin.ts`).
- Every session starts by comparing the descriptor's `environmentId` with that of the credentials,
  before the token is sent.

### MCP transport (`mcp.rs`)

This mirrors `apps/server/src/peer/PeerMcpClient.ts`. Protocol `2025-06-18`. The session comes from
the `mcp-session-id` header; after that, every request needs `mcp-protocol-version` (or the server
answers 400). Sessions live in server memory: a 404 means re-initialize. A request with an `Origin`
header gets 403 (`apps/server/src/mcp/McpHttpServer.ts`). The optional `t3-mode-limit:
<runtime>/<interaction>` header only ever narrows access (`MODE_LIMIT_HEADER` in
`apps/server/src/mcp/McpInvocationContext.ts`).

### Tool results and errors (`client.rs`)

- Success: one JSON text block, plus `structuredContent` for tools with an `outputSchema`.
- Refusal: `isError: true` with the text `{"_tag":"OrchestratorMcpFailure","code","message"}` →
  `Error::Tool`. Codes come from `OrchestratorMcpFailure` in
  `packages/contracts/src/orchestratorMcp.ts`.
- A JSON-RPC `error` (unknown tool, bad arguments) → `Error::Mcp`.
- `t3_thread_read` leaves fields out for a thread's own agent (a missing item `status` means
  `completed`; later pages only identify the thread), so most of its type is optional. Outside
  clients still get every field (`threadReadPageFor` in
  `apps/server/src/mcp/OrchestratorMcpService.ts`).
- `t3_thread_wait` is split into calls of at most 15 s (the server's limit is 45 s,
  `MAX_WAIT_TIMEOUT_MS`), with a look at pending requests between them. The server sends nothing
  during a wait, and T3 Connect drops idle requests after about 100 s (see "Peer links" in
  `docs/internals/remote.md`).

### Server policy we've observed (useful when a call is refused)

- Project tools (`t3_project_create/update/delete`) need a **full-access** client:
  `capability_denied` otherwise.
- `t3_thread_launch` in a project with no default model needs a model selection; pick one from
  `orchestrator_capabilities`. `schedule_task` refuses such a project.
- Tools that act *as the calling thread* (`delegate_task`, `task_status`, `create_threads`,
  `request_secret`, …) aren't offered to outside clients. Calling them returns
  `thread_credential_required`. Use `t3_thread_launch` and `t3_thread_wait` instead.
- The pull request and CI tools (`pull_request_*`, `ci_logs`, `ci_rerun`) act for the calling thread and
  take no `threadId`, so outside clients can't use them; the issue tools need the `issues` capability,
  which a pairing never grants. All are in `tools/list` nevertheless. `pyt3` has no commands for them.
  `watch_pull_request`, `unwatch_pull_request` and `t3_worktree_list` work with a `threadId`.
- A thread a client starts or steers can never run above the client's approved level, or above its
  `t3-mode-limit`.
- Linking and moving are thread-only over `/mcp`: `t3_environment_link` answers
  `thread_credential_required`, `t3_thread_handoff` answers `invalid_request` ("Only an agent running
  in a T3 thread can ask to move it"; it only proposes a move to the user). `t3_environment_links`,
  `t3_environment_unlink`, `t3_thread_group` and `t3_thread_force_stop` work for outside clients.
  Clients link and move over native RPC (`peerLinks.link`, `threadHandoff.*`).

### Linked environments and moves

Between two isolated servers, B with a project whose git remote matches A's:

- `peerLinks.link` with a pairing code from B (`t3 auth pairing create` there) returns the
  `PeerLink`; `peerLinks.list` shows it `reachable`.
- `threadHandoff.options` for a thread on A lists B with B's matching project (repository identity
  from the git remote) as `projectId`.
- `threadHandoff.start` on an idle thread answers once it departed, with
  `threadId: thread:import:<hex>` on B; the shell shows `departing` meanwhile. The thread's group
  moves with it. The copy on A stays listed (read-only), so the shell keeps `handoff` on it; a
  `thread.removed` shell item only means archived or deleted.

## Generated types: how and why

The tools are defined in `apps/server/src/mcp/toolkits/*/tools.ts` (Effect Schema) and advertised as
JSON Schema after `apps/server/src/mcp/advertisedJsonSchema.ts` simplifies them. Rather than port
TypeScript by hand, we snapshot the advertised schemas and generate the Rust types and the Python
`TypedDict`s from them, both from one model (`ir.rs`).

- **Schema patches** (`patch.rs`). Where the advertised schema is `{}` but the contract is precise,
  the canonical form is restored. The `ModelSelection` advertised is the lenient decode side
  (`ModelSelectionSource` in `packages/contracts/src/modelSelection.ts`). We use the wire form
  `{instanceId, model, options?: [{id, value}]}`. Re-check the patches whenever you re-snapshot.
- **Names** (`names.rs`). Nested objects are named after their place
  (`ThreadLaunchInputWorkspaceStrategy`), identical ones share a name. Give one that several tools
  use a name of its own there, as for `RuntimeMode`.
- **Limits** (`rules.rs`) become a table per tool, checked before a call.
- Non-finite numbers are advertised as `number | "Infinity" | "-Infinity" | "NaN"`: an `f64` here.
- Tools without an `outputSchema` (such as `t3_queue`) return `serde_json::Value` / `Any`.
- `crates/t3client/tests/models.rs` checks the types against the snapshot, and a test of the codegen
  crate that the committed files are current. If they fail after a regeneration, the generator is
  wrong.

To see what changed upstream, diff the watched paths of `.repodeck.toml` in a clone
(`git clone --filter=blob:none`, then `git diff <pin>..v<version> -- <paths>`): GitHub's compare API
stops at 300 files, so "0 watched files changed" can be wrong. Pin the native contracts to the commit
of the release you snapshot.

To bump to a newer T3 Code: start an isolated server on the new version, run `fetch`, review the diff
of `schemas/mcp_tools.json` and `models/tools.rs`, then run the tests and the integration tests, and
update the pins below and in `.repodeck.toml`.

**Switch the betas on before `fetch`**: tools behind Labs settings are only advertised while they are
on (`McpSchema.EnabledWhen` in `apps/server/src/mcp/McpInvocationContext.ts`). Before the first start,
write `<base-dir>/userdata/settings.json`:

```json
{"threadGroupsEnabled": true, "workflowsEnabled": true, "guestSharingEnabled": true,
 "reviewGuidesEnabled": true, "agentFeedback": {"mode": "on-request"}}
```

Without it the snapshot misses `t3_thread_group` and `t3_feedback`. Linked environments stopped being
a Labs beta in 0.1.16-nightly.6030 (on unless a managed policy turns them off); servers before that
also need `"linkedEnvironmentsEnabled": true`, or `t3_environment_link(s)`, `t3_environment_unlink`
and `t3_thread_handoff` are missing. Sign in with full access (`pyt3 login … --access full-access`)
and give the project folder a GitHub remote, or the forge tools are left out too.

## Releasing

The version is in `Cargo.toml` (`[workspace.package]`; `cargo check` and `uv lock` carry it into the lock
files). Pushing the tag `vX.Y.Z` makes `build.yml` build, test and publish the wheels (PyPI Trusted
Publishing, bound to that file name) and write the GitHub release. A manual run only builds and tests
them. Nothing publishes the crates.

## Specs

| Spec | URL | Targets | Code | Update check |
|---|---|---|---|---|
| T3 Code MCP tools (orchestrator MCP) | https://github.com/pingdotgg/t3code/blob/e642c1fa8fc2a4ee34376427185afc6b5859538d/packages/contracts/src/orchestratorMcp.ts | T3 Code `0.1.19-nightly.20261227.6859` (tag `v0.1.19-nightly.20261227.6859` = commit `e642c1fa8fc2a4ee34376427185afc6b5859538d`; `serverInfo` in `schemas/mcp_tools.json`) | `crates/t3client/src/models/tools.rs` and `crates/t3client-py/python/pyt3client/tools.py` (generated), `schemas/mcp_tools.json`, `crates/t3client-codegen/` | https://github.com/pingdotgg/t3code/releases; re-snapshot with `cargo run -p t3client-codegen -- fetch` |
| T3 Code native WebSocket RPC | https://github.com/pingdotgg/t3code/blob/e642c1fa8fc2a4ee34376427185afc6b5859538d/packages/contracts/src/environment.ts | `ORCHESTRATION_PROTOCOL_VERSION` 2 (`ORCHESTRATION_PROTOCOL` in `crates/t3client/src/native/client.rs`) | `crates/t3client/src/native/`, `crates/t3client-py/python/pyt3client/models.py` | upstream `packages/contracts/src/environment.ts`, `rpc.ts` (`threadHandoff.*`, `peerLinks.*`), `orchestrationV2.ts`, `peerLink.ts` |
| Model Context Protocol (Streamable HTTP) | https://modelcontextprotocol.io/specification/2025-06-18 | 2025-06-18 (`PROTOCOL_VERSION` in `crates/t3client/src/mcp.rs`, same as upstream `apps/server/src/peer/PeerMcpClient.ts`) | `crates/t3client/src/mcp.rs` | upstream `PeerMcpClient.ts` |
