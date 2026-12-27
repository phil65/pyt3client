# t3client-blood

A client for [T3 Code](https://github.com/pingdotgg/t3code) in Blood, ported from
[pyt3client](https://github.com/phil65/pyt3client). `blood guide` prints the language guide. How T3 Code works (sign-in,
transport, policies, traps of the server) is in pyt3client's `AGENTS.md`; read that before changing how this talks to it.

| File | Holds |
|---|---|
| `schema.blood`, `tools.blood`, `native_schema.blood`, `examples/roundtrip.blood` | **generated** by `tools/generate.py`; never edit |
| `schema/mcp_tools.json`, `schema/native.json` | what they come from: a real server's `tools/list`; the native types, written by hand after upstream's contracts |
| `wire.blood`, `call.blood` | helpers of the generated codecs; a tool call as a value |
| `errors.blood`, `web.blood` | `t3.Error`; HTTP requests, their limits and what goes into errors |
| `auth.blood` | pairing, revoking, the native sign-in, the socket's URL, the descriptor |
| `client.blood` | `t3.Client`: the MCP session, calls, listing tools, waiting for a thread |
| `credentials.blood` | the saved sign-ins, shared with pyt3client |
| `rpc.blood` | Effect RPC as a state machine, without I/O |
| `sockets.blood`, `native.blood` | the WebSocket as a service; `t3.native.Client` |
| `cli/` | `t3b`: `main` (commands, errors), `common`, `sign_in`, `threads`, `live` (native), `environment` (projects, env, mcp, models), `automation`, `forge`, `raw` |
| `testing/` | `fake.blood`, an environment in memory, and the library's tests |
| `examples/ask.blood`, `examples/live.blood` | the README's program; checks against a real server |

`cli`, `testing` and `examples` are packages of their own: with a `main` in it, Blood refuses a library as a dependency.

## Checks

`tools/check.sh` runs every check, CI included. Never run two `blood` builds or tests at once here: the newer stops the
older.

With `T3=…/t3 tools/check.sh` it also runs `tools/live.py`: a real server with a new home, data folder and project, and
`tools/echo_agent.py` as an agent without a model. Get the server from the
[release](https://github.com/pingdotgg/t3code/releases) named in the Specs table: `t3-<version>-linux-x64.tar.gz`, checked
against `SHA256SUMS`, unpacked anywhere. **Never let these checks at a T3 Code that someone uses** (`~/.t3/userdata`).

Tests of the library run against `t3.testing.Fake`, which is as strict as the server about headers, sessions and the
OAuth flow, and those in `cli/` run whole command lines against it. `std.sys.Clock.Test` makes waiting take no time.

## Decisions

- **Neither `mcp` ([mcp-blood](https://github.com/phil65/mcp-blood)) nor `acp`
  ([acp-blood](https://github.com/phil65/acp-blood)) is a dependency.** T3 Code needs `initialize`, `tools/list` and
  `tools/call` of one revision, which are some 200 lines here; `mcp` brings both eras of the protocol, its whole schema and
  a connection per request, and its OAuth has no way in for a pairing code. Blood's own `pkg/http` has a client with
  kept connections and a WebSocket. Adapted from the two: the generator's approach, the helpers of the codecs and PKCE.
- **The program provides the network.** The library needs `http.Client` and `t3.Sockets`, so tests replace both.
- **Input types leave out what is not set, output types write it as `null`** and keep unknown members, as the Python
  models dump. `std.FieldPatch` is for the one input where `null` differs from nothing (`beforeRunId`).
- **Everything the server may extend is open**: enums and output unions have `Other`, input enums too.
- **No error quotes a value it could not read**, only where it was and what should be there: a token could be in it. The
  socket's URL with its ticket never gets into an error either.
- **`wait_for_thread` asks every 15 s**, as upstream's own CLI, though the server would take 45 s: a pending approval
  shows only between two waits.

## Traps

Of Blood 0.0.24:

- A method of a `priv` type is not found from another file of the same namespace, even if the method is `pub`, while a
  free function is. Hence `pub enum ThreadVerb` in `cli/`.
- A layer for two services that both have an operation `open` ends the compiler (`internal_error: direct seal encode`).
  Hence `Sockets.dial`.
- A test and a function of one namespace cannot have the same name.
- `try { … } catch { e => … }` binds one error type. With two, name every other one first.
- `f(x)?.field` in `try` needs braces, and `??` on something borrowed borrows: `if x is .Some(v) { v.clone() } else { … }`.
- `mut` methods need a variable: `client().call(…)` does not compile.
- An unannotated `[…]` is an array of fixed size: write `let xs: Vec<str> = […]`.
- `std.url.push_query` writes one pair and no `&` before it.
- The current folder needs FFI (`std.sys.cwd`); `std.sys.Fs.resolve(".")` does not.
- Blood reads neither `HTTPS_PROXY` nor `SSL_CERT_FILE`. `t3b` reads the second itself (`Roots` in `cli/main.blood`).
- Blood checks a dependency's use of `.Env` only outside the workspace, so the README's `caps` are right though those in
  `cli/package.blood` are fewer.

Of T3 Code, beyond those that pyt3client knows:

- The shell's stream may send its snapshot twice before `synchronized`.
- `t3_project_create` refuses a default model; set it afterwards with `t3_project_update`.
- The addresses in its OAuth metadata are `http` behind a proxy that ends TLS without `X-Forwarded-Proto`. We refuse
  those for an https environment, since a code or token would go out in clear.

## Moving to a newer T3 Code

1. Start an isolated server of the new version. Write its `<base-dir>/userdata/settings.json` before the first start, or
   tools behind Labs settings are missing from the snapshot (`SETTINGS` in `tools/live.py` has them):

   ```sh
   env -i PATH="$PATH" HOME=/tmp/t3home /tmp/t3/t3 serve --base-dir /tmp/t3base --port 39731 --host 127.0.0.1 --no-browser
   ```

   Give the project folder a GitHub remote and sign in with `--access full-access`, or the forge tools are left out.
2. `python3 -I tools/generate.py --fetch http://127.0.0.1:39731`, with the MCP token on stdin, then
   `python3 -I tools/generate.py`. It stops at shapes its codecs would get wrong. Look at the patches at its top again:
   `ModelSelection` and the open strings are not what the server advertises.
3. For the native side, compare the watched paths of `.repodeck.toml` in a clone (`git clone --filter=blob:none`, then
   `git diff <pin>..v<version> -- <paths>`; GitHub's own comparison stops at 300 files), and change `schema/native.json`
   and `native.blood`.
4. Run `tools/check.sh` with `$T3`, and update the Specs table and the pins in `.repodeck.toml`.

## Specs

| Spec | URL | Targets | Code | Update check |
|---|---|---|---|---|
| T3 Code MCP tools (orchestrator MCP) | https://github.com/pingdotgg/t3code/blob/e642c1fa8fc2a4ee34376427185afc6b5859538d/packages/contracts/src/orchestratorMcp.ts | T3 Code `0.1.19-nightly.20261227.6859` (tag `v0.1.19-nightly.20261227.6859` = commit `e642c1fa8fc2a4ee34376427185afc6b5859538d`; `serverInfo` in `schema/mcp_tools.json`) | `schema.blood`, `tools.blood` (generated), `tools/generate.py` | https://github.com/pingdotgg/t3code/releases |
| T3 Code native WebSocket RPC | https://github.com/pingdotgg/t3code/blob/e642c1fa8fc2a4ee34376427185afc6b5859538d/packages/contracts/src/environment.ts | `ORCHESTRATION_PROTOCOL_VERSION` 2 (`NATIVE_PROTOCOL` in `auth.blood`) | `native.blood`, `rpc.blood`, `schema/native.json` | upstream `packages/contracts/src/environment.ts`, `rpc.ts` (`threadHandoff.*`, `peerLinks.*`), `orchestrationV2.ts`, `peerLink.ts` |
| Model Context Protocol (Streamable HTTP) | https://modelcontextprotocol.io/specification/2025-06-18 | 2025-06-18 (`PROTOCOL_VERSION` in `client.blood`, as in upstream's `apps/server/src/peer/PeerMcpClient.ts`) | `client.blood` | upstream `PeerMcpClient.ts` |
| pyt3client | https://github.com/phil65/pyt3client | v0.12.0 (`c704a0e828d8b3744f1671dcb38dc165e4e27d3d`) | all | commits on `src/pyt3client` |
