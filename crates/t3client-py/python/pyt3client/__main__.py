"""The `pyt3` command."""

import signal
import sys

from pyt3client._pyt3client import run_cli


def main() -> None:
    # Python only notes a Ctrl-C for later, and Rust code never gets back to it.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    sys.exit(run_cli(["pyt3", *sys.argv[1:]]))


if __name__ == "__main__":
    main()
