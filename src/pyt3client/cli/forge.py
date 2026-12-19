"""Forge commands: pull requests (`pyt3 pr`), CI (`pyt3 ci`), and issues (`pyt3 issue`)."""

from typing import TYPE_CHECKING, Annotated, Literal

import typer

from pyt3client.cli._common import (
    EXIT_OK,
    JsonFlag,
    echo_json,
    fail,
    read_message,
    resolve_project,
    run_mcp,
)
from pyt3client.models.tools import (
    CI_LOGS,
    CI_RERUN,
    COMMENT_ON_ISSUE,
    CREATE_ISSUE,
    LIST_ISSUES,
    PULL_REQUEST_CREATE,
    PULL_REQUEST_LIST,
    PULL_REQUEST_MERGE,
    PULL_REQUEST_READ,
    PULL_REQUEST_RESPOND,
    PULL_REQUEST_REVIEW,
    PULL_REQUEST_UPDATE,
    READ_ISSUE,
    SET_ISSUE_STATE,
    UNWATCH_PULL_REQUEST,
    WATCH_PULL_REQUEST,
    CiLogsInput,
    CiRerunInput,
    CommentOnIssueInput,
    CreateIssueInput,
    ListIssuesInput,
    PullRequestCreateInput,
    PullRequestListInput,
    PullRequestMergeInput,
    PullRequestReadInput,
    PullRequestRespondInput,
    PullRequestReviewInput,
    PullRequestUpdateInput,
    ReadIssueInput,
    SetIssueStateInput,
    UnwatchPullRequestInput,
    WatchPullRequestInput,
)


if TYPE_CHECKING:
    from pyt3client.client import T3Client


pr_app = typer.Typer(
    name="pr",
    help="List, read, create, update, review, merge, and watch pull requests.",
    no_args_is_help=True,
)

ci_app = typer.Typer(
    name="ci",
    help="Read failing CI check logs or re-run checks on a pull request.",
    no_args_is_help=True,
)

issue_app = typer.Typer(
    name="issue",
    help="List, read, create, comment on, and update tracker issues.",
    no_args_is_help=True,
)


# --- `pyt3 pr` -------------------------------------------------------------------


@pr_app.command("list")
def pr_list(
    ctx: typer.Context,
    state: Annotated[
        Literal["all", "open", "closed", "merged"] | None, typer.Option(help="PR state filter.")
    ] = None,
    involvement: Annotated[
        Literal["all", "reviewing", "authored"] | None,
        typer.Option(help="Filter by your involvement."),
    ] = None,
    query: Annotated[str | None, typer.Option(help="Search query.")] = None,
    limit: Annotated[int | None, typer.Option(min=1, max=100)] = None,
    as_json: JsonFlag = False,
) -> None:
    """List pull requests."""

    async def go(t3: T3Client) -> int:
        params = PullRequestListInput()
        if state is not None:
            params.state = state
        if involvement is not None:
            params.involvement = involvement
        if query is not None:
            params.query = query
        if limit is not None:
            params.limit = limit
        listed = await t3.call(PULL_REQUEST_LIST, params)
        if as_json:
            echo_json(listed)
            return EXIT_OK
        if not listed.pull_requests:
            typer.echo("No pull requests.")
            return EXIT_OK
        for pr in listed.pull_requests:
            draft = " (draft)" if pr.is_draft else ""
            typer.echo(f"#{pr.number}\t[{pr.state}{draft}]\t{pr.title}\t{pr.url}")
        return EXIT_OK

    run_mcp(ctx, go)


type PrInclude = Literal["body", "checks", "threads", "comments", "diff", "artifacts"]
_PR_INCLUDES: dict[str, PrInclude] = {
    "body": "body",
    "checks": "checks",
    "threads": "threads",
    "comments": "comments",
    "diff": "diff",
    "artifacts": "artifacts",
}


@pr_app.command("show")
def pr_show(
    ctx: typer.Context,
    number: Annotated[int | None, typer.Argument(help="PR number.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    include: Annotated[
        list[str] | None,
        typer.Option(
            "--include",
            help="Extra detail: body, checks, threads, comments, diff, artifacts (repeatable).",
        ),
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Read a pull request's state, checks, and optional details."""
    sections: list[PrInclude] = []
    for raw in include or []:
        section = _PR_INCLUDES.get(raw)
        if section is None:
            fail(f"unknown --include section {raw!r}; expected one of {', '.join(_PR_INCLUDES)}")
        sections.append(section)

    async def go(t3: T3Client) -> int:
        params = PullRequestReadInput()
        if number is not None:
            params.number = number
        if repo is not None:
            params.repository = repo
        if sections:
            params.include = sections
        pr = await t3.call(PULL_REQUEST_READ, params)
        if as_json:
            echo_json(pr)
            return EXIT_OK
        draft = " (draft)" if pr.is_draft else ""
        typer.echo(f"#{pr.number} {pr.title}  [{pr.state}{draft}]")
        typer.echo(f"{pr.head_branch} -> {pr.base_branch}  sha={pr.head_sha}")
        typer.echo(pr.url)
        if pr.body:
            typer.echo(f"\n{pr.body}")
        return EXIT_OK

    run_mcp(ctx, go)


@pr_app.command("create")
def pr_create(
    ctx: typer.Context,
    title: Annotated[str, typer.Argument(help="PR title.")],
    body: Annotated[str, typer.Argument(help="PR body; `-` reads stdin.")],
    head: Annotated[str | None, typer.Option(help="Head branch.")] = None,
    base: Annotated[str | None, typer.Option(help="Base branch.")] = None,
    draft: Annotated[bool, typer.Option("--draft", help="Open as draft.")] = False,
    label: Annotated[list[str] | None, typer.Option("--label", help="Label (repeatable).")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Create a pull request."""
    text = read_message(body)

    async def go(t3: T3Client) -> int:
        params = PullRequestCreateInput(title=title, body=text)
        if head is not None:
            params.head = head
        if base is not None:
            params.base = base
        if draft:
            params.draft = True
        if label:
            params.labels = list(label)
        created = await t3.call(PULL_REQUEST_CREATE, params)
        if as_json:
            echo_json(created)
        else:
            typer.echo(f"#{created.number}\t{created.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@pr_app.command("update")
def pr_update(
    ctx: typer.Context,
    number: Annotated[int | None, typer.Argument(help="PR number.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    title: Annotated[str | None, typer.Option(help="New title.")] = None,
    body: Annotated[str | None, typer.Option(help="New body (`-` reads stdin).")] = None,
    state: Annotated[
        Literal["open", "closed"] | None, typer.Option(help="Open or close the PR.")
    ] = None,
    ready: Annotated[
        bool | None, typer.Option("--ready/--draft", help="Mark ready for review or draft.")
    ] = None,
    add_label: Annotated[list[str] | None, typer.Option("--add-label")] = None,
    remove_label: Annotated[list[str] | None, typer.Option("--remove-label")] = None,
    reviewer: Annotated[list[str] | None, typer.Option("--reviewer")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Update a pull request's metadata, state, labels, or reviewers."""
    resolved_body = read_message(body) if body is not None else None

    async def go(t3: T3Client) -> int:
        params = PullRequestUpdateInput()
        if number is not None:
            params.number = number
        if repo is not None:
            params.repository = repo
        if title is not None:
            params.title = title
        if resolved_body is not None:
            params.body = resolved_body
        if state is not None:
            params.state = state
        if ready is not None:
            params.ready = ready
        if add_label:
            params.add_labels = list(add_label)
        if remove_label:
            params.remove_labels = list(remove_label)
        if reviewer:
            params.request_reviewers = list(reviewer)
        updated = await t3.call(PULL_REQUEST_UPDATE, params)
        if as_json:
            echo_json(updated)
        else:
            typer.echo(f"Updated #{updated.number}\t{updated.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@pr_app.command("review")
def pr_review(
    ctx: typer.Context,
    verdict: Annotated[
        Literal["comment", "approve", "request-changes"], typer.Argument(help="Review verdict.")
    ],
    number: Annotated[int | None, typer.Option("--number", help="PR number.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    body: Annotated[str | None, typer.Option(help="Review summary (`-` reads stdin).")] = None,
    expected_head_sha: Annotated[
        str | None, typer.Option("--sha", help="Expected head commit SHA.")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Submit a pull request review."""
    resolved_body = read_message(body) if body is not None else None

    async def go(t3: T3Client) -> int:
        params = PullRequestReviewInput(verdict=verdict)
        if number is not None:
            params.number = number
        if repo is not None:
            params.repository = repo
        if resolved_body is not None:
            params.body = resolved_body
        if expected_head_sha is not None:
            params.expected_head_sha = expected_head_sha
        reviewed = await t3.call(PULL_REQUEST_REVIEW, params)
        if as_json:
            echo_json(reviewed)
        else:
            typer.echo(f"Reviewed #{reviewed.number} ({verdict})\t{reviewed.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@pr_app.command("respond")
def pr_respond(
    ctx: typer.Context,
    number: Annotated[int | None, typer.Option("--number", help="PR number.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    review_thread: Annotated[
        str | None, typer.Option("--thread", help="Review thread id to reply to / resolve.")
    ] = None,
    body: Annotated[str | None, typer.Option(help="Comment or reply (`-` reads stdin).")] = None,
    resolved: Annotated[
        bool | None, typer.Option("--resolve/--reopen", help="Resolve or reopen the review thread.")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Comment on a PR, or reply to / resolve a review thread."""
    resolved_body = read_message(body) if body is not None else None

    async def go(t3: T3Client) -> int:
        params = PullRequestRespondInput()
        if number is not None:
            params.number = number
        if repo is not None:
            params.repository = repo
        if review_thread is not None:
            params.review_thread_id = review_thread
        if resolved_body is not None:
            params.body = resolved_body
        if resolved is not None:
            params.resolved = resolved
        result = await t3.call(PULL_REQUEST_RESPOND, params)
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"#{result.number}\t{result.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@pr_app.command("merge")
def pr_merge(
    ctx: typer.Context,
    expected_head_sha: Annotated[
        str, typer.Argument(help="Expected head SHA (from `pyt3 pr show`).")
    ],
    number: Annotated[int | None, typer.Option("--number", help="PR number.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    method: Annotated[
        Literal["merge", "squash", "rebase", "fast-forward"] | None,
        typer.Option(help="Merge method."),
    ] = None,
    auto: Annotated[
        bool, typer.Option("--auto", help="Enable auto-merge once checks pass.")
    ] = False,
    as_json: JsonFlag = False,
) -> None:
    """Merge a pull request."""

    async def go(t3: T3Client) -> int:
        params = PullRequestMergeInput(expected_head_sha=expected_head_sha)
        if number is not None:
            params.number = number
        if repo is not None:
            params.repository = repo
        if method is not None:
            params.method = method
        if auto:
            params.auto = True
        result = await t3.call(PULL_REQUEST_MERGE, params)
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"#{result.number}\t[{result.state}]\t{result.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@pr_app.command("watch")
def pr_watch(
    ctx: typer.Context,
    url: Annotated[str | None, typer.Option("--url", help="PR URL.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    number: Annotated[int | None, typer.Option("--number", help="PR number.")] = None,
    thread: Annotated[str | None, typer.Option("--thread", help="Thread to notify.")] = None,
    until: Annotated[
        Literal["checks", "merged"] | None, typer.Option(help="Watch until checks or merged.")
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Start watching a pull request for CI/merge updates."""

    async def go(t3: T3Client) -> int:
        params = WatchPullRequestInput()
        if url is not None:
            params.url = url
        if repo is not None:
            params.repository = repo
        if number is not None:
            params.number = number
        if thread is not None:
            params.thread_id = thread
        if until is not None:
            params.until = until
        result = await t3.call(WATCH_PULL_REQUEST, params)
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"Watching #{result.number} ({result.state})\t{result.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@pr_app.command("unwatch")
def pr_unwatch(
    ctx: typer.Context,
    url: Annotated[str | None, typer.Option("--url", help="PR URL.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    number: Annotated[int | None, typer.Option("--number", help="PR number.")] = None,
    thread: Annotated[str | None, typer.Option("--thread", help="Thread watching the PR.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Stop watching a pull request."""

    async def go(t3: T3Client) -> int:
        params = UnwatchPullRequestInput()
        if url is not None:
            params.url = url
        if repo is not None:
            params.repository = repo
        if number is not None:
            params.number = number
        if thread is not None:
            params.thread_id = thread
        result = await t3.call(UNWATCH_PULL_REQUEST, params)
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"Unwatched #{result.number}\t{result.url}")
        return EXIT_OK

    run_mcp(ctx, go)


# --- `pyt3 ci` -------------------------------------------------------------------


@ci_app.command("logs")
def ci_logs(
    ctx: typer.Context,
    number: Annotated[int | None, typer.Option("--number", help="PR number.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    check: Annotated[str | None, typer.Option("--check", help="Specific check name.")] = None,
    tail: Annotated[int | None, typer.Option("--tail", min=1, max=2000)] = None,
    as_json: JsonFlag = False,
) -> None:
    """Read tail of a PR's failing CI check logs."""

    async def go(t3: T3Client) -> int:
        params = CiLogsInput()
        if number is not None:
            params.number = number
        if repo is not None:
            params.repository = repo
        if check is not None:
            params.check = check
        if tail is not None:
            params.tail_lines = tail
        result = await t3.call(CI_LOGS, params)
        if as_json:
            echo_json(result)
            return EXIT_OK
        for entry in result.checks:
            typer.echo(f"=== {entry.name} ===")
            if entry.log:
                typer.echo(entry.log)
            elif entry.detail:
                typer.echo(entry.detail)
        return EXIT_OK

    run_mcp(ctx, go)


@ci_app.command("rerun")
def ci_rerun(
    ctx: typer.Context,
    number: Annotated[int | None, typer.Option("--number", help="PR number.")] = None,
    repo: Annotated[str | None, typer.Option("--repo", help="Repository (`owner/repo`).")] = None,
    check: Annotated[str | None, typer.Option("--check", help="Specific check name.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Re-run failing CI checks (or one named check) on a PR."""

    async def go(t3: T3Client) -> int:
        params = CiRerunInput()
        if number is not None:
            params.number = number
        if repo is not None:
            params.repository = repo
        if check is not None:
            params.check = check
        result = await t3.call(CI_RERUN, params)
        if as_json:
            echo_json(result)
            return EXIT_OK
        for entry in result.checks:
            status = "rerun" if entry.rerun else "skipped"
            detail = f" ({entry.detail})" if entry.detail else ""
            typer.echo(f"{entry.name}\t{status}{detail}")
        return EXIT_OK

    run_mcp(ctx, go)


# --- `pyt3 issue` ----------------------------------------------------------------


@issue_app.command("list")
def issue_list(
    ctx: typer.Context,
    project: Annotated[str | None, typer.Option(help="Project id or folder.")] = None,
    state: Annotated[
        Literal["all", "open", "closed"] | None, typer.Option(help="Issue state filter.")
    ] = None,
    query: Annotated[str | None, typer.Option(help="Search query.")] = None,
    limit: Annotated[int | None, typer.Option(min=1, max=100)] = None,
    as_json: JsonFlag = False,
) -> None:
    """List tracker issues."""

    async def go(t3: T3Client) -> int:
        params = ListIssuesInput()
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        if state is not None:
            params.state = state
        if query is not None:
            params.query = query
        if limit is not None:
            params.limit = limit
        listed = await t3.call(LIST_ISSUES, params)
        if as_json:
            echo_json(listed)
            return EXIT_OK
        if not listed.issues:
            typer.echo("No issues.")
            return EXIT_OK
        for issue in listed.issues:
            typer.echo(f"{issue.display_key}\t[{issue.state.name}]\t{issue.title}\t{issue.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@issue_app.command("show")
def issue_show(
    ctx: typer.Context,
    ref: Annotated[str, typer.Argument(help="Issue key (e.g. PROJ-12, #42) or full URL.")],
    project: Annotated[str | None, typer.Option(help="Project id or folder.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Read an issue and its comments."""

    async def go(t3: T3Client) -> int:
        params = (
            ReadIssueInput(url=ref)
            if ref.startswith(("http://", "https://"))
            else ReadIssueInput(key=ref)
        )
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        issue = await t3.call(READ_ISSUE, params)
        if as_json:
            echo_json(issue)
            return EXIT_OK
        typer.echo(f"{issue.display_key} {issue.title}  [{issue.state.name}]")
        typer.echo(issue.url)
        if issue.body:
            typer.echo(f"\n{issue.body}")
        return EXIT_OK

    run_mcp(ctx, go)


@issue_app.command("create")
def issue_create(
    ctx: typer.Context,
    title: Annotated[str, typer.Argument(help="Issue title.")],
    body: Annotated[str | None, typer.Option(help="Issue body (`-` reads stdin).")] = None,
    project: Annotated[str | None, typer.Option(help="Project id or folder.")] = None,
    scope: Annotated[str | None, typer.Option(help="Tracker scope/team/repo.")] = None,
    label: Annotated[list[str] | None, typer.Option("--label")] = None,
    assignee: Annotated[list[str] | None, typer.Option("--assignee")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Create an issue in the configured tracker."""
    resolved_body = read_message(body) if body is not None else None

    async def go(t3: T3Client) -> int:
        params = CreateIssueInput(title=title)
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        if scope is not None:
            params.scope = scope
        if resolved_body is not None:
            params.body = resolved_body
        if label:
            params.labels = list(label)
        if assignee:
            params.assignees = list(assignee)
        created = await t3.call(CREATE_ISSUE, params)
        if as_json:
            echo_json(created)
        else:
            typer.echo(f"{created.display_key}\t{created.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@issue_app.command("comment")
def issue_comment(
    ctx: typer.Context,
    ref: Annotated[str, typer.Argument(help="Issue key or URL.")],
    body: Annotated[str, typer.Argument(help="Comment text (`-` reads stdin).")],
    project: Annotated[str | None, typer.Option(help="Project id or folder.")] = None,
    audience: Annotated[
        Literal["internal", "public"] | None,
        typer.Option(help="Comment visibility (for trackers that support internal notes)."),
    ] = None,
    as_json: JsonFlag = False,
) -> None:
    """Post a comment on an issue."""
    text = read_message(body)

    async def go(t3: T3Client) -> int:
        params = (
            CommentOnIssueInput(url=ref, body=text)
            if ref.startswith(("http://", "https://"))
            else CommentOnIssueInput(key=ref, body=text)
        )
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        if audience is not None:
            params.audience = audience
        result = await t3.call(COMMENT_ON_ISSUE, params)
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"Commented on {result.key}\t{result.url}")
        return EXIT_OK

    run_mcp(ctx, go)


@issue_app.command("state")
def issue_state(
    ctx: typer.Context,
    ref: Annotated[str, typer.Argument(help="Issue key or URL.")],
    state: Annotated[str, typer.Argument(help="Target state name (e.g. closed, Done).")],
    project: Annotated[str | None, typer.Option(help="Project id or folder.")] = None,
    as_json: JsonFlag = False,
) -> None:
    """Change an issue's state."""
    if not state.strip():
        fail("state must not be empty")

    async def go(t3: T3Client) -> int:
        params = (
            SetIssueStateInput(url=ref, state=state)
            if ref.startswith(("http://", "https://"))
            else SetIssueStateInput(key=ref, state=state)
        )
        if project is not None:
            params.project_id = await resolve_project(t3, project)
        result = await t3.call(SET_ISSUE_STATE, params)
        if as_json:
            echo_json(result)
        else:
            typer.echo(f"{result.key} -> {state}\t{result.url}")
        return EXIT_OK

    run_mcp(ctx, go)


def register(app: typer.Typer) -> None:
    """Register `pr`, `ci`, and `issue` subcommand groups."""
    app.add_typer(pr_app, name="pr", rich_help_panel="Subcommand Groups")
    app.add_typer(ci_app, name="ci", rich_help_panel="Subcommand Groups")
    app.add_typer(issue_app, name="issue", rich_help_panel="Subcommand Groups")
