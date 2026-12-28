//! What `orchestration.subscribeThread` and its neighbours send, as far as clients need it.
//!
//! Hand-written, unlike the MCP models: the native contracts are Effect Schemas with no JSON
//! Schema endpoint. Fields not listed here are kept in `extra`.
//!
//! Upstream (`packages/contracts/src/orchestrationV2.ts`):
//!
//! - `OrchestrationV2ThreadStreamItem`: `snapshot` (the thread's projection), then `event`s
//!   (`OrchestrationV2DomainEvent`, numbered by `sequence`), `synchronized`.
//! - `OrchestrationV2TurnItem` (the payload of `turn-item.updated`): one row of the timeline. Text
//!   items grow in place while `streaming` is true.
//! - `OrchestrationV2RuntimeRequest` (`runtime-request.updated`): an approval or a question the
//!   provider waits on; answer it with `runtime-request.respond`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::json;
use crate::models::common::{string_enum, tagged_union};

pub use crate::models::tools::{Actor, CreationSource};

string_enum! {
    /// `ProviderApprovalDecision` (upstream `packages/contracts/src/providerPolicy.ts`).
    pub enum ApprovalDecision {
        Accept = "accept",
        AcceptForSession = "acceptForSession",
        AcceptAlways = "acceptAlways",
        Decline = "decline",
        Cancel = "cancel",
    }
}

string_enum! {
    /// Known statuses of `OrchestrationV2RuntimeRequest`.
    pub enum RuntimeRequestStatus {
        Pending = "pending",
        Resolved = "resolved",
        Expired = "expired",
        Cancelled = "cancelled",
    }
}

string_enum! {
    /// Which list of the shell a thread row is in.
    pub enum ShellLocation {
        Active = "active",
        Archive = "archive",
    }
}

/// Structs of the native contracts: camelCase on the wire, optional fields left out when unset,
/// unknown ones kept in `extra`.
macro_rules! native_models {
    ($(
        $(#[$meta:meta])*
        pub struct $name:ident {
            $($(#[$field_meta:meta])* pub $field:ident: $ty:ty,)*
            $(---
            $($(#[$optional_meta:meta])* pub $optional:ident: Option<$optional_ty:ty>,)*)?
        }
    )+) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $name {
            $($(#[$field_meta])* pub $field: $ty,)*
            $($(
                $(#[$optional_meta])*
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $optional: Option<$optional_ty>,
            )*)?
            /// Fields this version does not know.
            #[serde(flatten)]
            pub extra: Map<String, Value>,
        }
    )+};
}

native_models! {
    /// A choice an approval request offers (`ProviderApprovalOption`).
    pub struct ApprovalOption {
        pub decision: ApprovalDecision,
        pub label: String,
        ---
        pub warning: Option<String>,
    }

    /// The provider's own id of what an item stands for (`OrchestrationV2ProviderRef`).
    ///
    /// An approval request shares it with the tool call it is about.
    pub struct NativeItemRef {
        pub driver: String,
        ---
        pub native_id: Option<String>,
    }

    /// A timeline row (`OrchestrationV2TurnItem`): a message, reasoning, tool work, a request.
    ///
    /// `type` is e.g. `user_message`, `assistant_message`, `reasoning`, `command_execution`,
    /// `file_change`, `dynamic_tool`, `approval_request`, `user_input_request`, `handoff_request`,
    /// `feedback_request`, `checkpoint`. `status` is one of `idle`, `pending`, `running`, `waiting`,
    /// `completed`, `interrupted`, `failed`, `cancelled`, `rolled_back`.
    pub struct TurnItem {
        /// The item's id, as `/mcp`'s thread reads name it (`itemId`).
        pub id: String,
        pub thread_id: String,
        pub r#type: String,
        pub status: String,
        ---
        pub run_id: Option<String>,
        pub title: Option<String>,
        /// Text of message and reasoning items; complete once `streaming` is false.
        pub text: Option<String>,
        pub streaming: Option<bool>,
        pub native_item_ref: Option<NativeItemRef>,
        /// For `approval_request` and `user_input_request`: the runtime request to answer.
        pub request_id: Option<String>,
        /// For `approval_request`: `command`, `file-read`, `file-change`, `mcp-elicitation` or
        /// `permission` (`ProviderRequestKind`).
        pub request_kind: Option<String>,
        /// For `approval_request`: what is to be approved, such as the command.
        pub prompt: Option<String>,
        pub reason: Option<String>,
        /// For `approval_request`: the decisions on offer, when the provider names them.
        pub options: Option<Vec<ApprovalOption>>,
    }

    /// A run of a thread (`run.created` / `run.updated`).
    pub struct Run {
        pub id: String,
        pub thread_id: String,
        /// `preparing`, `queued`, `starting`, `running`, `waiting`, `completed`, `interrupted`,
        /// `failed`, `cancelled` or `rolled_back`.
        pub status: String,
        ---
        /// Set when the run ended on tool calls the provider blocked without asking the user.
        pub permission_denied: Option<bool>,
    }

    /// An approval or question a provider waits on (`OrchestrationV2RuntimeRequest`).
    pub struct RuntimeRequest {
        pub id: String,
        /// A `ProviderRequestKind`, or `dynamic_tool_call`, `user_input`, `auth_refresh`.
        pub kind: String,
        pub status: RuntimeRequestStatus,
        ---
        pub decision: Option<ApprovalDecision>,
    }

    /// A thread event (`OrchestrationV2DomainEvent`); `payload` depends on `type`.
    pub struct DomainEvent {
        pub r#type: String,
        pub payload: Map<String, Value>,
        ---
        pub thread_id: Option<String>,
        pub run_id: Option<String>,
    }

    /// The thread as it is when the subscription starts; events continue after it.
    pub struct ThreadSnapshot {
        pub snapshot_sequence: i64,
        /// `OrchestrationV2ThreadProjection`: thread, runs, turn items, requests, ...
        pub projection: Map<String, Value>,
    }

    /// One event of the thread, in `sequence` order.
    pub struct ThreadEvent {
        pub sequence: i64,
        pub event: DomainEvent,
    }

    /// The subscription caught up with the thread; sent on
    /// [`completion_marker`](super::Resume::completion_marker).
    pub struct ThreadSynchronized {
        ---
        /// The event log the sequences belong to, to resume with. `None` when it is the one the
        /// subscription named, and from servers before 0.1.18-nightly.20261223.6670.
        pub event_log_id: Option<String>,
    }

    /// A project row in the workspace shell (`OrchestrationProjectShell`).
    pub struct ProjectShell {
        pub id: String,
        pub title: String,
        pub workspace_root: String,
        ---
        pub default_model_selection: Option<Map<String, Value>>,
        pub pinned_at: Option<String>,
        pub archived_at: Option<String>,
        pub created_at: Option<String>,
        pub updated_at: Option<String>,
    }

    /// Summary of a pending approval or input request on a thread shell.
    pub struct PendingRuntimeRequestSummary {
        ---
        pub id: Option<String>,
        pub request_id: Option<String>,
        pub kind: Option<String>,
        pub prompt: Option<String>,
    }

    /// Preview of the latest visible message on a thread shell.
    pub struct LatestVisibleMessageSummary {
        ---
        pub text: Option<String>,
        pub role: Option<String>,
        pub r#type: Option<String>,
        pub created_at: Option<String>,
    }

    /// A thread's move to another machine (`OrchestrationV2ThreadHandoff`).
    ///
    /// `state` goes `pending` (proposed or accepted, waiting for the turn to end) -> `departing`
    /// (the git bundle and conversation are being sent) -> `departed` (`thread_id` names the thread
    /// on the destination; the copy here is read-only), or `failed` (`last_error`).
    pub struct ThreadHandoff {
        /// `pending`, `departing`, `departed` or `failed` (a plain string, so a state a newer server
        /// adds does not break the shell stream).
        pub state: String,
        pub handoff_id: String,
        pub environment_id: String,
        pub label: String,
        ---
        pub project_id: Option<String>,
        pub continuation_prompt: Option<String>,
        pub accepted_at: Option<String>,
        /// For `departed`: the thread on the destination.
        pub thread_id: Option<String>,
        /// For `failed`: why the move did not happen.
        pub last_error: Option<String>,
    }

    /// A destination project a move may land in (`ThreadHandoffProjectChoice`).
    pub struct HandoffProjectChoice {
        pub id: String,
        pub title: String,
        pub workspace_root: String,
    }

    /// A machine a thread can move to (`ThreadHandoffOption`).
    ///
    /// `reason` is set when the move is not possible there now (and says why). With
    /// `project_selection_required`, pass one of `project_choices` as the project.
    pub struct HandoffOption {
        pub environment_id: String,
        pub label: String,
        ---
        pub project_id: Option<String>,
        pub reason: Option<String>,
        pub project_selection_required: Option<bool>,
        pub project_choices: Option<Vec<HandoffProjectChoice>>,
    }

    /// A linked environment's name (`PeerLinkName`), from `peerLinks.names`.
    pub struct LinkedEnvironment {
        pub environment_id: String,
        pub label: String,
    }

    /// A link to another environment (`PeerLink`, `PeerLinkSummary` with `status`).
    ///
    /// This environment signed in to the peer's `/mcp` with a pairing code from the peer; the peer
    /// enforces `access` and can revoke the link from its own side.
    pub struct PeerLink {
        pub environment_id: String,
        pub label: String,
        /// Addresses the peer was linked at, tried in order.
        pub urls: Vec<String>,
        pub access: String,
        pub linked_at: String,
        pub expires_at: String,
        ---
        pub last_reached_at: Option<String>,
        pub last_error: Option<String>,
        /// From `peerLinks.list`: `reachable`, `unreachable` or `expired`.
        pub status: Option<String>,
    }

    /// What `peerLinks.unlink` did (`PeerLinkRemoveResult`).
    pub struct PeerLinkRemoved {
        pub removed: bool,
        ---
        /// Whether the peer ended the link's session too (older peers never do).
        pub ended_there: Option<bool>,
    }

    /// A thread row in the workspace shell (`OrchestrationV2ThreadShell`).
    pub struct ThreadShell {
        pub id: String,
        pub project_id: String,
        pub title: String,
        #[serde(default = "idle")]
        pub status: String,
        ---
        pub provider_instance_id: Option<String>,
        pub model_selection: Option<Map<String, Value>>,
        pub runtime_mode: Option<String>,
        pub interaction_mode: Option<String>,
        pub branch: Option<String>,
        pub worktree_path: Option<String>,
        pub active_run_id: Option<String>,
        pub latest_run_id: Option<String>,
        pub activity_run_status: Option<String>,
        /// Set when the latest run ended on tool calls the provider blocked itself.
        pub latest_run_permission_denied: Option<bool>,
        /// Set when the latest run is a completed scheduled run without a reply.
        pub latest_run_quiet: Option<bool>,
        /// While `latest_run_quiet`: when the last result before the quiet runs came in.
        pub last_result_at: Option<String>,
        pub last_error: Option<String>,
        pub pending_runtime_request: Option<PendingRuntimeRequestSummary>,
        pub latest_visible_message: Option<LatestVisibleMessageSummary>,
        pub pinned_at: Option<String>,
        pub archived_at: Option<String>,
        pub settled_at: Option<String>,
        pub last_visited_at: Option<String>,
        pub updated_at: Option<String>,
        pub created_at: Option<String>,
        pub deleted_at: Option<String>,
        pub group: Option<ThreadGroup>,
        /// Set while the thread moves to another machine, or after it moved there.
        pub handoff: Option<ThreadHandoff>,
        /// Set while some run blocks a user-started move (including a queued run held after Stop).
        pub handoff_blocked: Option<bool>,
    }

    /// Initial projects and threads payload (`OrchestrationV2ShellSnapshot`).
    pub struct ShellSnapshotData {
        #[serde(default = "first_schema")]
        pub schema_version: i64,
        #[serde(default)]
        pub snapshot_sequence: i64,
        #[serde(default)]
        pub projects: Vec<ProjectShell>,
        #[serde(default)]
        pub threads: Vec<ThreadShell>,
        #[serde(default)]
        pub archived_threads: Vec<ThreadShell>,
        ---
        /// The event log `snapshot_sequence` belongs to, to resume with (`None` from servers before
        /// 0.1.18-nightly.20261223.6670).
        pub event_log_id: Option<String>,
    }

    /// Initial workspace shell snapshot.
    pub struct ShellSnapshot {
        pub snapshot: ShellSnapshotData,
    }

    /// A project was created or updated.
    pub struct ShellProjectUpdated {
        pub sequence: i64,
        pub project: ProjectShell,
    }

    /// A project was removed.
    pub struct ShellProjectRemoved {
        pub sequence: i64,
        pub project_id: String,
    }

    /// A thread row was created or updated.
    pub struct ShellThreadUpdated {
        pub sequence: i64,
        pub location: ShellLocation,
        pub thread: ThreadShell,
    }

    /// A thread row was removed from `location`.
    pub struct ShellThreadRemoved {
        pub sequence: i64,
        pub location: ShellLocation,
        pub thread_id: String,
        ---
        /// Set when the thread was deleted; `None` when it was archived, and from servers before
        /// 0.1.19-nightly that do not tell the two apart.
        pub deleted: Option<bool>,
    }

    /// The shell subscription caught up; sent on
    /// [`completion_marker`](super::Resume::completion_marker).
    pub struct ShellSynchronized {
        ---
        /// The last sequence that the replay covered.
        pub through_sequence: Option<i64>,
        /// As in [`ThreadSynchronized`].
        pub event_log_id: Option<String>,
    }

    /// Resume gap too large; subscribe again without a sequence.
    pub struct ShellSnapshotRequired {}
}

fn idle() -> String {
    "idle".to_owned()
}

fn first_schema() -> i64 {
    1
}

/// A thread group (`ThreadGroup`): threads sharing `id` form one group across machines.
///
/// `id` is 1-64 characters of `[a-zA-Z0-9_-]` (a UUID works); `name` a short topic, at most 80
/// characters. Groups need the server's Thread groups beta. Closed (unknown fields are dropped),
/// since it is sent back in commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadGroup {
    pub id: String,
    pub name: String,
    /// Optional group icon (`ProjectIconOverride`), preserved when round-tripping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<Map<String, Value>>,
}

impl ThreadGroup {
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            icon: None,
        }
    }
}

tagged_union! {
    /// What a thread subscription yields.
    pub open enum ThreadStreamItem by "kind" {
        Snapshot(ThreadSnapshot) = implied "snapshot",
        Event(ThreadEvent) = implied "event",
        Synchronized(ThreadSynchronized) = implied "synchronized",
    }
}

tagged_union! {
    /// What a shell subscription yields.
    pub open enum ShellStreamItem by "kind" {
        Snapshot(ShellSnapshot) = implied "snapshot",
        ProjectUpdated(ShellProjectUpdated) = implied "project.updated",
        ProjectRemoved(ShellProjectRemoved) = implied "project.removed",
        ThreadUpdated(ShellThreadUpdated) = implied "thread.updated",
        ThreadRemoved(ShellThreadRemoved) = implied "thread.removed",
        Synchronized(ShellSynchronized) = implied "synchronized",
        SnapshotRequired(ShellSnapshotRequired) = implied "snapshot-required",
    }
}

fn payload<T: DeserializeOwned>(value: Value, what: &str) -> Result<T> {
    json::decode(value)
        .map_err(|error| Error::Protocol(format!("{what}: unexpected payload: {error}")))
}

impl DomainEvent {
    fn payload_of<T: DeserializeOwned>(&self, types: &[&str]) -> Result<Option<T>> {
        if !types.contains(&self.r#type.as_str()) {
            return Ok(None);
        }
        payload(self.payload.clone().into(), &self.r#type).map(Some)
    }

    /// The item of a `turn-item.updated` event.
    ///
    /// # Errors
    ///
    /// [`Error::Protocol`] when the payload has an unexpected shape.
    pub fn turn_item(&self) -> Result<Option<TurnItem>> {
        self.payload_of(&["turn-item.updated"])
    }

    /// The run of a `run.created` or `run.updated` event.
    ///
    /// # Errors
    ///
    /// [`Error::Protocol`] when the payload has an unexpected shape.
    pub fn run(&self) -> Result<Option<Run>> {
        self.payload_of(&["run.created", "run.updated"])
    }

    /// The request of a `runtime-request.updated` event.
    ///
    /// # Errors
    ///
    /// [`Error::Protocol`] when the payload has an unexpected shape.
    pub fn runtime_request(&self) -> Result<Option<RuntimeRequest>> {
        self.payload_of(&["runtime-request.updated"])
    }
}

/// A `subscribeThread` stream value.
///
/// # Errors
///
/// [`Error::Protocol`] for an item with an unexpected shape.
pub fn parse_stream_item(value: Value) -> Result<ThreadStreamItem> {
    payload(value, "subscribeThread item")
}

/// A `subscribeShell` stream value.
///
/// # Errors
///
/// [`Error::Protocol`] for an item with an unexpected shape.
pub fn parse_shell_stream_item(value: Value) -> Result<ShellStreamItem> {
    payload(value, "subscribeShell item")
}
