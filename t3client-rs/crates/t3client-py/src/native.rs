//! Sign-in and client for the native surface (WebSocket RPC).

use std::sync::{Arc, Mutex, PoisonError};

use futures_util::stream::{BoxStream, Stream, StreamExt};
use pyo3::exceptions::{PyRuntimeError, PyStopAsyncIteration};
use pyo3::prelude::*;
use pyo3::types::PyEllipsis;
use pyo3_async_runtimes::tokio::future_into_py;
use serde::Serialize;
use serde_json::{Map, Value, json};
use t3client::models::auth::{InteractionMode, McpAccess, RuntimeMode};
use t3client::models::tools::ModelSelection;
use t3client::native::{
    Actor, ApprovalDecision, CreateThread, CreationSource, DomainEvent, LinkEnvironment,
    NativeOptions, NativeSignInOptions, RequestResponse, Resume, SendMessage, T3NativeClient,
    ThreadGroup, sign_in_native_with,
};
use t3client::secrecy::SecretString;
use t3client::{DEFAULT_CLIENT_NAME, Result};
use tokio::sync::watch;

use crate::convert::{FromJson, Json, Literal, object, repr};
use crate::credentials::PyT3NativeCredentials;
use crate::error::to_py;

/// Exchange a one-time pairing token for a native bearer.
#[pyfunction]
#[pyo3(signature = (base_url, pairing_token, *, label = DEFAULT_CLIENT_NAME.to_owned(), scopes = None))]
pub fn sign_in_native(
    py: Python<'_>,
    base_url: String,
    pairing_token: String,
    label: String,
    scopes: Option<Vec<String>>,
) -> PyResult<Bound<'_, PyAny>> {
    let options = NativeSignInOptions {
        label,
        scopes: scopes.unwrap_or_default(),
        ..NativeSignInOptions::default()
    };
    future_into_py(py, async move {
        sign_in_native_with(&base_url, &pairing_token, options)
            .await
            .map(PyT3NativeCredentials)
            .map_err(to_py)
    })
}

fn payload_of<T>(
    event: FromJson<DomainEvent>,
    read: impl FnOnce(&DomainEvent) -> Result<Option<T>>,
) -> PyResult<Option<Json<T>>> {
    Ok(read(&event.0).map_err(to_py)?.map(Json))
}

/// The item of a `turn-item.updated` event, else None.
#[pyfunction]
pub fn turn_item_of(event: FromJson<DomainEvent>) -> PyResult<Option<Json<impl Serialize>>> {
    payload_of(event, DomainEvent::turn_item)
}

/// The run of a `run.created` or `run.updated` event, else None.
#[pyfunction]
pub fn run_of(event: FromJson<DomainEvent>) -> PyResult<Option<Json<impl Serialize>>> {
    payload_of(event, DomainEvent::run)
}

/// The request of a `runtime-request.updated` event, else None.
#[pyfunction]
pub fn runtime_request_of(event: FromJson<DomainEvent>) -> PyResult<Option<Json<impl Serialize>>> {
    payload_of(event, DomainEvent::runtime_request)
}

/// The group a thread has to be in for `set_thread_group`; `...` for any.
pub enum Expected {
    Any,
    Group(Option<ThreadGroup>),
}

impl FromPyObject<'_, '_> for Expected {
    type Error = PyErr;

    fn extract(value: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        if value.is_instance_of::<PyEllipsis>() {
            return Ok(Self::Any);
        }
        value
            .extract::<Option<FromJson<ThreadGroup>>>()
            .map(|group| Self::Group(group.map(|group| group.0)))
    }
}

/// One socket to an environment's native RPC; `async with` opens it.
#[pyclass(name = "T3NativeClient", module = "t3client_rs", frozen)]
pub struct PyT3NativeClient {
    base_url: String,
    access_token: SecretString,
    environment_id: Option<String>,
    connected: Arc<Mutex<Option<T3NativeClient>>>,
}

impl PyT3NativeClient {
    fn client(&self) -> PyResult<T3NativeClient> {
        let connected = self
            .connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        connected.ok_or_else(|| {
            PyRuntimeError::new_err("not connected: use `async with T3NativeClient(...)`")
        })
    }

    /// The awaitable for `request`, which answers with JSON.
    fn run<'py, T: Serialize + Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
        &self,
        py: Python<'py>,
        request: impl FnOnce(T3NativeClient) -> F,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = request(self.client()?);
        future_into_py(py, async move { request.await.map(Json).map_err(to_py) })
    }
}

#[pymethods]
#[allow(clippy::too_many_arguments)]
impl PyT3NativeClient {
    #[new]
    #[pyo3(signature = (base_url, access_token, *, environment_id = None))]
    fn new(base_url: String, access_token: String, environment_id: Option<String>) -> Self {
        Self {
            base_url,
            access_token: access_token.into(),
            environment_id,
            connected: Arc::default(),
        }
    }

    #[staticmethod]
    fn from_credentials(credentials: &PyT3NativeCredentials) -> Self {
        let credentials = credentials.0.clone();
        Self {
            base_url: credentials.base_url,
            access_token: credentials.access_token,
            environment_id: credentials.environment_id,
            connected: Arc::default(),
        }
    }

    #[getter]
    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn __aenter__<'py>(slf: Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let client = slf.get();
        if client.client().is_ok() {
            return Err(PyRuntimeError::new_err("already connected"));
        }
        let options = NativeOptions {
            environment_id: client.environment_id.clone(),
            ..NativeOptions::default()
        };
        let (base_url, token) = (client.base_url.clone(), client.access_token.clone());
        let (connected, entered) = (Arc::clone(&client.connected), slf.clone().unbind());
        future_into_py(slf.py(), async move {
            let client = T3NativeClient::connect_with(&base_url, &token, options)
                .await
                .map_err(to_py)?;
            *connected.lock().unwrap_or_else(PoisonError::into_inner) = Some(client);
            Ok(entered)
        })
    }

    #[pyo3(signature = (*_error))]
    fn __aexit__<'py>(
        &self,
        py: Python<'py>,
        _error: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.aclose(py)
    }

    /// Close the socket; open requests and subscriptions fail.
    fn aclose<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let client = self
            .connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        future_into_py(py, async move {
            if let Some(client) = client {
                client.close().await;
            }
            Ok(())
        })
    }

    /// Workspace shell snapshot (projects and threads), then live updates.
    #[pyo3(signature = (*, after_sequence = None, event_log_id = None, completion_marker = false))]
    fn subscribe_shell(
        &self,
        after_sequence: Option<i64>,
        event_log_id: Option<String>,
        completion_marker: bool,
    ) -> PyResult<PySubscription> {
        let resume = Resume {
            after_sequence,
            event_log_id,
            completion_marker,
        };
        self.client()?
            .subscribe_shell(&resume)
            .map(PySubscription::new)
            .map_err(to_py)
    }

    /// The thread's snapshot, then its events as they happen.
    #[pyo3(signature = (thread_id, *, after_sequence = None, event_log_id = None, completion_marker = false))]
    fn subscribe_thread(
        &self,
        thread_id: &str,
        after_sequence: Option<i64>,
        event_log_id: Option<String>,
        completion_marker: bool,
    ) -> PyResult<PySubscription> {
        let resume = Resume {
            after_sequence,
            event_log_id,
            completion_marker,
        };
        self.client()?
            .subscribe_thread(thread_id, &resume)
            .map(PySubscription::new)
            .map_err(to_py)
    }

    /// Call an RPC method that has no wrapper here.
    #[pyo3(signature = (method, payload = None))]
    fn call_raw<'py>(
        &self,
        py: Python<'py>,
        method: String,
        payload: Option<FromJson<Map<String, Value>>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let payload = Value::from(object(payload));
        self.run(
            py,
            |t3| async move { t3.socket().call(&method, &payload).await },
        )
    }

    /// Subscribe to a streaming RPC method that has no wrapper here.
    #[pyo3(signature = (method, payload = None))]
    fn subscribe_raw(
        &self,
        method: &str,
        payload: Option<FromJson<Map<String, Value>>>,
    ) -> PyResult<PySubscription> {
        let stream = self
            .client()?
            .socket()
            .stream(method, &object(payload).into());
        stream.map(PySubscription::new).map_err(to_py)
    }

    /// Server configuration (providers, models, capabilities).
    fn get_server_config<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move { t3.get_server_config().await })
    }

    /// Run an orchestration command; returns its event sequence.
    fn dispatch<'py>(
        &self,
        py: Python<'py>,
        command: FromJson<Map<String, Value>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move { t3.dispatch(command.0).await })
    }

    /// Dispatch a user message to a thread.
    #[pyo3(signature = (
        thread_id, text, *, dispatch_mode = None, model_selection = None, created_by = Literal(Actor::User),
        creation_source = Literal(CreationSource::Web)
    ))]
    fn send_message<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        text: String,
        dispatch_mode: Option<FromJson<Map<String, Value>>>,
        model_selection: Option<FromJson<ModelSelection>>,
        created_by: Literal<Actor>,
        creation_source: Literal<CreationSource>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let message = SendMessage {
            dispatch_mode: dispatch_mode.map(|mode| mode.0.into()),
            model_selection: model_selection.map(|selection| selection.0),
            created_by: created_by.0,
            creation_source: creation_source.0,
            ..SendMessage::new(thread_id, text)
        };
        self.run(py, |t3| async move { t3.send_message(message).await })
    }

    /// Stop the active run on a thread.
    #[pyo3(signature = (thread_id, *, reason = None))]
    fn stop_thread<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        reason: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move {
            t3.stop_thread(&thread_id, reason.as_deref()).await
        })
    }

    /// Record that the user viewed a thread.
    #[pyo3(signature = (thread_id, *, opened = true))]
    fn visit_thread<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        opened: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(
            py,
            |t3| async move { t3.visit_thread(&thread_id, opened).await },
        )
    }

    /// Create a new thread; returns its id and the event sequence.
    #[pyo3(signature = (
        project_id, title, *, model_selection, runtime_mode = Literal(RuntimeMode::ApprovalRequired),
        interaction_mode = Literal(InteractionMode::Default), thread_id = None, branch = None, worktree_path = None,
        tool_overrides = None, group = None, created_by = Literal(Actor::User),
        creation_source = Literal(CreationSource::Web)
    ))]
    fn create_thread<'py>(
        &self,
        py: Python<'py>,
        project_id: String,
        title: String,
        model_selection: FromJson<ModelSelection>,
        runtime_mode: Literal<RuntimeMode>,
        interaction_mode: Literal<InteractionMode>,
        thread_id: Option<String>,
        branch: Option<String>,
        worktree_path: Option<String>,
        tool_overrides: Option<FromJson<Map<String, Value>>>,
        group: Option<FromJson<ThreadGroup>>,
        created_by: Literal<Actor>,
        creation_source: Literal<CreationSource>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = CreateThread {
            runtime_mode: runtime_mode.0,
            interaction_mode: interaction_mode.0,
            thread_id,
            branch,
            worktree_path,
            tool_overrides: tool_overrides.map(|overrides| overrides.0),
            group: group.map(|group| group.0),
            created_by: created_by.0,
            creation_source: creation_source.0,
            ..CreateThread::new(project_id, title, model_selection.0)
        };
        let client = self.client()?;
        // A tuple, which JSON does not have.
        future_into_py(py, async move {
            client.create_thread(thread).await.map_err(to_py)
        })
    }

    /// Put a thread in `group`, or take it out with None.
    #[pyo3(signature = (thread_id, group, *, expected_group = Expected::Any))]
    fn set_thread_group<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        group: Option<FromJson<ThreadGroup>>,
        expected_group: Expected,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move {
            let group = group.map(|group| group.0);
            let expected = match &expected_group {
                Expected::Any => None,
                Expected::Group(group) => Some(group.as_ref()),
            };
            t3.set_thread_group(&thread_id, group.as_ref(), expected)
                .await
        })
    }

    /// The unexpired linked environments' ids and names.
    fn linked_environments<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move { t3.linked_environments().await })
    }

    /// The links with addresses, access and health.
    fn list_links<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move { t3.list_links().await })
    }

    /// Link this environment to another machine, so threads can move and run there.
    #[pyo3(signature = (
        url, pairing_code, *, access = Literal(McpAccess::ApprovalRequired), alternate_urls = None,
        expected_environment_id = None, expected_label = None
    ))]
    fn link_environment<'py>(
        &self,
        py: Python<'py>,
        url: String,
        pairing_code: String,
        access: Literal<McpAccess>,
        alternate_urls: Option<Vec<String>>,
        expected_environment_id: Option<String>,
        expected_label: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let peer = LinkEnvironment {
            access: access.0,
            alternate_urls: alternate_urls.unwrap_or_default(),
            expected_environment_id,
            expected_label,
            ..LinkEnvironment::new(url, pairing_code)
        };
        self.run(py, |t3| async move { t3.link_environment(peer).await })
    }

    /// Remove the link to an environment.
    fn unlink_environment<'py>(
        &self,
        py: Python<'py>,
        environment_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move {
            t3.unlink_environment(&environment_id).await
        })
    }

    /// The machines a thread can move to.
    fn handoff_options<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move { t3.handoff_options(&thread_id).await })
    }

    /// Move an idle thread, with its conversation and code, to a linked machine.
    #[pyo3(signature = (thread_id, environment_id, *, project_id = None, turn_item_id = None))]
    fn start_handoff<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        environment_id: String,
        project_id: Option<String>,
        turn_item_id: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move {
            t3.start_handoff(
                &thread_id,
                &environment_id,
                project_id.as_deref(),
                turn_item_id.as_deref(),
            )
            .await
        })
    }

    /// Cancel a waiting move, clear a failed one, or decline a request.
    #[pyo3(signature = (thread_id, *, turn_item_id = None, handoff_id = None))]
    fn cancel_handoff<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        turn_item_id: Option<String>,
        handoff_id: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move {
            t3.cancel_handoff(&thread_id, turn_item_id.as_deref(), handoff_id.as_deref())
                .await
        })
    }

    /// Make a thread moved here over a limited link an ordinary thread.
    fn adopt_handoff<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.run(py, |t3| async move { t3.adopt_handoff(&thread_id).await })
    }

    /// Answer an approval (`decision`) or a question (`answers`) a thread waits on.
    #[pyo3(signature = (thread_id, request_id, *, decision = None, answers = None, feedback = None))]
    fn respond_to_request<'py>(
        &self,
        py: Python<'py>,
        thread_id: String,
        request_id: String,
        decision: Option<Literal<ApprovalDecision>>,
        answers: Option<FromJson<Map<String, Value>>>,
        feedback: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let response = RequestResponse {
            decision: decision.map(|decision| decision.0),
            answers: answers.map(|answers| answers.0),
            feedback,
        };
        self.run(py, |t3| async move {
            t3.respond_to_request(&thread_id, &request_id, response)
                .await
        })
    }

    fn __repr__(&self) -> String {
        repr("T3NativeClient", &[("base_url", &self.base_url)])
    }
}

/// Async iterator over the items of a subscription; closing or dropping it ends it on the server.
#[pyclass(name = "Subscription", module = "t3client_rs", frozen, generic)]
pub struct PySubscription {
    items: Arc<tokio::sync::Mutex<Option<BoxStream<'static, Result<Value>>>>>,
    closed: Arc<watch::Sender<bool>>,
}

impl PySubscription {
    fn new<T: Serialize>(items: impl Stream<Item = Result<T>> + Send + 'static) -> Self {
        let items = items.map(|item| item.map(|item| json!(item))).boxed();
        Self {
            items: Arc::new(tokio::sync::Mutex::new(Some(items))),
            closed: Arc::default(),
        }
    }
}

#[pymethods]
impl PySubscription {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let (items, closed) = (Arc::clone(&self.items), Arc::clone(&self.closed));
        future_into_py(py, async move {
            let mut items = items.lock().await;
            let mut is_closed = closed.subscribe();
            let next = async { items.as_mut()?.next().await };
            let item = tokio::select! {
                item = next => item,
                _ = is_closed.wait_for(|closed| *closed) => None,
            };
            match item {
                Some(Ok(item)) => Ok(Json(item)),
                Some(Err(error)) => {
                    *items = None;
                    Err(to_py(error))
                }
                None => {
                    *items = None;
                    Err(PyStopAsyncIteration::new_err(()))
                }
            }
        })
    }

    /// End the subscription; an iteration that waits for an item ends too.
    fn aclose<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.closed.send_replace(true);
        let items = Arc::clone(&self.items);
        future_into_py(py, async move {
            *items.lock().await = None;
            Ok(())
        })
    }

    fn __aenter__<'py>(slf: Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let subscription = slf.clone().unbind();
        future_into_py(slf.py(), async move { Ok(subscription) })
    }

    #[pyo3(signature = (*_error))]
    fn __aexit__<'py>(
        &self,
        py: Python<'py>,
        _error: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.aclose(py)
    }
}
