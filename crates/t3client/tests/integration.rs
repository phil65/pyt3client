//! End-to-end against a real T3 Code server.
//!
//! Never point this at your live install: it creates and deletes projects. Run an isolated server
//! (see AGENTS.md), mint a code for each sign-in, and:
//!
//! ```bash
//! T3_URL=http://127.0.0.1:39741 T3_PAIRING_CODE=... T3_NATIVE_TOKEN=... \
//!     cargo test -p t3client --test integration -- --ignored
//! ```
//!
//! Pairing codes are single use; the tests sign in once per surface. With `T3_PEER_URL` and
//! `T3_PEER_CODE` (a second server whose project has the same git remote as `T3_PROJECT`, the
//! folder of a project on the first) the linking and moving test runs too.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use t3client::models::auth::McpAccess;
use t3client::models::tools::*;
use t3client::native::{
    ApprovalDecision, LinkEnvironment, RequestResponse, Resume, ShellStreamItem, T3NativeClient,
    ThreadGroup, ThreadStreamItem, sign_in_native,
};
use t3client::{
    Error, PairOptions, T3Client, T3Credentials, T3NativeCredentials, WaitOptions, pair_with,
};
use tokio::sync::OnceCell;
use tokio::time::timeout;

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

async fn credentials() -> &'static T3Credentials {
    static SIGN_IN: OnceCell<T3Credentials> = OnceCell::const_new();
    SIGN_IN
        .get_or_init(|| async {
            // Project tools need a full-access client (else `capability_denied`).
            let options = PairOptions {
                access: McpAccess::FullAccess,
                client_name: "t3client-tests".into(),
                ..PairOptions::default()
            };
            pair_with(&variable("T3_URL"), &variable("T3_PAIRING_CODE"), options)
                .await
                .unwrap()
        })
        .await
}

async fn client() -> T3Client {
    T3Client::from_credentials(credentials().await).unwrap()
}

async fn native() -> T3NativeClient {
    static SIGN_IN: OnceCell<T3NativeCredentials> = OnceCell::const_new();
    let credentials = SIGN_IN
        .get_or_init(|| async {
            sign_in_native(&variable("T3_URL"), &variable("T3_NATIVE_TOKEN"))
                .await
                .unwrap()
        })
        .await;
    T3NativeClient::connect(credentials).await.unwrap()
}

async fn capabilities(t3: &T3Client) -> OrchestratorCapabilitiesOutput {
    t3.call(
        &ORCHESTRATOR_CAPABILITIES,
        &OrchestratorCapabilitiesInput::default(),
    )
    .await
    .unwrap()
}

/// The `claudeAgent` provider's cheapest advertised model, preferring Haiku.
///
/// AGENTS.md describes a fake agent under that id, so that no real model runs.
async fn selection(t3: &T3Client) -> ModelSelection {
    let provider = capabilities(t3)
        .await
        .providers
        .into_iter()
        .find(|provider| {
            provider.provider_instance_id == "claudeAgent" && provider.can_run_child_task
        })
        .expect("claudeAgent is set up on this server");
    let model = provider
        .models
        .iter()
        .find(|model| model.id.contains("haiku"))
        .or(provider.models.last())
        .unwrap();
    ModelSelection::new("claudeAgent", &model.id)
}

/// A project in a folder of its own.
struct Project {
    id: String,
    folder: tempfile::TempDir,
}

impl Project {
    async fn create(t3: &T3Client) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_str().unwrap().to_owned();
        let input = ProjectCreateInput {
            workspace_root: Some(root),
            ..ProjectCreateInput::new("t3client test")
        };
        let project = t3.call(&PROJECT_CREATE, &input).await.unwrap();
        Self {
            id: project.id,
            folder,
        }
    }

    async fn delete(self, t3: &T3Client) {
        let input = ProjectDeleteInput {
            force: Some(true),
            ..ProjectDeleteInput::new(&self.id)
        };
        t3.call(&PROJECT_DELETE, &input).await.unwrap();
        drop(self.folder);
    }

    async fn launch(&self, t3: &T3Client, message: Option<&str>) -> ThreadLaunchOutput {
        let input = ThreadLaunchInput {
            project_id: Some(self.id.clone()),
            message: message.map(str::to_owned),
            model_selection: Some(selection(t3).await),
            // A tool request waits for approval instead of running.
            runtime_mode: Some(RuntimeMode::ApprovalRequired),
            ..ThreadLaunchInput::new("a thread")
        };
        t3.call(&THREAD_LAUNCH, &input).await.unwrap()
    }
}

fn for_run(run_id: Option<String>) -> WaitOptions {
    WaitOptions {
        run_id,
        timeout: Some(Duration::from_secs(180)),
        ..WaitOptions::default()
    }
}

async fn last_reply(t3: &T3Client, thread_id: &str) -> String {
    let read = t3
        .call(&THREAD_READ, &ThreadReadInput::new(thread_id))
        .await
        .unwrap();
    let replies = read
        .items
        .into_iter()
        .filter(|item| item.r#type == "assistant_message");
    replies
        .filter_map(|item| item.text)
        .next_back()
        .expect("a reply")
}

#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn the_descriptor_matches_the_credentials() {
    let credentials = credentials().await;
    let descriptor = t3client::fetch_descriptor(&credentials.base_url)
        .await
        .unwrap();
    assert_eq!(descriptor.environment_id, credentials.environment_id);
    assert_eq!(credentials.access, McpAccess::FullAccess);
    assert!(
        credentials
            .scopes
            .contains(&"orchestration:operate".to_owned())
    );
}

/// Drift check: a tool missing on the server means the snapshot is newer than it.
#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn the_server_offers_every_snapshot_tool() {
    let live: BTreeSet<String> = client()
        .await
        .list_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    let missing: Vec<&str> = ALL_TOOLS
        .iter()
        .map(|tool| tool.name)
        .filter(|name| !live.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "server lacks tools from the snapshot: {missing:?}"
    );
}

#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn an_unknown_thread_is_a_typed_refusal() {
    let input = ThreadReadInput::new(uuid::Uuid::new_v4().to_string());
    let error = client().await.call(&THREAD_READ, &input).await.unwrap_err();
    assert_eq!(error.tool_code(), Some("thread_not_found"));
}

/// Every read-only tool that takes no arguments answers in the shape of its generated type.
#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn read_only_tools_match_their_types() {
    let t3 = client().await;
    let mut answered = Vec::new();
    for tool in ALL_TOOLS.iter().filter(|tool| tool.read_only) {
        if tool
            .check_input(&Value::Object(serde_json::Map::new()))
            .is_err()
        {
            continue;
        }
        match t3
            .call_raw(tool.name, &Value::Object(serde_json::Map::new()), None)
            .await
        {
            Ok(result) => {
                tool.check_output(&result).unwrap();
                answered.push(tool.name);
            }
            // Needs a thread, a project or a pull request.
            Err(Error::Tool { .. } | Error::Mcp { .. }) => {}
            Err(error) => panic!("{}: {error}", tool.name),
        }
    }
    println!("answered: {answered:?}");
    assert!(answered.len() >= 5, "{answered:?}");
}

/// Create a project, an idle thread (no prompt, so no agent turn), rename, clean up.
#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn idle_thread_lifecycle() {
    let t3 = client().await;
    assert_eq!(
        capabilities(&t3).await.runtime_mode,
        RuntimeMode::FullAccess
    );
    let project = Project::create(&t3).await;
    let launched = project.launch(&t3, None).await;
    assert_eq!(launched.model_selection.instance_id, "claudeAgent");
    assert_eq!(
        (&launched.project_id, &launched.run_id),
        (&project.id, &None)
    );

    let input = ThreadListInput {
        project_id: Some(project.id.clone()),
        ..ThreadListInput::default()
    };
    let listed = t3.call(&THREAD_LIST, &input).await.unwrap();
    assert_eq!(
        listed
            .threads
            .iter()
            .map(|thread| &thread.thread_id)
            .collect::<Vec<_>>(),
        [&launched.thread_id]
    );

    let input = ThreadUpdateInput {
        thread_id: Some(launched.thread_id.clone()),
        title: Some("renamed".into()),
        ..ThreadUpdateInput::new(ThreadUpdateAction::Rename)
    };
    assert_eq!(
        t3.call(&THREAD_UPDATE, &input).await.unwrap().title,
        "renamed"
    );

    let read = t3
        .call(&THREAD_READ, &ThreadReadInput::new(&launched.thread_id))
        .await
        .unwrap();
    assert_eq!(read.thread.title, "renamed");
    assert_eq!(
        (read.thread.creation_source, read.thread.created_by),
        (Some(CreationSource::Mcp), Some(Actor::Agent))
    );

    let options = WaitOptions {
        timeout: Some(Duration::from_secs(5)),
        ..WaitOptions::default()
    };
    let waited = t3
        .wait_for_thread(&launched.thread_id, options)
        .await
        .unwrap();
    assert_eq!(
        (&waited.status, waited.timed_out),
        (&ThreadStatus::Idle, false)
    );
    project.delete(&t3).await;
    t3.close().await;
}

/// Prompt an agent, wait for its reply, then continue the conversation.
#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn agent_turn_and_follow_up() {
    let t3 = client().await;
    let project = Project::create(&t3).await;
    let prompt = "Reply with exactly the word PONG and nothing else. Do not use tools.";
    let launched = project.launch(&t3, Some(prompt)).await;
    assert!(launched.run_id.is_some());
    let first = t3
        .wait_for_thread(&launched.thread_id, for_run(launched.run_id))
        .await
        .unwrap();
    assert_eq!(first.status, ThreadStatus::Completed, "{first:?}");
    assert!(last_reply(&t3, &launched.thread_id).await.contains("PONG"));

    let input = ThreadSendInput {
        thread_id: launched.thread_id.clone(),
        ..ThreadSendInput::new(
            &launched.thread_id,
            "Now reply with exactly the word PING and nothing else.",
        )
    };
    let sent = t3.call(&THREAD_SEND, &input).await.unwrap();
    let second = t3
        .wait_for_thread(&launched.thread_id, for_run(Some(sent.run_id)))
        .await
        .unwrap();
    assert_eq!(second.status, ThreadStatus::Completed, "{second:?}");
    assert!(last_reply(&t3, &launched.thread_id).await.contains("PING"));
    project.delete(&t3).await;
}

/// Follow a turn over the native socket and answer its approval.
#[tokio::test]
#[ignore = "needs a T3 Code server with the fake agent"]
async fn native_stream_and_approval() {
    let (t3, native) = (client().await, native().await);
    let project = Project::create(&t3).await;
    let launched = project.launch(&t3, None).await;
    let thread_id = &launched.thread_id;
    let resume = Resume {
        completion_marker: true,
        ..Resume::default()
    };
    let mut items = native.subscribe_thread(thread_id, &resume).unwrap();
    let ThreadStreamItem::Snapshot(_) = items.next().await.unwrap().unwrap() else {
        panic!("no snapshot")
    };

    // The fake agent asks for approval when it reads this word.
    t3.call(
        &THREAD_SEND,
        &ThreadSendInput::new(thread_id, "APPROVE this"),
    )
    .await
    .unwrap();
    let (mut last_sequence, mut log, mut answered, mut reply) = (0, None, false, None);
    let follow = async {
        while let Some(item) = items.next().await {
            let event = match item.unwrap() {
                ThreadStreamItem::Synchronized(marker) => {
                    log = marker.event_log_id;
                    continue;
                }
                ThreadStreamItem::Event(event) => event,
                other => panic!("{other:?}"),
            };
            last_sequence = event.sequence;
            if let Some(item) = event.event.turn_item().unwrap() {
                if let (Some(request_id), "waiting", false) =
                    (&item.request_id, item.status.as_str(), answered)
                {
                    assert_eq!(item.r#type, "approval_request");
                    let decision = Some(ApprovalDecision::Accept);
                    let response = RequestResponse {
                        decision,
                        ..RequestResponse::default()
                    };
                    native
                        .respond_to_request(thread_id, request_id, response)
                        .await
                        .unwrap();
                    answered = true;
                }
                if item.r#type == "assistant_message" {
                    reply = item.text;
                }
            }
            if event
                .event
                .run()
                .unwrap()
                .is_some_and(|run| run.status == "completed")
            {
                break;
            }
        }
    };
    timeout(Duration::from_secs(60), follow)
        .await
        .expect("the turn ends");
    assert!(answered && reply.unwrap().contains("ANSWERED"));
    drop(items);

    // Resuming after the last event yields no snapshot.
    let resume = Resume {
        after_sequence: Some(last_sequence),
        event_log_id: log,
        completion_marker: true,
    };
    let mut resumed = native.subscribe_thread(thread_id, &resume).unwrap();
    let first = timeout(Duration::from_secs(10), resumed.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!matches!(first, ThreadStreamItem::Snapshot(_)), "{first:?}");
    drop(resumed);
    project.delete(&t3).await;
    native.close().await;
}

/// The shell stream shows what commands do; a group is set and taken off again.
#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn native_shell_groups_and_commands() {
    let (t3, native) = (client().await, native().await);
    let project = Project::create(&t3).await;
    let thread = t3client::native::CreateThread::new(&project.id, "native", selection(&t3).await);
    let (thread_id, created) = native.create_thread(thread).await.unwrap();
    let mut shell = native.subscribe_shell(&Resume::default()).unwrap();
    let ShellStreamItem::Snapshot(snapshot) = shell.next().await.unwrap().unwrap() else {
        panic!("no snapshot")
    };
    assert!(snapshot.snapshot.snapshot_sequence >= created);
    assert!(snapshot.snapshot.event_log_id.is_some());
    assert!(
        snapshot
            .snapshot
            .threads
            .iter()
            .any(|thread| thread.id == thread_id)
    );

    let group = ThreadGroup::new("g-1", "release");
    native
        .set_thread_group(&thread_id, Some(&group), Some(None))
        .await
        .unwrap();
    let grouped = async {
        loop {
            let item = shell.next().await.unwrap().unwrap();
            if let ShellStreamItem::ThreadUpdated(update) = item
                && update.thread.id == thread_id
                && update.thread.group.is_some()
            {
                return update.thread.group;
            }
        }
    };
    assert_eq!(
        timeout(Duration::from_secs(10), grouped).await.unwrap(),
        Some(group.clone())
    );
    // The thread is in a group now, so this expectation fails.
    let error = native
        .set_thread_group(&thread_id, None, Some(None))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Rpc { .. }), "{error}");
    native
        .set_thread_group(&thread_id, None, Some(Some(&group)))
        .await
        .unwrap();
    native.visit_thread(&thread_id, true).await.unwrap();
    assert!(native.get_server_config().await.unwrap().is_object());
    project.delete(&t3).await;
}

/// An MCP token is rejected on the native surface.
#[tokio::test]
#[ignore = "needs a T3 Code server"]
async fn surfaces_do_not_share_tokens() {
    let mcp = credentials().await;
    let error = t3client::native::websocket_url(&mcp.base_url, &mcp.access_token)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Auth(_)), "{error}");
}

/// Link the second server, move a thread there, unlink.
#[tokio::test]
#[ignore = "needs two T3 Code servers"]
async fn link_and_move() {
    let Ok(peer_url) = std::env::var("T3_PEER_URL") else {
        println!("skipped: set T3_PEER_URL, T3_PEER_CODE and T3_PROJECT");
        return;
    };
    let folder = variable("T3_PROJECT");
    let (t3, native) = (client().await, native().await);
    let peer = LinkEnvironment {
        access: McpAccess::Auto,
        ..LinkEnvironment::new(peer_url, variable("T3_PEER_CODE"))
    };
    let link = native.link_environment(peer).await.unwrap();
    assert_eq!(
        native.list_links().await.unwrap()[0].status.as_deref(),
        Some("reachable")
    );
    assert_eq!(
        native.linked_environments().await.unwrap()[0].environment_id,
        link.environment_id
    );

    let projects = t3
        .call(&PROJECT_LIST, &ProjectListInput::default())
        .await
        .unwrap()
        .projects;
    let project = projects
        .into_iter()
        .find(|project| Path::new(&project.workspace_root) == Path::new(&folder))
        .unwrap();
    let project = Project {
        id: project.id,
        folder: tempfile::tempdir().unwrap(),
    };
    let launched = project
        .launch(&t3, Some("Reply with exactly the word PONG."))
        .await;
    t3.wait_for_thread(&launched.thread_id, for_run(launched.run_id))
        .await
        .unwrap();

    let options = native.handoff_options(&launched.thread_id).await.unwrap();
    let option = options
        .iter()
        .find(|option| option.environment_id == link.environment_id)
        .unwrap();
    assert_eq!(option.reason, None);
    let handoff = native
        .start_handoff(
            &launched.thread_id,
            &link.environment_id,
            option.project_id.as_deref(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(handoff.state, "departed", "{handoff:?}");
    assert!(handoff.thread_id.is_some());
    assert!(
        native
            .unlink_environment(&link.environment_id)
            .await
            .unwrap()
            .removed
    );
}
