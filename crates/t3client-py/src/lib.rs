//! Async Python bindings for `t3client`.
//!
//! Only what behaves or holds a secret is a class here: clients, subscriptions, sign-ins, errors.
//! Data crosses as plain JSON values, which the package types with `TypedDict`s.

mod client;
mod convert;
mod credentials;
mod error;
mod native;

use pyo3::prelude::*;

/// Python module `t3client_rs._t3client_rs`.
#[pymodule]
mod _t3client_rs {
    use pyo3::prelude::*;

    #[pymodule_export]
    use crate::client::{PyT3Client, fetch_descriptor, pair, revoke};
    #[pymodule_export]
    use crate::credentials::{
        PyCredentialStore, PyT3Credentials, PyT3NativeCredentials, default_alias, select_sign_in,
    };
    #[pymodule_export]
    use crate::error::{
        StoreError, T3AuthError, T3ConnectionError, T3Error, T3HttpError, T3McpError,
        T3ProtocolError, T3RpcError, T3ToolError,
    };
    #[pymodule_export]
    use crate::native::{
        PySubscription, PyT3NativeClient, run_of, runtime_request_of, sign_in_native, turn_item_of,
    };

    #[pymodule_init]
    fn init(module: &Bound<'_, PyModule>) -> PyResult<()> {
        module.add("__version__", env!("CARGO_PKG_VERSION"))
    }
}
