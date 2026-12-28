//! Commands over native RPC.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use t3client_testing::{FakeNative, NativeServer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use crate::support::{Home, merged, native_credentials, run_of};

const SHELL: &str = "orchestration.subscribeShell";
const THREAD: &str = "orchestration.subscribeThread";
const START: &str = "threadHandoff.start";
const OPTIONS: &str = "threadHandoff.options";

fn pending() -> Value {
    json!({"state": "pending", "handoffId": "h1", "environmentId": "env-vps", "label": "VPS"})
}

fn shell_thread(handoff: &Value) -> Value {
    json!({"id": "t1", "projectId": "p1", "title": "Fix", "handoff": handoff})
}

fn updated(handoff: &Value) -> Value {
    json!({"kind": "thread.updated", "sequence": 2, "location": "active", "thread": shell_thread(handoff)})
}

fn removed() -> Value {
    json!({"kind": "thread.removed", "sequence": 3, "location": "active", "threadId": "t1"})
}

fn departed_stream() -> Vec<Value> {
    vec![
        json!({"kind": "snapshot", "snapshot": {"threads": [shell_thread(&pending())]}}),
        updated(&merged(pending(), json!({"state": "departing"}))),
        updated(&merged(
            pending(),
            json!({"state": "departed", "threadId": "t7"}),
        )),
    ]
}

fn link() -> Value {
    json!({
        "environmentId": "env-vps",
        "label": "VPS",
        "urls": ["https://vps.example"],
        "access": "auto",
        "linkedAt": "2026-12-08T00:00:00Z",
        "expiresAt": "2027-01-07T00:00:00Z",
    })
}

/// An environment with other machines that a thread can move to.
fn machines() -> FakeNative {
    let options = json!([
        {"environmentId": "env-vps", "label": "VPS", "projectId": "p9", "reason": null},
        {"environmentId": "env-mac", "label": "Laptop", "projectId": null, "reason": "offline"},
        {
            "environmentId": "env-box",
            "label": "Box",
            "projectId": null,
            "reason": null,
            "projectSelectionRequired": true,
            "projectChoices": [{"id": "p3", "title": "app", "workspaceRoot": "/srv/app"}],
        },
    ]);
    FakeNative::default()
        .result(OPTIONS, json!({"options": options}))
        .result(START, pending())
        .stream(SHELL, departed_stream())
}

fn signed_in(server: &NativeServer) -> Home {
    let home = Home::new();
    let credentials = native_credentials(&server.url, "bearer-1");
    home.store()
        .save_native(&[("home".to_owned(), credentials)].into())
        .unwrap();
    home
}

async fn start(fake: FakeNative) -> (NativeServer, Home) {
    let server = fake.start().await;
    let home = signed_in(&server);
    (server, home)
}

fn payloads(server: &NativeServer, method: &str) -> Vec<Value> {
    let requests = server
        .rpc_requests()
        .into_iter()
        .filter(|(tag, _)| tag == method);
    requests.map(|(_, payload)| payload).collect()
}

#[tokio::test]
async fn a_native_sign_in_is_needed() {
    let home = Home::signed_in("http://t3.test");
    home.run(&["links"])
        .await
        .fails(1, "hint: Run `pyt3 login-native");
}

#[tokio::test]
async fn links_lists_linked_environments() {
    let linked = merged(link(), json!({"status": "reachable"}));
    let (_server, home) =
        start(FakeNative::default().result("peerLinks.list", json!({"links": [linked]}))).await;
    let output = home.run(&["links"]).await.ok();
    assert_eq!(
        output,
        "env-vps\tVPS\treachable\tauto\thttps://vps.example\n"
    );
    assert_eq!(
        home.run(&["links", "--json"]).await.json()[0]["urls"],
        json!(["https://vps.example"])
    );
}

#[tokio::test]
async fn links_fall_back_to_names_without_access_read() {
    let mut fake = FakeNative::default().result(
        "peerLinks.names",
        json!({"links": [{"environmentId": "env-vps", "label": "VPS"}]}),
    );
    let refusal = (
        "EnvironmentAuthorizationError".to_owned(),
        "needs access:read".to_owned(),
    );
    fake.failures.insert("peerLinks.list".into(), refusal);
    let (_server, home) = start(fake).await;
    assert_eq!(home.run(&["links"]).await.ok(), "env-vps\tVPS\n");
}

#[tokio::test]
async fn machines_are_linked_and_unlinked() {
    let (server, home) = start(FakeNative::default().result("peerLinks.link", link())).await;
    let linked = home
        .run(&["link", "https://vps.example", "CODE", "--access", "auto"])
        .await
        .ok();
    assert_eq!(linked, "Linked VPS (env-vps), auto.\n");
    let expected = json!({"url": "https://vps.example", "pairingCode": "CODE", "access": "auto"});
    assert_eq!(payloads(&server, "peerLinks.link"), [expected]);

    for (removed, ended, stdout, stderr) in [
        (true, true, "Unlinked env-vps.\n", ""),
        (false, false, "No link to env-vps.\n", ""),
        (
            true,
            false,
            "Unlinked env-vps.\n",
            "did not end the link's session",
        ),
    ] {
        let result = json!({"removed": removed, "endedThere": ended});
        let (_server, home) = start(FakeNative::default().result("peerLinks.unlink", result)).await;
        let run = home.run(&["unlink", "env-vps"]).await;
        run.fails(0, stderr);
        assert_eq!(run.stdout, stdout);
    }
}

#[tokio::test]
async fn move_without_a_machine_lists_the_choices() {
    let (server, home) = start(machines()).await;
    let expected = [
        "env-vps\tVPS",
        "env-mac\tLaptop\tunavailable: offline",
        "env-box\tBox\tneeds --project: p3 (/srv/app)",
    ];
    assert_eq!(
        home.run(&["move", "t1"])
            .await
            .ok()
            .lines()
            .collect::<Vec<_>>(),
        expected
    );
    let listed = home.run(&["move", "t1", "--json"]).await.json();
    assert_eq!(listed[2]["environmentId"], "env-box");
    assert!(payloads(&server, START).is_empty());
}

#[tokio::test]
async fn move_by_label_waits_until_departed() {
    let (server, home) = start(machines()).await;
    let run = home.run(&["move", "t1", "vps", "--wait"]).await;
    run.fails(0, "[departing] VPS\n");
    assert_eq!(run.stdout, "Moved to VPS: thread t7.\n");
    let request = &payloads(&server, START)[0];
    assert_eq!(
        (
            &request["threadId"],
            &request["environmentId"],
            &request["projectId"]
        ),
        (&json!("t1"), &json!("env-vps"), &json!("p9"))
    );

    let run = home
        .run(&["move", "t1", "env-vps", "--wait", "--json"])
        .await;
    assert_eq!(run.stderr, "");
    let result = run.json();
    assert_eq!(
        [&result["state"], &result["threadId"], &result["outcome"]],
        ["departed", "t7", "done"]
    );
}

#[tokio::test]
async fn move_refuses_unavailable_or_unprojected_machines() {
    let (server, home) = start(machines()).await;
    home.run(&["move", "t1", "Laptop"])
        .await
        .fails(1, "Laptop cannot take the thread: offline");
    home.run(&["move", "t1", "nowhere"])
        .await
        .fails(1, "no machine 'nowhere'");
    home.run(&["move", "t1", "env-box"])
        .await
        .fails(1, "Box needs a project");
    assert!(payloads(&server, START).is_empty());
    let moved = home
        .run(&["move", "t1", "env-box", "--project", "p3", "--json"])
        .await
        .json();
    assert_eq!(
        (&moved["state"], &moved["outcome"]),
        (&json!("pending"), &json!("started"))
    );
    assert_eq!(payloads(&server, START)[0]["projectId"], "p3");
}

#[tokio::test]
async fn move_needs_an_unambiguous_machine() {
    let options = json!([
        {"environmentId": "env-1", "label": "MacBook", "projectId": "p1", "reason": null},
        {"environmentId": "env-2", "label": "macbook", "projectId": "p1", "reason": null},
    ]);
    let (server, home) = start(machines().result(OPTIONS, json!({"options": options}))).await;
    let ambiguous = home.run(&["move", "t1", "MacBook"]).await;
    ambiguous.fails(
        1,
        "names several machines; pass one environment id: env-1, env-2",
    );
    home.run(&["move", "t1", "env-2"]).await.ok();
    assert_eq!(payloads(&server, START)[0]["environmentId"], "env-2");
}

#[tokio::test]
async fn move_ends_when_the_move_goes_away() {
    let cases = [
        (
            vec![updated(&pending()), updated(&Value::Null)],
            "Move to VPS cancelled.\n",
        ),
        (vec![removed()], "Move to VPS removed.\n"),
    ];
    for (stream, message) in cases {
        let (_server, home) = start(machines().stream(SHELL, stream)).await;
        let run = home.run(&["move", "t1", "env-vps", "--wait"]).await;
        assert_eq!((run.code, run.stdout.as_str()), (1, message));
    }
}

/// The server can publish the move before it answers the request that started it.
#[tokio::test]
async fn move_uses_updates_from_before_the_start_response() {
    for (last, message) in [
        (updated(&Value::Null), "Move to VPS cancelled.\n"),
        (removed(), "Move to VPS removed.\n"),
    ] {
        for taken in [1, 2] {
            let mut fake = machines().stream(SHELL, vec![updated(&pending()), last.clone()]);
            fake.answer_after.insert(START.into(), taken);
            let (_server, home) = start(fake).await;
            let run = home
                .run(&["move", "t1", "env-vps", "--wait", "--timeout", "5"])
                .await;
            assert_eq!(
                (run.code, run.stdout.as_str()),
                (1, message),
                "after {taken}"
            );
        }
    }
}

#[tokio::test]
async fn move_ignores_an_older_handoff_and_times_out() {
    let old = merged(
        pending(),
        json!({"handoffId": "h0", "state": "failed", "lastError": "offline"}),
    );
    let (_server, home) = start(machines().stream(SHELL, vec![updated(&old)])).await;
    let run = home
        .run(&["move", "t1", "env-vps", "--wait", "--timeout", "0.5"])
        .await;
    run.fails(3, "continues on the server");
    assert_eq!(run.stdout, "Move to VPS pending (handoff h1).\n");
}

/// `--timeout` bounds a `threadHandoff.start` that blocks, too.
#[tokio::test]
async fn move_times_out_while_the_start_blocks() {
    let departing = updated(&merged(pending(), json!({"state": "departing"})));
    let mut fake = machines().stream(SHELL, vec![departing]);
    fake.silent.push(START.into());
    let (_server, home) = start(fake).await;
    let run = home
        .run(&["move", "t1", "env-vps", "--wait", "--timeout", "0.5"])
        .await;
    run.fails(3, "[departing] VPS");
    run.fails(3, "continues on the server");
    home.run(&["move", "t1", "env-vps", "--timeout", "0.1"])
        .await
        .fails(3, "timed out");
}

fn assistant(text: &str, streaming: bool) -> Value {
    let item = json!({
        "id": "turn-item:a",
        "threadId": "t1",
        "runId": "r1",
        "type": "assistant_message",
        "status": if streaming { "running" } else { "completed" },
        "text": text,
        "streaming": streaming,
    });
    json!({"kind": "event", "sequence": 1, "event": {"type": "turn-item.updated", "payload": item}})
}

/// A server whose thread stream ends after `items`.
async fn thread_server(items: Vec<Value>) -> (NativeServer, Home) {
    let mut fake = FakeNative::default().stream(THREAD, items);
    fake.end_streams = true;
    start(fake).await
}

#[tokio::test]
async fn watch_prints_each_message_once_and_ends_its_line() {
    let run = json!({"id": "r1", "threadId": "t1", "status": "completed"});
    let items = vec![
        assistant("", true),
        assistant("Hel", true),
        assistant("Hello", true),
        assistant("Hello", false),
        json!({"kind": "event", "sequence": 2, "event": {"type": "run.updated", "payload": run}}),
    ];
    let (server, home) = thread_server(items).await;
    let output = home.run(&["watch", "t1", "--after", "3"]).await.ok();
    assert_eq!(output, "[assistant] Hello\n[run r1] completed\n");
    assert_eq!(payloads(&server, THREAD)[0]["afterSequence"], 3);
    let lines = home.run(&["watch", "t1", "--json"]).await.ok();
    let kinds = lines
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["kind"].clone());
    assert_eq!(kinds.collect::<Vec<_>>(), vec![json!("event"); 5]);
}

#[tokio::test]
async fn watch_prints_approvals_that_wait_in_the_snapshot() {
    let request = |id, kind, status| json!({"id": id, "kind": kind, "status": status});
    let item = |id, prompt| {
        json!({
            "id": prompt,
            "threadId": "t1",
            "type": "approval_request",
            "status": "waiting",
            "requestId": id,
            "requestKind": "command",
            "prompt": prompt,
        })
    };
    let requests = [
        request("req-old", "command", "resolved"),
        request("req-42", "command", "pending"),
        request("req-tool", "dynamic_tool_call", "pending"),
    ];
    let projection = json!({"runtimeRequests": requests, "turnItems": [item("req-old", "old"), item("req-42", "git push")]});
    let snapshot = json!({"kind": "snapshot", "snapshotSequence": 4, "projection": projection});
    let (_server, home) = thread_server(vec![snapshot]).await;
    let output = home.run(&["watch", "t1"]).await.ok();
    assert_eq!(
        output,
        "[snapshot seq=4]\n[approval waiting] id=req-42 kind=command git push\n"
    );
}

#[tokio::test]
async fn approve_sends_the_decision() {
    let fake =
        FakeNative::default().result("orchestration.dispatchCommand", json!({"sequence": 12}));
    let (server, home) = start(fake).await;
    let output = home
        .run(&["approve", "t1", "req-1", "accept-session"])
        .await
        .ok();
    assert_eq!(output, "Sent acceptForSession for req-1 (seq 12).\n");
    let command = &payloads(&server, "orchestration.dispatchCommand")[0];
    assert_eq!(
        (&command["requestId"], &command["decision"]),
        (&json!("req-1"), &json!("acceptForSession"))
    );
}

/// Ctrl-C is how one stops `watch`; elsewhere it is an interruption.
#[cfg(unix)]
#[tokio::test]
async fn an_interrupt_ends_watch_with_0_and_move_with_130() {
    let snapshot = json!({"kind": "snapshot", "snapshotSequence": 4, "projection": {}});
    let departing = updated(&merged(pending(), json!({"state": "departing"})));
    let mut fake = machines()
        .stream(SHELL, vec![departing])
        .stream(THREAD, vec![snapshot]);
    fake.silent.push(START.into());
    let (_server, home) = start(fake).await;

    let interrupt = async |arguments: &[&str]| {
        let mut command = home.command(arguments);
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // It is under way once it printed something, on either stream.
        let (mut stdout, mut stderr) = (
            BufReader::new(child.stdout.take().unwrap()),
            BufReader::new(child.stderr.take().unwrap()),
        );
        let (mut first_out, mut first_err) = (String::new(), String::new());
        tokio::select! {
            _ = stdout.read_line(&mut first_out) => {}
            _ = stderr.read_line(&mut first_err) => {}
        }
        let pid = child.id().unwrap().to_string();
        assert!(
            tokio::process::Command::new("kill")
                .args(["-INT", &pid])
                .status()
                .await
                .unwrap()
                .success()
        );
        stderr.read_to_string(&mut first_err).await.unwrap();
        let mut output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        output.stderr = first_err.into_bytes();
        run_of(output)
    };
    interrupt(&["move", "t1", "env-vps", "--wait"])
        .await
        .fails(130, "continues on the server");
    assert_eq!(interrupt(&["watch", "t1"]).await.code, 0);
}
