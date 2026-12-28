//! Other machines over native RPC: `links`, `link`, `unlink`, `move`.

use std::time::Duration;

use clap::Subcommand;
use serde_json::json;
use t3client::Error;
use t3client::models::auth::McpAccess;
use t3client::native::{
    HandoffOption, LinkEnvironment, Resume, ShellStreamItem, T3NativeClient, ThreadHandoff,
    ThreadShell,
};
use tokio::time::{Instant, timeout_at};

use crate::common::{
    Context, EXIT_FAILED, EXIT_INTERRUPTED, EXIT_OK, EXIT_TIMEOUT, Failure, Outcome, Output,
    interrupted, literal, note, or_dash, say, say_json, seconds,
};

#[derive(Subcommand)]
pub enum Command {
    /// List the linked environments (your other machines) with access and health.
    Links {
        #[command(flatten)]
        output: Output,
    },
    /// Link this environment to another machine, so threads can run and move there.
    ///
    /// Servers before T3 Code 0.1.16-nightly.6030 need Settings -> Labs -> Linked environments on.
    Link {
        /// The other machine's T3 URL (https, LAN IP, ...).
        url: String,
        /// A pairing code made there (`t3 auth pairing create`).
        pairing_code: String,
        /// The most this environment may do there.
        #[arg(long, default_value = "approval-required", value_parser = literal::<McpAccess>(McpAccess::VALUES))]
        access: McpAccess,
        #[command(flatten)]
        output: Output,
    },
    /// Remove the link to another machine.
    Unlink {
        /// Environment id (from `pyt3 links`).
        environment: String,
        #[command(flatten)]
        output: Output,
    },
    /// Move a thread with its conversation and code to a linked machine (`login-native`).
    ///
    /// Unpushed commits, uncommitted edits and new files travel with it; ignored files (`.env`)
    /// stay. The thread continues there in a new worktree, the copy here turns read-only. With
    /// `--wait`: exit 0 once departed, 1 if it failed or was cancelled, 3 on `--timeout`.
    Move {
        /// Thread id; it has to be idle.
        thread: String,
        /// Destination environment id or label; omit to list the choices.
        machine: Option<String>,
        /// Destination project id, when the machine asks for one.
        #[arg(long)]
        project: Option<String>,
        /// Follow the move until it departed or failed.
        #[arg(long)]
        wait: bool,
        /// Stop waiting after this many seconds (exit 3).
        #[arg(long, value_parser = seconds)]
        timeout: Option<Duration>,
        #[command(flatten)]
        output: Output,
    },
}

impl Command {
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::Links { output } => {
                context
                    .run_native(interrupted, async |t3| links(t3, output).await)
                    .await
            }
            Self::Link {
                url,
                pairing_code,
                access,
                output,
            } => {
                let peer = LinkEnvironment {
                    access,
                    ..LinkEnvironment::new(url, pairing_code)
                };
                let link = async |t3: &T3NativeClient| {
                    let linked = t3.link_environment(peer).await?;
                    if output.json {
                        say_json(&linked);
                    } else {
                        say!(
                            "Linked {} ({}), {}.",
                            linked.label,
                            linked.environment_id,
                            linked.access
                        );
                    }
                    Ok(EXIT_OK)
                };
                context.run_native(interrupted, link).await
            }
            Self::Unlink {
                environment,
                output,
            } => {
                let unlink = async |t3: &T3NativeClient| {
                    let result = t3.unlink_environment(&environment).await?;
                    if output.json {
                        say_json(&result);
                    } else if result.removed {
                        say!("Unlinked {environment}.");
                        if result.ended_there == Some(false) {
                            note(
                                "warning: the other machine did not end the link's session; \
                                 revoke it there (Settings -> Sharing & access).",
                            );
                        }
                    } else {
                        say!("No link to {environment}.");
                    }
                    Ok(EXIT_OK)
                };
                context.run_native(interrupted, unlink).await
            }
            Self::Move {
                thread,
                machine,
                project,
                wait,
                timeout,
                output,
            } => {
                let on_interrupt = || {
                    if machine.is_some() {
                        note("Interrupted; the move continues on the server.");
                    }
                    EXIT_INTERRUPTED
                };
                let request = Move {
                    thread: &thread,
                    project,
                    wait,
                    timeout,
                    output,
                };
                context
                    .run_native(on_interrupt, async |t3| {
                        request.run(t3, machine.as_deref()).await
                    })
                    .await
            }
        }
    }
}

async fn links(t3: &T3NativeClient, output: Output) -> Outcome {
    let links = match t3.list_links().await {
        Ok(links) => links,
        // Without `access:read` only the names are readable.
        Err(Error::Rpc { message, .. }) if message.starts_with("EnvironmentAuthorizationError") => {
            let names = t3.linked_environments().await?;
            if output.json {
                say_json(&names);
            } else {
                names
                    .iter()
                    .for_each(|link| say!("{}\t{}", link.environment_id, link.label));
                print_no_links(names.is_empty());
            }
            return Ok(EXIT_OK);
        }
        Err(error) => return Err(error.into()),
    };
    if output.json {
        say_json(&links);
        return Ok(EXIT_OK);
    }
    print_no_links(links.is_empty());
    for link in links {
        let status = or_dash(link.status.as_deref());
        say!(
            "{}\t{}\t{status}\t{}\t{}",
            link.environment_id,
            link.label,
            link.access,
            link.urls.join(" ")
        );
    }
    Ok(EXIT_OK)
}

fn print_no_links(is_empty: bool) {
    if is_empty {
        say!("No linked environments (link one with `pyt3 link <url> <code>`).");
    }
}

/// How following a move ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The server took the request (without `--wait`).
    Started,
    /// `departed` or `failed`.
    Done,
    Cancelled,
    Removed,
    /// The server ended the stream.
    Closed,
    Timeout,
}

impl End {
    fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Removed => "removed",
            Self::Closed => "closed",
            Self::Timeout => "timeout",
        }
    }
}

struct Move<'a> {
    thread: &'a str,
    project: Option<String>,
    wait: bool,
    timeout: Option<Duration>,
    output: Output,
}

impl Move<'_> {
    async fn run(self, t3: &T3NativeClient, machine: Option<&str>) -> Outcome {
        let options = t3.handoff_options(self.thread).await?;
        let Some(machine) = machine else {
            if self.output.json {
                say_json(&options);
            } else if options.is_empty() {
                say!("No machine can take this thread (no linked environments).");
            }
            if !self.output.json {
                options
                    .iter()
                    .for_each(|option| say!("{}", describe(option)));
            }
            return Ok(EXIT_OK);
        };
        let chosen = pick(&options, machine)?;
        if let Some(reason) = chosen.reason.as_deref().filter(|reason| !reason.is_empty()) {
            return Err(Failure::new(format!(
                "{} cannot take the thread: {reason}",
                chosen.label
            )));
        }
        let project = self.project.as_deref().or(chosen.project_id.as_deref());
        if project.is_none() && chosen.project_selection_required == Some(true) {
            return Err(Failure::new(format!("{} needs a project", chosen.label))
                .with_hint(format!("pass --project: {}", describe(chosen))));
        }
        let deadline = self
            .timeout
            .and_then(|timeout| Instant::now().checked_add(timeout));
        let start = t3.start_handoff(self.thread, &chosen.environment_id, project, None);
        let (handoff, end) = if self.wait {
            let mut follow = Follow::new(self.thread, chosen, self.output.json);
            let end = until(deadline, follow.run(t3, start))
                .await
                .unwrap_or(Ok(End::Timeout))?;
            (follow.handoff, end)
        } else {
            match until(deadline, start).await {
                Some(handoff) => (Some(handoff?), End::Started),
                None => (None, End::Timeout),
            }
        };
        Ok(self.report(chosen, handoff, end))
    }

    fn report(&self, chosen: &HandoffOption, handoff: Option<ThreadHandoff>, end: End) -> u8 {
        let outcome = end.as_str();
        let Some(handoff) = handoff else {
            if self.output.json {
                let environment = &chosen.environment_id;
                say_json(
                    &json!({"environmentId": environment, "label": chosen.label, "outcome": outcome}),
                );
            } else {
                note(&format!("Move to {} timed out.", chosen.label));
                note("The move continues on the server.");
            }
            return EXIT_TIMEOUT;
        };
        let ThreadHandoff { label, state, .. } = &handoff;
        if self.output.json {
            let mut shown = json!(handoff);
            shown["outcome"] = json!(outcome);
            say_json(&shown);
        } else if state == "departed" {
            say!(
                "Moved to {label}: thread {}.",
                handoff.thread_id.as_deref().unwrap_or("?")
            );
        } else if state == "failed" {
            say!(
                "Move to {label} failed: {}",
                handoff.last_error.as_deref().unwrap_or("?")
            );
        } else if matches!(end, End::Cancelled | End::Removed) {
            say!("Move to {label} {outcome}.");
        } else {
            say!("Move to {label} {state} (handoff {}).", handoff.handoff_id);
            if end == End::Timeout {
                note("The move continues on the server.");
            }
        }
        match end {
            _ if state == "failed" => EXIT_FAILED,
            End::Cancelled | End::Removed | End::Closed => EXIT_FAILED,
            End::Timeout => EXIT_TIMEOUT,
            End::Started | End::Done => EXIT_OK,
        }
    }
}

/// `None` when the deadline passes first.
async fn until<T>(deadline: Option<Instant>, work: impl Future<Output = T>) -> Option<T> {
    match deadline {
        Some(deadline) => timeout_at(deadline, work).await.ok(),
        None => Some(work.await),
    }
}

fn describe(option: &HandoffOption) -> String {
    let line = format!("{}\t{}", option.environment_id, option.label);
    if let Some(reason) = option.reason.as_deref().filter(|reason| !reason.is_empty()) {
        return format!("{line}\tunavailable: {reason}");
    }
    if option.project_selection_required == Some(true) {
        let choices: Vec<String> = option
            .project_choices
            .iter()
            .flatten()
            .map(|choice| format!("{} ({})", choice.id, choice.workspace_root))
            .collect();
        let choices = if choices.is_empty() {
            "a project id on that machine".to_owned()
        } else {
            choices.join(", ")
        };
        return format!("{line}\tneeds --project: {choices}");
    }
    line
}

/// The option whose environment id is `machine`, else the one labelled so (case ignored).
fn pick<'a>(options: &'a [HandoffOption], machine: &str) -> Result<&'a HandoffOption, Failure> {
    if let Some(exact) = options
        .iter()
        .find(|option| option.environment_id == machine)
    {
        return Ok(exact);
    }
    let wanted = machine.to_lowercase();
    let matches: Vec<&HandoffOption> = options
        .iter()
        .filter(|option| {
            [&option.environment_id, &option.label]
                .iter()
                .any(|name| name.to_lowercase() == wanted)
        })
        .collect();
    let list = |names: Vec<String>| {
        if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        }
    };
    match matches[..] {
        [only] => Ok(only),
        [] => {
            let names = options
                .iter()
                .map(|option| format!("{} ({})", option.label, option.environment_id))
                .collect();
            Err(Failure::new(format!(
                "no machine '{machine}' for this thread; choices: {}",
                list(names)
            )))
        }
        _ => {
            let ids = matches
                .iter()
                .map(|option| option.environment_id.clone())
                .collect();
            Err(Failure::new(format!(
                "'{machine}' names several machines; pass one environment id: {}",
                list(ids)
            )))
        }
    }
}

/// Follows a move through the shell stream.
///
/// The stream is opened before the move starts: so `[departing]` shows while a blocking
/// `threadHandoff.start` is still in flight, and an update that the server publishes before it
/// answers that request is not lost.
struct Follow<'a> {
    thread: &'a str,
    destination: &'a HandoffOption,
    quiet: bool,
    /// The move as last seen; `None` until the server answered the request that started it.
    handoff: Option<ThreadHandoff>,
    /// Whether the stream has shown this move.
    seen: bool,
    reported: Option<String>,
    /// Items from before the server's answer.
    early: Vec<ShellStreamItem>,
}

impl<'a> Follow<'a> {
    fn new(thread: &'a str, destination: &'a HandoffOption, quiet: bool) -> Self {
        Self {
            thread,
            destination,
            quiet,
            handoff: None,
            seen: false,
            reported: None,
            early: Vec::new(),
        }
    }

    async fn run(
        &mut self,
        t3: &T3NativeClient,
        start: impl Future<Output = t3client::Result<ThreadHandoff>>,
    ) -> Result<End, Failure> {
        let mut shell = t3.subscribe_shell(&Resume::default())?;
        let mut start = std::pin::pin!(start);
        let mut is_open = true;
        loop {
            tokio::select! {
                answer = &mut start, if self.handoff.is_none() => {
                    let handoff = answer?;
                    let is_done = is_final(&handoff);
                    self.handoff = Some(handoff);
                    if is_done {
                        return Ok(End::Done);
                    }
                    for item in std::mem::take(&mut self.early) {
                        if let Some(end) = self.see(&item) {
                            return Ok(end);
                        }
                    }
                }
                item = shell.next(), if is_open => match item {
                    Some(item) => {
                        let item = item?;
                        if self.handoff.is_some() {
                            if let Some(end) = self.see(&item) {
                                return Ok(end);
                            }
                        } else {
                            self.announce_departure(&item);
                            self.early.push(item);
                        }
                    }
                    None => is_open = false,
                },
            }
            if !is_open && self.handoff.is_some() {
                return Ok(End::Closed);
            }
        }
    }

    /// The followed thread's rows in a shell item.
    fn rows<'i>(&self, item: &'i ShellStreamItem) -> impl Iterator<Item = &'i ThreadShell> {
        let rows = match item {
            ShellStreamItem::Snapshot(snapshot) => snapshot.snapshot.threads.as_slice(),
            ShellStreamItem::ThreadUpdated(update) => std::slice::from_ref(&update.thread),
            _ => &[],
        };
        let thread = self.thread;
        rows.iter().filter(move |row| row.id == thread)
    }

    /// Before the server's answer, only a departure to this destination is worth a word: anything
    /// else can be an older move.
    fn announce_departure(&mut self, item: &ShellStreamItem) {
        let is_departing = self
            .rows(item)
            .filter_map(|row| row.handoff.as_ref())
            .any(|handoff| {
                handoff.environment_id == self.destination.environment_id
                    && handoff.state == "departing"
            });
        if is_departing {
            self.report("departing");
        }
    }

    fn report(&mut self, state: &str) {
        if self.reported.as_deref() != Some(state) {
            self.reported = Some(state.to_owned());
            if !self.quiet {
                note(&format!("[{state}] {}", self.destination.label));
            }
        }
    }

    /// Take in a shell item; how the move ended, if it did.
    fn see(&mut self, item: &ShellStreamItem) -> Option<End> {
        if matches!(item, ShellStreamItem::ThreadRemoved(removed) if removed.thread_id == self.thread)
        {
            return Some(End::Removed);
        }
        let rows: Vec<Option<ThreadHandoff>> =
            self.rows(item).map(|row| row.handoff.clone()).collect();
        for update in rows {
            let current = self.handoff.as_ref()?;
            let Some(update) = update.filter(|update| update.handoff_id == current.handoff_id)
            else {
                // Another move, or none: this one is over if it was there.
                if self.seen {
                    return Some(End::Cancelled);
                }
                continue;
            };
            self.seen = true;
            if update.state != current.state {
                self.report(&update.state);
            }
            let is_done = is_final(&update);
            self.handoff = Some(update);
            if is_done {
                return Some(End::Done);
            }
        }
        None
    }
}

fn is_final(handoff: &ThreadHandoff) -> bool {
    matches!(handoff.state.as_str(), "departed" | "failed")
}
