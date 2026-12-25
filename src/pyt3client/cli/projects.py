"""Project and worktree commands: top-level `projects` shortcut and `pyt3 project` group."""

from typing import TYPE_CHECKING, Annotated, Literal

import httpx2
import typer

from pyt3client.cli._common import (
    EXIT_OK,
    JsonFlag,
    all_projects,
    build_model_selection,
    dump_model,
    echo_json,
    fail,
    resolve_project,
    run_mcp,
)
from pyt3client.models.tools import (
    PROJECT_CLONE,
    PROJECT_CREATE,
    PROJECT_DELETE,
    PROJECT_READ,
    PROJECT_UPDATE,
    WORKTREE_LIST,
    ProjectCloneInput,
    ProjectCreateInput,
    ProjectDeleteInput,
    ProjectReadInput,
    ProjectUpdateInput,
    WorktreeListInput,
)


if TYPE_CHECKING:
    from pyt3client.client import T3Client


DEFAULT_CLONE_TIMEOUT_SECONDS = 3600.0
"""Default read timeout for `pyt3 project clone` (git clone can take minutes)."""

project_app = typer.Typer(
    name="project",
    help="List, inspect, create, update, delete, and clone projects, or list worktrees.",
    no_args_is_help=True,
)


async def _list_projects(t3: T3Client, *, as_json: bool) -> int:
    found = await all_projects(t3)
    if as_json:
        echo_json([dump_model(project) for project in found])
        return EXIT_OK
    for project in found:
        typer.echo(f"{project.id}\t{project.title}\t{project.workspace_root}")
    return EXIT_OK


@project_app.command("list")
def project_list(ctx: typer.Context, as_json: JsonFlag = False) -> None:
    """List projects."""
    run_mcp(ctx, lambda t3: _list_projects(t3, as_json=as_json))


@project_app.command("show")
def project_show(
    ctx: typer.Context,
    project: Annotated[str, typer.Argument(help="Project id or folder inside a project.")],
    as_json: JsonFlag = False,
) -> None:
    """Show details of one project."""

    async def go(t3: T3Client) -> int:
        project_id = await resolve_project(t3, project)
        read = await t3.call(PROJECT_READ, ProjectReadInput(project_id=project_id))
        if as_json:
            echo_json(read)
            return EXIT_OK
        typer.echo(f"{read.title}  ({read.id})")
        typer.echo(f"root:  {read.workspace_root}")
        if read.default_model_selection is not None:
            ms = read.default_model_selection
            typer.echo(f"model: {ms.instance_id}/{ms.model}")
        if read.default_thread_env_mode:
            typer.echo(f"env:   {read.default_thread_env_mode}")
        if read.scripts:
            typer.echo(f"scripts: {', '.join(s.name for s in read.scripts)}")
        return EXIT_OK

    run_mcp(ctx, go)


@project_app.command("create")
def project_create(
    ctx: typer.Context,
    title: Annotated[str, typer.Argument(help="Project title.")],
    workspace_root: Annotated[
        str | None, typer.Argument(help="Workspace folder path on the server.")
    ] = None,
    create_dir: Annotated[
        bool, typer.Option("--create-dir", help="Create the workspace folder if missing.")
    ] = False,
    provider: Annotated[str | None, typer.Option(help="Default provider instance id.")] = None,
    model: Annotated[str | None, typer.Option(help="Default model slug.")] = None,
    option: Annotated[
        list[str] | None, typer.Option(help="Default model option id=value (repeatable).")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Create a project (requires a full-access sign-in)."""
    selection = build_model_selection(provider, model, option)

    async def go(t3: T3Client) -> int:
        params = ProjectCreateInput(title=title)
        if workspace_root is not None:
            params.workspace_root = workspace_root
        if create_dir:
            params.create_workspace_root_if_missing = True
        if selection is not None:
            params.default_model_selection = selection
        created = await t3.call(PROJECT_CREATE, params)
        if as_json:
            echo_json(created)
        else:
            typer.echo(f"{created.id}\t{created.title}\t{created.workspace_root}")
        return EXIT_OK

    run_mcp(ctx, go)


@project_app.command("update")
def project_update(
    ctx: typer.Context,
    project: Annotated[str, typer.Argument(help="Project id or workspace root.")],
    title: Annotated[str | None, typer.Option(help="New project title.")] = None,
    workspace_root: Annotated[str | None, typer.Option(help="New workspace folder path.")] = None,
    provider: Annotated[str | None, typer.Option(help="Default provider instance id.")] = None,
    model: Annotated[str | None, typer.Option(help="Default model slug.")] = None,
    option: Annotated[
        list[str] | None, typer.Option(help="Default model option id=value (repeatable).")
    ] = None,
    env_mode: Annotated[
        Literal["local", "worktree"] | None,
        typer.Option("--env-mode", help="Default thread environment mode."),
    ] = None,
    auto_pull: Annotated[
        bool | None, typer.Option("--auto-pull/--no-auto-pull", help="Auto-pull before worktrees.")
    ] = None,
    pinned: Annotated[bool | None, typer.Option("--pin/--unpin", help="Pin or unpin.")] = None,
    archived: Annotated[
        bool | None, typer.Option("--archive/--unarchive", help="Archive or unarchive.")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Update a project's settings (requires a full-access sign-in)."""
    selection = build_model_selection(provider, model, option)

    async def go(t3: T3Client) -> int:
        project_id = await resolve_project(t3, project, exact_root=True)
        params = ProjectUpdateInput(project_id=project_id)
        if title is not None:
            params.title = title
        if workspace_root is not None:
            params.workspace_root = workspace_root
        if selection is not None:
            params.default_model_selection = selection
        if env_mode is not None:
            params.default_thread_env_mode = env_mode
        if auto_pull is not None:
            params.auto_pull = auto_pull
        if pinned is not None:
            params.pinned = pinned
        if archived is not None:
            params.archived = archived
        updated = await t3.call(PROJECT_UPDATE, params)
        if as_json:
            echo_json(updated)
        else:
            typer.echo(f"{updated.id}\t{updated.title}\t{updated.workspace_root}")
        return EXIT_OK

    run_mcp(ctx, go)


@project_app.command("delete")
def project_delete(
    ctx: typer.Context,
    project: Annotated[str, typer.Argument(help="Project id or workspace root.")],
    force: Annotated[
        bool, typer.Option("--force", help="Delete even if the project still has threads.")
    ] = False,
    as_json: JsonFlag = False,
) -> None:
    """Delete a project (requires a full-access sign-in)."""

    async def go(t3: T3Client) -> int:
        project_id = await resolve_project(t3, project, exact_root=True)
        params = ProjectDeleteInput(project_id=project_id)
        if force:
            params.force = True
        deleted = await t3.call(PROJECT_DELETE, params)
        if as_json:
            echo_json(deleted)
        else:
            typer.echo(f"Deleted {deleted.id} ({deleted.title}).")
        return EXIT_OK

    run_mcp(ctx, go)


@project_app.command("clone")
def project_clone(
    ctx: typer.Context,
    destination: Annotated[str, typer.Argument(help="Destination folder on the server.")],
    remote_url: Annotated[
        str | None, typer.Option("--url", help="Git remote URL to clone.")
    ] = None,
    repository: Annotated[
        str | None, typer.Option("--repo", help="Repository slug such as `owner/repo`.")
    ] = None,
    provider: Annotated[
        str | None, typer.Option(help="Forge provider when using `--repo` (e.g. github).")
    ] = None,
    protocol: Annotated[
        Literal["auto", "ssh", "https"] | None, typer.Option(help="Clone protocol.")
    ] = None,
    timeout: Annotated[
        float,
        typer.Option(
            "--timeout",
            min=1.0,
            help="Read timeout in seconds for the clone on the server.",
        ),
    ] = DEFAULT_CLONE_TIMEOUT_SECONDS,
    as_json: JsonFlag = False,
) -> None:
    """Clone a repository on the server."""
    if remote_url is None and repository is None:
        fail("pass either --url or --repo")

    async def go(t3: T3Client) -> int:
        params = ProjectCloneInput(destination_path=destination)
        if remote_url is not None:
            params.remote_url = remote_url
        if repository is not None:
            params.repository = repository
        if provider is not None:
            params.provider = provider
        if protocol is not None:
            params.protocol = protocol
        cloned = await t3.call(PROJECT_CLONE, params, timeout=httpx2.Timeout(60.0, read=timeout))
        if as_json:
            echo_json(cloned)
        else:
            typer.echo(f"{cloned.cwd}\t{cloned.remote_url}")
        return EXIT_OK

    run_mcp(ctx, go)


@project_app.command("worktrees")
def project_worktrees(
    ctx: typer.Context,
    thread: Annotated[
        str | None, typer.Option("--thread", help="Thread id whose repository to list.")
    ] = None,
    query: Annotated[str | None, typer.Option(help="Filter refs by substring.")] = None,
    kind: Annotated[
        Literal["all", "local", "remote"] | None, typer.Option(help="Which refs to include.")
    ] = None,
    limit: Annotated[int | None, typer.Option(min=1, max=200)] = None,
    as_json: JsonFlag = False,
) -> None:
    """List git branches and worktrees."""

    async def go(t3: T3Client) -> int:
        params = WorktreeListInput()
        if thread is not None:
            params.thread_id = thread
        if query is not None:
            params.query = query
        if kind is not None:
            params.ref_kind = kind
        if limit is not None:
            params.limit = limit
        listed = await t3.call(WORKTREE_LIST, params)
        if as_json:
            echo_json(listed)
            return EXIT_OK
        for ref in listed.refs:
            marker = "*" if ref.current else " "
            wt = f"\t{ref.worktree_path}" if ref.worktree_path else ""
            typer.echo(f"{marker} {ref.name}{wt}")
        return EXIT_OK

    run_mcp(ctx, go)


def register(app: typer.Typer) -> None:
    """Register top-level `projects` shortcut and `project` subcommand group."""
    app.add_typer(project_app, name="project", rich_help_panel="Subcommand Groups")

    @app.command(rich_help_panel="Inspect")
    def projects(ctx: typer.Context, as_json: JsonFlag = False) -> None:
        """List projects (shortcut for `pyt3 project list`)."""
        run_mcp(ctx, lambda t3: _list_projects(t3, as_json=as_json))
