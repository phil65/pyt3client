//! Environment, provider/model, theme, and agent MCP server commands.

use clap::Subcommand;
use t3client::T3Client;
use t3client::models::tools::*;

use crate::common::{
    Context, EXIT_OK, Failure, Outcome, Output, literal, or_dash, read_json_object,
    resolve_optional, say, say_json, some_items, toggle, when,
};

#[derive(Subcommand)]
pub enum Command {
    /// Show environment version, platform, preferences, and host load/pressure.
    Info {
        #[command(flatten)]
        output: Output,
    },
    /// Update environment preferences.
    Prefs {
        /// Default thread environment mode.
        #[arg(long, value_parser = literal::<ThreadEnvMode>(ThreadEnvMode::VALUES))]
        default_env_mode: Option<ThreadEnvMode>,
        /// Start new worktrees from origin.
        #[arg(long)]
        worktrees_from_origin: bool,
        #[arg(long, conflicts_with = "worktrees_from_origin")]
        worktrees_from_local: bool,
        /// Enable provider update checks.
        #[arg(long)]
        provider_update_checks: bool,
        #[arg(long, conflicts_with = "provider_update_checks")]
        no_provider_update_checks: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Show current/available themes or switch theme/appearance.
    Theme {
        /// Switch active theme by id.
        #[arg(long)]
        set: Option<String>,
        /// Switch appearance mode.
        #[arg(long, value_parser = literal::<AppearanceMode>(AppearanceMode::VALUES))]
        appearance: Option<AppearanceMode>,
        /// Print one theme's full definition, as JSON.
        #[arg(long, conflicts_with_all = ["set", "appearance"])]
        inspect: Option<String>,
        #[command(flatten)]
        output: Output,
    },
}

impl Command {
    pub async fn run(self, context: &Context) -> Outcome {
        context.run_mcp(async |t3| self.call(t3).await).await
    }

    async fn call(self, t3: &T3Client) -> Outcome {
        match self {
            Self::Info { output } => {
                let info = t3
                    .call(&ENVIRONMENT_READ, &EnvironmentReadInput::default())
                    .await?;
                if output.json {
                    say_json(&info)
                } else {
                    print_environment(&info)
                }
            }
            Self::Prefs {
                default_env_mode,
                worktrees_from_origin,
                worktrees_from_local,
                provider_update_checks,
                no_provider_update_checks,
                output: _,
            } => {
                let params = EnvironmentPreferencesUpdateInput {
                    default_thread_env_mode: default_env_mode,
                    new_worktrees_start_from_origin: toggle(
                        worktrees_from_origin,
                        worktrees_from_local,
                    ),
                    enable_provider_update_checks: toggle(
                        provider_update_checks,
                        no_provider_update_checks,
                    ),
                    ..EnvironmentPreferencesUpdateInput::default()
                };
                say_json(&t3.call(&ENVIRONMENT_PREFERENCES_UPDATE, &params).await?);
            }
            Self::Theme {
                set,
                appearance,
                output,
                ..
            } if set.is_some() || appearance.is_some() => {
                let params = ThemeSetInput {
                    theme_id: set,
                    appearance,
                    ..ThemeSetInput::default()
                };
                let updated = t3.call(&THEME_SET, &params).await?;
                if output.json {
                    say_json(&updated);
                } else {
                    let appearance =
                        or_dash(updated.appearance.as_ref().map(AppearanceMode::as_str));
                    say!(
                        "theme={}  appearance={appearance}",
                        or_dash(updated.theme_id.as_deref())
                    );
                }
            }
            Self::Theme {
                inspect, output, ..
            } => {
                let params = ThemeReadInput {
                    theme_id: inspect.clone(),
                };
                let read = t3.call(&THEME_READ, &params).await?;
                if output.json {
                    say_json(&read);
                    return Ok(EXIT_OK);
                }
                if let Some(id) = inspect {
                    let Some(theme) = &read.theme else {
                        return Err(Failure::new(format!("the server has no theme {id:?}")));
                    };
                    say_json(theme);
                    return Ok(EXIT_OK);
                }
                say!("current:  {}", read.current);
                say!("built-in: {}", read.built_in.join(", "));
                if !read.published.is_empty() {
                    let ids: Vec<&str> = read
                        .published
                        .iter()
                        .map(|theme| theme.id.as_str())
                        .collect();
                    say!("custom:   {}", ids.join(", "));
                }
            }
        }
        Ok(EXIT_OK)
    }
}

fn print_environment(info: &EnvironmentReadOutput) {
    let platform = &info.platform;
    let machine = platform.machine.as_deref().filter(|kind| !kind.is_empty());
    let machine = machine.map(|kind| format!(" ({kind})")).unwrap_or_default();
    say!("{}  ({})", info.label, info.environment_id);
    say!("version:  {}", info.server_version);
    say!("platform: {}/{}{machine}", platform.os, platform.arch);
    if let Some(mode) = &info.preferences.default_thread_env_mode {
        say!("env mode: {mode}");
    }
    if let Some(machine) = &info.machine {
        let EnvironmentReadOutputMachinePressure {
            cpu,
            memory,
            io,
            disk,
            ..
        } = &machine.pressure;
        let (cpus, free, total) = (
            machine.cpu_count,
            machine.memory_available_gb,
            machine.memory_total_gb,
        );
        say!(
            "pressure: cpu={cpu} mem={memory} io={io} disk={disk}  (cpus={cpus}, mem={free}/{total} GiB)"
        );
    }
}

/// `pyt3 models`
pub async fn models(context: &Context, output: Output) -> Outcome {
    let run = async |t3: &T3Client| {
        let params = OrchestratorCapabilitiesInput::default();
        let capabilities = t3.call(&ORCHESTRATOR_CAPABILITIES, &params).await?;
        if output.json {
            say_json(&capabilities);
        } else {
            capabilities.providers.iter().for_each(print_provider);
        }
        Ok(EXIT_OK)
    };
    context.run_mcp(run).await
}

fn print_provider(provider: &OrchestratorCapabilitiesOutputProvidersItem) {
    let state = if provider.can_run_child_task {
        "can run"
    } else {
        "unavailable"
    };
    let name = provider
        .display_name
        .as_deref()
        .filter(|name| !name.is_empty());
    let name = name.map(|name| format!(" ({name})")).unwrap_or_default();
    say!("{}{name}  [{state}]", provider.provider_instance_id);
    for constraint in &provider.constraints {
        say!("    ! {constraint}");
    }
    for model in &provider.models {
        let star = when(model.favorite == Some(true), " ★");
        let options: Vec<String> = model
            .options
            .iter()
            .flatten()
            .map(|option| {
                let values: Vec<String> = option.values.iter().map(ToString::to_string).collect();
                format!("{}={}", option.id, values.join("|"))
            })
            .collect();
        let options = if options.is_empty() {
            String::new()
        } else {
            format!("  ({})", options.join(", "))
        };
        say!("  {}{star}{options}", model.id);
    }
    if let Some(omitted) = provider.omitted_models.filter(|omitted| *omitted > 0) {
        say!("  … {omitted} more");
    }
}

#[derive(Subcommand)]
pub enum McpCommand {
    /// List MCP servers configured for agents.
    List {
        /// Project id or folder (default: environment-wide servers).
        #[arg(long)]
        project: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Add or update an agent MCP server (requires a full-access sign-in).
    Set {
        /// Server name.
        name: String,
        /// Server config as JSON, `@file.json`, or `-` (stdin).
        spec: Option<String>,
        /// HTTP/SSE server URL (shorthand).
        #[arg(long)]
        url: Option<String>,
        /// Stdio command (shorthand).
        #[arg(long)]
        command: Option<String>,
        /// Stdio arg (repeatable).
        #[arg(long = "arg", allow_hyphen_values = true)]
        args: Vec<String>,
        /// Save server as disabled.
        #[arg(long)]
        disabled: bool,
        /// Project id or folder (default: environment-wide).
        #[arg(long)]
        project: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Remove an agent MCP server (requires a full-access sign-in).
    Remove {
        /// Server name to remove.
        name: String,
        /// Project id or folder (default: environment-wide).
        #[arg(long)]
        project: Option<String>,
        #[command(flatten)]
        output: Output,
    },
}

impl McpCommand {
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::List { project, output } => {
                context
                    .run_mcp(async |t3| list_servers(t3, project.as_deref(), output).await)
                    .await
            }
            Self::Set {
                name,
                spec,
                url,
                command,
                args,
                disabled,
                project,
                output,
            } => {
                let mut server = server_config(spec, url, command, args)?;
                server.enabled = if disabled {
                    Some(false)
                } else {
                    server.enabled
                };
                update_server(context, name, Some(server), project, output).await
            }
            Self::Remove {
                name,
                project,
                output,
            } => update_server(context, name, None, project, output).await,
        }
    }
}

fn server_config(
    spec: Option<String>,
    url: Option<String>,
    command: Option<String>,
    args: Vec<String>,
) -> Result<McpServerUpdateInputServer, Failure> {
    if let Some(spec) = spec {
        if url.is_some() || command.is_some() || !args.is_empty() {
            return Err(Failure::new(
                "do not pass --url, --command or --arg together with a JSON spec",
            ));
        }
        let config = read_json_object(&spec, "MCP server config")?;
        return serde_json::from_value(config.into())
            .map_err(|error| Failure::new(format!("invalid MCP server config: {error}")));
    }
    if url.is_some() && (command.is_some() || !args.is_empty()) {
        return Err(Failure::new(
            "pass either --url or --command/--arg, not both",
        ));
    }
    if url.is_none() && command.is_none() {
        return Err(Failure::new("pass a JSON spec, --url, or --command"));
    }
    Ok(McpServerUpdateInputServer {
        url,
        command,
        args: some_items(args),
        ..McpServerUpdateInputServer::default()
    })
}

async fn list_servers(t3: &T3Client, project: Option<&str>, output: Output) -> Outcome {
    let project_id = resolve_optional(t3, project).await?;
    let params = McpServersReadInput {
        project_id,
        ..McpServersReadInput::default()
    };
    let listed = t3.call(&MCP_SERVERS_READ, &params).await?;
    if output.json {
        say_json(&listed);
    } else if listed.servers.is_empty() {
        say!("No MCP servers configured.");
    } else {
        for (name, server) in listed.servers {
            let state = if server.enabled == Some(false) {
                "disabled"
            } else {
                "enabled"
            };
            let target = server.url.unwrap_or_else(|| {
                let command = server
                    .command
                    .into_iter()
                    .chain(server.args.into_iter().flatten());
                command.collect::<Vec<_>>().join(" ")
            });
            say!("{name}\t[{state}]\t{target}");
        }
    }
    Ok(EXIT_OK)
}

async fn update_server(
    context: &Context,
    name: String,
    server: Option<McpServerUpdateInputServer>,
    project: Option<String>,
    output: Output,
) -> Outcome {
    let is_removal = server.is_none();
    let mut params = McpServerUpdateInput::new(&name, server);
    let run = async |t3: &T3Client| {
        params.project_id = resolve_optional(t3, project.as_deref()).await?;
        let updated = t3.call(&MCP_SERVER_UPDATE, &params).await?;
        let count = updated.servers.len();
        if output.json {
            say_json(&updated);
        } else if is_removal {
            say!("Removed MCP server '{name}' ({count} remaining).");
        } else {
            say!("Saved MCP server '{name}' ({count} total).");
        }
        Ok(EXIT_OK)
    };
    context.run_mcp(run).await
}
