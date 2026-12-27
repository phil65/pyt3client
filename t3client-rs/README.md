# t3client-rs

Typed async client for [T3 Code](https://github.com/pingdotgg/t3code) environments, in Rust, with
Python bindings and a command line. It drives T3 Code's threads, projects and agents from another
program or machine, through the two interfaces an environment has:

- **MCP** (`/mcp`), the one T3 Code offers to outside agents and scripts: every tool the server
  advertises, with types generated from the server's own JSON Schemas.
- **Native WebSocket RPC**, the one its own apps use: threads streamed live, approvals, links to
  other machines, and moving threads between them.

It is a port of [pyt3client](https://github.com/phil65/pyt3client) and shares its saved sign-ins.

| Package | What |
|---|---|
| [`t3client`](crates/t3client) | the Rust library |
| [`t3client-rs`](crates/t3client-py) (module `t3client_rs`) | async Python bindings, Python 3.14+ |
| [`t3client-cli`](crates/t3client-cli) (binary `t3c`) | the command line |

None of them is published yet; see [Development](#development) for building from a checkout.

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

## Rust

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

## Python

```python
from t3client_rs import T3Client, pair
from t3client_rs.tools import THREAD_LAUNCH

credentials = await pair("http://127.0.0.1:3773", "PAIRING-CODE")
async with T3Client.from_credentials(credentials) as t3:
    launched = await t3.call(
        THREAD_LAUNCH,
        {"projectId": "<project id>", "title": "Find slow tests", "message": "Find them."},
    )
    done = await t3.wait_for_thread(launched["threadId"], run_id=launched.get("runId"))
```

Inputs and outputs are typed dictionaries with the server's own keys. More in
[the package's README](crates/t3client-py/README.md).

## Command line: `t3c`

T3 Code's own `t3` CLI only works on the machine running the server. `t3c` signs in once and then
drives any environment it can reach, such as a homelab box over Tailscale or a VPS over T3 Connect.
It has the commands of pyt3client's `pyt3`.

```bash
cargo install --path crates/t3client-cli

# Auth & environments
t3c login https://box.tailnet.ts.net:3773 PAIRING-CODE --name box
t3c login-native https://box.tailnet.ts.net:3773 PAIRING-TOKEN   # watch/approve/links/move
t3c envs

# Everyday thread shortcuts
t3c models                                    # providers, models, options
t3c projects                                  # list projects
t3c start /srv/app "Find why the tests are slow" \
    --provider claudeAgent --model claude-haiku-5-5 --wait
t3c threads                                   # or --search, --status, --project
echo "Now fix it" | t3c send <thread-id> - --wait
t3c show <thread-id>                          # state + latest messages
t3c watch <thread-id>                         # live native WS stream
t3c approve <thread-id> <request-id> accept   # answer native approval
t3c pending <thread-id>                       # pending questions
t3c answer <thread-id> <request-id> color=red
t3c interrupt <thread-id>

# Other machines (native)
t3c link https://vps.example:3773 PAIRING-CODE --access auto   # link this env to another
t3c links                                     # linked machines, access, health
t3c move <thread-id>                          # where it can go
t3c move <thread-id> vps --wait               # move it, with its code and edits
t3c unlink <environment-id>

# Subcommand groups & raw MCP escape hatch
t3c thread   # configure, rename, regenerate-title, organize, queue, transfer, group, force-stop
t3c project  # list, show, create, update, delete, clone, worktrees
t3c env      # info (version & host pressure), prefs, theme
t3c mcp      # list, set, remove (agent MCP servers)
t3c schedule # list, create, run, delete
t3c workflow # list, show, start, signal, questions, resume, cancel, stop
t3c pr       # list, show, create, update, review, respond, merge, watch, unwatch
t3c ci       # logs, rerun
t3c issue    # list, show, create, comment, state
t3c tools    # discover all server MCP tools & schemas
t3c call <tool> '{"key": "value"}'            # invoke any MCP tool directly
```

`start` takes a project id or any folder inside a project. Relative paths resolve against your
shell, which only makes sense when the server runs on this machine. Without `--worktree <base>` the
project's default for new threads decides where the agent works; `--local` always picks the project
folder. Every command but `logout` takes `--json` where it does not print JSON anyway. With several
saved environments, pick one with `--env <alias>` or `T3C_ENV` (`PYT3_ENV` works too).

`start --wait`, `send --wait` and `wait` exit like upstream `t3 thread --wait`: 0 when the run
completed, 1 when it failed (or on any error), 2 when the agent waits for an answer or approval, and
3 when `--timeout` ran out. A mistyped command line exits with 2 as well.

Tokens are saved in `$XDG_CONFIG_HOME/pyt3client/credentials.json` (mode 0600), the file of `pyt3`:
each uses the other's sign-ins. `t3c envs` lists them without the tokens. `t3c logout` revokes the
MCP token on the server (when supported and reachable) and forgets the saved sign-in, the native one
included (its token stays valid until you revoke it in T3 Code). `T3C_LOG=t3client=debug` logs what
the client does to stderr, without tokens.

## Other machines

An environment can link to your other machines (on servers before 0.1.16-nightly.6030, turn on
Settings -> Labs -> Linked environments first). Over a link, most tools act on the other machine
when given its `environmentId`; `t3_environment_links` lists the links. Linking itself and moving a
thread go through the native RPC: `link_environment`, `handoff_options`, `start_handoff`, or
`t3c link` and `t3c move`.

The address of the other machine has to be https, Tailscale or loopback, or plain `http` to a
private IPv4 address (`10.x`, `172.16-31.x`, `192.168.x`; not a host name), which sends the code and
the link's token unencrypted. If one of several addresses is encrypted, T3 Code (0.1.19-nightly or
later) never uses the plain ones.

A move takes the conversation plus unpushed commits, uncommitted edits and new files (not ignored
files such as `.env`; at most 50 MB). The thread continues there in a new worktree, and the copy here
turns read-only. The thread has to be idle.

## Coming from pyt3client

- Python data is plain dicts with the wire names (`thread["threadId"]`) instead of Pydantic models,
  and inputs refuse misspelled keys instead of ignoring them.
- Results, and so `--json`, are as the server sent them: a field it left out is missing, not `null`.
- Literals that a newer server adds don't fail a call.
- `timeout` is for a whole request rather than for each read.
- The Python clients take no HTTP client of yours; the Rust ones do (`reqwest`).

## Development

Rust 1.95 or later; the Python bindings also need [uv](https://docs.astral.sh/uv/) and Python 3.14.

```bash
cargo test --workspace
cd crates/t3client-py && uv sync && uv run pytest
```

See [AGENTS.md](AGENTS.md) for the upstream map: where each protocol detail lives in the t3code
repository, how the types are generated, and how to test against an isolated server.

MIT licensed.
