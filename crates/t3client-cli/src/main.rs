//! The `pyt3` command.

use std::process::ExitCode;

fn main() -> ExitCode {
    t3client_cli::main_with(std::env::args_os()).into()
}
