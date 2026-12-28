//! JSON and plain values between Python and Rust.

use std::str::FromStr;
use std::time::Duration;

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyFloat, PyInt, PyList, PyMapping, PyString, PyTuple};
use pythonize::pythonize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};

/// Deeper values are taken for cyclic ones. The decoder of the server's answers stops there too.
const MAX_DEPTH: usize = 128;

/// A result as dicts, lists and scalars.
pub struct Json<T>(pub T);

impl<'py, T: Serialize> IntoPyObject<'py> for Json<T> {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        Ok(pythonize(py, &self.0)?)
    }
}

/// A parameter given as dicts, lists and scalars.
pub struct FromJson<T>(pub T);

impl<T: DeserializeOwned> FromPyObject<'_, '_> for FromJson<T> {
    type Error = PyErr;

    fn extract(value: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        let value = json(&value, 0)?;
        serde_json::from_value(value)
            .map(Self)
            .map_err(|error| PyValueError::new_err(error.to_string()))
    }
}

/// Unlike a serde deserializer, refuses NaN and the infinities instead of making them null.
fn json(value: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    if depth > MAX_DEPTH {
        return Err(PyValueError::new_err(
            "the value is nested too deeply for JSON",
        ));
    }
    if value.is_none() {
        Ok(Value::Null)
    } else if let Ok(flag) = value.cast::<PyBool>() {
        Ok(flag.is_true().into())
    } else if value.is_instance_of::<PyInt>() {
        let signed = value.extract::<i64>().map(Value::from);
        signed.or_else(|_| value.extract::<u64>().map(Value::from))
    } else if let Ok(number) = value.cast::<PyFloat>() {
        let number = Number::from_f64(number.extract()?);
        number
            .map(Value::Number)
            .ok_or_else(|| PyValueError::new_err("JSON has no NaN or infinity"))
    } else if let Ok(text) = value.cast::<PyString>() {
        text.extract::<String>().map(Value::String)
    } else if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
        value
            .try_iter()?
            .map(|item| json(&item?, depth + 1))
            .collect::<PyResult<_>>()
            .map(Value::Array)
    } else if let Ok(mapping) = value.cast::<PyMapping>() {
        let mut object = Map::new();
        for item in mapping.items()?.try_iter()? {
            let (key, value): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item?.extract()?;
            let key = key
                .extract::<String>()
                .map_err(|_| PyTypeError::new_err("JSON keys are strings"))?;
            object.insert(key, json(&value, depth + 1)?);
        }
        Ok(Value::Object(object))
    } else {
        Err(PyTypeError::new_err(format!(
            "{} is no JSON value",
            value.get_type().name()?
        )))
    }
}

/// An empty object for an omitted one.
pub fn object(value: Option<FromJson<Map<String, Value>>>) -> Map<String, Value> {
    value.map(|FromJson(object)| object).unwrap_or_default()
}

/// A duration in seconds.
#[derive(Clone, Copy)]
pub struct Seconds(pub Duration);

impl FromPyObject<'_, '_> for Seconds {
    type Error = PyErr;

    fn extract(value: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        let duration = Duration::try_from_secs_f64(value.extract()?);
        duration
            .map(Self)
            .map_err(|error| PyValueError::new_err(format!("not a number of seconds: {error}")))
    }
}

/// One of an enum's literals.
pub struct Literal<T>(pub T);

impl<T: FromStr<Err: std::fmt::Display>> FromPyObject<'_, '_> for Literal<T> {
    type Error = PyErr;

    fn extract(value: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        let text: String = value.extract()?;
        text.parse()
            .map(Self)
            .map_err(|error: T::Err| PyValueError::new_err(error.to_string()))
    }
}

/// The `repr` of a sign-in or client: never with its token.
pub fn repr(name: &str, fields: &[(&str, &str)]) -> String {
    let fields: Vec<String> = fields
        .iter()
        .map(|(key, value)| format!("{key}={value:?}"))
        .collect();
    format!("{name}({})", fields.join(", "))
}
