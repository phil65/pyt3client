//! Sign-ins and the file that keeps them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, FixedOffset, Utc};
use pyo3::prelude::*;
use t3client::credentials::{self, CredentialStore};
use t3client::models::auth::McpAccess;
use t3client::secrecy::ExposeSecret;
use t3client::{SignIn, T3Credentials, T3NativeCredentials};

use crate::convert::{Literal, repr};
use crate::error::to_py;

/// A sign-in for `/mcp`, from `pair`.
#[pyclass(name = "T3Credentials", module = "t3client_rs", frozen, from_py_object)]
#[derive(Clone)]
pub struct PyT3Credentials(pub T3Credentials);

#[pymethods]
impl PyT3Credentials {
    #[new]
    #[pyo3(signature = (*, base_url, environment_id, access_token, expires_at, scopes, access, client_id))]
    fn new(
        base_url: String,
        environment_id: String,
        access_token: String,
        expires_at: DateTime<FixedOffset>,
        scopes: Vec<String>,
        access: Literal<McpAccess>,
        client_id: String,
    ) -> Self {
        Self(T3Credentials {
            base_url,
            environment_id,
            access_token: access_token.into(),
            expires_at: expires_at.with_timezone(&Utc),
            scopes,
            access: access.0,
            client_id,
        })
    }

    #[getter]
    fn base_url(&self) -> &str {
        &self.0.base_url
    }

    #[getter]
    fn environment_id(&self) -> &str {
        &self.0.environment_id
    }

    #[getter]
    fn access_token(&self) -> &str {
        self.0.access_token.expose_secret()
    }

    #[getter]
    fn expires_at(&self) -> DateTime<Utc> {
        self.0.expires_at
    }

    #[getter]
    fn is_expired(&self) -> bool {
        self.0.is_expired()
    }

    #[getter]
    fn scopes(&self) -> Vec<String> {
        self.0.scopes.clone()
    }

    #[getter]
    fn access(&self) -> &str {
        self.0.access.as_str()
    }

    #[getter]
    fn client_id(&self) -> &str {
        &self.0.client_id
    }

    fn __repr__(&self) -> String {
        let T3Credentials {
            base_url,
            environment_id,
            access,
            ..
        } = &self.0;
        let fields = [
            ("base_url", base_url.as_str()),
            ("environment_id", environment_id),
            ("access", access.as_str()),
        ];
        repr("T3Credentials", &fields)
    }
}

/// A sign-in for the native surface, from `sign_in_native`.
#[pyclass(
    name = "T3NativeCredentials",
    module = "t3client_rs",
    frozen,
    from_py_object
)]
#[derive(Clone)]
pub struct PyT3NativeCredentials(pub T3NativeCredentials);

#[pymethods]
impl PyT3NativeCredentials {
    #[new]
    #[pyo3(signature = (*, base_url, access_token, expires_at, scopes, environment_id = None))]
    fn new(
        base_url: String,
        access_token: String,
        expires_at: DateTime<FixedOffset>,
        scopes: Vec<String>,
        environment_id: Option<String>,
    ) -> Self {
        Self(T3NativeCredentials {
            base_url,
            access_token: access_token.into(),
            expires_at: expires_at.with_timezone(&Utc),
            scopes,
            environment_id,
        })
    }

    #[getter]
    fn base_url(&self) -> &str {
        &self.0.base_url
    }

    #[getter]
    fn environment_id(&self) -> Option<&str> {
        self.0.environment_id.as_deref()
    }

    #[getter]
    fn access_token(&self) -> &str {
        self.0.access_token.expose_secret()
    }

    #[getter]
    fn expires_at(&self) -> DateTime<Utc> {
        self.0.expires_at
    }

    #[getter]
    fn is_expired(&self) -> bool {
        self.0.is_expired()
    }

    #[getter]
    fn scopes(&self) -> Vec<String> {
        self.0.scopes.clone()
    }

    fn __repr__(&self) -> String {
        repr("T3NativeCredentials", &[("base_url", &self.0.base_url)])
    }
}

/// Saved sign-ins, one per environment alias.
///
/// Without a path it is the file that `t3c` and pyt3client use. Its methods read and write it at
/// once: they block, for as long as another process holds its lock.
#[pyclass(name = "CredentialStore", module = "t3client_rs", frozen)]
pub struct PyCredentialStore(CredentialStore);

#[pymethods]
impl PyCredentialStore {
    #[new]
    #[pyo3(signature = (path = None))]
    fn new(path: Option<PathBuf>) -> PyResult<Self> {
        path.map_or_else(CredentialStore::shared, |path| {
            Ok(CredentialStore::at(path))
        })
        .map(Self)
        .map_err(to_py)
    }

    #[getter]
    fn path(&self) -> PathBuf {
        self.0.path().to_owned()
    }

    /// The saved MCP sign-ins by alias.
    fn load(&self, py: Python<'_>) -> PyResult<BTreeMap<String, PyT3Credentials>> {
        let saved = py.detach(|| self.0.load()).map_err(to_py)?;
        Ok(saved
            .into_iter()
            .map(|(alias, credentials)| (alias, PyT3Credentials(credentials)))
            .collect())
    }

    /// The saved native sign-ins by alias.
    fn load_native(&self, py: Python<'_>) -> PyResult<BTreeMap<String, PyT3NativeCredentials>> {
        let saved = py.detach(|| self.0.load_native()).map_err(to_py)?;
        Ok(saved
            .into_iter()
            .map(|(alias, credentials)| (alias, PyT3NativeCredentials(credentials)))
            .collect())
    }

    /// Replace all MCP sign-ins; native ones stay.
    fn save(
        &self,
        py: Python<'_>,
        environments: BTreeMap<String, PyT3Credentials>,
    ) -> PyResult<()> {
        let environments = environments
            .into_iter()
            .map(|(alias, credentials)| (alias, credentials.0))
            .collect();
        py.detach(|| self.0.save(&environments)).map_err(to_py)
    }

    /// Replace all native sign-ins; MCP ones stay.
    fn save_native(
        &self,
        py: Python<'_>,
        native: BTreeMap<String, PyT3NativeCredentials>,
    ) -> PyResult<()> {
        let native = native
            .into_iter()
            .map(|(alias, credentials)| (alias, credentials.0))
            .collect();
        py.detach(|| self.0.save_native(&native)).map_err(to_py)
    }

    /// Set one MCP sign-in, or forget it with `None`.
    fn update(
        &self,
        py: Python<'_>,
        alias: &str,
        credentials: Option<PyT3Credentials>,
    ) -> PyResult<()> {
        let credentials = credentials.map(|credentials| credentials.0);
        py.detach(|| self.0.update(alias, credentials.as_ref()))
            .map_err(to_py)
    }

    /// Set one native sign-in, or forget it with `None`.
    fn update_native(
        &self,
        py: Python<'_>,
        alias: &str,
        credentials: Option<PyT3NativeCredentials>,
    ) -> PyResult<()> {
        let credentials = credentials.map(|credentials| credentials.0);
        py.detach(|| self.0.update_native(alias, credentials.as_ref()))
            .map_err(to_py)
    }

    fn __repr__(&self) -> String {
        repr(
            "CredentialStore",
            &[("path", &self.0.path().to_string_lossy())],
        )
    }
}

/// The saved sign-in named `alias`, or the only one: `(alias, sign-in)`.
#[pyfunction]
#[pyo3(signature = (saved, alias = None))]
pub fn select_sign_in(
    saved: BTreeMap<String, Py<PyAny>>,
    alias: Option<&str>,
) -> PyResult<(String, Py<PyAny>)> {
    let (alias, _) = credentials::select(&saved, alias).map_err(to_py)?;
    let alias = alias.to_owned();
    let mut saved = saved;
    let chosen = saved.remove(&alias).expect("selected from here");
    Ok((alias, chosen))
}

/// An alias for an environment, from its label or else its address.
#[pyfunction]
pub fn default_alias(label: &str, base_url: &str) -> String {
    credentials::default_alias(label, base_url)
}
