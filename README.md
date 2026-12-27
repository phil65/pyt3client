# t3client-blood

A typed client for [T3 Code](https://github.com/pingdotgg/t3code) environments in
[Blood](https://github.com/anomalyco/blood): it drives their threads, projects and agents from a program, or from a
shell with `t3b`. A port of [pyt3client](https://github.com/phil65/pyt3client), with which it shares the saved sign-ins.

- Signs in without a browser: a one-time pairing code gives a 30-day token.
- All 69 tools of the environment's MCP endpoint (`/mcp`) have types and calls, generated from the JSON Schemas a real
  server advertises.
- The native WebSocket RPC, which T3 Code's own apps use, for what `/mcp` does not have: live streaming, approvals,
  links to other machines and moving threads there.

An experiment, written against Blood 0.0.24, which still changes with every release.

> **HTTPS uses Blood's own TLS**, whose authors call it "EARLY PRE-ALPHA and UNAUDITED. Do not use in production."
> Prefer loopback or a tunnel such as Tailscale for tokens you care about.

## Library

In your `package.blood`, with the grants that Blood wants for what the library itself uses:

```blood
deps: [
    Dep { name: "t3", source: .Git { url: "https://github.com/phil65/t3client-blood", branch: "main" }, caps: [.Clock, .Env, .Fs, .Net, .Process, .Random, .Scheduler] }
    Dep { name: "http", source: .Blood, caps: [.Clock, .Fs, .Net, .Process, .Random, .Scheduler] }
]
grants: [
    Grant { via: ["http", "schedule"], caps: [.Clock] }
    Grant { via: ["http", "tls"], caps: [.Fs] }
    Grant { via: ["http", "tls.io"], caps: [.Fs, .Net] }
]
```

On the machine that runs T3 Code, `t3 auth pairing create` (or Settings → Sharing & access) makes a code.

```blood
// Once: a code works one time. Keep what it gives, for example with `t3.credentials.update`.
let me = t3.pair("http://127.0.0.1:3773", "PAIRING-CODE", access: t3.Access.Auto)?
let client = t3.Client.of(me)

let started = client.call(t3.thread_launch(t3.ThreadLaunchInput {
    project_id: .Some(project), title: "Find slow tests", message: .Some("Find why the test suite is slow."),
}))?
let done = client.wait_for_thread(started.thread_id, run_id: started.run_id)?
// The server cuts each text, by default after 500 characters.
let read = client.call(t3.thread_read(t3.ThreadReadInput { thread_id: started.thread_id, max_chars_per_item: .Some(20_000) }))?
client.close()
```

The library only asks for an `http.Client`; the program says which:

```blood
provide { std.tasks.PoolTasks, http.DnsLookup, http.Client.Reactor(t3.http_config()) } { … }
```

[`examples/ask.blood`](examples/ask.blood) is a whole program.

- Everything fails with a `t3.Error`. A refusal is `.Tool` with the server's code, such as `thread_not_found` or
  `capability_denied`; `error.message()` is a line for people. No error holds a token.
- `client.call_raw(name, arguments)` calls a tool that this version does not know, `client.list_tools()` lists them.
- What a newer server adds does not break anything: unknown members are in `extra`, unknown values and variants in
  `.Other`.
- `t3.Client.of(me, mode_limit: .Some((t3.RuntimeMode.ApprovalRequired, t3.InteractionMode.Plan)))` narrows what the
  client may do.
- One task uses a client at a time.

### Native RPC

A sign-in of its own, with a pairing token from the same command; the program also provides `t3.Sockets.Live`:

```blood
let me = t3.sign_in_native("http://127.0.0.1:3773", "PAIRING-TOKEN")?
let client = t3.native.Client.of(me)?
let events = client.subscribe_thread(thread_id)?
while client.next(events)? is .Some(item) {
    if item is .Event(e) && e.event.turn_item()? is .Some(i) && i.r#type == "approval_request" && i.status == "waiting" {
        let _ = client.decide(thread_id, i.request_id ?? "", .Accept)?
    }
}
client.close()
```

`next_within` waits only so long, which is also how one task follows several streams. The connection is served only while
the client waits for something: call `client.pump(ms)` now and then if you do other things for longer than a minute.

A stream goes on where another one ended with its sequence and event log:
`client.subscribe_thread(id, after_sequence: .Some(n), event_log_id: log, completion_marker: true)`.

Other machines: `link_environment`, `list_links`, `unlink_environment`, `handoff_options`, `start_handoff`,
`cancel_handoff`, `adopt_handoff`. A move takes the conversation with unpushed commits, uncommitted edits and new files
(not ignored ones; at most 50 MB), and the copy here can only be read from then on.

## Command line

```sh
blood build --release t3.cli.main -o build/t3b
```

```sh
t3b login https://box.tailnet.ts.net:3773 PAIRING-CODE --name box
t3b login-native https://box.tailnet.ts.net:3773 PAIRING-TOKEN   # for watch, approve, links and move
t3b envs

t3b models
t3b start /srv/app "Find why the tests are slow" --provider claudeAgent --model claude-haiku-5-5 --wait
echo "Now fix it" | t3b send <thread-id> - --wait
t3b threads                                    # or --search, --status, --project
t3b show <thread-id>
t3b watch <thread-id>                          # live
t3b approve <thread-id> <request-id> accept
t3b pending <thread-id>
t3b answer <thread-id> <request-id> color=red

t3b link https://vps.example:3773 PAIRING-CODE --access auto
t3b move <thread-id> vps --wait

t3b tools                                      # what the server offers
t3b call t3_environment_read                   # any of it
```

There are also `wait`, `interrupt`, `projects`, `links`, `unlink`, `logout` and the groups `thread`, `project`, `env`,
`mcp`, `schedule`, `workflow`, `pr`, `ci` and `issue`; `t3b --help` and `t3b <command> --help` list everything, and
`t3b --completions bash` completes it.

`start` takes a project's ID or any folder inside a project, on the server's machine. Every command takes `--json`.
With several environments saved, choose one with `--env NAME` or `PYT3_ENV`.

`start --wait`, `send --wait` and `wait` exit with 0 when the run completed, 1 when it failed (as on any error), 2 when
the agent waits for an answer or approval, and 3 when `--timeout` ran out.

Sign-ins are in `$XDG_CONFIG_HOME/pyt3client/credentials.json` (mode 0600), the file of pyt3client: what one of them
saves, the other one uses. `$SSL_CERT_FILE` names a file with the roots to trust instead of the system's.

## Access levels

| Level | Can |
|---|---|
| `read-only` | read projects, threads, providers, models |
| `approval-required` … `auto` | also start, message, wait for and stop threads |
| `full-access` | also create, change and delete projects |

A thread that the client starts or steers never runs above its level.

## Different from pyt3client

- No proxy support (`HTTPS_PROXY`), and only https with the system's or your own roots.
- The library sends no signs of life by itself on a quiet native connection, see above.
- Lengths, ranges and patterns of tool arguments are left to the server, except in `t3b`, which checks ranges.
- `t3b pending` reads one question after the other.
- https sign-ins are refused if the server names plain http addresses for them (a proxy without `X-Forwarded-Proto`).

## License

MIT
