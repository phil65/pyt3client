//! Sign-in and the client for `/mcp`.

use pyo3::prelude::*;
use pyo3_async_runtimes::tokio::future_into_py;
use serde_json::{Map, Value};
use t3client::models::auth::{InteractionMode, McpAccess, RuntimeMode};
use t3client::secrecy::SecretString;
use t3client::{
    AnyTool, DEFAULT_CLIENT_NAME, DEFAULT_CLOSE_TIMEOUT, DEFAULT_TIMEOUT, PairOptions, T3Client,
    T3ClientBuilder, WaitOptions,
};

use crate::convert::{FromJson, Json, Literal, Seconds, object, repr};
use crate::credentials::PyT3Credentials;
use crate::error::to_py;

/// Sign in with a one-time pairing code.
#[pyfunction]
#[pyo3(signature = (base_url, pairing_code, *, access = Literal(McpAccess::Auto), client_name = DEFAULT_CLIENT_NAME.to_owned()))]
pub fn pair(
    py: Python<'_>,
    base_url: String,
    pairing_code: String,
    access: Literal<McpAccess>,
    client_name: String,
) -> PyResult<Bound<'_, PyAny>> {
    let options = PairOptions {
        access: access.0,
        client_name,
        ..PairOptions::default()
    };
    future_into_py(py, async move {
        t3client::pair_with(&base_url, &pairing_code, options)
            .await
            .map(PyT3Credentials)
            .map_err(to_py)
    })
}

/// Revoke an MCP token. False when the server cannot do that.
#[pyfunction]
#[pyo3(signature = (base_url, token, *, environment_id = None))]
pub fn revoke(
    py: Python<'_>,
    base_url: String,
    token: String,
    environment_id: Option<String>,
) -> PyResult<Bound<'_, PyAny>> {
    let token = SecretString::from(token);
    future_into_py(py, async move {
        t3client::revoke(&base_url, &token, environment_id.as_deref())
            .await
            .map_err(to_py)
    })
}

/// The environment's public descriptor (id, version, capability flags).
#[pyfunction]
pub fn fetch_descriptor(py: Python<'_>, base_url: String) -> PyResult<Bound<'_, PyAny>> {
    future_into_py(py, async move {
        t3client::fetch_descriptor(&base_url)
            .await
            .map(Json)
            .map_err(to_py)
    })
}

type ModeLimit = (Literal<RuntimeMode>, Literal<InteractionMode>);

/// Typed client for one environment, over its `/mcp` endpoint.
#[pyclass(name = "T3Client", module = "t3client_rs", frozen)]
pub struct PyT3Client(T3Client);

fn build(
    builder: T3ClientBuilder,
    mode_limit: Option<ModeLimit>,
    client_name: String,
    timeout: Seconds,
    close_timeout: Seconds,
) -> PyResult<PyT3Client> {
    let mut builder = builder
        .client_name(client_name)
        .timeout(timeout.0)
        .close_timeout(close_timeout.0);
    if let Some((runtime, interaction)) = mode_limit {
        builder = builder.mode_limit(runtime.0, interaction.0);
    }
    builder.build().map(PyT3Client).map_err(to_py)
}

#[pymethods]
impl PyT3Client {
    #[new]
    #[pyo3(signature = (
        base_url, token, *, environment_id = None, mode_limit = None, client_name = DEFAULT_CLIENT_NAME.to_owned(), timeout = Seconds(DEFAULT_TIMEOUT),
        close_timeout = Seconds(DEFAULT_CLOSE_TIMEOUT)
    ))]
    fn new(
        base_url: String,
        token: String,
        environment_id: Option<String>,
        mode_limit: Option<ModeLimit>,
        client_name: String,
        timeout: Seconds,
        close_timeout: Seconds,
    ) -> PyResult<Self> {
        let mut builder = T3Client::builder(base_url, token);
        if let Some(id) = environment_id {
            builder = builder.environment_id(id);
        }
        build(builder, mode_limit, client_name, timeout, close_timeout)
    }

    /// A client from the result of `pair`, which checks the environment before it sends the token.
    #[staticmethod]
    #[pyo3(signature = (credentials, *, mode_limit = None, client_name = DEFAULT_CLIENT_NAME.to_owned(), timeout = Seconds(DEFAULT_TIMEOUT), close_timeout = Seconds(DEFAULT_CLOSE_TIMEOUT)))]
    fn from_credentials(
        credentials: &PyT3Credentials,
        mode_limit: Option<ModeLimit>,
        client_name: String,
        timeout: Seconds,
        close_timeout: Seconds,
    ) -> PyResult<Self> {
        build(
            T3Client::builder_from(&credentials.0),
            mode_limit,
            client_name,
            timeout,
            close_timeout,
        )
    }

    #[getter]
    fn base_url(&self) -> &str {
        self.0.base_url()
    }

    /// `serverInfo` from the MCP handshake, once a request has been made.
    #[getter]
    fn server_info(&self) -> Option<Json<Map<String, Value>>> {
        self.0.server_info().map(Json)
    }

    /// Call a tool from `t3client_rs.tools` with its input; returns its output.
    #[pyo3(signature = (tool, params = None, *, timeout = None))]
    fn call<'py>(
        &self,
        py: Python<'py>,
        tool: &Bound<'py, PyAny>,
        params: Option<FromJson<Map<String, Value>>>,
        timeout: Option<Seconds>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let name: String = tool.getattr("name")?.extract()?;
        // A tool that a caller declares, newer than the models, goes unchecked.
        let known = AnyTool::find(&name);
        let arguments = Value::from(object(params));
        if let Some(tool) = known {
            tool.check_input(&arguments).map_err(to_py)?;
        }
        let client = self.0.clone();
        future_into_py(py, async move {
            let timeout = timeout.map(|Seconds(timeout)| timeout);
            let result = client
                .call_raw(&name, &arguments, timeout)
                .await
                .map_err(to_py)?;
            if let Some(tool) = known {
                tool.check_output(&result).map_err(to_py)?;
            }
            Ok(Json(result))
        })
    }

    /// Call any tool by name, unchecked; for tools newer than the models.
    #[pyo3(signature = (name, arguments = None, *, timeout = None))]
    fn call_raw<'py>(
        &self,
        py: Python<'py>,
        name: String,
        arguments: Option<FromJson<Map<String, Value>>>,
        timeout: Option<Seconds>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let (client, arguments) = (self.0.clone(), Value::from(object(arguments)));
        future_into_py(py, async move {
            let timeout = timeout.map(|Seconds(timeout)| timeout);
            client
                .call_raw(&name, &arguments, timeout)
                .await
                .map(Json)
                .map_err(to_py)
        })
    }

    /// Tools the server offers this credential, with their JSON Schemas.
    fn list_tools<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.0.clone();
        future_into_py(py, async move {
            client.list_tools().await.map(Json).map_err(to_py)
        })
    }

    /// The environment's public descriptor.
    fn descriptor<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.0.clone();
        future_into_py(py, async move {
            client.descriptor().await.map(Json).map_err(to_py)
        })
    }

    /// Wait until a thread's run ends, for longer than one HTTP request may stay idle.
    #[pyo3(signature = (
        thread_id, *, run_id = None, timeout = None, until_delegated_work_settled = false, until_output = false,
        environment_id = None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn wait_for_thread<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        run_id: Option<String>,
        timeout: Option<Seconds>,
        until_delegated_work_settled: bool,
        until_output: bool,
        environment_id: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let client = self.0.clone();
        let options = WaitOptions {
            run_id,
            timeout: timeout.map(|Seconds(timeout)| timeout),
            until_delegated_work_settled,
            until_output,
            environment_id,
        };
        future_into_py(py, async move {
            client
                .wait_for_thread(&thread_id, options)
                .await
                .map(Json)
                .map_err(to_py)
        })
    }

    /// End the MCP session on the server (best effort). A later call opens a new one.
    fn aclose<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self.0.clone();
        future_into_py(py, async move {
            client.close().await;
            Ok(())
        })
    }

    fn __aenter__<'py>(slf: Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let client = slf.clone().unbind();
        future_into_py(slf.py(), async move { Ok(client) })
    }

    #[pyo3(signature = (*_error))]
    fn __aexit__<'py>(
        &self,
        py: Python<'py>,
        _error: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.aclose(py)
    }

    fn __repr__(&self) -> String {
        repr("T3Client", &[("base_url", self.0.base_url())])
    }
}
