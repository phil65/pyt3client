//! The command groups, `tools` and `call`.

use serde_json::{Value, json};
use t3client_testing::{FakeMcp, tool_result, tool_text};

use crate::support::{Home, NOW, environment, is_uncalled, last_call, merged, project};

fn serve(fake: &mut FakeMcp, tool: &str, result: Value) {
    fake.tool(tool, move |_| tool_result(result.clone()));
}

fn serve_text(fake: &mut FakeMcp, tool: &str, result: Value) {
    fake.tool(tool, move |_| tool_text(&result));
}

fn call(name: &str, arguments: Value) -> (String, Value) {
    (name.to_owned(), arguments)
}

fn workflow_run(id: &str, workflow: &str) -> Value {
    json!({
        "runId": id,
        "workflow": workflow,
        "version": 1,
        "title": workflow,
        "status": "running",
        "detail": null,
        "result": null,
        "pauses": 0,
        "retired": false,
        "resumesAt": null,
        "parentRunId": null,
        "parentStep": null,
        "startedAt": NOW,
        "updatedAt": NOW,
        "endedAt": null,
    })
}

#[tokio::test]
async fn json_output() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    let projects = home.run(&["projects", "--json"]).await.json();
    let roots: Vec<&Value> = projects
        .as_array()
        .unwrap()
        .iter()
        .map(|project| &project["workspaceRoot"])
        .collect();
    assert_eq!(roots, ["/srv/app", "/srv/app/packages/lib"]);
    assert_eq!(
        home.run(&["projects"]).await.ok(),
        home.run(&["project", "list"]).await.ok()
    );
}

#[tokio::test]
async fn tools_and_raw_call() {
    let server = environment(|fake| {
        fake.tool("custom_echo", |arguments| {
            tool_text(&json!({"echo": arguments}))
        })
    })
    .await;
    let home = Home::signed_in(&server.url);
    assert_eq!(
        home.run(&["tools", "--search", "custom"]).await.ok(),
        "RW\tcustom_echo\t\n"
    );
    assert_eq!(
        home.run(&["tools", "--schema", "custom_echo"]).await.json()["name"],
        "custom_echo"
    );
    home.run(&["tools", "--schema", "nope"])
        .await
        .fails(1, "unknown tool 'nope'");

    let called = home
        .run(&[
            "call",
            "custom_echo",
            r#"{"a": 1}"#,
            "-p",
            "flag=true",
            "-p",
            "name=bob",
        ])
        .await;
    assert_eq!(
        called.json(),
        json!({"echo": {"a": 1, "flag": true, "name": "bob"}})
    );
    let piped = home
        .run_with_stdin(
            &["call", "custom_echo", "-"],
            r#"{"fromStdin": "Prüfe 🚀"}"#,
        )
        .await;
    assert_eq!(piped.json(), json!({"echo": {"fromStdin": "Prüfe 🚀"}}));
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), r#"{"b": 2}"#).unwrap();
    let from_file = home
        .run(&[
            "call",
            "custom_echo",
            &format!("@{}", file.path().display()),
        ])
        .await;
    assert_eq!(from_file.json(), json!({"echo": {"b": 2}}));
    home.run(&["call", "custom_echo", "novalue"])
        .await
        .fails(1, "expected key=value");
}

#[tokio::test]
async fn threads_are_managed() {
    let server = environment(|fake| {
        for tool in ["t3_thread_configure", "t3_thread_organize"] {
            serve_text(fake, tool, json!({"ok": true}));
        }
        fake.tool("t3_thread_update", |arguments| {
            tool_result(json!({
                "threadId": arguments["threadId"],
                "action": arguments["action"],
                "commandId": "c1",
                "sequence": 1,
                "title": arguments["title"].as_str().unwrap_or("Auto Title"),
                "titleRegeneration": null,
                "linkedPullRequest": null,
                "updatedAt": NOW,
            }))
        });
        serve_text(fake, "t3_queue", json!({"items": []}));
        serve_text(fake, "t3_thread_transfer", json!({"threadId": "t2"}));
    })
    .await;
    let home = Home::signed_in(&server.url);
    let model = ["--provider", "claudeAgent", "--model", "claude-sonnet-4-5"];
    home.run(&[&["thread", "configure", "t1"], &model[..]].concat())
        .await
        .ok();
    let selection = json!({"instanceId": "claudeAgent", "model": "claude-sonnet-4-5"});
    let expected = json!({"threadId": "t1", "modelSelection": selection});
    assert_eq!(last_call(&server), call("t3_thread_configure", expected));
    home.run(&["thread", "configure", "t1"])
        .await
        .fails(1, "--provider and --model");

    assert_eq!(
        home.run(&["thread", "rename", "t1", "Better title"])
            .await
            .ok(),
        "t1\tBetter title\n"
    );
    assert_eq!(
        home.run(&["thread", "regenerate-title", "t1"]).await.ok(),
        "t1\tAuto Title\n"
    );
    home.run(&["thread", "organize", "t1", "archive"])
        .await
        .ok();
    assert_eq!(
        last_call(&server),
        call(
            "t3_thread_organize",
            json!({"threadId": "t1", "action": "archive"})
        )
    );
    assert_eq!(
        home.run(&["thread", "queue", "t1", "list"]).await.json(),
        json!({"items": []})
    );
    home.run(&["thread", "transfer", "t1", "fork", "--title", "Forked"])
        .await
        .ok();
    let expected = json!({"threadId": "t1", "action": "fork", "title": "Forked"});
    assert_eq!(last_call(&server), call("t3_thread_transfer", expected));
}

#[tokio::test]
async fn threads_are_grouped_stopped_and_reordered() {
    let server = environment(|fake| {
        serve(fake, "t3_thread_group", json!({"sequence": 4}));
        serve(
            fake,
            "t3_thread_force_stop",
            json!({"outcome": "shared", "sharedWithThreadIds": ["t9"]}),
        );
        serve_text(fake, "t3_queue", json!({"delivery": "steered"}));
    })
    .await;
    let home = Home::signed_in(&server.url);
    let group = async |arguments: &[&str]| {
        home.run(&[&["thread", "group", "t1"], arguments].concat())
            .await
    };
    group(&["--name", "release", "--id", "g-1"]).await.ok();
    let expected =
        json!({"threadId": "t1", "action": "group", "group": {"id": "g-1", "name": "release"}});
    assert_eq!(last_call(&server), call("t3_thread_group", expected));
    group(&["--name", "new"]).await.ok();
    assert_eq!(
        last_call(&server).1["group"]["id"].as_str().unwrap().len(),
        36
    );
    group(&["--ungroup"]).await.ok();
    assert_eq!(
        last_call(&server),
        call(
            "t3_thread_group",
            json!({"threadId": "t1", "action": "ungroup"})
        )
    );
    group(&["--ungroup", "--name", "x"])
        .await
        .fails(1, "--ungroup");
    group(&["--name", "x", "--id", ""])
        .await
        .fails(1, "is not a group id");
    group(&["--name", " "]).await.fails(1, "non-empty --name");

    let stopped = home.run(&["thread", "force-stop", "t1", "r1"]).await.ok();
    assert_eq!(stopped, "shared (process shared with t9)\n");
    assert_eq!(
        last_call(&server),
        call(
            "t3_thread_force_stop",
            json!({"threadId": "t1", "runId": "r1"})
        )
    );

    home.run(&["thread", "queue", "t1", "reorder", "--run", "q1"])
        .await
        .ok();
    let to_end =
        json!({"threadId": "t1", "action": "reorder", "queuedRunId": "q1", "beforeRunId": null});
    assert_eq!(last_call(&server), call("t3_queue", to_end));
    let promoted = home
        .run(&["thread", "queue", "t1", "promote_to_steer", "--run", "q1"])
        .await;
    assert_eq!(promoted.json(), json!({"delivery": "steered"}));
    let expected = json!({"threadId": "t1", "action": "promote_to_steer", "queuedRunId": "q1"});
    assert_eq!(last_call(&server), call("t3_queue", expected));
}

#[tokio::test]
async fn projects_are_managed() {
    let server = environment(|fake| {
        for tool in ["t3_project_read", "t3_project_update", "t3_project_delete"] {
            fake.tool(tool, |arguments| {
                tool_result(project(arguments["projectId"].as_str().unwrap(), "/srv/a"))
            });
        }
        fake.tool("t3_project_create", |arguments| {
            tool_result(merged(
                project("p3", "/srv/demo"),
                json!({"title": arguments["title"]}),
            ))
        });
        fake.tool("t3_project_clone", |arguments| {
            let (cwd, url) = (&arguments["destinationPath"], &arguments["remoteUrl"]);
            tool_result(json!({"cwd": cwd, "remoteUrl": url, "repository": null}))
        });
        let main =
            json!({"name": "main", "current": true, "isDefault": true, "worktreePath": "/srv/app"});
        let refs = json!({
            "isAtRepositoryRoot": true,
            "refs": [main],
            "isRepo": true,
            "hasPrimaryRemote": true,
            "nextCursor": null,
            "totalCount": 1,
        });
        serve(fake, "t3_worktree_list", refs);
    })
    .await;
    let home = Home::signed_in(&server.url);
    assert_eq!(
        home.run(&["project", "show", "p1"]).await.ok(),
        "p1  (p1)\nroot:  /srv/a\n"
    );
    let created = home
        .run(&["project", "create", "Demo", "/srv/demo", "--create-dir"])
        .await
        .ok();
    assert_eq!(created, "p3\tDemo\t/srv/demo\n");
    assert_eq!(last_call(&server).1["createWorkspaceRootIfMissing"], true);
    home.run(&[
        "project",
        "update",
        "p1",
        "--title",
        "Renamed",
        "--pin",
        "--no-auto-pull",
    ])
    .await
    .ok();
    let expected =
        json!({"projectId": "p1", "title": "Renamed", "autoPull": false, "pinned": true});
    assert_eq!(last_call(&server).1, expected);
    home.run(&["project", "delete", "p1", "--force"]).await.ok();
    assert_eq!(last_call(&server).1["force"], true);
    let cloned = home
        .run(&[
            "project",
            "clone",
            "/srv/cloned",
            "--url",
            "https://git.test/a/b.git",
        ])
        .await
        .ok();
    assert_eq!(cloned, "/srv/cloned\thttps://git.test/a/b.git\n");
    home.run(&["project", "clone", "/srv/cloned"])
        .await
        .fails(1, "--url or --repo");
    assert_eq!(
        home.run(&["project", "worktrees"]).await.ok(),
        "* main\t/srv/app\n"
    );
}

/// `project clone` waits longer than other calls by default, and `--timeout` bounds it.
#[tokio::test]
async fn the_clone_timeout_can_be_set() {
    let server = environment(|fake| {
        fake.intercept = Some(Box::new(|request| {
            let is_clone =
                request.method == "POST" && request.json()["params"]["name"] == "t3_project_clone";
            is_clone.then(|| {
                t3client_testing::Reply::status(200).after(std::time::Duration::from_secs(5))
            })
        }));
    })
    .await;
    let home = Home::signed_in(&server.url);
    let arguments = [
        "project",
        "clone",
        "/srv/c",
        "--url",
        "https://git.test/a.git",
        "--timeout",
        "0.2",
    ];
    let started = std::time::Instant::now();
    assert_eq!(home.run(&arguments).await.code, 1);
    assert!(started.elapsed().as_secs() < 4);
    assert!(
        home.run(&["project", "clone", "--help"])
            .await
            .ok()
            .contains("[default: 3600]")
    );
}

#[tokio::test]
async fn environment_and_mcp_servers() {
    let server = environment(|fake| {
        let style = json!({
            "mode": "default",
            "followChangeRequestTemplates": true,
            "customInstructions": "",
            "truncated": false,
        });
        let info = json!({
            "environmentId": "env-1",
            "label": "box",
            "serverVersion": "0.1.15",
            "platform": {"os": "linux", "arch": "x64", "machine": "laptop"},
            "preferences": {
                "defaultThreadEnvMode": "local",
                "backgroundActivity": {"profile": "balanced"},
                "sourceControlWritingStyle": style,
            },
            "machine": {
                "pressure": {"cpu": "none", "memory": "none", "io": "none", "disk": "none"},
                "cpuCount": 8,
                "cpuUsedPercent": 12.5,
                "memoryAvailableGb": 16,
                "memoryTotalGb": 32.5,
                "diskFreeGb": 100,
            },
        });
        serve(fake, "t3_environment_read", info);
        serve(
            fake,
            "t3_mcp_servers_read",
            json!({"servers": {"docs": {"url": "https://docs.example/mcp"}}}),
        );
        serve(
            fake,
            "t3_theme_set",
            json!({"themeId": "nord", "appearance": "dark", "published": false}),
        );
    })
    .await;
    let home = Home::signed_in(&server.url);
    let expected = [
        "box  (env-1)",
        "version:  0.1.15",
        "platform: linux/x64 (laptop)",
        "env mode: local",
        "pressure: cpu=none mem=none io=none disk=none  (cpus=8, mem=16/32.5 GiB)",
    ];
    assert_eq!(
        home.run(&["env", "info"])
            .await
            .ok()
            .lines()
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        home.run(&["env", "theme", "--set", "nord"]).await.ok(),
        "theme=nord  appearance=dark\n"
    );
    assert_eq!(last_call(&server).1, json!({"themeId": "nord"}));
    assert_eq!(
        home.run(&["mcp", "list"]).await.ok(),
        "docs\t[enabled]\thttps://docs.example/mcp\n"
    );
}

#[tokio::test]
async fn mcp_set_checks_its_arguments() {
    let server = environment(|fake| {
        fake.tool("t3_mcp_server_update", |arguments| {
            let (name, server) = (arguments["name"].as_str().unwrap(), &arguments["server"]);
            tool_result(if server.is_null() {
                json!({"servers": {}})
            } else {
                json!({"servers": {name: server}})
            })
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    let set = async |arguments: &[&str]| {
        home.run(&[&["mcp", "set", "docs"], arguments].concat())
            .await
    };
    assert_eq!(
        set(&["--command", "npx", "--arg", "-y"]).await.ok(),
        "Saved MCP server 'docs' (1 total).\n"
    );
    assert_eq!(
        last_call(&server).1["server"],
        json!({"command": "npx", "args": ["-y"]})
    );
    set(&[r#"{"command": "npx"}"#, "--disabled"]).await.ok();
    assert_eq!(
        last_call(&server).1["server"],
        json!({"command": "npx", "enabled": false})
    );
    set(&[r#"{"command": "npx", "disabled": true}"#])
        .await
        .fails(1, "disabled");
    set(&[r#"{"command": "npx", "args": "not-a-list"}"#])
        .await
        .fails(1, "invalid MCP server config");
    set(&[r#"{"command": "npx"}"#, "--url", "https://example.com"])
        .await
        .fails(1, "JSON spec");
    set(&["--url", "https://example.com", "--command", "npx"])
        .await
        .fails(1, "not both");
    set(&[]).await.fails(1, "--url");
    assert_eq!(server.state().calls.len(), 2);
    assert_eq!(
        home.run(&["mcp", "remove", "docs"]).await.ok(),
        "Removed MCP server 'docs' (0 remaining).\n"
    );
    assert_eq!(
        last_call(&server).1,
        json!({"name": "docs", "server": null})
    );
}

#[tokio::test]
async fn schedules() {
    let task = json!({
        "scheduledTaskId": "st-1",
        "title": "Nightly",
        "prompt": "Check CI",
        "enabled": true,
        "projectId": "p1",
        "boundThreadId": null,
        "freshSession": false,
        "schedule": {"type": "interval", "everyMs": 3_600_000},
        "nextRunAt": NOW,
        "lastRunStatus": "never",
    });
    let server = environment(|fake| {
        serve(fake, "list_scheduled_tasks", json!({"tasks": [task]}));
        serve(fake, "schedule_task", task);
        let run = json!({
            "taskId": "st-1",
            "threadId": "t1",
            "link": null,
            "lastRunStatus": "running",
            "lastRunError": null,
            "runCount": 1,
            "nextRunAt": NOW,
        });
        serve(fake, "run_scheduled_task_now", run);
        serve(
            fake,
            "delete_scheduled_task",
            json!({"scheduledTaskId": "st-1", "deleted": true}),
        );
    })
    .await;
    let home = Home::signed_in(&server.url);
    let line = format!("st-1\t[on]\tinterval\tnever\tnext={NOW}\tNightly\n");
    assert_eq!(home.run(&["schedule", "list"]).await.ok(), line);
    assert_eq!(
        home.run(&["schedule", "list", "--id", "st-1"]).await.ok(),
        format!("{line}\nCheck CI\n")
    );

    let create = async |arguments: &[&str]| {
        home.run(&[&["schedule", "create", "p1", "Check CI"], arguments].concat())
            .await
    };
    assert_eq!(create(&["--every", "3600"]).await.ok(), "st-1\tNightly\n");
    assert_eq!(
        last_call(&server).1["schedule"],
        json!({"type": "interval", "everyMs": 3_600_000})
    );
    create(&["--at", "09:00", "--weekday", "1", "--weekday", "5"])
        .await
        .ok();
    let fixed = json!({"type": "fixed_time", "timeOfDay": "09:00", "weekdays": [1, 5]});
    assert_eq!(last_call(&server).1["schedule"], fixed);
    // Out of range, or not one kind.
    create(&["--every", "30"]).await.fails(2, "--every");
    create(&["--at", "09:00", "--weekday", "7"])
        .await
        .fails(2, "--weekday");
    create(&["--at", "09:00", "--webhook"])
        .await
        .fails(2, "--webhook");
    create(&[]).await.fails(2, "--every");
    assert_eq!(server.state().calls_of("schedule_task").len(), 2);

    assert_eq!(
        home.run(&["schedule", "run", "st-1"]).await.ok(),
        "st-1\tthread=t1\trunning\n"
    );
    assert_eq!(
        home.run(&["schedule", "delete", "st-1"]).await.ok(),
        "Deleted st-1.\n"
    );
}

#[tokio::test]
async fn workflows_are_listed_and_started() {
    let server = environment(|fake| {
        fake.tool("t3_workflow", |arguments| {
            let question = |id, name| json!({"runId": id, "name": name, "request": {}, "askedAt": NOW, "thread": null});
            let deploy = workflow_run("wf-1", "deploy");
            tool_result(match arguments["action"].as_str().unwrap() {
                "list" => json!({"runs": [deploy, workflow_run("wf-2", "triage")]}),
                "questions" => json!({"questions": [question("wf-1", "approve"), question("wf-2", "confirm")]}),
                _ => json!({"run": deploy, "steps": []}),
            })
        });
    })
    .await;
    let home = Home::signed_in(&server.url);
    let listed = home.run(&["workflow", "list"]).await.ok();
    assert_eq!(
        listed.lines().next(),
        Some(format!("wf-1\t[running]\tdeploy\t{NOW}").as_str())
    );
    let runs = home
        .run(&["workflow", "list", "--workflow", "deploy", "--json"])
        .await
        .json();
    assert_eq!(runs["runs"].as_array().unwrap().len(), 1);
    let questions = home
        .run(&["workflow", "questions", "--run", "wf-2", "--json"])
        .await
        .json();
    assert_eq!(questions["questions"].as_array().unwrap().len(), 1);
    assert_eq!(questions["questions"][0]["runId"], "wf-2");

    let input = r#"{"env": "prod"}"#;
    let started = home
        .run(&[
            "workflow", "start", "deploy", "--key", "k1", "--input", input,
        ])
        .await
        .ok();
    assert_eq!(started, "wf-1\t[running]\tdeploy\n");
    let expected = json!({"action": "start", "workflow": "deploy", "idempotencyKey": "k1", "input": {"env": "prod"}});
    assert_eq!(last_call(&server).1, expected);
    home.run(&["workflow", "start", "deploy"])
        .await
        .fails(2, "--key");
}

#[tokio::test]
async fn a_workflow_signal_is_addressed_by_run_or_channel() {
    let server =
        environment(|fake| serve(fake, "t3_workflow", json!({"delivery": "delivered"}))).await;
    let home = Home::signed_in(&server.url);
    let signal = async |arguments: &[&str]| {
        home.run(&[&["workflow", "signal"], arguments].concat())
            .await
    };
    signal(&["wf-1", "approval", "--value", r#"{"ok": true}"#])
        .await
        .ok();
    let expected =
        json!({"action": "signal", "runId": "wf-1", "wait": "approval", "value": {"ok": true}});
    assert_eq!(last_call(&server).1, expected);
    signal(&[
        "--workflow",
        "deploy",
        "--channel",
        "release",
        "--value",
        "\"v1\"",
    ])
    .await
    .ok();
    let expected =
        json!({"action": "signal", "workflow": "deploy", "channel": "release", "value": "v1"});
    assert_eq!(last_call(&server).1, expected);
    // null is a payload too.
    signal(&["wf-1", "approval", "--value", "null"]).await.ok();
    assert_eq!(
        last_call(&server).1.as_object().unwrap().get("value"),
        Some(&Value::Null)
    );

    let rejected: [&[&str]; 6] = [
        &[
            "wf-1",
            "approval",
            "--workflow",
            "deploy",
            "--channel",
            "release",
            "--value",
            "true",
        ],
        &["wf-1", "approval"],
        &["wf-1", "--value", "true"],
        &["--workflow", "deploy", "--value", "true"],
        &["--channel", "release", "--value", "true"],
        &["--value", "true"],
    ];
    for arguments in rejected {
        signal(arguments).await.fails(2, "error: ");
    }
    assert_eq!(server.state().calls_of("t3_workflow").len(), 3);
}

#[tokio::test]
async fn pull_requests_ci_and_issues() {
    let server = environment(|fake| {
        let pr = json!({
            "host": "github.com",
            "repository": "o/r",
            "number": 7,
            "url": "https://github.com/o/r/pull/7",
            "title": "Fix bug",
            "state": "open",
            "isDraft": false,
            "author": "alice",
            "headBranch": "fix",
            "baseBranch": "main",
        });
        let row = json!({"reviewDecision": "approved", "checksState": "passing", "updatedAt": NOW});
        let list = json!({"pullRequests": [merged(pr.clone(), row)], "truncated": false, "nextCursor": null});
        serve(fake, "pull_request_list", list);
        let checks = json!({
            "total": 1,
            "passed": 1,
            "failed": [],
            "pending": 0,
            "skipped": 0,
            "failingNames": [],
            "pendingNames": [],
        });
        let detail = json!({
            "visibility": "public",
            "headSha": "abc123",
            "mergeability": "mergeable",
            "behindBy": 0,
            "autoMergeEnabled": false,
            "checks": checks,
            "unresolvedThreads": 0,
        });
        serve(fake, "pull_request_read", merged(pr, detail));
        let log = json!({"name": "pytest", "url": null, "log": "FAILED x", "truncated": false, "detail": null});
        let logs = json!({
            "host": "github.com",
            "repository": "o/r",
            "number": 7,
            "url": "https://github.com/o/r/pull/7",
            "checks": [log],
        });
        serve(fake, "ci_logs", logs);
        let issue = json!({
            "projectId": "p1",
            "tracker": "github",
            "host": "github.com",
            "scope": "o/r",
            "key": "42",
            "url": "https://github.com/o/r/issues/42",
            "displayKey": "#42",
            "title": "Crash on start",
            "state": {"name": "open", "category": "open"},
            "author": "bob",
            "assignees": [],
            "labels": [],
            "updatedAt": NOW,
            "commentCount": 0,
        });
        serve(fake, "list_issues", json!({"issues": [issue], "nextCursors": {}, "errors": []}));
    })
    .await;
    let home = Home::signed_in(&server.url);
    let listed = home.run(&["pr", "list"]).await.ok();
    assert_eq!(
        listed,
        "#7\t[open]\tFix bug\thttps://github.com/o/r/pull/7\n"
    );
    let shown = home
        .run(&["pr", "show", "7", "--include", "checks"])
        .await
        .ok();
    assert_eq!(
        shown,
        "#7 Fix bug  [open]\nfix -> main  sha=abc123\nhttps://github.com/o/r/pull/7\n"
    );
    assert_eq!(
        last_call(&server).1,
        json!({"number": 7, "include": ["checks"]})
    );
    assert_eq!(
        home.run(&["ci", "logs", "--number", "7"]).await.ok(),
        "=== pytest ===\nFAILED x\n"
    );
    let issues = home.run(&["issue", "list"]).await.ok();
    assert_eq!(
        issues,
        "#42\t[open]\tCrash on start\thttps://github.com/o/r/issues/42\n"
    );
}

#[tokio::test]
async fn values_beyond_the_advertised_limits_are_not_sent() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    // From stdin: Windows takes no arguments this long.
    home.run_with_stdin(&["start", "p1", "-"], &"x".repeat(120_001))
        .await
        .fails(1, "error: invalid value: ");
    assert!(is_uncalled(&server, "t3_thread_launch"));
    home.run_with_stdin(&["start", "p1", "-"], " \n")
        .await
        .fails(1, "the message is empty");
}
