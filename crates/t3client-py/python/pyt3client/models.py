"""Typed dictionaries for everything but the MCP tools: descriptors, waits, native RPC.

Keys are the wire names. The server may send more keys than listed (all are passed through), and
an `X | None` one that is `NotRequired` can be missing or null: read those with `.get()`.
"""

from typing import Any, Literal, NotRequired, TypedDict

from pyt3client.tools import InteractionMode, ModelSelection, RuntimeMode, ThreadWaitOutput


type JsonObject = dict[str, Any]


class EnvironmentPlatform(TypedDict):
    os: str
    arch: str
    machine: NotRequired[str | None]


class EnvironmentDescriptor(TypedDict):
    """`GET /.well-known/t3/environment`, which every environment serves without a sign-in."""

    environmentId: str
    """Stable across restarts and address changes; identifies the environment."""
    label: str
    platform: EnvironmentPlatform
    serverVersion: str
    orchestrationProtocolVersion: NotRequired[int | None]
    """Version of the native WebSocket RPC protocol."""
    databaseMigration: NotRequired[int | None]
    capabilities: JsonObject
    """Feature flags; dozens that grow with every release, such as `mcpApprovalCodes`."""


class ToolAnnotations(TypedDict):
    readOnlyHint: NotRequired[bool | None]
    destructiveHint: NotRequired[bool | None]
    idempotentHint: NotRequired[bool | None]
    openWorldHint: NotRequired[bool | None]


class ToolInfo(TypedDict):
    """One entry of `tools/list`."""

    name: str
    title: NotRequired[str | None]
    description: NotRequired[str | None]
    inputSchema: JsonObject
    outputSchema: NotRequired[JsonObject | None]
    annotations: NotRequired[ToolAnnotations | None]


class ThreadWaitResult(ThreadWaitOutput):
    """What `T3Client.wait_for_thread` returns."""

    needsInput: bool
    """The wait stopped because an approval or question blocks the thread."""


# --- Native RPC ---

type ModeLimit = tuple[RuntimeMode, InteractionMode]

type ApprovalDecision = Literal["accept", "acceptForSession", "acceptAlways", "decline", "cancel"]
"""`ProviderApprovalDecision` (upstream `packages/contracts/src/providerPolicy.ts`)."""

type RuntimeRequestStatus = Literal["pending", "resolved", "expired", "cancelled"]

type ShellLocation = Literal["active", "archive"]


class ApprovalOption(TypedDict):
    """A choice an approval request offers."""

    decision: ApprovalDecision
    label: str
    warning: NotRequired[str | None]


class NativeItemRef(TypedDict):
    """The provider's own id of what an item stands for.

    An approval request shares it with the tool call it is about.
    """

    driver: str
    nativeId: NotRequired[str | None]


class TurnItem(TypedDict):
    """A timeline row (`OrchestrationV2TurnItem`): a message, reasoning, tool work, a request."""

    id: str
    """The item's id, as `/mcp`'s thread reads name it (`itemId`)."""
    threadId: str
    type: str
    """E.g. `user_message`, `assistant_message`, `reasoning`, `command_execution`,
    `file_change`, `dynamic_tool`, `approval_request`, `user_input_request`, `handoff_request`,
    `feedback_request`, `checkpoint`."""
    status: str
    """`idle`, `pending`, `running`, `waiting`, `completed`, `interrupted`, `failed`,
    `cancelled` or `rolled_back`."""
    runId: NotRequired[str | None]
    title: NotRequired[str | None]
    text: NotRequired[str | None]
    """Text of message and reasoning items; complete once `streaming` is false."""
    streaming: NotRequired[bool | None]
    nativeItemRef: NotRequired[NativeItemRef | None]
    requestId: NotRequired[str | None]
    """For `approval_request` and `user_input_request`: the runtime request to answer."""
    requestKind: NotRequired[str | None]
    """For `approval_request`: `command`, `file-read`, `file-change`, `mcp-elicitation` or
    `permission`."""
    prompt: NotRequired[str | None]
    """For `approval_request`: what is to be approved, such as the command."""
    reason: NotRequired[str | None]
    options: NotRequired[list[ApprovalOption] | None]
    """For `approval_request`: the decisions on offer, when the provider names them."""


class Run(TypedDict):
    """A run of a thread."""

    id: str
    threadId: str
    status: str
    """`preparing`, `queued`, `starting`, `running`, `waiting`, `completed`, `interrupted`,
    `failed`, `cancelled` or `rolled_back`."""
    permissionDenied: NotRequired[bool | None]
    """Set when the run ended on tool calls the provider blocked without asking the user."""


class RuntimeRequest(TypedDict):
    """An approval or question a provider waits on (`OrchestrationV2RuntimeRequest`)."""

    id: str
    kind: str
    """As `TurnItem.requestKind`, or `dynamic_tool_call`, `user_input`, `auth_refresh`."""
    status: RuntimeRequestStatus
    decision: NotRequired[ApprovalDecision | None]


class DomainEvent(TypedDict):
    """A thread event (`OrchestrationV2DomainEvent`); `payload` depends on `type`.

    `turn_item_of`, `run_of` and `runtime_request_of` read the payloads known here.
    """

    type: str
    payload: JsonObject
    threadId: NotRequired[str | None]
    runId: NotRequired[str | None]


class ThreadSnapshot(TypedDict):
    """The thread as it is when the subscription starts; events continue after it."""

    kind: Literal["snapshot"]
    snapshotSequence: int
    projection: JsonObject
    """`OrchestrationV2ThreadProjection`: thread, runs, turn items, requests, ..."""


class ThreadEvent(TypedDict):
    """One event of the thread, in `sequence` order."""

    kind: Literal["event"]
    sequence: int
    event: DomainEvent


class ThreadSynchronized(TypedDict):
    """The subscription caught up with the thread; sent on `completion_marker`."""

    kind: Literal["synchronized"]
    eventLogId: NotRequired[str | None]
    """The event log the sequences belong to, to resume with. Missing when it is the one the
    subscription named, and from servers before 0.1.18-nightly.20261223.6670."""


type ThreadStreamItem = ThreadSnapshot | ThreadEvent | ThreadSynchronized
"""What a thread subscription yields, told apart by `kind`.

A newer server may send other kinds, which are passed through: ignore those you don't know."""


class ThreadGroup(TypedDict):
    """Threads sharing `id` form one group across machines.

    `id` is 1-64 characters of `[a-zA-Z0-9_-]` (a UUID works); `name` a short topic, at most 80
    characters. Groups need the server's Thread groups beta.
    """

    id: str
    name: str
    icon: NotRequired[JsonObject | None]


class ProjectShell(TypedDict):
    """A project row in the workspace shell."""

    id: str
    title: str
    workspaceRoot: str
    defaultModelSelection: NotRequired[ModelSelection | None]
    pinnedAt: NotRequired[str | None]
    archivedAt: NotRequired[str | None]
    createdAt: NotRequired[str | None]
    updatedAt: NotRequired[str | None]


class PendingRuntimeRequestSummary(TypedDict):
    """Summary of a pending approval or input request on a thread row."""

    id: NotRequired[str | None]
    requestId: NotRequired[str | None]
    kind: NotRequired[str | None]
    prompt: NotRequired[str | None]


class LatestVisibleMessageSummary(TypedDict):
    """Preview of the latest visible message on a thread row."""

    text: NotRequired[str | None]
    role: NotRequired[str | None]
    type: NotRequired[str | None]
    createdAt: NotRequired[str | None]


class ThreadHandoff(TypedDict):
    """A thread's move to another machine.

    `state` goes `pending` (proposed or accepted, waiting for the turn to end) -> `departing`
    (the git bundle and conversation are being sent) -> `departed` (`threadId` names the thread
    on the destination; the copy here is read-only), or `failed` (`lastError`).
    """

    state: str
    handoffId: str
    environmentId: str
    label: str
    projectId: NotRequired[str | None]
    continuationPrompt: NotRequired[str | None]
    acceptedAt: NotRequired[str | None]
    threadId: NotRequired[str | None]
    lastError: NotRequired[str | None]


class HandoffProjectChoice(TypedDict):
    """A destination project a move may land in."""

    id: str
    title: str
    workspaceRoot: str


class HandoffOption(TypedDict):
    """A machine a thread can move to.

    `reason` is set when the move is not possible there now (and says why). With
    `projectSelectionRequired`, pass one of `projectChoices` as the project.
    """

    environmentId: str
    label: str
    projectId: NotRequired[str | None]
    reason: NotRequired[str | None]
    projectSelectionRequired: NotRequired[bool | None]
    projectChoices: NotRequired[list[HandoffProjectChoice] | None]


class LinkedEnvironment(TypedDict):
    """A linked environment's name."""

    environmentId: str
    label: str


class PeerLink(TypedDict):
    """A link to another environment.

    This environment signed in to the peer's `/mcp` with a pairing code from the peer; the peer
    enforces `access` and can revoke the link from its own side.
    """

    environmentId: str
    label: str
    urls: list[str]
    """Addresses the peer was linked at, tried in order."""
    access: str
    linkedAt: str
    expiresAt: str
    lastReachedAt: NotRequired[str | None]
    lastError: NotRequired[str | None]
    status: NotRequired[str | None]
    """From `list_links`: `reachable`, `unreachable` or `expired`."""


class PeerLinkRemoved(TypedDict):
    """What `unlink_environment` did."""

    removed: bool
    endedThere: NotRequired[bool | None]
    """Whether the peer ended the link's session too (older peers never do)."""


class ThreadShell(TypedDict):
    """A thread row in the workspace shell."""

    id: str
    projectId: str
    title: str
    status: str
    providerInstanceId: NotRequired[str | None]
    modelSelection: NotRequired[ModelSelection | None]
    runtimeMode: NotRequired[str | None]
    interactionMode: NotRequired[str | None]
    branch: NotRequired[str | None]
    worktreePath: NotRequired[str | None]
    activeRunId: NotRequired[str | None]
    latestRunId: NotRequired[str | None]
    activityRunStatus: NotRequired[str | None]
    latestRunPermissionDenied: NotRequired[bool | None]
    """Set when the latest run ended on tool calls the provider blocked itself."""
    latestRunQuiet: NotRequired[bool | None]
    """Set when the latest run is a completed scheduled run without a reply."""
    lastResultAt: NotRequired[str | None]
    """While `latestRunQuiet`: when the last result before the quiet runs came in."""
    lastError: NotRequired[str | None]
    pendingRuntimeRequest: NotRequired[PendingRuntimeRequestSummary | None]
    latestVisibleMessage: NotRequired[LatestVisibleMessageSummary | None]
    pinnedAt: NotRequired[str | None]
    archivedAt: NotRequired[str | None]
    settledAt: NotRequired[str | None]
    lastVisitedAt: NotRequired[str | None]
    updatedAt: NotRequired[str | None]
    createdAt: NotRequired[str | None]
    deletedAt: NotRequired[str | None]
    group: NotRequired[ThreadGroup | None]
    handoff: NotRequired[ThreadHandoff | None]
    """Set while the thread moves to another machine, or after it moved there."""
    handoffBlocked: NotRequired[bool | None]
    """Set while some run blocks a user-started move."""


class ShellSnapshotData(TypedDict):
    schemaVersion: int
    snapshotSequence: int
    projects: list[ProjectShell]
    threads: list[ThreadShell]
    archivedThreads: list[ThreadShell]
    eventLogId: NotRequired[str | None]
    """The event log `snapshotSequence` belongs to, to resume with (missing from servers before
    0.1.18-nightly.20261223.6670)."""


class ShellSnapshot(TypedDict):
    """Projects and threads as they are when the subscription starts."""

    kind: Literal["snapshot"]
    snapshot: ShellSnapshotData


class ShellProjectUpdated(TypedDict):
    kind: Literal["project.updated"]
    sequence: int
    project: ProjectShell


class ShellProjectRemoved(TypedDict):
    kind: Literal["project.removed"]
    sequence: int
    projectId: str


class ShellThreadUpdated(TypedDict):
    kind: Literal["thread.updated"]
    sequence: int
    location: ShellLocation
    thread: ThreadShell


class ShellThreadRemoved(TypedDict):
    """A thread row was removed from `location`."""

    kind: Literal["thread.removed"]
    sequence: int
    location: ShellLocation
    threadId: str
    deleted: NotRequired[bool | None]
    """Set when the thread was deleted; missing when it was archived, and from servers before
    0.1.19-nightly that do not tell the two apart."""


class ShellSynchronized(TypedDict):
    """The shell subscription caught up; sent on `completion_marker`."""

    kind: Literal["synchronized"]
    throughSequence: NotRequired[int | None]
    """The last sequence that the replay covered."""
    eventLogId: NotRequired[str | None]


class ShellSnapshotRequired(TypedDict):
    """Resume gap too large; subscribe again without a sequence."""

    kind: Literal["snapshot-required"]


type ShellStreamItem = (
    ShellSnapshot
    | ShellProjectUpdated
    | ShellProjectRemoved
    | ShellThreadUpdated
    | ShellThreadRemoved
    | ShellSynchronized
    | ShellSnapshotRequired
)
"""What a shell subscription yields, told apart by `kind`; see `ThreadStreamItem`."""
