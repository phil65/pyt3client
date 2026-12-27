use std::path::Path;
use std::process::Stdio;

use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use t3client::credentials::CredentialStore;
use t3client::models::auth::McpAccess;
use t3client::{T3Credentials, T3NativeCredentials};
use t3client_testing::{FakeMcp, McpServer, TOKEN, tool_result};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub const NOW: &str = "2026-01-01T00:00:00Z";

/// What a run of `t3c` left.
#[derive(Debug)]
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    #[track_caller]
    pub fn ok(self) -> String {
        assert_eq!(self.code, 0, "{self:?}");
        self.stdout
    }

    #[track_caller]
    pub fn json(self) -> Value {
        serde_json::from_str(&self.ok()).expect("only JSON on stdout")
    }

    /// Failed with `code`, naming `part` on stderr.
    #[track_caller]
    pub fn fails(&self, code: i32, part: &str) {
        assert_eq!(self.code, code, "{self:?}");
        assert!(self.stderr.contains(part), "{self:?}");
    }
}

/// A user's home with saved sign-ins.
pub struct Home {
    config: TempDir,
}

impl Home {
    pub fn new() -> Self {
        Self {
            config: tempfile::tempdir().unwrap(),
        }
    }

    /// Signed in to `url` as `home`.
    pub fn signed_in(url: &str) -> Self {
        let home = Self::new();
        home.store()
            .save(&[("home".to_owned(), credentials(url))].into())
            .unwrap();
        home
    }

    pub fn store(&self) -> CredentialStore {
        CredentialStore::at(self.config.path().join("pyt3client/credentials.json"))
    }

    pub fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_t3c"));
        command
            .args(arguments)
            .env("XDG_CONFIG_HOME", self.config.path())
            .stdin(Stdio::null());
        for variable in ["T3C_ENV", "PYT3_ENV", "T3C_LOG"] {
            command.env_remove(variable);
        }
        command.kill_on_drop(true);
        command
    }

    pub async fn run(&self, arguments: &[&str]) -> Run {
        finish(self.command(arguments)).await
    }

    pub async fn run_in(&self, folder: &Path, arguments: &[&str]) -> Run {
        let mut command = self.command(arguments);
        command.current_dir(folder);
        finish(command).await
    }

    pub async fn run_with_stdin(&self, arguments: &[&str], stdin: &str) -> Run {
        let mut command = self.command(arguments);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .await
            .unwrap();
        run_of(child.wait_with_output().await.unwrap())
    }
}

pub async fn finish(mut command: Command) -> Run {
    run_of(command.output().await.unwrap())
}

pub fn run_of(output: std::process::Output) -> Run {
    Run {
        code: output.status.code().expect("not killed"),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

pub fn credentials(url: &str) -> T3Credentials {
    T3Credentials {
        base_url: url.to_owned(),
        environment_id: "env-1".into(),
        access_token: TOKEN.into(),
        expires_at: Utc::now() + TimeDelta::days(30),
        scopes: vec!["orchestration:read".into(), "orchestration:operate".into()],
        access: McpAccess::Auto,
        client_id: "client-1".into(),
    }
}

pub fn native_credentials(url: &str, token: &str) -> T3NativeCredentials {
    T3NativeCredentials {
        base_url: url.to_owned(),
        access_token: token.into(),
        expires_at: Utc::now() + TimeDelta::days(1),
        scopes: Vec::new(),
        environment_id: None,
    }
}

/// `base` with `fields` on top.
pub fn merged(mut base: Value, fields: Value) -> Value {
    let Value::Object(fields) = fields else {
        panic!("not an object")
    };
    base.as_object_mut().unwrap().extend(fields);
    base
}

pub fn project(id: &str, root: &str) -> Value {
    json!({
        "id": id,
        "title": id,
        "workspaceRoot": root,
        "defaultModelSelection": null,
        "scripts": [],
        "createdAt": NOW,
        "updatedAt": NOW,
        "deletedAt": null,
    })
}

pub fn thread_state(status: &str) -> Value {
    json!({
        "threadId": "t1",
        "projectId": "p1",
        "title": "Fix bug",
        "createdBy": "agent",
        "creationSource": "mcp",
        "status": status,
        "latestRunId": "r1",
        "activeRunId": null,
        "providerInstanceId": "claudeAgent",
        "model": "claude-haiku-5-5",
        "runtimeMode": "auto",
        "interactionMode": "default",
        "linkedPullRequest": null,
        "titleRegeneration": null,
        "branch": null,
        "worktreePath": null,
        "parentThreadId": null,
        "relationshipToParent": null,
        "runCount": 1,
        "itemCount": 2,
        "pendingRequestCount": 0,
        "archived": false,
        "settled": false,
        "settledAt": null,
        "snoozed": false,
        "snoozedUntil": null,
        "createdAt": NOW,
        "updatedAt": NOW,
    })
}

pub fn item(position: i64, kind: &str, text: &str) -> Value {
    json!({
        "position": position,
        "visibility": "local",
        "sourceThreadId": "t1",
        "itemId": format!("i{position}"),
        "runId": "r1",
        "messageId": null,
        "createdBy": "agent",
        "creationSource": "provider",
        "type": kind,
        "status": "completed",
        "title": null,
        "text": text,
        "textTruncated": false,
        "updatedAt": NOW,
    })
}

/// A `t3_thread_read` result.
pub fn read_result(thread: &Value, items: &[Value]) -> Value {
    json!({"thread": thread, "recentRuns": [], "items": items, "nextPosition": null, "hasMore": false})
}

/// Serve a `t3_thread_wait` result for `r1`.
pub fn waited(
    status: &'static str,
    timed_out: bool,
) -> impl FnMut(&Value) -> Value + Send + 'static {
    move |_| {
        tool_result(
            json!({"threadId": "t1", "runId": "r1", "status": status, "timedOut": timed_out}),
        )
    }
}

/// An environment with two projects and a thread that has answered.
pub async fn environment(change: impl FnOnce(&mut FakeMcp)) -> McpServer {
    let mut fake = FakeMcp::default();
    fake.tool("t3_project_list", |_| {
        let projects = [
            project("p1", "/srv/app"),
            project("p2", "/srv/app/packages/lib"),
        ];
        tool_result(json!({"projects": projects, "nextCursor": null}))
    });
    fake.tool("t3_thread_launch", |_| {
        tool_result(json!({
            "threadId": "t1",
            "projectId": "p1",
            "modelSelection": {"instanceId": "claudeAgent", "model": "claude-haiku-5-5"},
            "runId": "r1",
            "status": "starting",
        }))
    });
    fake.tool("t3_thread_read", |_| {
        let items = [
            item(0, "user_message", "Say PONG"),
            item(1, "assistant_message", "PONG"),
        ];
        tool_result(read_result(&thread_state("completed"), &items))
    });
    fake.tool("t3_thread_wait", waited("completed", false));
    change(&mut fake);
    fake.start().await
}

/// The last tool call: name and arguments.
pub fn last_call(server: &McpServer) -> (String, Value) {
    server.state().calls.last().cloned().expect("a call")
}

pub fn is_uncalled(server: &McpServer, tool: &str) -> bool {
    server.state().calls_of(tool).is_empty()
}
