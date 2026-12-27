//! Limits of tool arguments that types do not express, checked before anything is sent.

use serde_json::Value;

/// One limit, for every value `path` leads to: fields joined by `.`, `[]` for the items of a list,
/// `{}` for the values of an object.
#[derive(Debug)]
pub(crate) struct Rule {
    pub path: &'static str,
    pub check: Check,
}

#[derive(Debug)]
pub(crate) enum Check {
    /// In UTF-16 units, as JavaScript counts.
    MinLength(usize),
    MaxLength(usize),
    MinItems(usize),
    MaxItems(usize),
    Min(i64),
    Max(i64),
    OneOf(&'static [&'static str]),
}

/// The first broken rule, as `field: problem`.
pub(crate) fn check(rules: &[Rule], arguments: &Value) -> Result<(), String> {
    rules
        .iter()
        .try_for_each(|rule| apply(rule, rule.path, arguments))
}

/// Follow `path`; a value that is left out or `null` breaks no rule.
fn apply(rule: &Rule, path: &str, value: &Value) -> Result<(), String> {
    if path.is_empty() {
        return rule
            .check
            .apply(value)
            .map_err(|problem| format!("{}: {problem}", rule.path));
    }
    let path = path.strip_prefix('.').unwrap_or(path);
    if let Some(rest) = path.strip_prefix("[]") {
        return value
            .as_array()
            .into_iter()
            .flatten()
            .try_for_each(|item| apply(rule, rest, item));
    }
    if let Some(rest) = path.strip_prefix("{}") {
        return value
            .as_object()
            .into_iter()
            .flatten()
            .try_for_each(|(_, item)| apply(rule, rest, item));
    }
    let (field, rest) = path.split_at(path.find(['.', '[', '{']).unwrap_or(path.len()));
    value
        .get(field)
        .map_or(Ok(()), |value| apply(rule, rest, value))
}

impl Check {
    fn apply(&self, value: &Value) -> Result<(), String> {
        let length = value.as_str().map(|text| text.encode_utf16().count());
        let items = value.as_array().map(Vec::len);
        let number = value.as_f64();
        let problem = match self {
            Self::MinLength(min) if length.is_some_and(|length| length < *min) => {
                format!("shorter than {min} characters")
            }
            Self::MaxLength(max) if length.is_some_and(|length| length > *max) => {
                format!("longer than {max} characters")
            }
            Self::MinItems(min) if items.is_some_and(|items| items < *min) => {
                format!("fewer than {min} items")
            }
            Self::MaxItems(max) if items.is_some_and(|items| items > *max) => {
                format!("more than {max} items")
            }
            Self::Min(min) if number.is_some_and(|number| number < *min as f64) => {
                format!("less than {min}")
            }
            Self::Max(max) if number.is_some_and(|number| number > *max as f64) => {
                format!("greater than {max}")
            }
            Self::OneOf(known) => match value.as_str().filter(|text| !known.contains(text)) {
                Some(text) => format!("{text:?} is none of {}", known.join(", ")),
                None => return Ok(()),
            },
            _ => return Ok(()),
        };
        Err(problem)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const RULES: &[Rule] = &[
        Rule {
            path: "title",
            check: Check::MaxLength(3),
        },
        Rule {
            path: "items",
            check: Check::MinItems(1),
        },
        Rule {
            path: "items[].size",
            check: Check::Max(10),
        },
        Rule {
            path: "env{}.kind",
            check: Check::OneOf(&["a", "b"]),
        },
    ];

    #[test]
    fn rules_follow_their_path() {
        let problem = |value: Value| check(RULES, &value).err();
        assert_eq!(problem(json!({})), None);
        assert_eq!(
            problem(
                json!({"title": null, "items": [{"size": 10}, {}], "env": {"x": {"kind": "b"}}})
            ),
            None
        );
        assert_eq!(
            problem(json!({"title": "long"})).unwrap(),
            "title: longer than 3 characters"
        );
        // Two UTF-16 units each.
        assert!(problem(json!({"title": "\u{1f680}\u{1f680}"})).is_some());
        assert_eq!(
            problem(json!({"items": []})).unwrap(),
            "items: fewer than 1 items"
        );
        assert_eq!(
            problem(json!({"items": [{"size": 1}, {"size": 11}]})).unwrap(),
            "items[].size: greater than 10"
        );
        assert_eq!(
            problem(json!({"env": {"x": {"kind": "c"}}})).unwrap(),
            "env{}.kind: \"c\" is none of a, b"
        );
    }
}
