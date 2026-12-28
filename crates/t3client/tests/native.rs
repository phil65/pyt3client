//! The native surface: sign-in over HTTP, Effect RPC over a WebSocket.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use t3client::models::tools::ModelSelection;
use t3client::native::{
    ApprovalDecision, CreateThread, LinkEnvironment, NativeOptions, NativeSignInOptions,
    RequestResponse, Resume, RpcSocket, SendMessage, ShellStreamItem, T3NativeClient, ThreadGroup,
    ThreadShell, ThreadStreamItem, parse_shell_stream_item, parse_stream_item, sign_in_native,
    sign_in_native_with, websocket_url,
};
use t3client::secrecy::{ExposeSecret, SecretString};
use t3client::{Error, Result};
use t3client_testing::{FakeNative, NativeServer, Reply, TestServer, native_server};
use tokio::time::{sleep, timeout};

const THREAD: &str = "orchestration.subscribeThread";
const SHELL: &str = "orchestration.subscribeShell";
const DISPATCH: &str = "orchestration.dispatchCommand";

fn snapshot() -> Value {
    json!({"kind": "snapshot", "snapshotSequence": 7, "projection": {"thread": {"id": "t1"}}})
}

fn item_event() -> Value {
    json!({
        "kind": "event",
        "sequence": 8,
        "event": {
            "type": "turn-item.updated",
            "threadId": "t1",
            "payload": {
                "id": "turn-item:a",
                "threadId": "t1",
                "runId": "r1",
                "type": "assistant_message",
                "status": "running",
                "text": "Hel",
                "streaming": true,
                "ordinal": 3,
            },
        },
    })
}

async fn connect(server: &NativeServer) -> T3NativeClient {
    let token = SecretString::from("bearer-1");
    T3NativeClient::connect_with(&server.url, &token, NativeOptions::default())
        .await
        .unwrap()
}

async fn collect(socket: &RpcSocket) -> (Vec<Value>, Option<Error>) {
    let mut stream = socket.stream(THREAD, &json!({"threadId": "t1"})).unwrap();
    let mut values = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(value) => values.push(value),
            Err(error) => return (values, Some(error)),
        }
    }
    (values, None)
}

fn is_rpc_error(error: &Error, part: &str) -> bool {
    matches!(error, Error::Rpc { .. }) && error.to_string().contains(part)
}

// --- RPC ---

#[tokio::test]
async fn a_stream_acks_chunks_and_yields_items() {
    let server = native_server(|mut connection| async move {
        let request = connection.receive().await.unwrap();
        connection.chunk(&request, json!([snapshot()])).await;
        let ack = connection.receive().await.unwrap();
        assert_eq!(ack, json!({"_tag": "Ack", "requestId": request["id"]}));
        connection
            .chunk(&request, json!([item_event(), {"kind": "x"}]))
            .await;
        connection.receive().await;
        connection.succeed(&request, Value::Null).await;
        connection.wait_closed().await;
    })
    .await;
    let socket = RpcSocket::connect(&server.socket_url()).await.unwrap();
    let (values, error) = collect(&socket).await;
    assert!(error.is_none());
    assert_eq!(values, [snapshot(), item_event(), json!({"kind": "x"})]);
    assert_eq!(
        server.rpc_requests(),
        [(THREAD.to_owned(), json!({"threadId": "t1"}))]
    );
    let acks = server
        .received()
        .iter()
        .filter(|frame| frame["_tag"] == "Ack")
        .count();
    assert_eq!((acks, server.received().len()), (2, 3)); // No Interrupt after the end
}

#[tokio::test]
async fn a_call_returns_its_value_or_a_typed_failure() {
    let server = native_server(|mut connection| async move {
        let ok = connection.receive().await.unwrap();
        connection.succeed(&ok, json!({"sequence": 5})).await;
        let bad = connection.receive().await.unwrap();
        connection
            .fail(
                &bad,
                "OrchestrationV2DispatchCommandError",
                "thread is busy",
            )
            .await;
        connection.wait_closed().await;
    })
    .await;
    let socket = RpcSocket::connect(&server.socket_url()).await.unwrap();
    assert_eq!(
        socket.call(DISPATCH, &json!({"type": "x"})).await.unwrap(),
        json!({"sequence": 5})
    );
    let error = socket
        .call(DISPATCH, &json!({"type": "y"}))
        .await
        .unwrap_err();
    assert!(
        is_rpc_error(
            &error,
            "OrchestrationV2DispatchCommandError: thread is busy"
        ),
        "{error}"
    );
    let Error::Rpc {
        cause: Some(cause), ..
    } = error
    else {
        panic!("no cause")
    };
    assert_eq!(cause["cause"][0]["error"]["message"], "thread is busy");
}

#[tokio::test]
async fn dropping_a_stream_early_interrupts_it() {
    let server = native_server(|mut connection| async move {
        let request = connection.receive().await.unwrap();
        connection.chunk(&request, json!([snapshot()])).await;
        connection.wait_closed().await;
    })
    .await;
    let socket = RpcSocket::connect(&server.socket_url()).await.unwrap();
    let mut stream = socket.stream(THREAD, &json!({"threadId": "t1"})).unwrap();
    stream.next().await.unwrap().unwrap();
    drop(stream);
    let interrupt = wait_for(&server, "Interrupt").await;
    assert_eq!(
        interrupt,
        json!({"_tag": "Interrupt", "requestId": "1", "interruptors": []})
    );
}

/// The first frame of this kind the client sent.
async fn wait_for(server: &NativeServer, tag: &str) -> Value {
    let found = async {
        loop {
            if let Some(frame) = server
                .received()
                .into_iter()
                .find(|frame| frame["_tag"] == tag)
            {
                return frame;
            }
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(5), found)
        .await
        .expect("the frame in time")
}

#[tokio::test]
async fn a_ping_is_answered_and_closing_fails_open_requests() {
    let server = native_server(|mut connection| async move {
        connection.receive().await; // The request, left unanswered
        connection.send(json!({"_tag": "Ping"})).await;
        assert_eq!(connection.receive().await.unwrap(), json!({"_tag": "Pong"}));
        connection.close().await;
    })
    .await;
    let socket = RpcSocket::connect(&server.socket_url()).await.unwrap();
    let request = json!({"threadId": "t1"});
    let error = socket
        .call("orchestration.getThreadProjection", &request)
        .await
        .unwrap_err();
    assert!(is_rpc_error(&error, "closed"), "{error}");
    // Later requests fail at once
    assert!(is_rpc_error(
        &socket.call("x", &request).await.unwrap_err(),
        "closed"
    ));
    assert!(is_rpc_error(
        &socket.stream("x", &request).unwrap_err(),
        "closed"
    ));
}

#[tokio::test]
async fn a_socket_closing_under_a_stream_fails_it_after_its_items() {
    let server = native_server(|mut connection| async move {
        let request = connection.receive().await.unwrap();
        connection.chunk(&request, json!([snapshot()])).await;
        connection.receive().await; // The ack
        connection.chunk(&request, json!([item_event()])).await;
        connection.close().await;
    })
    .await;
    let socket = RpcSocket::connect(&server.socket_url()).await.unwrap();
    let mut stream = socket.stream(THREAD, &json!({"threadId": "t1"})).unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), snapshot());
    sleep(Duration::from_millis(200)).await; // The second chunk and the close arrive meanwhile
    assert_eq!(stream.next().await.unwrap().unwrap(), item_event());
    assert!(is_rpc_error(
        &stream.next().await.unwrap().unwrap_err(),
        "closed"
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn a_server_defect_ends_every_request() {
    let server = native_server(|mut connection| async move {
        connection.receive().await;
        connection
            .send(json!({"_tag": "Defect", "defect": "boom"}))
            .await;
        connection.wait_closed().await;
    })
    .await;
    let socket = RpcSocket::connect(&server.socket_url()).await.unwrap();
    assert!(is_rpc_error(
        &socket.call("x", &json!({})).await.unwrap_err(),
        "server defect: \"boom\""
    ));
}

#[tokio::test]
async fn closing_ends_open_streams() {
    let server = FakeNative::default()
        .stream(THREAD, vec![snapshot()])
        .start()
        .await;
    let t3 = connect(&server).await;
    let mut items = t3.subscribe_thread("t1", &Resume::default()).unwrap();
    items.next().await.unwrap().unwrap();
    t3.close().await;
    assert!(is_rpc_error(
        &items.next().await.unwrap().unwrap_err(),
        "closed"
    ));
}

#[tokio::test]
async fn a_socket_that_cannot_connect_is_a_connection_error_without_its_ticket() {
    let unused = TestServer::unused_url().await.replace("http", "ws");
    let refusing = TestServer::start(|_| Reply::status(403))
        .await
        .url
        .replace("http", "ws");
    let plain = TestServer::start(|_| Reply::status(200))
        .await
        .url
        .replace("http", "ws");
    for url in [&unused, &refusing, &plain, "nonsense"] {
        let error = RpcSocket::connect(&format!("{url}/ws?wsTicket=secret-ticket"))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Connection { .. }), "{error}");
        assert!(
            !format!("{error} {error:?}").contains("secret-ticket"),
            "{error:?}"
        );
    }
}

/// pyt3client #28: half an emoji does not stall a subscription; unreadable frames fail their
/// request.
#[tokio::test]
async fn a_lone_surrogate_and_an_unreadable_frame() {
    let server = native_server(|mut connection| async move {
        let stream = connection.receive().await.unwrap();
        let mut event = item_event();
        event["event"]["payload"]["text"] = json!("done HALF");
        let chunk =
            json!({"_tag": "Chunk", "requestId": stream["id"], "values": [event]}).to_string();
        connection.send_text("not JSON").await;
        connection
            .send_text(&chunk.replace("HALF", r"\ud83c"))
            .await;
        assert_eq!(connection.receive().await.unwrap()["_tag"], "Ack");
        connection.succeed(&stream, Value::Null).await;
        let call = connection.receive().await.unwrap();
        connection
            .send(json!({"_tag": "Exit", "requestId": call["id"], "exit": "not-a-valid-exit"}))
            .await;
        connection.wait_closed().await;
    })
    .await;
    let t3 = connect(&server).await;
    let mut items = t3.subscribe_thread("t1", &Resume::default()).unwrap();
    let ThreadStreamItem::Event(event) = items.next().await.unwrap().unwrap() else {
        panic!("no event")
    };
    assert!(items.next().await.is_none());
    assert_eq!(
        event.event.turn_item().unwrap().unwrap().text.as_deref(),
        Some("done ?")
    );
    let error = timeout(Duration::from_secs(2), t3.get_server_config())
        .await
        .unwrap()
        .unwrap_err();
    assert!(is_rpc_error(&error, "unreadable"), "{error}");
}

#[tokio::test]
async fn an_unreadable_chunk_interrupts_its_stream_on_the_server() {
    let server = native_server(|mut connection| async move {
        let request = connection.receive().await.unwrap();
        connection.chunk(&request, json!("no list")).await;
        connection.wait_closed().await;
    })
    .await;
    let socket = RpcSocket::connect(&server.socket_url()).await.unwrap();
    let (values, error) = collect(&socket).await;
    assert!(values.is_empty() && is_rpc_error(&error.unwrap(), "unreadable"));
    wait_for(&server, "Interrupt").await;
    assert_eq!(
        server
            .received()
            .iter()
            .filter(|frame| frame["_tag"] == "Interrupt")
            .count(),
        1
    );
}

// --- Sign-in ---

#[tokio::test]
async fn sign_in_exchanges_the_pairing_token() {
    let server = native_server(|_| async {}).await;
    let options = NativeSignInOptions {
        label: "me".into(),
        ..NativeSignInOptions::default()
    };
    let credentials = sign_in_native_with(&format!("{}/", server.url), " GOOD ", options)
        .await
        .unwrap();
    let form = server.requests()[0].form();
    assert_eq!(
        form["subject_token_type"],
        "urn:t3:params:oauth:token-type:environment-bootstrap"
    );
    assert_eq!(form["client_label"], "me");
    assert!(!form.contains_key("scope"));
    assert_eq!(credentials.base_url, server.url);
    assert_eq!(credentials.access_token.expose_secret(), "bearer-1");
    assert_eq!(credentials.scopes, ["a", "b"]);
    assert_eq!(credentials.environment_id.as_deref(), Some("env-1"));

    let error = sign_in_native(&server.url, "USED").await.unwrap_err();
    assert!(
        matches!(&error, Error::Auth(message) if message.contains("refused")),
        "{error}"
    );
}

#[tokio::test]
async fn websocket_url_carries_a_fresh_ticket() {
    let server = native_server(|_| async {}).await;
    // The scheme in any case
    let address = server.url.replace("http", "HTTP");
    let url = websocket_url(&address, &SecretString::from("bearer-1"))
        .await
        .unwrap();
    assert_eq!(
        url,
        format!(
            "{}?orchestrationProtocol=2&wsTicket=t%2F1%2B",
            server.socket_url()
        )
    );
    assert_eq!(
        server.requests()[0].header("x-t3-orchestration-protocol"),
        Some("2")
    );
    let error = websocket_url(&server.url, &SecretString::from("mcp-token"))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Auth(message) if message.contains("native credential")),
        "{error}"
    );
}

#[tokio::test]
async fn unreadable_sign_in_answers_do_not_leak() {
    let page = TestServer::start(|_| Reply::text(200, "text/html", "<html>secret</html>")).await;
    assert!(matches!(
        sign_in_native(&page.url, "CODE").await.unwrap_err(),
        Error::Protocol(_)
    ));
    let token = SecretString::from("token");
    assert!(matches!(
        websocket_url(&page.url, &token).await.unwrap_err(),
        Error::Protocol(_)
    ));

    let bad_token = TestServer::start(|request| {
        Reply::json(
            200,
            &match request.path.as_str() {
                "/oauth/token" => {
                    json!({"access_token": "SUPER-SECRET-TOKEN", "expires_in": "not-an-int"})
                }
                _ => t3client_testing::descriptor("env-1"),
            },
        )
    })
    .await;
    let error = sign_in_native(&bad_token.url, "CODE").await.unwrap_err();
    assert!(
        matches!(&error, Error::Protocol(_))
            && !format!("{error:?}").contains("SUPER-SECRET-TOKEN")
    );

    let unused = TestServer::unused_url().await;
    assert!(matches!(
        sign_in_native(&unused, "CODE").await.unwrap_err(),
        Error::Connection { .. }
    ));
    assert!(matches!(
        websocket_url(&unused, &token).await.unwrap_err(),
        Error::Connection { .. }
    ));
}

#[tokio::test]
async fn another_environment_at_the_address_is_refused() {
    let server = native_server(|_| async {}).await;
    let options = NativeOptions {
        environment_id: Some("env-2".into()),
        ..NativeOptions::default()
    };
    let error = T3NativeClient::connect_with(&server.url, &"token".into(), options)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Auth(message) if message.contains("expected 'env-2'")),
        "{error}"
    );
    assert!(server.requests().is_empty());
}

// --- Client ---

#[tokio::test]
async fn subscribe_and_answer_an_approval() {
    let server = FakeNative::default()
        .stream(THREAD, vec![snapshot(), item_event()])
        .result(DISPATCH, json!({"sequence": 9}))
        .start()
        .await;
    let t3 = connect(&server).await;
    let mut items = t3.subscribe_thread("t1", &Resume::default()).unwrap();
    let ThreadStreamItem::Snapshot(snapshot) = items.next().await.unwrap().unwrap() else {
        panic!("no snapshot")
    };
    let ThreadStreamItem::Event(event) = items.next().await.unwrap().unwrap() else {
        panic!("no event")
    };
    drop(items);
    assert_eq!(snapshot.snapshot_sequence, 7);
    let item = event.event.turn_item().unwrap().unwrap();
    assert_eq!(
        (item.id.as_str(), item.text.as_deref(), item.streaming),
        ("turn-item:a", Some("Hel"), Some(true))
    );
    assert_eq!(Value::from(item.extra), json!({"ordinal": 3}));
    assert!(event.event.run().unwrap().is_none());

    let response = RequestResponse {
        decision: Some(ApprovalDecision::Accept),
        ..RequestResponse::default()
    };
    assert_eq!(
        t3.respond_to_request("t1", "req-1", response)
            .await
            .unwrap(),
        9
    );
    assert_eq!(
        server.requests().last().unwrap().target,
        "/ws?orchestrationProtocol=2&wsTicket=t%2F1%2B"
    );
    let (_, mut command) = server.rpc_requests().pop().unwrap();
    assert!(
        command
            .as_object_mut()
            .unwrap()
            .remove("commandId")
            .is_some()
    );
    let expected = json!({"type": "runtime-request.respond", "threadId": "t1", "requestId": "req-1", "decision": "accept"});
    assert_eq!(command, expected);
}

#[tokio::test]
async fn resuming_names_the_event_log_and_asks_for_the_marker() {
    let server = FakeNative::default()
        .stream(THREAD, vec![json!({"kind": "synchronized", "eventLogId": "log-2"})])
        .stream(
            SHELL,
            vec![
                json!({"kind": "snapshot", "snapshot": {"snapshotSequence": 8, "eventLogId": "log-2", "projects": []}}),
                json!({"kind": "synchronized", "throughSequence": 8}),
            ],
        )
        .start()
        .await;
    let t3 = connect(&server).await;
    let resume = Resume {
        after_sequence: Some(7),
        event_log_id: Some("log-1".into()),
        completion_marker: true,
    };
    let mut thread = t3.subscribe_thread("t1", &resume).unwrap();
    let ThreadStreamItem::Synchronized(synced) = thread.next().await.unwrap().unwrap() else {
        panic!("not synced")
    };
    assert_eq!(synced.event_log_id.as_deref(), Some("log-2"));

    let resume = Resume {
        after_sequence: None,
        event_log_id: Some("log-2".into()),
        completion_marker: true,
    };
    let mut shell = t3.subscribe_shell(&resume).unwrap();
    let ShellStreamItem::Snapshot(snapshot) = shell.next().await.unwrap().unwrap() else {
        panic!("no snapshot")
    };
    assert_eq!(snapshot.snapshot.event_log_id.as_deref(), Some("log-2"));
    let ShellStreamItem::Synchronized(synced) = shell.next().await.unwrap().unwrap() else {
        panic!("not synced")
    };
    assert_eq!(
        (synced.through_sequence, synced.event_log_id),
        (Some(8), None)
    );
    let payloads: Vec<Value> = server
        .rpc_requests()
        .into_iter()
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(
        payloads,
        [
            json!({"threadId": "t1", "afterSequence": 7, "eventLogId": "log-1", "requestCompletionMarker": true}),
            json!({"eventLogId": "log-2", "requestCompletionMarker": true}),
        ]
    );
}

#[tokio::test]
async fn subscribe_shell_and_dispatch_thread_commands() {
    let shell_snapshot = json!({
        "kind": "snapshot",
        "snapshot": {
            "schemaVersion": 2,
            "snapshotSequence": 10,
            "projects": [{"id": "p1", "title": "acptui", "workspaceRoot": "/srv/acptui"}],
            "threads": [{
                "id": "t1",
                "projectId": "p1",
                "title": "Fix bug",
                "status": "running",
                "latestVisibleMessage": {"text": "Working on it", "role": "assistant"},
            }],
            "archivedThreads": [],
        },
    });
    let shell_update = json!({
        "kind": "thread.updated",
        "sequence": 11,
        "location": "active",
        "thread": {
            "id": "t1",
            "projectId": "p1",
            "title": "Fix bug",
            "status": "waiting",
            "pendingRuntimeRequest": {"requestId": "req-9", "kind": "command", "prompt": "rm -rf"},
        },
    });
    let sequence = Arc::new(Mutex::new(11));
    let server = native_server(move |mut connection| {
        let (items, sequence) = (
            json!([shell_snapshot, shell_update, {"kind": "synchronized"}]),
            Arc::clone(&sequence),
        );
        async move {
            let subscription = connection.receive().await.unwrap();
            connection.chunk(&subscription, items).await;
            while let Some(request) = connection.request().await {
                let next = {
                    let mut sequence = sequence.lock().unwrap();
                    *sequence += 1;
                    *sequence
                };
                connection
                    .succeed(&request, json!({"sequence": next}))
                    .await;
            }
        }
    })
    .await;
    let t3 = connect(&server).await;
    let mut items = t3.subscribe_shell(&Resume::default()).unwrap();
    let ShellStreamItem::Snapshot(snapshot) = items.next().await.unwrap().unwrap() else {
        panic!("no snapshot")
    };
    let ShellStreamItem::ThreadUpdated(update) = items.next().await.unwrap().unwrap() else {
        panic!("no update")
    };
    assert!(matches!(
        items.next().await.unwrap().unwrap(),
        ShellStreamItem::Synchronized(_)
    ));
    drop(items);
    assert_eq!(snapshot.snapshot.projects[0].title, "acptui");
    assert_eq!(snapshot.snapshot.threads[0].status, "running");
    assert_eq!(update.thread.status, "waiting");
    assert_eq!(
        update
            .thread
            .pending_runtime_request
            .unwrap()
            .request_id
            .as_deref(),
        Some("req-9")
    );

    // pyt3client #24: thread.create and message.dispatch require createdBy and creationSource.
    let selection = ModelSelection::new("claudeAgent", "claude-sonnet-4-5");
    let thread = CreateThread {
        thread_id: Some("t1".into()),
        ..CreateThread::new("p1", "Fix bug", selection)
    };
    assert_eq!(
        t3.create_thread(thread).await.unwrap(),
        ("t1".to_owned(), 12)
    );
    assert_eq!(
        t3.send_message(SendMessage::new("t1", "Hello!"))
            .await
            .unwrap(),
        13
    );
    assert_eq!(t3.stop_thread("t1", Some("user")).await.unwrap(), 14);
    assert_eq!(t3.visit_thread("t1", true).await.unwrap(), 15);

    let commands: Vec<Value> = server
        .rpc_requests()
        .into_iter()
        .skip(1)
        .map(|(_, payload)| payload)
        .collect();
    let types: Vec<&str> = commands
        .iter()
        .map(|command| command["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "thread.create",
            "message.dispatch",
            "thread.stop",
            "thread.visit"
        ]
    );
    for command in &commands[..2] {
        assert_eq!(
            (&command["createdBy"], &command["creationSource"]),
            (&json!("user"), &json!("web"))
        );
    }
    assert_eq!(commands[0]["runtimeMode"], "approval-required");
    assert_eq!(commands[0]["branch"], Value::Null);
    assert_eq!(commands[1]["text"], "Hello!");
    assert_eq!(
        commands[1]["dispatchMode"],
        json!({"type": "start_immediately"})
    );
    assert_eq!(commands[2]["reason"], "user");
}

#[tokio::test]
async fn move_threads_link_machines_and_set_groups() -> Result<()> {
    let vps = json!({
        "environmentId": "env-vps",
        "label": "VPS",
        "urls": ["https://vps.example"],
        "access": "auto",
        "linkedAt": "2026-12-08T00:00:00Z",
        "expiresAt": "2027-01-07T00:00:00Z",
        "lastReachedAt": null,
        "lastError": null,
    });
    let server = FakeNative::default()
        .result("peerLinks.names", json!({"links": [{"environmentId": "env-vps", "label": "VPS"}]}))
        .result("peerLinks.list", json!({"links": [vps]}))
        .result(
            "threadHandoff.options",
            json!({"options": [{
                "environmentId": "env-vps",
                "label": "VPS",
                "projectId": null,
                "reason": null,
                "projectSelectionRequired": true,
                "projectChoices": [{"id": "p9", "title": "app", "workspaceRoot": "/srv/app"}],
            }]}),
        )
        .result(
            "threadHandoff.start",
            json!({"state": "pending", "handoffId": "h1", "environmentId": "env-vps", "label": "VPS", "projectId": "p9"}),
        )
        .result("threadHandoff.cancel", json!({}))
        .result("threadHandoff.adopt", json!({}))
        .result(DISPATCH, json!({"sequence": 21}))
        .result("peerLinks.link", vps.clone())
        .result("peerLinks.unlink", json!({"removed": true, "endedThere": true}))
        .start()
        .await;
    let t3 = connect(&server).await;
    let group = ThreadGroup::new("g-1", "release");

    let links = t3.linked_environments().await?;
    assert_eq!(
        (links[0].environment_id.as_str(), links[0].label.as_str()),
        ("env-vps", "VPS")
    );
    assert_eq!(t3.list_links().await?[0].urls, ["https://vps.example"]);
    let option = t3.handoff_options("t1").await?.remove(0);
    assert_eq!(option.project_selection_required, Some(true));
    assert_eq!(
        option.project_choices.unwrap()[0].workspace_root,
        "/srv/app"
    );
    let handoff = t3.start_handoff("t1", "env-vps", Some("p9"), None).await?;
    assert_eq!(
        (handoff.state.as_str(), handoff.handoff_id.as_str()),
        ("pending", "h1")
    );
    t3.cancel_handoff("t1", Some("item-3"), None).await?;
    t3.cancel_handoff("t1", None, Some("h1")).await?;
    t3.adopt_handoff("t1").await?;
    assert_eq!(
        t3.set_thread_group("t1", Some(&group), Some(None)).await?,
        21
    );
    assert_eq!(t3.set_thread_group("t1", None, None).await?, 21);
    let peer = LinkEnvironment {
        access: t3client::models::auth::McpAccess::Auto,
        expected_label: Some("VPS".into()),
        ..LinkEnvironment::new("https://vps.example", "CODE")
    };
    assert!(!format!("{peer:?}").contains("CODE"));
    assert_eq!(t3.link_environment(peer).await?.status, None);
    assert!(t3.unlink_environment("env-vps").await?.removed);

    let sent: Vec<Value> = server
        .rpc_requests()
        .into_iter()
        .map(|(tag, mut payload)| {
            payload.as_object_mut().unwrap().remove("commandId");
            json!([tag, payload])
        })
        .collect();
    let group_set = "thread.group.set";
    assert_eq!(
        sent,
        [
            json!(["peerLinks.names", {}]),
            json!(["peerLinks.list", {}]),
            json!(["threadHandoff.options", {"threadId": "t1"}]),
            json!(["threadHandoff.start", {"threadId": "t1", "environmentId": "env-vps", "projectId": "p9"}]),
            json!(["threadHandoff.cancel", {"threadId": "t1", "turnItemId": "item-3"}]),
            json!(["threadHandoff.cancel", {"threadId": "t1", "handoffId": "h1"}]),
            json!(["threadHandoff.adopt", {"threadId": "t1"}]),
            json!([DISPATCH, {
                "type": group_set, "threadId": "t1", "group": {"id": "g-1", "name": "release"}, "expectedGroup": null,
            }]),
            json!([DISPATCH, {"type": group_set, "threadId": "t1", "group": null}]),
            json!(["peerLinks.link", {
                "url": "https://vps.example", "pairingCode": "CODE", "access": "auto", "expectedLabel": "VPS",
            }]),
            json!(["peerLinks.unlink", {"environmentId": "env-vps"}]),
        ]
    );

    let shell: ThreadShell = serde_json::from_value(json!({
        "id": "t1",
        "projectId": "p1",
        "title": "Moved",
        "group": {"id": "g-1", "name": "release"},
        "handoff": {
            "state": "departed", "handoffId": "h1", "environmentId": "env-vps", "label": "VPS", "threadId": "t7",
        },
    }))
    .unwrap();
    assert_eq!((shell.group, shell.status.as_str()), (Some(group), "idle"));
    assert_eq!(shell.handoff.unwrap().thread_id.as_deref(), Some("t7"));
    Ok(())
}

// --- Models ---

#[test]
fn the_shell_tells_deleted_threads_and_blocked_runs_apart() {
    let mut removed =
        json!({"kind": "thread.removed", "sequence": 3, "location": "active", "threadId": "t1"});
    let ShellStreamItem::ThreadRemoved(archived) =
        parse_shell_stream_item(removed.clone()).unwrap()
    else {
        panic!()
    };
    assert_eq!(archived.deleted, None);
    removed["deleted"] = json!(true);
    let ShellStreamItem::ThreadRemoved(deleted) = parse_shell_stream_item(removed).unwrap() else {
        panic!()
    };
    assert_eq!(deleted.deleted, Some(true));

    let updated = json!({
        "kind": "thread.updated",
        "sequence": 4,
        "location": "active",
        "thread": {
            "id": "t1",
            "projectId": "p1",
            "title": "x",
            "latestRunPermissionDenied": true,
            "latestRunQuiet": true,
            "lastResultAt": "2026-12-27T00:00:00.000Z",
        },
    });
    let ShellStreamItem::ThreadUpdated(updated) = parse_shell_stream_item(updated).unwrap() else {
        panic!()
    };
    assert_eq!(updated.thread.latest_run_permission_denied, Some(true));
    assert_eq!(updated.thread.latest_run_quiet, Some(true));
    assert_eq!(
        updated.thread.last_result_at.as_deref(),
        Some("2026-12-27T00:00:00.000Z")
    );
}

#[test]
fn unknown_stream_kinds_are_kept() {
    let value = json!({"kind": "bounded-snapshot", "x": 1});
    let ThreadStreamItem::Unrecognized(item) = parse_stream_item(value.clone()).unwrap() else {
        panic!()
    };
    assert_eq!(Value::from(item), value);
    let value = json!({"kind": "future-shell-event", "y": 2});
    let ShellStreamItem::Unrecognized(item) = parse_shell_stream_item(value.clone()).unwrap()
    else {
        panic!()
    };
    assert_eq!(Value::from(item), value);
}

/// Items are written as the server sent them, for `pyt3 watch --json`.
#[test]
fn stream_items_round_trip() {
    for value in [snapshot(), item_event(), json!({"kind": "synchronized"})] {
        let item = parse_stream_item(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(item).unwrap(), value);
    }
}

/// pyt3client #30: a null `nativeId`, unknown decisions and statuses, and protocol errors.
#[test]
fn models_accept_newer_values_and_report_wrong_shapes() {
    let event = |kind: &str, payload: Value| {
        let value = json!({"kind": "event", "sequence": 1, "event": {"type": kind, "threadId": "t1", "payload": payload}});
        let ThreadStreamItem::Event(event) = parse_stream_item(value).unwrap() else {
            panic!()
        };
        event.event
    };
    let item = event(
        "turn-item.updated",
        json!({
            "id": "i1",
            "threadId": "t1",
            "type": "approval_request",
            "status": "waiting",
            "nativeItemRef": {"driver": "codex", "nativeId": null},
            "options": [{"decision": "acceptForProject", "label": "Allow in project"}],
        }),
    );
    let item = item.turn_item().unwrap().unwrap();
    assert_eq!(item.native_item_ref.unwrap().native_id, None);
    assert_eq!(
        item.options.unwrap()[0].decision.as_str(),
        "acceptForProject"
    );

    let payload =
        json!({"id": "req-1", "kind": "command", "status": "deferred", "decision": "once"});
    let request = event("runtime-request.updated", payload)
        .runtime_request()
        .unwrap()
        .unwrap();
    assert_eq!(
        (request.status.as_str(), request.decision.unwrap().as_str()),
        ("deferred", "once")
    );

    let is_protocol_error = |result: Result<()>| matches!(result.unwrap_err(), Error::Protocol(_));
    assert!(is_protocol_error(
        parse_stream_item(json!({"kind": "snapshot"})).map(drop)
    ));
    assert!(is_protocol_error(
        parse_shell_stream_item(json!({"kind": "thread.updated"})).map(drop)
    ));
    assert!(is_protocol_error(
        event("turn-item.updated", json!({})).turn_item().map(drop)
    ));
}
