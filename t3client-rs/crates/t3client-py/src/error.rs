use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyValueError};
use pyo3::prelude::*;
use t3client::Error;

use crate::convert::Json;

create_exception!(
    t3client_rs,
    T3Error,
    PyException,
    "Base class of this package's errors."
);
create_exception!(
    t3client_rs,
    T3HttpError,
    T3Error,
    "The server answered with an unexpected HTTP status (`status`, `body`)."
);
create_exception!(
    t3client_rs,
    T3ConnectionError,
    T3Error,
    "The server could not be reached, or the connection failed or timed out."
);
create_exception!(
    t3client_rs,
    T3AuthError,
    T3Error,
    "Signing in failed, or the server no longer accepts the credential."
);
create_exception!(
    t3client_rs,
    T3ProtocolError,
    T3Error,
    "The server answered in a shape this client does not understand; usually it is newer."
);
create_exception!(
    t3client_rs,
    T3McpError,
    T3Error,
    "The server answered a request with a JSON-RPC error (`method`, `code`, `message`)."
);
create_exception!(
    t3client_rs,
    T3ToolError,
    T3Error,
    "A tool call was refused (`tool`, `code` such as `thread_not_found`, `message`)."
);
create_exception!(
    t3client_rs,
    T3RpcError,
    T3Error,
    "A native RPC failed (`tag`, `message`, `cause`)."
);
create_exception!(
    t3client_rs,
    StoreError,
    T3Error,
    "The credentials file cannot be read or written, or no saved environment matches."
);

/// Set attributes on an exception.
fn with_attributes(error: PyErr, set: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<()>) -> PyErr {
    Python::attach(|py| match set(error.value(py).as_any()) {
        Ok(()) => error,
        Err(failed) => failed,
    })
}

pub fn to_py(error: Error) -> PyErr {
    let text = error.to_string();
    match error {
        Error::Http { status, body, .. } => with_attributes(T3HttpError::new_err(text), |e| {
            e.setattr("status", status)?;
            e.setattr("body", body)
        }),
        Error::Connection { .. } => T3ConnectionError::new_err(text),
        Error::Auth(_) => T3AuthError::new_err(text),
        Error::Protocol(_) => T3ProtocolError::new_err(text),
        Error::Arguments { .. } => PyValueError::new_err(text),
        Error::Mcp {
            method,
            code,
            message,
        } => with_attributes(T3McpError::new_err(text), |e| {
            e.setattr("method", method)?;
            e.setattr("code", code)?;
            e.setattr("message", message)
        }),
        Error::Tool {
            tool,
            code,
            message,
        } => with_attributes(T3ToolError::new_err(text), |e| {
            e.setattr("tool", tool)?;
            e.setattr("code", code)?;
            e.setattr("message", message)
        }),
        Error::Rpc {
            tag,
            message,
            cause,
        } => with_attributes(T3RpcError::new_err(text), |e| {
            e.setattr("tag", tag)?;
            e.setattr("message", message)?;
            e.setattr("cause", Json(cause))
        }),
        Error::Store(_) => StoreError::new_err(text),
        _ => T3Error::new_err(text),
    }
}
