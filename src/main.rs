//! Launcher for the Podman/Nix sandbox: parses the CLI, then hands the
//! resolved options to the sandbox runner.

mod cli;

use std::process::ExitCode;

fn main() -> ExitCode {
    match cli::parse() {
        Ok(_options) => ExitCode::SUCCESS,
        Err(code) => code,
    }
}
