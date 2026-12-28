//! Project and worktree commands: `pyt3 project`, and `pyt3 projects`.

use std::time::Duration;

use clap::{Subcommand, value_parser};
use t3client::T3Client;
use t3client::models::tools::*;

use crate::common::{
    Context, EXIT_OK, Failure, ModelArgs, Outcome, Output, all_projects, literal, resolve_project,
    say, say_json, seconds, set, toggle, when,
};

#[derive(Subcommand)]
pub enum Command {
    /// List projects.
    List {
        #[command(flatten)]
        output: Output,
    },
    /// Show details of one project.
    Show {
        /// Project id or folder inside a project.
        project: String,
        #[command(flatten)]
        output: Output,
    },
    /// Create a project (requires a full-access sign-in).
    Create {
        /// Project title.
        title: String,
        /// Workspace folder path on the server.
        workspace_root: Option<String>,
        /// Create the workspace folder if missing.
        #[arg(long)]
        create_dir: bool,
        #[command(flatten)]
        model: ModelArgs,
        #[command(flatten)]
        output: Output,
    },
    /// Update a project's settings (requires a full-access sign-in).
    Update {
        /// Project id or workspace root.
        project: String,
        /// New project title.
        #[arg(long)]
        title: Option<String>,
        /// New workspace folder path.
        #[arg(long)]
        workspace_root: Option<String>,
        #[command(flatten)]
        model: ModelArgs,
        /// Default thread environment mode.
        #[arg(long, value_parser = literal::<ThreadEnvMode>(ThreadEnvMode::VALUES))]
        env_mode: Option<ThreadEnvMode>,
        /// Auto-pull before worktrees.
        #[arg(long)]
        auto_pull: bool,
        #[arg(long, conflicts_with = "auto_pull")]
        no_auto_pull: bool,
        /// Pin the project.
        #[arg(long)]
        pin: bool,
        #[arg(long, conflicts_with = "pin")]
        unpin: bool,
        /// Archive the project.
        #[arg(long)]
        archive: bool,
        #[arg(long, conflicts_with = "archive")]
        unarchive: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Delete a project (requires a full-access sign-in).
    Delete {
        /// Project id or workspace root.
        project: String,
        /// Delete even if the project still has threads.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Clone a repository on the server.
    Clone {
        /// Destination folder on the server.
        destination: String,
        /// Git remote URL to clone.
        #[arg(long)]
        url: Option<String>,
        /// Repository slug such as `owner/repo`.
        #[arg(long)]
        repo: Option<String>,
        /// Forge provider when using `--repo` (e.g. github).
        #[arg(long)]
        provider: Option<String>,
        /// Clone protocol.
        #[arg(long, value_parser = literal::<ProjectCloneInputProtocol>(ProjectCloneInputProtocol::VALUES))]
        protocol: Option<ProjectCloneInputProtocol>,
        /// Seconds to wait for the clone on the server (it can take minutes).
        #[arg(long, default_value = "3600", value_parser = seconds)]
        timeout: Duration,
        #[command(flatten)]
        output: Output,
    },
    /// List git branches and worktrees.
    Worktrees {
        /// Thread id whose repository to list.
        #[arg(long)]
        thread: Option<String>,
        /// Filter refs by substring.
        #[arg(long)]
        query: Option<String>,
        /// Which refs to include.
        #[arg(long, value_parser = literal::<WorktreeListInputRefKind>(WorktreeListInputRefKind::VALUES))]
        kind: Option<WorktreeListInputRefKind>,
        #[arg(long, value_parser = value_parser!(i64).range(1..=200))]
        limit: Option<i64>,
        #[command(flatten)]
        output: Output,
    },
}

impl Command {
    pub async fn run(self, context: &Context) -> Outcome {
        if matches!(
            &self,
            Self::Clone {
                url: None,
                repo: None,
                ..
            }
        ) {
            return Err(Failure::new("pass either --url or --repo"));
        }
        context.run_mcp(async |t3| self.call(t3).await).await
    }

    async fn call(self, t3: &T3Client) -> Outcome {
        match self {
            Self::List { output } => {
                let projects = all_projects(t3).await?;
                if output.json {
                    say_json(&projects);
                } else {
                    projects.iter().for_each(|found| {
                        say!("{}\t{}\t{}", found.id, found.title, found.workspace_root)
                    });
                }
            }
            Self::Show { project, output } => {
                let id = resolve_project(t3, &project, false).await?;
                let read = t3.call(&PROJECT_READ, &ProjectReadInput::new(id)).await?;
                if output.json {
                    say_json(&read)
                } else {
                    print_project(&read)
                }
            }
            Self::Create {
                title,
                workspace_root,
                create_dir,
                model,
                output,
            } => {
                let params = ProjectCreateInput {
                    workspace_root,
                    create_workspace_root_if_missing: set(create_dir),
                    default_model_selection: model.selection(),
                    ..ProjectCreateInput::new(title)
                };
                let created = t3.call(&PROJECT_CREATE, &params).await?;
                if output.json {
                    say_json(&created);
                } else {
                    say!(
                        "{}\t{}\t{}",
                        created.id,
                        created.title,
                        created.workspace_root
                    );
                }
            }
            Self::Update {
                project,
                title,
                workspace_root,
                model,
                env_mode,
                auto_pull,
                no_auto_pull,
                pin,
                unpin,
                archive,
                unarchive,
                output,
            } => {
                let params = ProjectUpdateInput {
                    title,
                    workspace_root,
                    default_model_selection: model.selection(),
                    default_thread_env_mode: env_mode,
                    auto_pull: toggle(auto_pull, no_auto_pull),
                    pinned: toggle(pin, unpin),
                    archived: toggle(archive, unarchive),
                    ..ProjectUpdateInput::new(resolve_project(t3, &project, true).await?)
                };
                let updated = t3.call(&PROJECT_UPDATE, &params).await?;
                if output.json {
                    say_json(&updated);
                } else {
                    say!(
                        "{}\t{}\t{}",
                        updated.id,
                        updated.title,
                        updated.workspace_root
                    );
                }
            }
            Self::Delete {
                project,
                force,
                output,
            } => {
                let id = resolve_project(t3, &project, true).await?;
                let params = ProjectDeleteInput {
                    force: set(force),
                    ..ProjectDeleteInput::new(id)
                };
                let deleted = t3.call(&PROJECT_DELETE, &params).await?;
                if output.json {
                    say_json(&deleted)
                } else {
                    say!("Deleted {} ({}).", deleted.id, deleted.title)
                }
            }
            Self::Clone {
                destination,
                url,
                repo,
                provider,
                protocol,
                timeout,
                output,
            } => {
                let params = ProjectCloneInput {
                    remote_url: url,
                    repository: repo,
                    provider,
                    protocol,
                    ..ProjectCloneInput::new(destination)
                };
                let cloned = t3
                    .call_within(&PROJECT_CLONE, &params, Some(timeout))
                    .await?;
                if output.json {
                    say_json(&cloned)
                } else {
                    say!("{}\t{}", cloned.cwd, cloned.remote_url)
                }
            }
            Self::Worktrees {
                thread,
                query,
                kind,
                limit,
                output,
            } => {
                let params = WorktreeListInput {
                    thread_id: thread,
                    query,
                    ref_kind: kind,
                    limit,
                    ..WorktreeListInput::default()
                };
                let listed = t3.call(&WORKTREE_LIST, &params).await?;
                if output.json {
                    say_json(&listed);
                    return Ok(EXIT_OK);
                }
                for found in listed.refs {
                    let mark = if found.current { "*" } else { " " };
                    let path = found.worktree_path.unwrap_or_default();
                    say!(
                        "{mark} {}{}{path}",
                        found.name,
                        when(!path.is_empty(), "\t")
                    );
                }
            }
        }
        Ok(EXIT_OK)
    }
}

fn print_project(project: &ProjectReadOutput) {
    say!("{}  ({})", project.title, project.id);
    say!("root:  {}", project.workspace_root);
    if let Some(selection) = &project.default_model_selection {
        say!("model: {}/{}", selection.instance_id, selection.model);
    }
    if let Some(mode) = &project.default_thread_env_mode {
        say!("env:   {mode}");
    }
    if !project.scripts.is_empty() {
        let names: Vec<&str> = project
            .scripts
            .iter()
            .map(|script| script.name.as_str())
            .collect();
        say!("scripts: {}", names.join(", "));
    }
}
