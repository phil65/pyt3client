//! Threads over MCP: launching, waiting, reading, listing, questions.

use std::path::PathBuf;

use serde_json::{Value, json};
use t3client_testing::{tool_failure, tool_result, tool_text};

use crate::support::{
    Home, NOW, environment, is_uncalled, item, last_call, merged, project, read_result,
    thread_state, waited,
};

const LAUNCH: &str = "t3_thread_launch";
const READ: &str = "t3_thread_read";
const WAIT: &str = "t3_thread_wait";

#[tokio::test]
async fn start_reads_stdin_waits_and_prints_the_reply() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    let model = ["--provider", "claudeAgent", "--model", "claude-haiku-5-5"];
    let options = ["--option", "effort=high", "--option", "fast=true", "--wait"];
    let arguments = [
        &["start", "/srv/app/packages/lib/src", "-"],
        &model[..],
        &options,
    ]
    .concat();
    let run = home.run_with_stdin(&arguments, "Say PONG\nplease").await;
    assert_eq!(run.ok(), "PONG\n");
    // The deepest project containing the path wins; the title is the first line.
    let expected = json!({
        "projectId": "p2",
        "title": "Say PONG",
        "message": "Say PONG\nplease",
        "modelSelection": {
            "instanceId": "claudeAgent",
            "model": "claude-haiku-5-5",
            "options": [{"id": "effort", "value": "high"}, {"id": "fast", "value": true}],
        },
    });
    assert_eq!(server.state().calls_of(LAUNCH), [expected]);
}

#[tokio::test]
async fn the_exit_code_tells_how_a_run_ended() {
    let cases = [
        ("completed", false, 0),
        ("failed", false, 1),
        ("cancelled", false, 1),
        ("interrupted", false, 1),
        ("waiting", false, 2),
        ("running", true, 3),
    ];
    for (status, timed_out, code) in cases {
        let server = environment(|fake| fake.tool(WAIT, waited(status, timed_out))).await;
        let home = Home::signed_in(&server.url);
        let run = home
            .run(&["wait", "t1", "--run", "r1", "--timeout", "0"])
            .await;
        assert_eq!(run.code, code, "{status}: {run:?}");
        let started = home
            .run(&["start", "p1", "hi", "--wait", "--timeout", "0", "--json"])
            .await;
        assert_eq!(started.code, code, "{status}: {started:?}");
        let result: Value = serde_json::from_str(&started.stdout).unwrap();
        assert_eq!(result["wait"]["status"], status);
    }
}

#[tokio::test]
async fn a_blocked_run_exits_2_while_its_status_is_running() {
    let server = environment(|fake| {
        fake.tool(WAIT, waited("running", true));
        fake.tool(READ, |_| {
            let thread = merged(thread_state("running"), json!({"pendingRequestCount": 1}));
            tool_result(read_result(&thread, &[]))
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    let run = home.run(&["wait", "t1", "--timeout", "0.1"]).await;
    assert_eq!((run.code, run.stdout.as_str()), (2, "r1\twaiting\n"));
    let started = home
        .run(&["start", "p1", "hi", "--wait", "--timeout", "0.1", "--json"])
        .await;
    assert_eq!(started.code, 2);
    assert_eq!(
        serde_json::from_str::<Value>(&started.stdout).unwrap()["reply"],
        Value::Null
    );
}

#[tokio::test]
async fn an_earlier_reply_is_not_printed_when_the_run_fails() {
    let server = environment(|fake| {
        fake.tool("t3_thread_send", |_| {
            tool_result(json!({
                "threadId": "t1",
                "messageId": "m2",
                "runId": "r2",
                "status": "starting",
                "delivery": "started",
            }))
        });
        fake.tool(WAIT, |_| {
            tool_result(
                json!({"threadId": "t1", "runId": "r2", "status": "failed", "timedOut": false}),
            )
        });
        fake.tool(READ, |_| {
            tool_result(read_result(
                &thread_state("failed"),
                &[item(0, "assistant_message", "OLD ANSWER")],
            ))
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    let run = home.run(&["send", "t1", "new question", "--wait"]).await;
    run.fails(1, "t1: failed");
    assert_eq!(run.stdout, "");
    let run = home
        .run(&["send", "t1", "new question", "--wait", "--json"])
        .await;
    assert_eq!(run.code, 1);
    assert_eq!(
        serde_json::from_str::<Value>(&run.stdout).unwrap()["reply"],
        Value::Null
    );
}

/// Truncated messages are followed through `nextTextOffset`.
#[tokio::test]
async fn long_messages_are_fetched_in_full() {
    let full = "A".repeat(500) + &"B".repeat(700);
    let text = full.clone();
    let server = environment(|fake| {
        fake.tool(READ, move |arguments| {
            let is_item = arguments["itemId"] == "i1";
            let start = arguments["textOffset"]
                .as_u64()
                .map_or(0, |offset| usize::try_from(offset).unwrap());
            let end = (start + if is_item { 400 } else { 500 }).min(text.len());
            let is_cut = end < text.len();
            let next = is_cut.then_some(end);
            let cut = json!({"textTruncated": is_cut, "nextTextOffset": next});
            let mut read = read_result(
                &thread_state("completed"),
                &[merged(item(1, "assistant_message", &text[start..end]), cut)],
            );
            if !is_item {
                read["note"] = json!("Text was cut off.");
            }
            tool_result(read)
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    assert_eq!(
        home.run(&["start", "p1", "hi", "--wait"]).await.ok(),
        format!("{full}\n")
    );
    let shown = home.run(&["show", "t1"]).await;
    assert_eq!(shown.stderr, "");
    assert!(shown.ok().contains(&format!("[assistant] {full}\n")));
}

#[tokio::test]
async fn a_run_without_its_typed_output_fails() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    let schema = r#"{"type": "object", "properties": {"ok": {"type": "boolean"}}}"#;
    let run = home
        .run(&["start", "p1", "Count", "--wait", "--output-schema", schema])
        .await;
    run.fails(1, "completed without the requested output");
    assert_eq!(run.stdout, "PONG\n");
    let sent = server.state().calls_of(LAUNCH)[0]["outputSchema"].clone();
    assert_eq!(sent, serde_json::from_str::<Value>(schema).unwrap());
}

#[tokio::test]
async fn wait_until_output_returns_it() {
    let server = environment(|fake| {
        fake.tool(WAIT, |arguments| {
            let mut result =
                json!({"threadId": "t1", "runId": "r1", "status": "completed", "timedOut": false});
            if arguments["untilOutput"] == true {
                result["output"] = json!({"answer": 42});
            } else if arguments["untilDelegatedWorkSettled"] == true {
                result["timedOut"] = json!(true);
            }
            tool_result(result)
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    let result = home
        .run(&["wait", "t1", "--until-output", "--json"])
        .await
        .json();
    assert_eq!(result["output"], json!({"answer": 42}));
    assert_eq!(last_call(&server).1["untilOutput"], true);
}

#[tokio::test]
async fn a_tool_refusal_is_one_line() {
    let server = environment(|fake| {
        fake.tool(READ, |_| {
            tool_failure("thread_not_found", "Thread nope is no longer available.")
        });
    })
    .await;
    let run = Home::signed_in(&server.url).run(&["show", "nope"]).await;
    assert_eq!(run.code, 1);
    assert_eq!(
        run.stderr,
        "error: thread_not_found: Thread nope is no longer available.\n"
    );
}

#[tokio::test]
async fn an_unreachable_environment_is_named() {
    let url = t3client_testing::TestServer::unused_url().await;
    Home::signed_in(&url)
        .run(&["projects"])
        .await
        .fails(1, &url);
}

#[tokio::test]
async fn show_reads_the_newest_items() {
    let server = environment(|_| {}).await;
    let output = Home::signed_in(&server.url)
        .run(&["show", "t1", "--limit", "5"])
        .await
        .ok();
    assert!(
        output
            .starts_with("Fix bug  [completed]  claudeAgent/claude-haiku-5-5\nt1  auto/default\n")
    );
    assert!(
        output.ends_with("\n[user] Say PONG\n[assistant] PONG\n"),
        "{output}"
    );
    let (_, arguments) = last_call(&server);
    assert_eq!(arguments["limit"], 5);
    assert_eq!(arguments["beforePosition"], 9_007_199_254_740_991_i64);
}

#[tokio::test]
async fn show_copes_without_optional_fields_and_names_the_last_error() {
    let server = environment(|fake| {
        fake.tool(READ, |arguments| {
            let thread = if arguments["threadId"] == "bare" {
                json!({"threadId": "t1", "title": "Fix bug"})
            } else {
                let error = json!({"lastErrorClass": "usage_limit", "usageLimitResetAt": NOW});
                merged(thread_state("failed"), error)
            };
            tool_result(read_result(&thread, &[]))
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    assert_eq!(
        home.run(&["show", "bare"]).await.ok(),
        "Fix bug  [?]  ?/?\nt1  ?/?\n\n"
    );
    let limited = home.run(&["show", "t1"]).await.ok();
    assert!(
        limited.contains(&format!("error: usage_limit, resets at {NOW}\n")),
        "{limited}"
    );
}

/// Without a flag the server applies the project's default for new threads.
#[tokio::test]
async fn start_picks_the_workspace() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    let cases = [
        (&[][..], Value::Null),
        (&["--local"], json!({"type": "root"})),
        (
            &["--worktree", "main"],
            json!({"type": "worktree", "baseRef": "main"}),
        ),
    ];
    for (flags, strategy) in cases {
        assert_eq!(
            home.run(&[&["start", "p1", "hi"], flags].concat())
                .await
                .ok(),
            "t1\n"
        );
        let (name, arguments) = last_call(&server);
        assert_eq!(name, LAUNCH);
        assert_eq!(arguments["workspaceStrategy"], strategy);
    }
}

#[tokio::test]
async fn start_local_excludes_a_worktree() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    for flags in [["--worktree", "main"], ["--branch", "x"]] {
        home.run(&[&["start", "p1", "hi", "--local"], &flags[..]].concat())
            .await
            .fails(1, "--local");
    }
    assert!(server.state().calls.is_empty());
}

#[tokio::test]
async fn an_unknown_project_is_refused() {
    let server = environment(|_| {}).await;
    Home::signed_in(&server.url)
        .run(&["start", "/elsewhere", "hi"])
        .await
        .fails(1, "no project");
}

#[tokio::test]
async fn project_paths_are_server_paths() {
    let server = environment(|fake| {
        fake.tool("t3_project_list", |_| {
            let projects = [project("win", "C:\\src\\app"), project("posix", "/srv/app")];
            tool_result(json!({"projects": projects, "nextCursor": null}))
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    // Windows paths compare case-insensitively.
    for (reference, expected) in [
        ("c:\\src\\app\\lib", "win"),
        ("C:\\src\\app", "win"),
        ("/srv/app/lib", "posix"),
    ] {
        home.run(&["start", reference, "hi"]).await.ok();
        assert_eq!(last_call(&server).1["projectId"], expected);
    }
    // A POSIX path is never inside a Windows folder.
    home.run(&["start", "/src/app", "hi"])
        .await
        .fails(1, "no project");
    assert_eq!(server.state().calls_of(LAUNCH).len(), 3);
}

/// Mistyped ids don't resolve to the current folder, `..` is resolved, delete/update need the root.
#[tokio::test]
async fn project_references_are_not_guessed() {
    let folder = tempfile::tempdir().unwrap();
    let checkout = folder.path().canonicalize().unwrap().join("repo");
    // On Windows without the `\\?\` of `canonicalize`, which no server reports.
    let checkout = checkout.to_str().unwrap();
    let checkout = PathBuf::from(checkout.strip_prefix(r"\\?\").unwrap_or(checkout));
    let sub = checkout.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let root = checkout.to_str().unwrap().to_owned();
    let listed = root.clone();
    let server = environment(|fake| {
        fake.tool("t3_project_list", move |_| {
            let projects = [project("p1", &listed), project("p2", "/srv/app")];
            tool_result(json!({"projects": projects, "nextCursor": null}))
        });
        for tool in ["t3_project_delete", "t3_project_update"] {
            fake.tool(tool, |arguments| {
                tool_result(project(arguments["projectId"].as_str().unwrap(), "/x"))
            });
        }
    })
    .await;
    let home = Home::signed_in(&server.url);
    let run = async |arguments: &[&str]| home.run_in(&checkout, arguments).await;

    run(&["project", "delete", "p-typo", "--force"])
        .await
        .fails(1, "no project");
    run(&["start", "p-stale", "hi"])
        .await
        .fails(1, "no project");
    assert!(is_uncalled(&server, "t3_project_delete") && is_uncalled(&server, LAUNCH));
    // An explicit relative path or an existing folder still works.
    for reference in [".", "sub", "./sub"] {
        run(&["start", reference, "hi"]).await.ok();
        assert_eq!(last_call(&server).1["projectId"], "p1");
    }
    run(&["start", "/srv/app/../other", "hi"])
        .await
        .fails(1, "no project");

    let sub = sub.to_str().unwrap();
    run(&["project", "delete", sub, "--force"])
        .await
        .fails(1, "workspace root");
    run(&["project", "update", sub, "--title", "x"])
        .await
        .fails(1, "workspace root");
    run(&["project", "delete", &root, "--force"]).await.ok();
    assert_eq!(
        server.state().calls_of("t3_project_delete"),
        [json!({"projectId": "p1", "force": true})]
    );
}

/// The server caps its pages by size, whatever the limit.
#[tokio::test]
async fn threads_follows_pages() {
    let server = environment(|fake| {
        fake.tool("t3_thread_list", |arguments| {
            let limit = arguments["limit"].as_u64().unwrap();
            assert!(limit <= 100);
            let start = arguments["cursor"].as_u64().unwrap_or_default();
            let end = (start + limit.min(32)).min(130);
            let threads: Vec<Value> = (start..end)
                .map(|n| merged(thread_state("idle"), json!({"threadId": format!("t{n}")})))
                .collect();
            tool_result(json!({
                "projectId": null,
                "currentThreadId": null,
                "threads": threads,
                "nextCursor": (end < 130).then_some(end),
                "total": 130,
            }))
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    let some = home.run(&["threads"]).await;
    some.fails(0, "80 more");
    assert_eq!(some.stdout.lines().count(), 50);
    assert_eq!(
        some.stdout.lines().next(),
        Some("t0\tidle\tFix bug\tclaudeAgent/claude-haiku-5-5")
    );
    let all = home
        .run(&["threads", "--limit", "200", "--json"])
        .await
        .json();
    assert_eq!(all["threads"].as_array().unwrap().len(), 130);
    assert_eq!(all["nextCursor"], Value::Null);
}

#[tokio::test]
async fn search_excludes_the_list_filters() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    for flags in [&["--status", "failed"][..], &["--archived"], &["--all"]] {
        home.run(&[&["threads", "--search", "foo"], flags].concat())
            .await
            .fails(1, "--search");
    }
}

#[tokio::test]
async fn choices_are_checked_before_anything_is_sent() {
    let home = Home::new();
    for arguments in [
        ["env", "theme", "--appearance", "bogus"].as_slice(),
        &["threads", "--status", "bogus"],
    ] {
        home.run(arguments).await.fails(2, "possible values: ");
    }
}

#[tokio::test]
async fn answers_with_the_same_question_id_are_collected() {
    let server =
        environment(|fake| fake.tool("t3_pending_request", |_| tool_text(&json!({"sequence": 7}))))
            .await;
    let home = Home::signed_in(&server.url);
    let arguments = [
        "answer",
        "t1",
        "req-1",
        "color=red",
        "toppings=a",
        "toppings=b",
    ];
    assert_eq!(home.run(&arguments).await.ok(), "Answered.\n");
    let expected = json!({
        "action": "respond",
        "threadId": "t1",
        "requestId": "req-1",
        "answers": {"color": "red", "toppings": ["a", "b"]},
    });
    assert_eq!(last_call(&server).1, expected);
    home.run(&["answer", "t1", "req-1", "red"])
        .await
        .fails(1, "question-id=answer");
}

#[tokio::test]
async fn pending_lists_questions() {
    let server = environment(|fake| {
        fake.tool("t3_pending_request", |arguments| {
            if arguments["action"] == "list" {
                return tool_text(&json!({"requestIds": ["req-1"]}));
            }
            let question = json!({
                "id": "color",
                "header": "Color",
                "question": "Which color?",
                "options": [{"label": "Red", "description": "warm", "value": "red"}],
            });
            tool_text(&json!({"requestId": "req-1", "questions": [question]}))
        });
    })
    .await;
    let output = Home::signed_in(&server.url)
        .run(&["pending", "t1"])
        .await
        .ok();
    assert_eq!(
        output,
        "request req-1\n  color: Which color?\n    - Red = red: warm\n"
    );
}

#[tokio::test]
async fn pending_mentions_approvals() {
    let server = environment(|fake| {
        fake.tool("t3_pending_request", |_| {
            tool_text(&json!({"requestIds": []}))
        });
        fake.tool(READ, |_| {
            let thread = merged(thread_state("running"), json!({"pendingRequestCount": 1}));
            tool_result(read_result(&thread, &[]))
        });
    })
    .await;
    let output = Home::signed_in(&server.url)
        .run(&["pending", "t1"])
        .await
        .ok();
    assert!(
        output.contains("approval") && output.contains("pyt3 watch t1"),
        "{output}"
    );
}
