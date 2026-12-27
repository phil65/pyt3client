//! The generated types must match the committed schema snapshot.

use std::collections::BTreeSet;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use t3client::models::StringOrBool;
use t3client::models::tools::*;

fn snapshot() -> Vec<Value> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../schemas/mcp_tools.json");
    let snapshot: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    snapshot["tools"].as_array().unwrap().clone()
}

/// A value of the shape `schema` describes, with every property set.
fn example(schema: &Value) -> Value {
    if let Some(members) = schema["anyOf"].as_array() {
        return example(
            members
                .iter()
                .find(|member| member["type"] != "null")
                .unwrap(),
        );
    }
    if let Some(value) = schema["enum"].as_array().and_then(|values| values.first()) {
        return value.clone();
    }
    match schema["type"].as_str() {
        Some("string") => json!(
            "x".repeat(
                schema["minLength"]
                    .as_u64()
                    .unwrap_or(1)
                    .try_into()
                    .unwrap()
            )
        ),
        Some("integer" | "number") => json!(schema["minimum"].as_i64().unwrap_or(1).max(1)),
        Some("boolean") => json!(true),
        Some("array") => json!([example(&schema["items"])]),
        Some("object") => {
            let properties = schema["properties"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if properties.contains_key("instanceId") && properties.contains_key("model") {
                // Advertised more loosely than it is sent (see the schema patches).
                return json!({"instanceId": "x", "model": "x", "options": [{"id": "x", "value": true}]});
            }
            let mut object: Map<String, Value> = properties
                .iter()
                .map(|(name, field)| match name.as_str() {
                    "defaultThreadEnvMode" | "machine" if *field == json!({}) => {
                        (name.clone(), json!("x"))
                    }
                    _ => (name.clone(), example(field)),
                })
                .collect();
            if schema["additionalProperties"].is_object() {
                object.insert("key".into(), example(&schema["additionalProperties"]));
            }
            object.into()
        }
        _ => json!({"any": "thing"}),
    }
}

#[test]
fn the_registry_covers_the_snapshot() {
    let snapshot = snapshot();
    let names: Vec<&str> = snapshot
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        ALL_TOOLS.iter().map(|tool| tool.name).collect::<Vec<_>>(),
        names
    );
    for (tool, listed) in ALL_TOOLS.iter().zip(&snapshot) {
        assert_eq!(
            tool.read_only,
            listed["annotations"]["readOnlyHint"] == true,
            "{}",
            tool.name
        );
    }
}

/// Inputs are closed, so an example with every advertised field decodes only if all names match.
#[test]
fn input_wire_names_match_the_schema() {
    for (tool, listed) in ALL_TOOLS.iter().zip(snapshot()) {
        let mut arguments = example(&listed["inputSchema"]);
        tool.check_input(&arguments)
            .unwrap_or_else(|error| panic!("{error}\n{arguments}"));
        arguments["mistyped"] = json!(1);
        assert!(tool.check_input(&arguments).is_err(), "{}", tool.name);
    }
}

/// A required output field is required under its wire name, whatever else is there.
#[test]
fn output_wire_names_match_the_schema() {
    for (tool, listed) in ALL_TOOLS.iter().zip(snapshot()) {
        let Some(schema) = listed.get("outputSchema") else {
            continue;
        };
        let mut result = example(schema);
        result["addedByANewerServer"] = json!({"x": 1});
        tool.check_output(&result)
            .unwrap_or_else(|error| panic!("{error}\n{result}"));
        for name in schema["required"].as_array().into_iter().flatten() {
            let name = name.as_str().unwrap();
            let members = schema["properties"][name]["anyOf"].as_array();
            // A nullable field may be missing: it then reads as null.
            if members.is_some_and(|members| members.iter().any(|member| member["type"] == "null"))
            {
                continue;
            }
            let mut without = result.clone();
            without.as_object_mut().unwrap().remove(name);
            assert!(
                tool.check_output(&without).is_err(),
                "{} without {name}",
                tool.name
            );
        }
    }
}

/// `value` read as a `T` and written again.
fn round_trip<T: DeserializeOwned + serde::Serialize>(value: &Value) -> Value {
    serde_json::to_value(serde_json::from_value::<T>(value.clone()).unwrap()).unwrap()
}

/// Every field of the biggest outputs is known by name, not only kept in `extra`.
#[test]
fn outputs_round_trip_and_know_their_fields() {
    let tools = snapshot();
    let schema =
        |name: &str| &tools.iter().find(|tool| tool["name"] == name).unwrap()["outputSchema"];
    let read = example(schema("t3_thread_read"));
    assert_eq!(round_trip::<ThreadReadOutput>(&read), read);
    let parsed: ThreadReadOutput = serde_json::from_value(read).unwrap();
    assert_eq!(
        (
            parsed.extra.len(),
            parsed.thread.extra.len(),
            parsed.items[0].extra.len()
        ),
        (0, 0, 0)
    );
    let project = example(schema("t3_project_read"));
    assert_eq!(round_trip::<ProjectReadOutput>(&project), project);
    let task = example(schema("schedule_task"));
    assert_eq!(round_trip::<ScheduleTaskOutput>(&task), task);
    let workflow = example(schema("t3_workflow"));
    assert_eq!(round_trip::<WorkflowOutput>(&workflow), workflow);
}

#[test]
fn unset_fields_are_left_out() {
    let params = ThreadWaitInput {
        timeout_ms: Some(1000.0),
        ..ThreadWaitInput::new("t1")
    };
    assert_eq!(
        serde_json::to_value(params).unwrap(),
        json!({"threadId": "t1", "timeoutMs": 1000})
    );
}

#[test]
fn a_field_can_be_sent_as_null() {
    let mut params = QueueInput::new(QueueInputAction::Reorder);
    assert_eq!(
        serde_json::to_value(&params).unwrap(),
        json!({"action": "reorder"})
    );
    params.before_run_id = Some(None);
    assert_eq!(
        serde_json::to_value(&params).unwrap(),
        json!({"action": "reorder", "beforeRunId": null})
    );
    assert_eq!(
        serde_json::from_value::<QueueInput>(json!({"action": "reorder", "beforeRunId": null}))
            .unwrap(),
        params
    );
    assert_eq!(
        serde_json::to_value(McpServerUpdateInput::new("docs", None)).unwrap(),
        json!({"name": "docs", "server": null})
    );
}

/// `_tag` and `async` have no name of their own in Rust.
#[test]
fn special_names_survive() {
    let guide = ReadPullRequestGuideOutputRun::Running(ReadPullRequestGuideOutputRunRunning {
        head_sha: "abc".into(),
        started_at: "now".into(),
        extra: Map::new(),
    });
    assert_eq!(
        serde_json::to_value(guide).unwrap(),
        json!({"_tag": "Running", "headSha": "abc", "startedAt": "now"})
    );
    let script = json!({"id": "i", "name": "n", "command": "c", "icon": "play", "runOnWorktreeCreate": false, "async": true});
    assert_eq!(
        serde_json::from_value::<ProjectCreateInputScriptsItem>(script)
            .unwrap()
            .r#async,
        Some(true)
    );
}

/// The loosened advertised ModelSelection is replaced by the upstream wire form.
#[test]
fn model_selection_is_canonical() {
    let selection: ModelSelection = serde_json::from_value(json!({
        "instanceId": "codex",
        "model": "gpt-5",
        "options": [{"id": "reasoningEffort", "value": "high"}, {"id": "fast", "value": true}],
    }))
    .unwrap();
    assert_eq!(selection.instance_id, "codex");
    let values: Vec<StringOrBool> = selection
        .options
        .clone()
        .unwrap()
        .into_iter()
        .map(|option| option.value)
        .collect();
    assert_eq!(values, ["high".into(), true.into()]);
    // Both advertised forms (lenient, or canonical since 6030) map to it.
    let _ = ThreadLaunchInput {
        model_selection: Some(selection.clone()),
        ..ThreadLaunchInput::new("t")
    };
    let _ = ThreadConfigureInput {
        model_selection: Some(selection.clone()),
        ..ThreadConfigureInput::default()
    };
    let _ = ProjectCreateInput {
        default_model_selection: Some(selection.clone()),
        ..ProjectCreateInput::new("t")
    };
    let _ = ProjectUpdateInput {
        default_model_selection: Some(selection),
        ..ProjectUpdateInput::new("p")
    };
}

/// A thread's own agent gets later pages with little more than ids (0.1.19-nightly).
#[test]
fn thread_read_short_form() {
    let read: ThreadReadOutput = serde_json::from_value(json!({
        "thread": {"threadId": "t1", "title": "x"},
        "recentRuns": [],
        "items": [{
            "position": 0,
            "itemId": "i0",
            "runId": null,
            "type": "assistant_message",
            "updatedAt": "2026-12-27T00:00:00.000Z",
        }],
        "nextPosition": null,
        "hasMore": false,
    }))
    .unwrap();
    assert_eq!((read.thread.status, &read.items[0].status), (None, &None));
}

/// Since 0.1.16-nightly.6030 task lists omit `prompt` unless one task is asked for.
#[test]
fn scheduled_task_list_without_prompt() {
    let listed: ListScheduledTasksOutput = serde_json::from_value(json!({"tasks": [{
        "scheduledTaskId": "st-1",
        "title": "Nightly",
        "enabled": true,
        "projectId": "p-1",
        "boundThreadId": null,
        "freshSession": true,
        "schedule": {"type": "interval", "everyMs": 3_600_000},
        "nextRunAt": null,
        "lastRunStatus": "never",
    }]}))
    .unwrap();
    assert_eq!(listed.tasks[0].prompt, None);
    let ScheduleTaskOutputSchedule::Interval(interval) = &listed.tasks[0].schedule else {
        panic!("{listed:?}")
    };
    assert_eq!(interval.every_ms, 3_600_000);
}

#[test]
fn values_of_newer_servers_do_not_break_decoding() {
    let status: ThreadStatus = serde_json::from_value(json!("hibernating")).unwrap();
    assert_eq!(status, ThreadStatus::Unrecognized("hibernating".into()));
    assert_eq!(serde_json::to_value(&status).unwrap(), json!("hibernating"));
    assert!("hibernating".parse::<ThreadStatus>().is_err());

    let schedule = json!({"type": "lunar", "phase": "full"});
    let parsed: ScheduleTaskOutputSchedule = serde_json::from_value(schedule.clone()).unwrap();
    assert!(matches!(
        parsed,
        ScheduleTaskOutputSchedule::Unrecognized(_)
    ));
    assert_eq!(serde_json::to_value(parsed).unwrap(), schedule);
    // Upstream lets any object with a kind through as an icon.
    let icon: ProjectReadOutputProjectIcon =
        serde_json::from_value(json!({"kind": "lucide", "name": "x"})).unwrap();
    assert!(matches!(
        icon,
        ProjectReadOutputProjectIcon::Unrecognized(_)
    ));
    // A known schedule in a wrong shape is an error, and so is an unknown filter in an input.
    assert!(
        serde_json::from_value::<ScheduleTaskOutputSchedule>(json!({"type": "interval"})).is_err()
    );
    assert!(
        serde_json::from_value::<ScheduleTaskInputScheduleFiltersItem>(
            json!({"op": "like", "path": "x"})
        )
        .is_err()
    );
}

#[test]
fn non_finite_numbers_are_strings_on_the_wire() {
    let mut features = json!({
        "appOwnedSubagents": true, "asyncPolling": true, "cancellation": true, "batchThreadCreation": true,
        "threadManagement": true, "incrementalThreadRead": true, "scheduledTasks": true, "maxBatchThreads": "Infinity",
    });
    let parsed: OrchestratorCapabilitiesOutputFeatures =
        serde_json::from_value(features.clone()).unwrap();
    assert!(parsed.max_batch_threads.is_infinite());
    assert_eq!(serde_json::to_value(parsed).unwrap(), features);
    features["maxBatchThreads"] = json!(12.5);
    assert_eq!(
        round_trip::<OrchestratorCapabilitiesOutputFeatures>(&features),
        features
    );
}

#[test]
fn literals_are_listed_once() {
    let values: BTreeSet<_> = ThreadStatus::VALUES.iter().collect();
    assert_eq!(values.len(), ThreadStatus::VALUES.len());
    assert_eq!(ThreadStatus::RolledBack.to_string(), "rolled_back");
}
