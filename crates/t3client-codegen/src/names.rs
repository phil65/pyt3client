//! Names of the generated types, fields and constants.

/// `t3_thread_launch` -> `ThreadLaunch`, `schedule_task` -> `ScheduleTask`.
pub fn class_base(tool: &str) -> String {
    tool.strip_prefix("t3_")
        .unwrap_or(tool)
        .split('_')
        .map(capitalize)
        .collect()
}

/// `t3_thread_launch` -> `THREAD_LAUNCH`.
pub fn constant(tool: &str) -> String {
    tool.strip_prefix("t3_").unwrap_or(tool).to_uppercase()
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// `workspaceStrategy`, `fixed_time` and `auto-accept-edits` in PascalCase.
pub fn pascal(name: &str) -> String {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .map(capitalize)
        .collect()
}

/// `maxCharsPerItem` -> `max_chars_per_item`.
pub fn snake(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim_start_matches('_').chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// What serde's `rename_all = "camelCase"` makes of a snake_case field.
pub fn camel(name: &str) -> String {
    let pascal = pascal(name);
    let mut chars = pascal.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
    })
}

/// Names for literals that occur in several places or are part of T3 Code's vocabulary; others are
/// named after their place, like nested objects.
pub fn enumeration(values: &[String]) -> Option<&'static str> {
    let name = match values.join(" ").as_str() {
        "read-only approval-required auto-accept-edits auto full-access" => "McpAccess",
        "approval-required auto-accept-edits auto full-access" => "RuntimeMode",
        "default plan" => "InteractionMode",
        "idle preparing queued starting running waiting completed interrupted failed cancelled rolled_back" => {
            "ThreadStatus"
        }
        "preparing queued starting running waiting completed interrupted failed cancelled rolled_back" => {
            "RunStatus"
        }
        "user agent system" => "Actor",
        "web mobile mcp provider server" => "CreationSource",
        "fork subagent" => "ThreadRelationship",
        "subagent command monitor background_task" => "BackgroundTaskKind",
        "local worktree" => "ThreadEnvMode",
        "open closed merged" => "PullRequestState",
        "open closed" => "OpenState",
        "manual created agent stack stack-dismissed" => "PullRequestSource",
        "passing failing pending" => "ChecksState",
        "merged closed" => "PullRequestEndState",
        "native derived" => "StackKind",
        "new old" => "DiffSide",
        "running waiting paused completed stopped skipped cancelled" => "WorkflowStatus",
        "interval fixed_time once webhook" => "ScheduleKind",
        "never running succeeded failed" => "ScheduledRunStatus",
        "queue auto" => "ScheduledSendMode",
        "none set" => "WebhookSignatureState",
        "hex base64" => "SignatureEncoding",
        "equals notEquals startsWith" => "FilterComparison",
        "image file" => "AttachmentKind",
        "lucide emoji monogram" => "IconKind",
        "play test lint configure build debug" => "ScriptIcon",
        "gray red orange amber yellow lime green emerald teal cyan sky blue indigo violet purple fuchsia pink rose" => {
            "IconColor"
        }
        "none elevated severe" => "PressureLevel",
        "light dark" => "Appearance",
        "light dark system" => "AppearanceMode",
        "balanced performance battery-saver custom" => "BackgroundActivityProfile",
        "rename regenerate_title" => "ThreadUpdateAction",
        "pasted-text" => "AttachmentSourceKind",
        "git-remote" => "RepositoryLocatorSource",
        _ => return None,
    };
    Some(name)
}

/// Names for union variants with several literals.
pub fn variant(values: &[String]) -> Option<&'static str> {
    match values.join(" ").as_str() {
        "equals notEquals startsWith" => Some("Compare"),
        _ => None,
    }
}
