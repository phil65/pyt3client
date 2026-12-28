"""The typed handle of an MCP tool."""

from dataclasses import dataclass, field
from typing import TYPE_CHECKING


if TYPE_CHECKING:
    from collections.abc import Callable


@dataclass(frozen=True, slots=True)
class ToolSpec[InputT, OutputT]:
    """A T3 Code MCP tool: its wire name plus the types of its arguments and result.

    `pyt3client.tools` has one for every tool in the snapshot. Declare one yourself for a tool
    of a newer server: `T3Client.call` then sends and returns values without checking them.
    """

    name: str
    """Tool name as advertised in `tools/list`, such as `t3_thread_launch`."""
    read_only: bool = field(default=False, kw_only=True)
    """The tool's `readOnlyHint`. Read-only sign-ins can call only these tools."""
    _types: Callable[[InputT], OutputT] | None = field(
        default=None, init=False, repr=False, compare=False
    )
    """For type checkers only: what makes `InputT` and `OutputT` part of the type."""
