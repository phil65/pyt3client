"""Extended result type returned by `T3Client.wait_for_thread`."""

from typing import Self

from pyt3client.models.tools import ThreadWaitOutput


class ThreadWaitResult(ThreadWaitOutput):
    """`ThreadWaitOutput` plus whether the wait stopped because the thread needs human input."""

    needs_input: bool = False
    """True when `t3_thread_read` reported pending requests blocking the thread."""

    @classmethod
    def from_wait(cls, output: ThreadWaitOutput, *, needs_input: bool = False) -> Self:
        """Wrap a `ThreadWaitOutput` from `t3_thread_wait` with `needs_input`."""
        data = output.model_dump(by_alias=True)
        data["needs_input"] = needs_input
        return cls.model_validate(data)
