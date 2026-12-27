//! Output, input and runners shared by the commands.

use std::io::{ErrorKind, Read, Write};
use std::time::Duration;

use clap::Args;
use clap::builder::{PossibleValuesParser, TypedValueParser};
use serde::Serialize;
use serde_json::{Map, Value, json};
use t3client::credentials::{self, CredentialStore};
use t3client::models::StringOrBool;
use t3client::models::tools::{
    ModelSelection, PROJECT_LIST, ProjectListInput, ProjectListOutputProjectsItem,
    ProviderOptionSelection, THREAD_READ, ThreadReadInput, ThreadReadInputView, ThreadReadOutput,
    ThreadReadOutputItemsItem, ThreadStatus,
};
use t3client::native::T3NativeClient;
use t3client::{Error, SignIn, T3Client, ThreadWaitResult, WaitOptions, failure_code};

pub const EXIT_OK: u8 = 0;
pub const EXIT_FAILED: u8 = 1;
pub const EXIT_WAITING: u8 = 2;
pub const EXIT_TIMEOUT: u8 = 3;
pub const EXIT_INTERRUPTED: u8 = 130;

const LOGIN_HINT: &str = "Run `t3c login <url> <pairing-code>` again.";
const LOGIN_NATIVE_HINT: &str = "Run `t3c login-native <url> <pairing-token>` first.";

/// Older T3 servers paged `t3_thread_read` from the oldest item for outside clients; passing the
/// largest JS safe integer as `beforePosition` asks for the newest page on all versions.
const NEWEST_POSITION: i64 = 9_007_199_254_740_991;

const READ_ITEM_MAX_CHARS: i64 = 20_000;

/// Exit code of a command, or why it could not do its job (exit 1).
pub type Outcome = Result<u8, Failure>;

/// An error as the user sees it.
#[derive(Debug)]
pub struct Failure {
    message: String,
    hint: Option<String>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn print(&self) {
        note(&format!("error: {}", self.message));
        if let Some(hint) = &self.hint {
            note(&format!("hint: {hint}"));
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::Tool { code, message, .. } => {
                let is_denied = code == failure_code::CAPABILITY_DENIED;
                let failure = Self::new(format!("{code}: {message}"));
                if is_denied {
                    failure.with_hint(LOGIN_HINT)
                } else {
                    failure
                }
            }
            Error::Arguments { message, .. } => Self::new(format!("invalid value: {message}")),
            Error::Auth(message) => Self::new(format!("auth: {message}")).with_hint(LOGIN_HINT),
            Error::Mcp { message, .. } => Self::new(format!("request: {message}")),
            Error::Http { .. } => Self::new(format!("http: {error}")),
            Error::Protocol(message) => Self::new(format!("protocol: {message}")),
            Error::Rpc { .. } => Self::new(format!("rpc: {error}")),
            other => Self::new(other.to_string()),
        }
    }
}

// --- Output ---

/// Write text to stdout. A reader that went away (`t3c threads | head`) ends the program quietly.
pub fn write_out(text: &str) {
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        let code = if error.kind() == ErrorKind::BrokenPipe {
            EXIT_OK
        } else {
            EXIT_FAILED
        };
        std::process::exit(code.into());
    }
}

/// Print a line to stdout.
macro_rules! say {
    ($($argument:tt)*) => { $crate::common::write_out(&(format!($($argument)*) + "\n")) };
}
pub(crate) use say;

/// Print a line to stderr.
pub fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

pub fn say_json(value: &impl Serialize) {
    say!(
        "{}",
        serde_json::to_string_pretty(value).expect("results are JSON")
    );
}

#[derive(Args, Clone, Copy)]
pub struct Output {
    /// Print JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

/// `value` as a tab-separated cell.
pub fn or_dash(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

/// ` (draft)` and the like: `text` if `condition`.
pub fn when(condition: bool, text: &str) -> &str {
    if condition { text } else { "" }
}

// --- Arguments ---

/// The literals of one of the tools' enums as choices.
pub fn literal<T>(values: &'static [&'static str]) -> impl TypedValueParser<Value = T>
where
    T: for<'a> From<&'a str> + Clone + Send + Sync + 'static,
{
    PossibleValuesParser::new(values).map(|value| T::from(&value))
}

/// Seconds, with fractions.
pub fn seconds(text: &str) -> Result<Duration, String> {
    let seconds: f64 = text
        .parse()
        .map_err(|_| format!("{text:?} is not a number of seconds"))?;
    Duration::try_from_secs_f64(seconds).map_err(|error| error.to_string())
}

/// A pair of flags such as `--pin/--unpin`: neither, or which.
pub fn toggle(on: bool, off: bool) -> Option<bool> {
    (on || off).then_some(on)
}

/// `Some(true)` for a set flag; a flag that is not set is not sent.
pub fn set(flag: bool) -> Option<bool> {
    flag.then_some(true)
}

/// A list option that was not used is not sent.
pub fn some_items<T>(items: Vec<T>) -> Option<Vec<T>> {
    Some(items).filter(|items| !items.is_empty())
}

fn read_stdin() -> Result<String, Failure> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| Failure::new(format!("cannot read stdin: {error}")))?;
    Ok(text)
}

/// The message argument, or stdin when it is `-`.
pub fn read_message(message: String) -> Result<String, Failure> {
    let text = if message == "-" {
        read_stdin()?
    } else {
        message
    };
    if text.trim().is_empty() {
        return Err(Failure::new("the message is empty"));
    }
    Ok(text)
}

/// Parse inline JSON, `-` (stdin), or `@path/to/file.json`.
pub fn read_json(raw: &str, label: &str) -> Result<Value, Failure> {
    let source = if raw == "-" {
        read_stdin()?
    } else if let Some(path) = raw.strip_prefix('@') {
        std::fs::read_to_string(path)
            .map_err(|error| Failure::new(format!("cannot read {label} from {path}: {error}")))?
    } else {
        raw.to_owned()
    };
    serde_json::from_str(&source).map_err(|error| Failure::new(format!("invalid {label}: {error}")))
}

pub fn read_json_object(raw: &str, label: &str) -> Result<Map<String, Value>, Failure> {
    match read_json(raw, label)? {
        Value::Object(object) => Ok(object),
        _ => Err(Failure::new(format!("{label} must be a JSON object"))),
    }
}

fn parse_option(raw: &str) -> Result<ProviderOptionSelection, String> {
    match raw.split_once('=') {
        Some((id, value)) if !id.trim().is_empty() => {
            let value = value.trim();
            let value = match value.to_lowercase().as_str() {
                "true" => StringOrBool::Bool(true),
                "false" => StringOrBool::Bool(false),
                _ => StringOrBool::String(value.to_owned()),
            };
            Ok(ProviderOptionSelection::new(id.trim(), value))
        }
        _ => Err(format!("--option takes id=value, got '{raw}'")),
    }
}

/// `--provider`, `--model` and `--option`, which belong together.
#[derive(Args)]
pub struct ModelArgs {
    /// Provider instance id (see `t3c models`).
    #[arg(long, requires = "model")]
    pub provider: Option<String>,
    /// Model slug of that provider.
    #[arg(long, requires = "provider")]
    pub model: Option<String>,
    /// Model option id=value (repeatable).
    #[arg(long = "option", requires = "provider", value_name = "ID=VALUE", value_parser = parse_option)]
    pub options: Vec<ProviderOptionSelection>,
}

impl ModelArgs {
    pub fn selection(self) -> Option<ModelSelection> {
        let selection = ModelSelection::new(self.provider?, self.model?);
        Some(ModelSelection {
            options: some_items(self.options),
            ..selection
        })
    }
}

// --- Environments ---

pub struct Context {
    /// `--env`, `T3C_ENV` or `PYT3_ENV`.
    pub alias: Option<String>,
}

impl Context {
    pub fn new(alias: Option<String>) -> Self {
        let variable = |name| std::env::var(name).ok().filter(|alias| !alias.is_empty());
        Self {
            alias: alias
                .or_else(|| variable("T3C_ENV"))
                .or_else(|| variable("PYT3_ENV")),
        }
    }

    /// A client for the selected environment's `/mcp`.
    pub fn mcp(&self) -> Result<T3Client, Failure> {
        let saved = CredentialStore::shared()?.load()?;
        let (alias, credentials) = credentials::select(&saved, self.alias.as_deref())?;
        if credentials.is_expired() {
            let day = credentials.expires_at.format("%Y-%m-%d");
            return Err(
                Failure::new(format!("the sign-in for '{alias}' expired on {day}"))
                    .with_hint(LOGIN_HINT),
            );
        }
        Ok(T3Client::builder_from(credentials)
            .client_name("t3c")
            .build()?)
    }

    /// Run `operation` against the selected environment's `/mcp`.
    pub async fn run_mcp(&self, operation: impl AsyncFnOnce(&T3Client) -> Outcome) -> Outcome {
        let t3 = self.mcp()?;
        let outcome = operation(&t3).await;
        t3.close().await;
        outcome
    }

    async fn native(&self) -> Result<T3NativeClient, Failure> {
        let saved = CredentialStore::shared()?.load_native()?;
        if saved.is_empty() {
            return Err(Failure::new("No native sign-in saved.").with_hint(LOGIN_NATIVE_HINT));
        }
        let names = saved
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let (alias, credentials) = match &self.alias {
            Some(alias) => saved.get_key_value(alias).ok_or_else(|| {
                Failure::new(format!(
                    "No native sign-in for '{alias}'. Saved native sign-ins: {names}"
                ))
                .with_hint(LOGIN_NATIVE_HINT)
            })?,
            None if saved.len() == 1 => saved.iter().next().expect("one sign-in"),
            None => {
                return Err(Failure::new(format!(
                    "Several native sign-ins are saved; choose one with --env or T3C_ENV: {names}"
                )));
            }
        };
        if credentials.is_expired() {
            let day = credentials.expires_at.format("%Y-%m-%d");
            let message = format!("the native sign-in for '{alias}' expired on {day}");
            return Err(Failure::new(message).with_hint(LOGIN_NATIVE_HINT));
        }
        T3NativeClient::connect(credentials)
            .await
            .map_err(|error| match error {
                Error::Auth(message) => {
                    Failure::new(format!("auth: {message}")).with_hint(LOGIN_NATIVE_HINT)
                }
                other => other.into(),
            })
    }

    /// Run `operation` against the selected environment's native WebSocket RPC. Ctrl-C ends it
    /// with `on_interrupt`.
    pub async fn run_native(
        &self,
        on_interrupt: impl FnOnce() -> u8,
        operation: impl AsyncFnOnce(&T3NativeClient) -> Outcome,
    ) -> Outcome {
        let work = async {
            let t3 = self.native().await?;
            let outcome = operation(&t3).await;
            t3.close().await;
            outcome
        };
        tokio::select! {
            outcome = work => outcome,
            _ = tokio::signal::ctrl_c() => Ok(on_interrupt()),
        }
    }
}

/// Ctrl-C ends most native commands like a signal would.
pub fn interrupted() -> u8 {
    EXIT_INTERRUPTED
}

// --- Projects ---

pub async fn all_projects(t3: &T3Client) -> Result<Vec<ProjectListOutputProjectsItem>, Failure> {
    let mut projects = Vec::new();
    let mut params = ProjectListInput {
        limit: Some(100),
        ..ProjectListInput::default()
    };
    loop {
        let page = t3.call(&PROJECT_LIST, &params).await?;
        projects.extend(page.projects);
        if page.next_cursor.is_none() {
            return Ok(projects);
        }
        params = ProjectListInput {
            cursor: page.next_cursor,
            ..ProjectListInput::default()
        };
    }
}

/// An absolute path on the server's machine, POSIX or Windows by its form, whatever this machine
/// runs.
#[derive(Debug, PartialEq)]
struct ServerPath {
    is_windows: bool,
    /// Drive or share, then the folders; `.` and `..` resolved.
    parts: Vec<String>,
}

impl ServerPath {
    /// `None` for a relative path. `/srv/app` is POSIX; `C:\src\app` and `\\host\share` are Windows
    /// paths, whose case does not matter.
    fn parse(text: &str) -> Option<Self> {
        let (is_windows, root, rest) = if let Some(rest) = text.strip_prefix('/') {
            (false, Vec::new(), rest.to_owned())
        } else {
            let text = text.replace('/', "\\").to_lowercase();
            if let Some(share) = text.strip_prefix("\\\\") {
                let mut parts = share.splitn(3, '\\');
                let root = vec![parts.next()?.to_owned(), parts.next()?.to_owned()];
                (true, root, parts.next().unwrap_or_default().to_owned())
            } else {
                let (drive, rest) = text.split_once(":\\")?;
                let is_drive = drive.len() == 1 && drive.chars().all(|c| c.is_ascii_alphabetic());
                (
                    true,
                    vec![is_drive.then(|| drive.to_owned())?],
                    rest.to_owned(),
                )
            }
        };
        let fixed = root.len();
        let mut parts = root;
        for part in rest.split(if is_windows { '\\' } else { '/' }) {
            match part {
                "" | "." => {}
                ".." if parts.len() > fixed => drop(parts.pop()),
                ".." => {}
                part => parts.push(part.to_owned()),
            }
        }
        Some(Self { is_windows, parts })
    }

    fn contains(&self, other: &Self) -> bool {
        self.is_windows == other.is_windows && other.parts.starts_with(&self.parts)
    }
}

/// A project id, or the project a path belongs to.
///
/// Absolute paths are paths on the server and are compared as given (after resolving `..`).
/// Relative ones are accepted only when path-like (`.`, `/` or `\`) or existing locally, so an
/// unknown or mistyped project id never silently resolves to the current directory's project.
///
/// With `exact_root` (destructive commands such as `project delete`), a path must be the project's
/// workspace root rather than any folder inside it.
pub async fn resolve_project(
    t3: &T3Client,
    reference: &str,
    exact_root: bool,
) -> Result<String, Failure> {
    let projects = all_projects(t3).await?;
    if projects.iter().any(|project| project.id == reference) {
        return Ok(reference.to_owned());
    }
    let mut shown = reference.to_owned();
    let path = if let Some(path) = ServerPath::parse(reference) {
        path
    } else {
        let is_path_like = reference.starts_with('.')
            || reference.contains(['/', '\\'])
            || std::path::Path::new(reference).exists();
        if !is_path_like {
            return Err(Failure::new(format!("no project with id '{reference}'")));
        }
        // Not canonical: symlinks stay as they are.
        let absolute = std::path::absolute(reference)
            .map_err(|error| Failure::new(format!("cannot resolve {reference}: {error}")))?;
        shown = absolute.display().to_string();
        ServerPath::parse(&shown)
            .ok_or_else(|| Failure::new(format!("{shown} is no absolute path")))?
    };
    projects
        .into_iter()
        .filter(|project| {
            ServerPath::parse(&project.workspace_root).is_some_and(|root| {
                if exact_root {
                    root == path
                } else {
                    root.contains(&path)
                }
            })
        })
        .max_by_key(|project| project.workspace_root.len())
        .map(|project| project.id)
        .ok_or_else(|| {
            let relation = if exact_root {
                "workspace root"
            } else {
                "containing"
            };
            Failure::new(format!(
                "no project with id '{reference}' or {relation} {shown}"
            ))
        })
}

/// [`resolve_project`] for an optional `--project`.
pub async fn resolve_optional(
    t3: &T3Client,
    reference: Option<&str>,
) -> Result<Option<String>, Failure> {
    match reference {
        Some(reference) => resolve_project(t3, reference, false).await.map(Some),
        None => Ok(None),
    }
}

// --- Threads ---

/// Follow `next_text_offset` until a truncated item's full text has been read.
async fn read_full_text(
    t3: &T3Client,
    thread_id: &str,
    item: &mut ThreadReadOutputItemsItem,
) -> Result<(), Failure> {
    let Some(mut offset) = item
        .next_text_offset
        .filter(|_| item.text_truncated == Some(true))
    else {
        return Ok(());
    };
    let mut text = item.text.take().unwrap_or_default();
    loop {
        let params = ThreadReadInput {
            item_id: Some(item.item_id.clone()),
            text_offset: Some(offset),
            run_limit: Some(1),
            max_chars_per_item: Some(READ_ITEM_MAX_CHARS),
            ..ThreadReadInput::new(thread_id)
        };
        let page = t3.call(&THREAD_READ, &params).await?;
        let Some(chunk) = page
            .items
            .into_iter()
            .find(|candidate| candidate.item_id == item.item_id)
        else {
            // Gone meanwhile: what was read stays marked as truncated.
            item.text = Some(text);
            return Ok(());
        };
        text += chunk.text.as_deref().unwrap_or_default();
        match chunk.next_text_offset {
            Some(next) if chunk.text_truncated == Some(true) && next > offset => offset = next,
            _ => break,
        }
    }
    item.text = Some(text);
    item.text_truncated = Some(false);
    item.next_text_offset = None;
    Ok(())
}

async fn read_page(
    t3: &T3Client,
    thread_id: &str,
    limit: i64,
    activity: bool,
) -> Result<ThreadReadOutput, Failure> {
    let params = ThreadReadInput {
        view: Some(if activity {
            ThreadReadInputView::Activity
        } else {
            ThreadReadInputView::Messages
        }),
        before_position: Some(NEWEST_POSITION),
        limit: Some(limit),
        ..ThreadReadInput::new(thread_id)
    };
    Ok(t3.call(&THREAD_READ, &params).await?)
}

/// The thread's newest items, with the full text of its messages.
pub async fn read_newest(
    t3: &T3Client,
    thread_id: &str,
    limit: i64,
    activity: bool,
) -> Result<ThreadReadOutput, Failure> {
    let mut read = read_page(t3, thread_id, limit, activity).await?;
    for item in &mut read.items {
        if matches!(item.r#type.as_str(), "user_message" | "assistant_message") {
            read_full_text(t3, thread_id, item).await?;
        }
    }
    // The note says that text was cut off and how to read it.
    if !read
        .items
        .iter()
        .any(|item| item.text_truncated == Some(true))
    {
        read.note = None;
    }
    Ok(read)
}

/// The run's last assistant message, or the thread's last one without a run.
async fn latest_reply(
    t3: &T3Client,
    thread_id: &str,
    run_id: Option<&str>,
) -> Result<Option<String>, Failure> {
    let read = read_page(t3, thread_id, 20, false).await?;
    let reply = read.items.into_iter().rev().find(|item| {
        item.r#type == "assistant_message"
            && item.text.as_deref().is_some_and(|text| !text.is_empty())
            && run_id.is_none_or(|run_id| item.run_id.as_deref() == Some(run_id))
    });
    let Some(mut reply) = reply else {
        return Ok(None);
    };
    read_full_text(t3, thread_id, &mut reply).await?;
    Ok(reply.text)
}

pub fn wait_exit_code(result: &ThreadWaitResult, require_output: bool) -> u8 {
    if result.needs_input {
        return EXIT_WAITING;
    }
    if result.timed_out {
        return EXIT_TIMEOUT;
    }
    match result.status {
        ThreadStatus::Completed | ThreadStatus::Idle
            if require_output && result.output.is_none() =>
        {
            EXIT_FAILED
        }
        ThreadStatus::Completed | ThreadStatus::Idle => EXIT_OK,
        ThreadStatus::Waiting => EXIT_WAITING,
        ThreadStatus::Preparing
        | ThreadStatus::Queued
        | ThreadStatus::Starting
        | ThreadStatus::Running => EXIT_TIMEOUT,
        _ => EXIT_FAILED,
    }
}

pub fn wait_state(result: &ThreadWaitResult, require_output: bool) -> &str {
    if result.needs_input {
        "waiting"
    } else if result.timed_out {
        "timed out"
    } else if require_output && result.status == ThreadStatus::Completed && result.output.is_none()
    {
        "completed without the requested output"
    } else {
        result.status.as_str()
    }
}

/// `--wait`: wait for a run and print the agent's reply (or typed output).
pub async fn wait_and_report(
    t3: &T3Client,
    thread_id: &str,
    launched: &impl Serialize,
    options: WaitOptions,
    output: Output,
) -> Outcome {
    let until_output = options.until_output;
    let result = t3.wait_for_thread(thread_id, options).await?;
    let mut reply = None;
    if !result.timed_out && !result.needs_input && result.status == ThreadStatus::Completed {
        let run_id = result
            .result_run
            .as_ref()
            .map(|run| &run.run_id)
            .or(result.run_id.as_ref());
        reply = latest_reply(t3, thread_id, run_id.map(String::as_str)).await?;
    }
    let code = wait_exit_code(&result, until_output);
    if output.json {
        say_json(&json!({"thread": launched, "wait": result, "reply": reply}));
        return Ok(code);
    }
    if let Some(output) = &result.output {
        say_json(output);
    } else if let Some(reply) = reply {
        say!("{}", reply.trim());
    }
    if code != EXIT_OK {
        note(&format!(
            "{thread_id}: {}",
            wait_state(&result, until_output)
        ));
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_paths_are_absolute_and_normalized() {
        let path = |text| ServerPath::parse(text).unwrap();
        assert!(path("/srv/app").contains(&path("/srv/app/lib/")));
        assert!(path("/srv/app").contains(&path("/srv/other/../app")));
        assert!(!path("/srv/app").contains(&path("/srv/app/../other")));
        assert!(!path("/srv/app").contains(&path("/srv/application")));
        // Windows paths compare case-insensitively.
        assert!(path("C:\\src\\app").contains(&path("c:/SRC/App/lib")));
        assert!(path("\\\\host\\share").contains(&path("\\\\HOST\\share\\x")));
        assert!(!path("C:\\src").contains(&path("/src")));
        for relative in ["app", "./app", "C:app", "\\app", "ab:\\x", ""] {
            assert_eq!(ServerPath::parse(relative), None, "{relative}");
        }
    }

    #[test]
    fn options_know_switches() {
        assert_eq!(
            parse_option("fast = TRUE").unwrap(),
            ProviderOptionSelection::new("fast", true.into())
        );
        assert_eq!(
            parse_option("effort=a=b").unwrap(),
            ProviderOptionSelection::new("effort", "a=b".into())
        );
        assert!(parse_option("=x").is_err() && parse_option("x").is_err());
    }
}
