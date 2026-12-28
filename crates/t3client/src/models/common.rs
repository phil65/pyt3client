//! Building blocks of the generated tool types.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A value that is a string or a switch, such as a model option's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StringOrBool {
    Bool(bool),
    String(String),
}

impl fmt::Display for StringOrBool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => value.fmt(f),
            Self::String(value) => value.fmt(f),
        }
    }
}

impl From<bool> for StringOrBool {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<&str> for StringOrBool {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// A value that is a number or a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IntOrString {
    Int(i64),
    String(String),
}

/// A string that is not one of an enum's literals.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{value:?} is none of {}", .expected.join(", "))]
pub struct UnknownLiteral {
    pub value: String,
    pub expected: &'static [&'static str],
}

/// An enum of string literals that keeps values of newer servers in `Unrecognized`.
///
/// Decoding accepts any string; `FromStr` (for user input) only the known literals.
macro_rules! string_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident { $($variant:ident = $value:literal,)+ }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum $name {
            $($variant,)+
            /// A value this version does not know (newer servers).
            Unrecognized(String),
        }

        impl $name {
            /// The literals this version knows.
            pub const VALUES: &'static [&'static str] = &[$($value),+];

            #[must_use]
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $value,)+
                    Self::Unrecognized(value) => value,
                }
            }
        }

        impl From<&str> for $name {
            /// The literal; an unknown one becomes `Unrecognized`.
            fn from(value: &str) -> Self {
                match value {
                    $($value => Self::$variant,)+
                    _ => Self::Unrecognized(value.to_owned()),
                }
            }
        }

        impl std::str::FromStr for $name {
            type Err = $crate::models::UnknownLiteral;

            fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
                match Self::from(value) {
                    Self::Unrecognized(value) => {
                        Err($crate::models::UnknownLiteral { value, expected: Self::VALUES })
                    }
                    known => Ok(known),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.pad(self.as_str())
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                let value = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
                Ok(Self::from(&*value))
            }
        }
    };
}
pub(crate) use string_enum;

/// Objects told apart by a literal field.
///
/// - `closed` (inputs): an unknown literal is an error.
/// - `open`: an unknown literal becomes `Unrecognized`.
/// - `lenient`: so does a known one in an unexpected shape.
///
/// An `implied` literal is not a field of the variant's struct; a variant with several literals
/// keeps it as a `field`.
macro_rules! tagged_union {
    (
        $(#[$meta:meta])*
        pub closed enum $name:ident by $tag:literal {
            $($variant:ident($ty:ty) = $kept:ident $($value:literal)|+,)+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        pub enum $name {
            $($variant($ty),)+
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                match self {
                    $(Self::$variant(value) => {
                        $crate::models::common::tagged_union!(@write $kept serializer, $tag, value, $($value)|+)
                    })+
                }
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                use serde::de::Error;
                #[allow(unused_mut)]
                let mut object = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
                let Some(tag) = object.get($tag).and_then(serde_json::Value::as_str) else {
                    return Err(D::Error::missing_field($tag));
                };
                match tag {
                    $($($value)|+ => {
                        $crate::models::common::tagged_union!(@strip $kept object, $tag);
                        serde_json::from_value(object.into()).map(Self::$variant).map_err(D::Error::custom)
                    })+
                    _ => Err(D::Error::unknown_variant(tag, &[$($($value),+),+])),
                }
            }
        }
    };
    (
        $(#[$meta:meta])*
        pub $mode:ident enum $name:ident by $tag:literal {
            $($variant:ident($ty:ty) = $kept:ident $($value:literal)|+,)+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        #[non_exhaustive]
        #[allow(clippy::large_enum_variant)]
        pub enum $name {
            $($variant($ty),)+
            /// An object this version does not know (newer servers).
            Unrecognized(serde_json::Map<String, serde_json::Value>),
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                match self {
                    $(Self::$variant(value) => {
                        $crate::models::common::tagged_union!(@write $kept serializer, $tag, value, $($value)|+)
                    })+
                    Self::Unrecognized(object) => object.serialize(serializer),
                }
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                use serde::de::Error;
                let original = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
                let Some(tag) = original.get($tag).and_then(serde_json::Value::as_str) else {
                    return Err(D::Error::missing_field($tag));
                };
                let known: std::result::Result<Self, serde_json::Error> = match tag {
                    $($($value)|+ => {
                        #[allow(unused_mut)]
                        let mut object = original.clone();
                        $crate::models::common::tagged_union!(@strip $kept object, $tag);
                        serde_json::from_value(object.into()).map(Self::$variant)
                    })+
                    _ => return Ok(Self::Unrecognized(original)),
                };
                $crate::models::common::tagged_union!(@$mode D, known, original)
            }
        }
    };
    (@open $de:ident, $known:ident, $original:ident) => {{
        $known.map_err($de::Error::custom)
    }};
    (@lenient $de:ident, $known:ident, $original:ident) => {{
        Ok($known.unwrap_or(Self::Unrecognized($original)))
    }};
    (@strip implied $object:ident, $tag:literal) => { $object.shift_remove($tag); };
    (@strip field $object:ident, $tag:literal) => {};
    (@write implied $serializer:ident, $tag:literal, $value:ident, $literal:literal) => {{
        #[derive(serde::Serialize)]
        struct Tagged<'a, T> {
            #[serde(rename = $tag)]
            tag: &'static str,
            #[serde(flatten)]
            value: &'a T,
        }
        Tagged { tag: $literal, value: $value }.serialize($serializer)
    }};
    (@write field $serializer:ident, $tag:literal, $value:ident, $($literal:literal)|+) => {
        $value.serialize($serializer)
    };
}
pub(crate) use tagged_union;

/// JSON numbers, of which Effect encodes the non-finite ones as strings.
pub(crate) mod number {
    use super::{Deserialize, Deserializer, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Wire {
        Number(f64),
        Text(String),
    }

    pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
        if value.is_nan() {
            serializer.serialize_str("NaN")
        } else if value.is_infinite() {
            serializer.serialize_str(if *value > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            })
        } else if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
            // As JavaScript writes it: `15000`, not `15000.0`.
            serializer.serialize_i64(*value as i64)
        } else {
            serializer.serialize_f64(*value)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        match Wire::deserialize(deserializer)? {
            Wire::Number(value) => Ok(value),
            Wire::Text(text) => match text.as_str() {
                "Infinity" => Ok(f64::INFINITY),
                "-Infinity" => Ok(f64::NEG_INFINITY),
                "NaN" => Ok(f64::NAN),
                _ => Err(serde::de::Error::custom(format!(
                    "{text:?} is not a number"
                ))),
            },
        }
    }
}

pub(crate) mod optional_number {
    use super::{Deserialize, Deserializer, Serialize, Serializer, number};

    #[derive(Deserialize, Serialize)]
    struct Number(#[serde(with = "number")] f64);

    pub fn serialize<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
        value.map(Number).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<f64>, D::Error> {
        Ok(Option::<Number>::deserialize(deserializer)?.map(|number| number.0))
    }
}

/// `Option<Option<T>>`: a field left out, or sent as `null`.
pub(crate) mod nullable {
    use super::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer, T: Serialize>(
        value: &Option<Option<T>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value
            .as_ref()
            .and_then(Option::as_ref)
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::deserialize(deserializer).map(Some)
    }
}
