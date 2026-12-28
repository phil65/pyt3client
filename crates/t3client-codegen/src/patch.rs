//! Schema patches: restore precise upstream types where the advertised schema is loosened.
//!
//! T3 Code simplifies its Effect Schemas before advertising them
//! (`apps/server/src/mcp/advertisedJsonSchema.ts`), so some fields arrive as `{}` (anything).
//! Each patch names the upstream schema it mirrors; re-check them whenever the snapshot moves.

use serde_json::{Map, Value, json};

/// Named definitions the patches refer to with `$ref`.
///
/// `packages/contracts/src/modelSelection.ts` `ModelSelectionWire` (+ `model.ts`
/// `ProviderOptionSelection`). The advertised schema is the lenient decode side
/// (`ModelSelectionSource`, which also accepts a legacy `provider`); the server always encodes
/// this canonical form, and accepts it on input.
pub fn definitions() -> Vec<(&'static str, Value)> {
    vec![
        (
            "ProviderOptionSelection",
            json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "value": {"anyOf": [{"type": "string"}, {"type": "boolean"}]},
                },
                "required": ["id", "value"],
            }),
        ),
        (
            "ModelSelection",
            json!({
                "type": "object",
                "properties": {
                    "instanceId": {
                        "type": "string",
                        "description": "Provider instance id, such as `codex` or `claudeAgent`.",
                    },
                    "model": {"type": "string", "description": "Model slug of that provider."},
                    "options": {
                        "type": "array",
                        "description": "Model options, as listed by `orchestrator_capabilities`.",
                        "items": {"$ref": "#/$defs/ProviderOptionSelection"},
                    },
                },
                "required": ["instanceId", "model"],
            }),
        ),
    ]
}

/// Advertised forms of a model selection: the lenient decode side (with `provider`), and since
/// 0.1.16-nightly.6030 the canonical shape (`OrchestratorMcpModelSelection` in
/// `orchestratorMcp.ts`), whose `options` union the advertised schema flattens to a bare `object`.
fn is_model_selection(properties: &Map<String, Value>) -> bool {
    let mut keys: Vec<&str> = properties.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys == ["instanceId", "model", "options"]
        || keys == ["instanceId", "model", "options", "provider"]
}

/// Forward-compatible literals the server advertises as `{}`, typed as strings so a newer
/// server's values still decode.
fn forward_compatible_string(name: &str) -> Option<&'static str> {
    match name {
        // packages/contracts/src/environment.ts `ThreadEnvMode`
        "defaultThreadEnvMode" => Some("`local` or `worktree` (upstream `ThreadEnvMode`)."),
        // packages/contracts/src/environment.ts `EnvironmentMachineKind`
        "machine" => Some("Machine kind such as `laptop` (upstream `EnvironmentMachineKind`)."),
        _ => None,
    }
}

/// Move the description of a nested `anyOf` up to the field, where the models keep it.
///
/// `Schema.optional` around an already optional field (`OrchestratorMcpThreadReadPage` in
/// `orchestratorMcp.ts`) is advertised as `anyOf: [{anyOf: [X, null], description}, null]`.
fn lift_description(node: &Map<String, Value>) -> Map<String, Value> {
    let null = json!({"type": "null"});
    if let Some([Value::Object(nested), outer]) = node
        .get("anyOf")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        && *outer == null
        && let (Some(Value::Array(inner)), Some(description)) =
            (nested.get("anyOf"), nested.get("description"))
        && inner.contains(&null)
    {
        let mut lifted = Map::new();
        lifted.insert("description".into(), description.clone());
        lifted.extend(node.clone());
        lifted.insert("anyOf".into(), Value::Array(inner.clone()));
        return lifted;
    }
    node.clone()
}

/// Apply every patch to `node` and what it contains.
pub fn patch(node: &Value) -> Value {
    let object = match node {
        Value::Array(items) => return Value::Array(items.iter().map(patch).collect()),
        Value::Object(object) => lift_description(object),
        other => return other.clone(),
    };
    let properties = object.get("properties").and_then(Value::as_object);
    if properties.is_some_and(is_model_selection) {
        return json!({"$ref": "#/$defs/ModelSelection"});
    }
    let mut patched: Map<String, Value> = object
        .iter()
        .map(|(key, value)| (key.clone(), patch(value)))
        .collect();
    if let Some(properties) = properties {
        let fields = properties
            .iter()
            .map(|(key, value)| {
                let string = forward_compatible_string(key).filter(|_| *value == json!({}));
                let value = match string {
                    Some(description) => json!({"type": "string", "description": description}),
                    None => patch(value),
                };
                (key.clone(), value)
            })
            .collect();
        patched.insert("properties".into(), Value::Object(fields));
    }
    patched.into_iter().collect::<Map<String, Value>>().into()
}
