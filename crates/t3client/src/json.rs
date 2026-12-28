//! Decoding of server JSON.

use std::borrow::Cow;

use serde::de::{DeserializeOwned, IntoDeserializer};
use serde_json::Value;

use crate::error::{Error, Result};

/// Parse JSON, with lone UTF-16 surrogates (e.g. half an emoji from a cut JavaScript string)
/// replaced by `?`.
///
/// `JSON.stringify` writes them as `\ud83c`, which no Rust string can hold.
pub(crate) fn parse(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(bytes).or_else(|error| {
        let text = String::from_utf8_lossy(bytes);
        match scrub_surrogates(&text) {
            Cow::Owned(scrubbed) => serde_json::from_str(&scrubbed),
            // Nothing was replaced: only invalid UTF-8 can make a second try worthwhile.
            Cow::Borrowed(same) if matches!(text, Cow::Owned(_)) => serde_json::from_str(same),
            Cow::Borrowed(_) => Err(error),
        }
    })
}

/// Replace the escapes of lone surrogates in JSON text with `?`.
fn scrub_surrogates(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some(offset) = bytes[at..].iter().position(|byte| *byte == b'\\') {
        let escape = at + offset;
        at = match unit(bytes, escape) {
            None => escape + 2,
            Some(0xD800..=0xDBFF) if matches!(unit(bytes, escape + 6), Some(0xDC00..=0xDFFF)) => {
                escape + 12
            }
            Some(0xD800..=0xDFFF) => {
                out.push_str(&text[copied..escape]);
                out.push('?');
                copied = escape + 6;
                copied
            }
            Some(_) => escape + 6,
        }
        .min(bytes.len());
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// The UTF-16 unit of a `\uXXXX` escape at `at`.
fn unit(bytes: &[u8], at: usize) -> Option<u16> {
    let escape = bytes.get(at..at + 6)?;
    if !escape.starts_with(b"\\u") {
        return None;
    }
    u16::from_str_radix(std::str::from_utf8(&escape[2..]).ok()?, 16).ok()
}

/// Whether `value` has the shape of `T`; says where it does not.
pub(crate) fn check<T: DeserializeOwned>(value: &Value) -> std::result::Result<(), String> {
    serde_path_to_error::deserialize::<_, T>(value)
        .map(drop)
        .map_err(|error| describe(&error))
}

/// `value` as a `T`; the error says where it does not fit.
pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> std::result::Result<T, String> {
    serde_path_to_error::deserialize(value.into_deserializer()).map_err(|error| describe(&error))
}

fn describe(error: &serde_path_to_error::Error<serde_json::Error>) -> String {
    let path = error.path().to_string();
    if path == "." {
        error.inner().to_string()
    } else {
        format!("{path}: {}", error.inner())
    }
}

/// The body of a sign-in response. Errors leave out what was received: it may contain a token.
pub(crate) fn decode_auth<T: DeserializeOwned>(body: &[u8], what: &str, url: &str) -> Result<T> {
    let unexpected =
        |detail: &str| Error::Protocol(format!("Unexpected {what} response from {url}: {detail}"));
    let value = parse(body).map_err(|_| unexpected("not JSON"))?;
    serde_path_to_error::deserialize::<_, T>(&value).map_err(|error| {
        let path = error.path().to_string();
        let message = error.inner().to_string();
        let reason = if message.starts_with("missing field") {
            message
        } else {
            match message.split_once(", expected ") {
                Some((_, expected)) => format!("expected {expected}"),
                None => "invalid value".to_owned(),
            }
        };
        unexpected(&format!("{path}: {reason}"))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lone_surrogates_become_question_marks() {
        for (raw, expected) in [
            (r#""done \ud83c""#, "done ?"),
            (r#""\udf89 party""#, "? party"),
            (r#""\ud83c\ud83c\udf89""#, "?\u{1f389}"),
            (r#""\ud83cx \u00e9""#, "?x \u{e9}"),
            // An escaped backslash before a `u` is no escape.
            (r#""\\ud83c \ud83c""#, "\\ud83c ?"),
        ] {
            assert_eq!(parse(raw.as_bytes()).unwrap(), json!(expected), "{raw}");
        }
    }

    #[test]
    fn valid_and_broken_json_is_left_alone() {
        assert_eq!(parse(br#""\ud83c\udf89""#).unwrap(), json!("\u{1f389}"));
        assert!(parse(br#"{"a": "#).is_err());
        assert!(parse(br#""\"#).is_err());
        assert!(parse(br#""\ud8"#).is_err());
    }

    #[test]
    fn auth_errors_do_not_quote_values() {
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code)]
        struct Token {
            access_token: String,
            expires_in: u64,
        }
        for body in [
            r#"{"access_token": "SECRET", "expires_in": "SECRET"}"#,
            r#"{"access_token": ["SECRET"], "expires_in": 1}"#,
            r#"{"access_token": "SECRET"}"#,
            r#""SECRET""#,
            "SECRET",
        ] {
            let error = decode_auth::<Token>(body.as_bytes(), "token", "http://x").unwrap_err();
            assert!(!error.to_string().contains("SECRET"), "{error}");
        }
    }
}
