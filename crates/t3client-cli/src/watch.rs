//! Live native commands: `watch` and `approve`.

use std::collections::{HashMap, HashSet};

use clap::{Subcommand, ValueEnum};
use serde_json::{Map, Value, json};
use t3client::native::{
    ApprovalDecision, DomainEvent, RequestResponse, Resume, T3NativeClient, ThreadStreamItem,
    TurnItem,
};

use crate::common::{
    Context, EXIT_OK, Failure, Outcome, Output, interrupted, say, say_json, write_out,
};

#[derive(Subcommand)]
pub enum Command {
    /// Stream a thread's events live over native WebSocket RPC (requires `login-native`).
    Watch {
        /// Thread id to stream live.
        thread: String,
        /// Resume after this event sequence.
        #[arg(long)]
        after: Option<i64>,
        /// Print each stream item as one NDJSON line.
        #[arg(long)]
        json: bool,
    },
    /// Approve or decline a pending permission request over native RPC (`login-native`).
    Approve {
        /// Thread id.
        thread: String,
        /// Approval request id (from `pyt3 watch`).
        request_id: String,
        /// Decision to send.
        #[arg(default_value = "accept")]
        decision: Decision,
        /// Optional feedback text sent with the decision.
        #[arg(long)]
        feedback: Option<String>,
        #[command(flatten)]
        output: Output,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Decision {
    Accept,
    AcceptSession,
    AcceptAlways,
    Decline,
    Cancel,
}

impl From<Decision> for ApprovalDecision {
    fn from(decision: Decision) -> Self {
        match decision {
            Decision::Accept => Self::Accept,
            Decision::AcceptSession => Self::AcceptForSession,
            Decision::AcceptAlways => Self::AcceptAlways,
            Decision::Decline => Self::Decline,
            Decision::Cancel => Self::Cancel,
        }
    }
}

impl Command {
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            // Ctrl-C is how one stops watching.
            Self::Watch {
                thread,
                after,
                json,
            } => {
                context
                    .run_native(|| EXIT_OK, async |t3| watch(t3, &thread, after, json).await)
                    .await
            }
            Self::Approve {
                thread,
                request_id,
                decision,
                feedback,
                output,
            } => {
                let decision = ApprovalDecision::from(decision);
                let response = RequestResponse {
                    decision: Some(decision.clone()),
                    feedback,
                    ..RequestResponse::default()
                };
                let approve = async |t3: &T3NativeClient| {
                    let sequence = t3
                        .respond_to_request(&thread, &request_id, response)
                        .await?;
                    if output.json {
                        say_json(&json!({
                            "threadId": thread,
                            "requestId": request_id,
                            "decision": decision,
                            "sequence": sequence,
                        }));
                    } else {
                        say!("Sent {decision} for {request_id} (seq {sequence}).");
                    }
                    Ok(EXIT_OK)
                };
                context.run_native(interrupted, approve).await
            }
        }
    }
}

async fn watch(t3: &T3NativeClient, thread: &str, after: Option<i64>, json: bool) -> Outcome {
    let resume = Resume {
        after_sequence: after,
        ..Resume::default()
    };
    let mut items = t3.subscribe_thread(thread, &resume)?;
    let mut messages = Messages::default();
    while let Some(item) = items.next().await {
        let item = item?;
        if json {
            say!("{}", serde_json::to_string(&item).expect("items are JSON"));
            continue;
        }
        match item {
            ThreadStreamItem::Snapshot(snapshot) => {
                say!("[snapshot seq={}]", snapshot.snapshot_sequence);
                print_waiting_approvals(&snapshot.projection);
            }
            ThreadStreamItem::Event(event) => print_event(&event.event, &mut messages)?,
            _ => {}
        }
    }
    Ok(EXIT_OK)
}

fn print_event(event: &DomainEvent, messages: &mut Messages) -> Result<(), Failure> {
    if let Some(item) = event.turn_item()? {
        if item.r#type == "approval_request" {
            print_approval(
                &item.status,
                item.request_id.as_deref(),
                item.request_kind.as_deref(),
                item.prompt.as_deref(),
            );
        } else if item.text.is_some() {
            messages.print(&item);
        } else {
            say!(
                "[{} {}] {}",
                item.r#type,
                item.status,
                item.title.unwrap_or_default()
            );
        }
    } else if let Some(run) = event.run()? {
        say!("[run {}] {}", run.id, run.status);
    }
    Ok(())
}

fn print_approval(status: &str, id: Option<&str>, kind: Option<&str>, prompt: Option<&str>) {
    let (id, kind, prompt) = (
        id.unwrap_or("?"),
        kind.unwrap_or("?"),
        prompt.unwrap_or_default(),
    );
    say!("[approval {status}] id={id} kind={kind} {prompt}");
}

/// Texts that grow while they are streamed: what is printed of each, and which are complete.
#[derive(Default)]
struct Messages {
    /// Turn item id -> characters printed.
    printed: HashMap<String, usize>,
    ended: HashSet<String>,
}

impl Messages {
    /// Print what is new in a message's text: its role first, a newline once it is complete.
    fn print(&mut self, item: &TurnItem) {
        let Some(text) = item
            .text
            .as_deref()
            .filter(|_| !self.ended.contains(&item.id))
        else {
            return;
        };
        let mut out = String::new();
        let printed = self.printed.entry(item.id.clone()).or_insert_with(|| {
            out = format!(
                "[{}] ",
                item.r#type.strip_suffix("_message").unwrap_or(&item.r#type)
            );
            0
        });
        out.extend(text.chars().skip(*printed));
        *printed = text.chars().count();
        if item.streaming != Some(true) {
            self.ended.insert(item.id.clone());
            out.push('\n');
        }
        write_out(&out);
    }
}

/// Print approval requests that already wait in a thread's initial snapshot.
fn print_waiting_approvals(projection: &Map<String, Value>) {
    let list = |key| {
        projection
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    let status_of: HashMap<&str, &str> = list("runtimeRequests")
        .filter_map(|request| Some((request["id"].as_str()?, request["status"].as_str()?)))
        .collect();
    let mut printed = HashSet::new();
    for item in list("turnItems") {
        if item["type"] != "approval_request" || item["status"] != "waiting" {
            continue;
        }
        let id = item["requestId"].as_str();
        if id
            .and_then(|id| status_of.get(id))
            .is_some_and(|status| *status != "pending")
        {
            continue;
        }
        printed.extend(id);
        print_approval(
            "waiting",
            id,
            item["requestKind"].as_str(),
            item["prompt"].as_str(),
        );
    }
    for request in list("runtimeRequests").filter(|request| request["status"] == "pending") {
        let (id, kind) = (request["id"].as_str(), request["kind"].as_str());
        // `pyt3 approve` could not answer these.
        let is_approval = !matches!(
            kind,
            Some("user_input" | "dynamic_tool_call" | "auth_refresh")
        );
        if is_approval && id.is_some_and(|id| !printed.contains(id)) {
            print_approval("waiting", id, kind, None);
        }
    }
}
