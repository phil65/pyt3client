# pyt3client

Typed async client for [T3 Code](https://github.com/pingdotgg/t3code) environments, for Python and
Rust, with a command line. It drives T3 Code's threads, projects and agents from another program or
machine, through the two interfaces an environment has:

- **MCP** (`/mcp`), the one T3 Code offers to outside agents and scripts: every tool the server
  advertises, with types generated from the server's own JSON Schemas.
- **Native WebSocket RPC**, the one its own apps use: threads streamed live, approvals, links to
  other machines, and moving threads between them.

```bash
pip install pyt3client      # Python 3.14+, with the `pyt3` command; no Python dependencies
```

The core is Rust (since 1.0; [what changed](#coming-from-pyt3client-0x)).

## Sign in

On the machine that runs T3 Code, create a pairing code. It works once:

```bash
t3 auth pairing create      # or in the app: Settings -> Sharing & access
```

Signing in turns it into a token for 30 days, without a browser. `/mcp` and the native RPC each
need a sign-in, and so a code, of their own.

The access level picks what the client may do. A thread it starts or steers can never run above it;
to narrow it further for one client, use `mode_limit`.

| Level | Can |
|---|---|
| `read-only` | read projects, threads, providers, models |
| `approval-required` … `auto` | also start, message, wait for and stop threads |
| `full-access` | also create, update and delete projects |

Use `https`, `localhost` or Tailscale HTTPS addresses. Over plain `http` on a LAN, the pairing code
and token travel unencrypted.

## Python

```python
import asyncio

from pyt3client import T3Client, pair
from pyt3client.tools import THREAD_LAUNCH


async def main() -> None:
    # A code from `t3 auth pairing create` on the machine that runs T3 Code.
    credentials = await pair("http://127.0.0.1:3773", "PAIRING-CODE")
    async with T3Client.from_credentials(credentials) as t3:
        launched = await t3.call(
            THREAD_LAUNCH,
            {"projectId": "...", "title": "Fix tests", "message": "Fix the failing tests"},
        )
        done = await t3.wait_for_thread(launched["threadId"], run_id=launched.get("runId"))
        print(done["status"])


asyncio.run(main())
```

Every tool of the server's `/mcp` is a constant in `pyt3client.tools`. `T3Client.call` takes its
input as a plain dict and returns its output as one; both are `TypedDict`s, so a type checker knows
the keys and literals, and both are checked at run time as well: a misspelled key or a text beyond
the server's limit raises `ValueError` before anything is sent. Keys are the wire names
(`threadId`), as in the server's own schemas. Keys and literals of a newer server are passed
through; use `T3Client.call_raw` for tools that this version does not know.

Live events and approvals need the native WebSocket RPC and a sign-in of its own:

```python
from pyt3client import T3NativeClient, sign_in_native, turn_item_of

credentials = await sign_in_native("http://127.0.0.1:3773", "PAIRING-TOKEN")
async with T3NativeClient.from_credentials(credentials) as t3:
    async for item in t3.subscribe_thread(thread_id):
        if item["kind"] != "event":
            continue
        turn_item = turn_item_of(item["event"])
        if (
            turn_item
            and turn_item["type"] == "approval_request"
            and turn_item["status"] == "waiting"
        ):
            await t3.respond_to_request(thread_id, turn_item["requestId"], decision="accept")
```

`CredentialStore` reads and writes the sign-ins that the `pyt3` command saves. All errors derive from
`T3Error`; a refusal is a `T3ToolError` with the server's code (for example `thread_not_found` or
`capability_denied`).

## Command line: `pyt3`

T3 Code's own `t3` CLI only works on the machine running the server. `pyt3` signs in once and then
drives any environment it can reach, such as a homelab box over Tailscale or a VPS over T3 Connect.

```bash
uv tool install pyt3client          # or, without Python: cargo install --git https://github.com/phil65/t3client-rs t3client-cli

# Auth & environments
pyt3 login https://box.tailnet.ts.net:3773 PAIRING-CODE --name box
pyt3 login-native https://box.tailnet.ts.net:3773 PAIRING-TOKEN   # watch/approve/links/move
pyt3 envs

# Everyday thread shortcuts
pyt3 models                                    # providers, models, options
pyt3 projects                                  # list projects
pyt3 start /srv/app "Find why the tests are slow" \
    --provider claudeAgent --model claude-haiku-5-5 --wait
pyt3 threads                                   # or --search, --status, --project
echo "Now fix it" | pyt3 send <thread-id> - --wait
pyt3 show <thread-id>                          # state + latest messages
pyt3 watch <thread-id>                         # live native WS stream
pyt3 approve <thread-id> <request-id> accept   # answer native approval
pyt3 pending <thread-id>                       # pending questions
pyt3 answer <thread-id> <request-id> color=red
pyt3 interrupt <thread-id>

# Other machines (native)
pyt3 link https://vps.example:3773 PAIRING-CODE --access auto   # link this env to another
pyt3 links                                     # linked machines, access, health
pyt3 move <thread-id>                          # where it can go
pyt3 move <thread-id> vps --wait               # move it, with its code and edits
pyt3 unlink <environment-id>

# Subcommand groups & raw MCP escape hatch
pyt3 thread   # configure, rename, regenerate-title, organize, queue, transfer, group, force-stop
pyt3 project  # list, show, create, update, delete, clone, worktrees
pyt3 env      # info (version & host pressure), prefs, theme
pyt3 mcp      # list, set, remove (agent MCP servers)
pyt3 schedule # list, create, run, delete
pyt3 workflow # list, show, start, signal, questions, resume, cancel, stop
pyt3 pr       # watch, unwatch (tell a thread about a pull request's checks and merge)
pyt3 tools    # discover all server MCP tools & schemas
pyt3 call <tool> '{"key": "value"}'            # invoke any MCP tool directly
```

`start` takes a project id or any folder inside a project. Relative paths resolve against your
shell, which only makes sense when the server runs on this machine. Without `--worktree <base>` the
project's default for new threads decides where the agent works; `--local` always picks the project
folder. Every command but `logout` takes `--json` where it does not print JSON anyway. With several
saved environments, pick one with `--env <alias>` or `PYT3_ENV`.

`start --wait`, `send --wait` and `wait` exit like upstream `t3 thread --wait`: 0 when the run
completed, 1 when it failed (or on any error), 2 when the agent waits for an answer or approval, and
3 when `--timeout` ran out. A mistyped command line exits with 2 as well.

Tokens are saved in `$XDG_CONFIG_HOME/pyt3client/credentials.json` (mode 0600).
`pyt3 envs` lists them without the tokens. `pyt3 logout` revokes the
MCP token on the server (when supported and reachable) and forgets the saved sign-in, the native one
included (its token stays valid until you revoke it in T3 Code). `PYT3_LOG=t3client=debug` logs what
the client does to stderr, without tokens.

## Other machines

An environment can link to your other machines (on servers before 0.1.16-nightly.6030, turn on
Settings -> Labs -> Linked environments first). Over a link, most tools act on the other machine
when given its `environmentId`; `t3_environment_links` lists the links. Linking itself and moving a
thread go through the native RPC: `link_environment`, `handoff_options`, `start_handoff`, or
`pyt3 link` and `pyt3 move`.

The address of the other machine has to be https, Tailscale or loopback, or plain `http` to a
private IPv4 address (`10.x`, `172.16-31.x`, `192.168.x`; not a host name), which sends the code and
the link's token unencrypted. If one of several addresses is encrypted, T3 Code (0.1.19-nightly or
later) never uses the plain ones.

A move takes the conversation plus unpushed commits, uncommitted edits and new files (not ignored
files such as `.env`; at most 50 MB). The thread continues there in a new worktree, and the copy here
turns read-only. The thread has to be idle.

## Rust

The crate `t3client` is not on crates.io:
`t3client = { git = "https://github.com/phil65/t3client-rs" }`.

```rust,no_run
use t3client::models::tools::{
    ModelSelection, ORCHESTRATOR_CAPABILITIES, OrchestratorCapabilitiesInput, THREAD_LAUNCH, THREAD_READ,
    ThreadLaunchInput, ThreadReadInput,
};
use t3client::{T3Client, WaitOptions, pair};

#[tokio::main]
async fn main() -> t3client::Result<()> {
    // One time: spend the pairing code. Keep the credentials, e.g. in a `CredentialStore`.
    let credentials = pair("http://127.0.0.1:3773", "PAIRING-CODE").await?;
    let t3 = T3Client::from_credentials(&credentials)?;

    let capabilities = t3.call(&ORCHESTRATOR_CAPABILITIES, &OrchestratorCapabilitiesInput::default()).await?;
    let provider = &capabilities.providers[0];
    let launch = ThreadLaunchInput {
        project_id: Some("<project id>".into()),
        message: Some("Find why the test suite is slow.".into()),
        model_selection: Some(ModelSelection::new(&provider.provider_instance_id, &provider.models[0].id)),
        ..ThreadLaunchInput::new("Find slow tests")
    };
    let launched = t3.call(&THREAD_LAUNCH, &launch).await?;

    let options = WaitOptions { run_id: launched.run_id, ..WaitOptions::default() };
    let done = t3.wait_for_thread(&launched.thread_id, options).await?;
    // The server cuts each item's text, by default after 500 characters.
    let read = ThreadReadInput { max_chars_per_item: Some(20_000), ..ThreadReadInput::new(&launched.thread_id) };
    let transcript = t3.call(&THREAD_READ, &read).await?;
    println!("{}", done.status);
    for item in transcript.items {
        println!("{}", item.text.unwrap_or_default());
    }
    t3.close().await;
    Ok(())
}
```

A refusal is an `Error::Tool` with the server's code (for example `thread_not_found` or
`capability_denied`). For a tool newer than the generated types, use `t3.call_raw(name, arguments)`.
Fields and literals that a newer server adds to a known tool are kept rather than refused.

The native RPC:

```rust,no_run
use t3client::native::{
    ApprovalDecision, RequestResponse, Resume, T3NativeClient, ThreadStreamItem, sign_in_native,
};

async fn accept_everything(thread_id: &str) -> t3client::Result<()> {
    let credentials = sign_in_native("http://127.0.0.1:3773", "PAIRING-TOKEN").await?;
    let t3 = T3NativeClient::connect(&credentials).await?;
    let mut items = t3.subscribe_thread(thread_id, &Resume::default())?;
    while let Some(item) = items.next().await {
        let ThreadStreamItem::Event(event) = item? else { continue };
        let Some(row) = event.event.turn_item()? else { continue };
        if let ("approval_request", "waiting", Some(request)) = (&*row.r#type, &*row.status, &row.request_id) {
            let accept = RequestResponse { decision: Some(ApprovalDecision::Accept), ..RequestResponse::default() };
            t3.respond_to_request(thread_id, request, accept).await?;
        }
    }
    Ok(())
}
```

## Coming from pyt3client 0.x

1.0 replaces the Python code with bindings to a Rust core. The saved sign-ins stay valid, and the
`pyt3` commands are the same but for `pyt3 ci`, `pyt3 issue` and most of `pyt3 pr`: T3 Code only takes
those from agents inside a thread, so they never worked and are gone. `project worktrees`, `pr watch`
and `pr unwatch` need `--thread`, as the server does. What changed for Python code:

| 0.x | 1.0 |
|---|---|
| `from pyt3client.models.tools import THREAD_READ` | `from pyt3client.tools import THREAD_READ` |
| `ThreadReadInput(thread_id=…)`, a Pydantic model | `{"threadId": …}`, a `TypedDict` with the server's own names |
| `thread.thread_id` | `thread["threadId"]`; `.get()` for what the server may leave out |
| `pyt3client.native`, extra `native` | `pyt3client`, no extras |
| `pyt3client.credentials.load()`, `save()`, `select()` | `CredentialStore().load()`, `.save()`, `select_sign_in()` |
| `T3Client(…, http_client=…)` | no HTTP client of yours; in Rust there is |

- Inputs refuse misspelled keys instead of ignoring them.
- Results, and so `--json`, are as the server sent them: a field it left out is missing, not `null`.
- Literals that a newer server adds don't fail a call.
- `timeout` is for a whole request rather than for each read.

## Development

Rust 1.95 or later; the Python bindings also need [uv](https://docs.astral.sh/uv/) and Python 3.14.

```bash
cargo test --workspace
cd crates/t3client-py && uv sync && uv run pytest
```

See [AGENTS.md](https://github.com/phil65/t3client-rs/blob/main/AGENTS.md) for the upstream map: where
each protocol detail lives in the t3code repository, how the types are generated, and how to test
against an isolated server.

MIT licensed.
