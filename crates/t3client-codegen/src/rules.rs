//! Limits of tool arguments that types do not express: lengths, ranges and literals.

use serde_json::{Map, Value};

use crate::patch;

/// One limit: where (`filters[].path`, `env{}`), and what as Rust source.
#[derive(Debug, PartialEq)]
pub struct Rule {
    pub path: String,
    pub check: String,
}

/// The limits of a tool's `inputSchema`, in schema order.
pub fn of(schema: &Value) -> Vec<Rule> {
    let mut rules = Vec::new();
    walk(&patch::patch(schema), "", &mut rules);
    rules
}

fn walk(schema: &Value, path: &str, rules: &mut Vec<Rule>) {
    let Some(node) = schema.as_object() else {
        return;
    };
    if let Some(members) = node.get("anyOf").and_then(Value::as_array) {
        // Only for one kind of value: which member of a real union applies is up to the server.
        let mut members = members.iter().filter(|member| member["type"] != "null");
        if let (Some(only), None) = (members.next(), members.next()) {
            walk(only, path, rules);
        }
        return;
    }
    let mut add = |check: String| {
        rules.push(Rule {
            path: path.to_owned(),
            check,
        })
    };
    for (keyword, check) in [
        ("minLength", "MinLength"),
        ("maxLength", "MaxLength"),
        ("minItems", "MinItems"),
        ("maxItems", "MaxItems"),
        ("minimum", "Min"),
        ("maximum", "Max"),
    ] {
        // The largest integer JavaScript holds is no limit worth checking.
        if let Some(limit) = node
            .get(keyword)
            .filter(|limit| limit.as_i64() != Some(9_007_199_254_740_991))
        {
            add(format!("Check::{check}({limit})"));
        }
    }
    if let Some(values) = node.get("enum").and_then(Value::as_array)
        && node["type"] == "string"
    {
        add(format!(
            "Check::OneOf(&{})",
            serde_json::to_string(values).expect("strings")
        ));
    }
    let empty = Map::new();
    for (name, field) in node
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty)
    {
        let path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}.{name}")
        };
        walk(field, &path, rules);
    }
    if let Some(items) = node.get("items") {
        walk(items, &format!("{path}[]"), rules);
    }
    if let Some(values) = node.get("additionalProperties") {
        walk(values, &format!("{path}{{}}"), rules);
    }
}
