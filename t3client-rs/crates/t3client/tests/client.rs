//! `T3Client` against the fake `/mcp` server.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use t3client::models::auth::{InteractionMode, RuntimeMode};
use t3client::models::tools::{
    ALL_TOOLS, PENDING_REQUEST, PendingRequestInput, PendingRequestInputAction, THREAD_LAUNCH,
    THREAD_LIST, THREAD_READ, ThreadLaunchInput, ThreadListInput, ThreadReadInput, ThreadStatus,
};
use t3client::{Error, RetryPolicy, T3Client, WaitOptions};
use t3client_testing::{
    FakeMcp, McpServer, Reply, TOKEN, TestServer, tool_failure, tool_result, tool_text,
};

fn thread_list() -> Value {
    json!({"projectId": null, "currentThreadId": null, "threads": [], "nextCursor": null, "total": 0})
}

fn with_thread_list() -> FakeMcp {
    let mut fake = FakeMcp::default();
    fake.tool("t3_thread_list", |_| tool_result(thread_list()));
    fake
}

fn client(server: &McpServer) -> T3Client {
    T3Client::builder(&server.url, TOKEN).build().unwrap()
}

async fn list(t3: &T3Client) -> t3client::Result<t3client::models::tools::ThreadListOutput> {
    t3.call(&THREAD_LIST, &ThreadListInput::default()).await
}

#[tokio::test]
async fn typed_call() {
    let server = with_thread_list().start().await;
    let t3 = client(&server);
    let params = ThreadListInput {
        all_projects: Some(true),
        limit: Some(5),
        ..ThreadListInput::default()
    };
    let result = t3.call(&THREAD_LIST, &params).await.unwrap();
    assert_eq!(
        Value::from(t3.server_info().unwrap()),
        json!({"name": "T3 Code", "version": "test"})
    );
    assert_eq!((result.total, result.threads.len()), (0, 0));
    // snake_case in Rust, camelCase on the wire; unset fields are not sent
    let state = server.state();
    assert_eq!(
        state.calls,
        [(
            "t3_thread_list".to_owned(),
            json!({"allProjects": true, "limit": 5})
        )]
    );
    assert_eq!(state.sessions_opened, 1);
}

#[tokio::test]
async fn sse_responses() {
    let mut fake = with_thread_list();
    fake.sse = true;
    let server = fake.start().await;
    assert_eq!(list(&client(&server)).await.unwrap().total, 0);
}

/// Tools without an `outputSchema` answer with a JSON text block only.
#[tokio::test]
async fn text_only_result() {
    let mut fake = FakeMcp::default();
    fake.tool("t3_pending_request", |_| {
        tool_text(&json!({"requests": []}))
    });
    let server = fake.start().await;
    let params = PendingRequestInput::new(PendingRequestInputAction::List);
    let result = client(&server)
        .call(&PENDING_REQUEST, &params)
        .await
        .unwrap();
    assert_eq!(result, json!({"requests": []}));
}

#[tokio::test]
async fn a_refusal_has_its_code() {
    let mut fake = FakeMcp::default();
    fake.tool("t3_thread_read", |_| {
        tool_failure("thread_not_found", "Thread nope is no longer available.")
    });
    let server = fake.start().await;
    let error = client(&server)
        .call(&THREAD_READ, &ThreadReadInput::new("nope"))
        .await
        .unwrap_err();
    assert_eq!(error.tool_code(), Some("thread_not_found"));
    assert!(matches!(&error, Error::Tool { tool, .. } if tool == "t3_thread_read"));
}

#[tokio::test]
async fn a_refusal_without_failure_json_is_an_orchestration_error() {
    let mut fake = FakeMcp::default();
    fake.tool(
        "t3_thread_list",
        |_| json!({"content": [{"type": "text", "text": "Something broke"}], "isError": true}),
    );
    let server = fake.start().await;
    let error = client(&server)
        .call_raw("t3_thread_list", &json!({}), None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Tool { code, message, .. } if code == "orchestration_error" && message == "Something broke")
    );
}

/// A few tools answer prose rather than JSON.
#[tokio::test]
async fn plain_text_is_returned_unchanged() {
    let mut fake = FakeMcp::default();
    fake.tool(
        "t3_html_render",
        |_| json!({"content": [{"type": "text", "text": "Rendered."}]}),
    );
    let server = fake.start().await;
    assert_eq!(
        client(&server)
            .call_raw("t3_html_render", &json!({}), None)
            .await
            .unwrap(),
        json!("Rendered.")
    );
}

#[tokio::test]
async fn an_unknown_tool_is_a_json_rpc_error() {
    let server = FakeMcp::default().start().await;
    let error = client(&server)
        .call_raw("t3_does_not_exist", &json!({}), None)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Mcp { code: -32602, .. }));
}

#[tokio::test]
async fn a_result_in_another_shape() {
    let mut fake = FakeMcp::default();
    fake.tool("t3_thread_list", |_| {
        tool_result(json!({"unexpected": true}))
    });
    let server = fake.start().await;
    let error = list(&client(&server)).await.unwrap_err();
    assert!(
        matches!(&error, Error::Protocol(message) if message.contains("regenerate")),
        "{error}"
    );
}

#[tokio::test]
async fn arguments_over_an_advertised_limit_are_not_sent() {
    let server = FakeMcp::default().start().await;
    let params = ThreadLaunchInput {
        message: Some("x".repeat(120_001)),
        ..ThreadLaunchInput::new("t")
    };
    let error = client(&server)
        .call(&THREAD_LAUNCH, &params)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Arguments { message, .. } if message.contains("message")),
        "{error}"
    );
    assert!(server.state().requests.is_empty());
}

#[tokio::test]
async fn a_session_is_reopened_after_a_server_restart() {
    let server = with_thread_list().start().await;
    let t3 = client(&server);
    list(&t3).await.unwrap();
    server.state().drop_session_once = true;
    list(&t3).await.unwrap();
    assert_eq!(server.state().sessions_opened, 2);
    assert_eq!(server.state().calls.len(), 2);
}

#[tokio::test]
async fn concurrent_calls_share_one_session() {
    let server = with_thread_list().start().await;
    let t3 = client(&server);
    let calls: Vec<_> = (0..8)
        .map(|_| {
            let t3 = t3.clone();
            tokio::spawn(async move { list(&t3).await })
        })
        .collect();
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(server.state().sessions_opened, 1);
}

#[tokio::test]
async fn a_rejected_token() {
    let server = with_thread_list().start().await;
    let t3 = T3Client::builder(&server.url, "revoked").build().unwrap();
    let error = list(&t3).await.unwrap_err();
    assert!(
        matches!(&error, Error::Auth(message) if message.contains("no longer accepts")),
        "{error}"
    );
}

#[tokio::test]
async fn another_environment_does_not_get_the_token() {
    let mut fake = with_thread_list();
    fake.environment_id = Some("env-other".into());
    let server = fake.start().await;
    let t3 = T3Client::builder(&server.url, TOKEN)
        .environment_id("env-1")
        .build()
        .unwrap();
    let error = list(&t3).await.unwrap_err();
    assert!(
        matches!(&error, Error::Auth(message) if message.contains("env-other")),
        "{error}"
    );
    assert!(server.state().requests.is_empty());
}

#[tokio::test]
async fn headers_of_every_request() {
    let server = with_thread_list().start().await;
    let t3 = T3Client::builder(&server.url, TOKEN)
        .mode_limit(RuntimeMode::ApprovalRequired, InteractionMode::Plan)
        .build()
        .unwrap();
    list(&t3).await.unwrap();
    t3.close().await;
    let state = server.state();
    assert_eq!(state.requests.last().unwrap().method, "DELETE");
    for request in &state.requests {
        assert_eq!(
            request.header("t3-mode-limit"),
            Some("approval-required/plan")
        );
        // `/mcp` refuses requests that look like they come from a browser.
        assert_eq!(request.header("origin"), None);
    }
}

#[tokio::test]
async fn list_tools_follows_pagination() {
    let names: Vec<String> = (0..5).map(|index| format!("t3_tool_{index}")).collect();
    let mut fake = FakeMcp::default();
    fake.tools_page_size = Some(2);
    for name in &names {
        fake.tool(name, |_| tool_result(json!({})));
    }
    let server = fake.start().await;
    let listed = client(&server).list_tools().await.unwrap();
    assert_eq!(
        listed.iter().map(|tool| &tool.name).collect::<Vec<_>>(),
        names.iter().collect::<Vec<_>>()
    );
}

/// pyt3client #28: half an emoji in an MCP response does not fail decoding.
#[tokio::test]
async fn a_lone_surrogate_is_scrubbed() {
    for (sse, structured) in [(false, true), (true, true), (false, false)] {
        let server = TestServer::start(move |request| {
            let body = request.json();
            if request.method == "DELETE" || body.get("id").is_none() {
                return Reply::status(202);
            }
            let result = if body["method"] == "initialize" {
                json!({"serverInfo": {"name": "T3 Code", "version": "test"}}).to_string()
            } else {
                // Node's JSON.stringify emits lone surrogates as ASCII \uXXXX escapes.
                let mut payload = thread_list();
                payload["projectId"] = json!("done HALF");
                let result = if structured {
                    tool_result(payload)
                } else {
                    tool_text(&payload)
                };
                let escape = if structured { r"\ud83c" } else { r"\\ud83c" };
                let text = result.to_string();
                let split = text.find("structuredContent").unwrap_or(text.len());
                // The text block holds JSON in a string: one more level of escaping.
                format!(
                    "{}{}",
                    text[..split].replace("HALF", r"\\ud83c"),
                    text[split..].replace("HALF", escape)
                )
            };
            let message = format!(
                r#"{{"jsonrpc": "2.0", "id": {}, "result": {result}}}"#,
                body["id"]
            );
            let reply = if sse {
                Reply::text(
                    200,
                    "text/event-stream",
                    &format!("event: message\ndata: {message}\n\n"),
                )
            } else {
                Reply::text(200, "application/json", &message)
            };
            reply.with_header("mcp-session-id", "s1")
        })
        .await;
        let t3 = T3Client::builder(&server.url, TOKEN).build().unwrap();
        assert_eq!(
            list(&t3).await.unwrap().project_id.as_deref(),
            Some("done ?"),
            "{sse} {structured}"
        );
    }
}

// --- Failures ---

/// A session whose `notifications/initialized` failed is not reused.
#[tokio::test]
async fn a_failed_initialized_notification_reopens_the_session() {
    let mut fake = with_thread_list();
    let mut fail = true;
    fake.intercept = Some(Box::new(move |request| {
        let is_notification = request.json()["method"] == "notifications/initialized";
        (is_notification && std::mem::take(&mut fail))
            .then(|| Reply::text(503, "text/plain", "busy"))
    }));
    let server = fake.start().await;
    let t3 = client(&server);
    assert!(matches!(
        list(&t3).await.unwrap_err(),
        Error::Http { status: 503, .. }
    ));
    assert_eq!(list(&t3).await.unwrap().total, 0);
    assert_eq!(server.state().sessions_opened, 2);
}

#[tokio::test]
async fn transport_errors_name_the_address() {
    let refused = TestServer::unused_url().await;
    let hanging = TestServer::start(|_| Reply::status(200).after(Duration::from_secs(10))).await;
    for url in [&refused, &hanging.url] {
        let t3 = T3Client::builder(url, TOKEN)
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        let error = list(&t3).await.unwrap_err();
        assert!(
            matches!(
                &error,
                Error::Connection {
                    source: Some(_),
                    ..
                }
            ),
            "{error}"
        );
        assert!(error.to_string().contains(url.as_str()), "{error}");
    }
}

#[tokio::test]
async fn a_connection_dropped_after_the_handshake() {
    let mut fake = with_thread_list();
    fake.intercept = Some(Box::new(|request| {
        (request.json()["method"] == "tools/call").then_some(Reply::Drop)
    }));
    let server = fake.start().await;
    assert!(matches!(
        list(&client(&server)).await.unwrap_err(),
        Error::Connection { .. }
    ));
}

/// pyt3client #32: closing does not wait for a hanging DELETE.
#[tokio::test]
async fn close_bounds_the_delete() {
    let mut fake = with_thread_list();
    fake.intercept = Some(Box::new(|request| {
        (request.method == "DELETE").then(|| Reply::status(200).after(Duration::from_secs(10)))
    }));
    let server = fake.start().await;
    let t3 = T3Client::builder(&server.url, TOKEN)
        .close_timeout(Duration::from_millis(50))
        .build()
        .unwrap();
    list(&t3).await.unwrap();
    let started = Instant::now();
    t3.close().await;
    assert!(started.elapsed() < Duration::from_secs(1));
}

// --- wait_for_thread ---

fn waited(run_id: &str, status: &str, timed_out: bool) -> Value {
    tool_result(json!({"threadId": "t1", "runId": run_id, "status": status, "timedOut": timed_out}))
}

fn thread_read(pending_requests: i64) -> Value {
    tool_result(json!({
        "thread": {"threadId": "t1", "title": "t", "status": "running", "pendingRequestCount": pending_requests},
        "recentRuns": [],
        "items": [],
        "nextPosition": null,
        "hasMore": false,
    }))
}

/// Answers `t3_thread_wait` with these results in turn.
fn waiting(answers: Vec<Value>, pending_requests: i64) -> FakeMcp {
    let mut answers = answers.into_iter();
    let mut fake = FakeMcp::default();
    fake.tool("t3_thread_wait", move |_| {
        answers.next().expect("no more waits")
    });
    fake.tool("t3_thread_read", move |_| thread_read(pending_requests));
    fake
}

fn for_run(run_id: &str) -> WaitOptions {
    WaitOptions {
        run_id: Some(run_id.to_owned()),
        ..WaitOptions::default()
    }
}

#[tokio::test]
async fn wait_repeats_chunks_and_pins_the_run() {
    let answers = vec![
        waited("r1", "running", true),
        waited("r1", "running", true),
        waited("r1", "completed", false),
    ];
    let server = waiting(answers, 0).start().await;
    let result = client(&server)
        .wait_for_thread("t1", WaitOptions::default())
        .await
        .unwrap();
    assert_eq!(result.status, ThreadStatus::Completed);
    let sent = server.state().calls_of("t3_thread_wait");
    // The first chunk lets the server pin the latest run; later chunks keep that run.
    assert!(sent[0].get("runId").is_none());
    assert_eq!(
        sent.iter()
            .map(|call| call["runId"].as_str())
            .collect::<Vec<_>>(),
        [None, Some("r1"), Some("r1")]
    );
    assert!(sent.iter().all(|call| call["timeoutMs"] == 15_000));
}

#[tokio::test]
async fn wait_until_output() {
    let mut fake = FakeMcp::default();
    fake.tool("t3_thread_wait", |args| {
        if args["untilOutput"] == true {
            let mut result =
                json!({"threadId": "t1", "runId": "r1", "status": "completed", "timedOut": false});
            result["output"] = json!({"ok": true});
            tool_result(result)
        } else {
            waited("r1", "completed", args["untilDelegatedWorkSettled"] == true)
        }
    });
    let server = fake.start().await;
    let options = WaitOptions {
        until_output: true,
        ..WaitOptions::default()
    };
    let result = client(&server)
        .wait_for_thread("t1", options)
        .await
        .unwrap();
    assert_eq!(result.output, Some(json!({"ok": true})));
    assert_eq!(server.state().calls.last().unwrap().1["untilOutput"], true);
}

/// pyt3client #26: `until_output` stops once run and delegated work are settled even without output.
#[tokio::test]
async fn wait_until_output_stops_when_the_run_ends_without_output() {
    let mut calls = 0;
    let mut fake = FakeMcp::default();
    fake.tool("t3_thread_wait", move |args| {
        calls += 1;
        assert!(
            calls <= 5,
            "polled forever when agent answered without typed output"
        );
        waited("r1", "completed", args["untilOutput"] == true)
    });
    fake.tool("t3_thread_read", |_| thread_read(0));
    let server = fake.start().await;
    let options = WaitOptions {
        until_output: true,
        ..for_run("r1")
    };
    let result = client(&server)
        .wait_for_thread("t1", options)
        .await
        .unwrap();
    assert_eq!(
        (&result.status, result.timed_out, &result.output),
        (&ThreadStatus::Completed, false, &None)
    );
}

#[tokio::test]
async fn wait_with_an_overall_timeout() {
    let server = waiting(vec![waited("r1", "running", true)], 0)
        .start()
        .await;
    let options = WaitOptions {
        timeout: Some(Duration::ZERO),
        ..for_run("r1")
    };
    let result = client(&server)
        .wait_for_thread("t1", options)
        .await
        .unwrap();
    assert!(result.timed_out);
    let sent = server.state().calls_of("t3_thread_wait");
    assert_eq!(
        sent.iter()
            .map(|call| call["timeoutMs"].clone())
            .collect::<Vec<_>>(),
        [1]
    );
}

/// pyt3client #8: a timed-out wait with a pending request needs input.
#[tokio::test]
async fn wait_stops_when_a_pending_request_blocks_the_run() {
    let answers = vec![waited("r1", "running", true), waited("r1", "running", true)];
    let server = waiting(answers, 1).start().await;
    let result = client(&server)
        .wait_for_thread("t1", for_run("r1"))
        .await
        .unwrap();
    assert!(result.needs_input);
    let sent = server.state().calls_of("t3_thread_wait");
    // Initial wait slice + 1 ms recheck after seeing the pending request.
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["timeoutMs"], 1);
}

/// pyt3client #27: a run given by the caller is not replaced by the one reported mid-wait.
#[tokio::test]
async fn wait_keeps_the_callers_run() {
    let answers = vec![
        waited("r-earlier", "running", true),
        waited("r-mine", "completed", false),
    ];
    let server = waiting(answers, 0).start().await;
    let result = client(&server)
        .wait_for_thread("t1", for_run("r-mine"))
        .await
        .unwrap();
    assert_eq!(result.run_id.as_deref(), Some("r-mine"));
    assert!(
        server
            .state()
            .calls_of("t3_thread_wait")
            .iter()
            .all(|call| call["runId"] == "r-mine")
    );
}

fn with_retry_delay(server: &McpServer, delay: Duration) -> T3Client {
    let retry = RetryPolicy {
        delay,
        ..RetryPolicy::default()
    };
    T3Client::builder(&server.url, TOKEN)
        .retry(retry)
        .build()
        .unwrap()
}

/// The session is open, so the server is there; the repeated wait ends with the timeout.
#[tokio::test]
async fn wait_retries_its_first_request_within_the_timeout() {
    let mut fake = waiting(vec![waited("r1", "completed", false)], 0);
    let mut lost = false;
    fake.intercept = Some(Box::new(move |request| {
        let is_call = request.json()["method"] == "tools/call";
        (is_call && !std::mem::replace(&mut lost, true)).then_some(Reply::Drop)
    }));
    let server = fake.start().await;
    let options = WaitOptions {
        timeout: Some(Duration::from_secs(1)),
        ..WaitOptions::default()
    };
    let t3 = with_retry_delay(&server, Duration::from_millis(300));
    let result = t3.wait_for_thread("t1", options).await.unwrap();
    assert_eq!(result.status, ThreadStatus::Completed);
    assert!(
        server.state().calls.last().unwrap().1["timeoutMs"]
            .as_i64()
            .unwrap()
            <= 700
    );
}

/// pyt3client #33: a dropped connection or 502/503 mid-wait is retried.
#[tokio::test]
async fn wait_retries_transient_failures_after_an_answer() {
    let mut fake = waiting(
        vec![
            waited("r1", "running", true),
            waited("r1", "completed", false),
        ],
        0,
    );
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&steps);
    fake.intercept = Some(Box::new(move |request| {
        if request.json()["params"]["name"] != "t3_thread_wait" {
            return None;
        }
        match counter.fetch_add(1, Ordering::Relaxed) {
            1 => Some(Reply::Drop),
            2 => Some(Reply::text(503, "text/plain", "restarting")),
            _ => None,
        }
    }));
    let server = fake.start().await;
    let t3 = with_retry_delay(&server, Duration::from_millis(10));
    let result = t3.wait_for_thread("t1", for_run("r1")).await.unwrap();
    assert_eq!(result.status, ThreadStatus::Completed);
    assert_eq!(steps.load(Ordering::Relaxed), 4);
}

/// An address that has never answered fails at once, without a retry.
#[tokio::test]
async fn wait_does_not_retry_an_unreachable_address() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let server = TestServer::start(move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
        Reply::Drop
    })
    .await;
    let t3 = T3Client::builder(&server.url, TOKEN).build().unwrap();
    assert!(matches!(
        t3.wait_for_thread("t1", for_run("r1")).await.unwrap_err(),
        Error::Connection { .. }
    ));
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
}

#[test]
fn all_tools_are_known_by_name() {
    for tool in &ALL_TOOLS {
        assert_eq!(
            t3client::AnyTool::find(tool.name).unwrap().read_only,
            tool.read_only
        );
    }
}
