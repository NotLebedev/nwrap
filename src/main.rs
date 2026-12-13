//! Launcher for the bubblewrap/Nix sandbox: parses the CLI and the config
//! files, resolves them into a `Config`, builds the base profile, and runs
//! `bwrap` with the resolved arguments.

mod bwrap;
mod cli;
mod config;
mod envs;
mod error;
mod home;
mod mount;
mod nix;
mod paths;
mod signal;

use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bwrap::Layout;
use error::{Error, Result};
use home::SandboxHome;
use paths::PathContext;
use signal::IgnoreSigint;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            error.report();
            error.exit_code()
        }
    }
}

fn run() -> Result<ExitCode> {
    let options = cli::parse()?;
    let paths = PathContext::from_env()?;
    let config = config::load(&options, &paths)?;

    let nix = nix::find_executable()?;
    nix::ensure_daemon()?;
    let sandbox_base = nix::build_base_profile(&paths)?;
    let shell = resolve_shell(&sandbox_base)?;
    let etc_entries = bwrap::etc_entries(&sandbox_base)?;
    let home = SandboxHome::create()?;
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    let layout = Layout {
        nix_bin_dir: nix.parent().unwrap_or_else(|| Path::new("/")).to_path_buf(),
        sandbox_base,
        etc_entries,
        shell,
        sandbox_home: home.path().to_path_buf(),
        workspace: paths.cwd().to_path_buf(),
    };

    let term = std::env::var("TERM").ok();
    bwrap::ensure_mount_sources(&config)?;
    let argv = bwrap::run_argv(&config, &layout, interactive, term.as_deref());
    // The guard is dropped before the home is cleaned up, so a second Ctrl-C
    // during cleanup behaves normally again.
    let _sigint = interactive.then(IgnoreSigint::install).transpose()?;
    bwrap::run(&argv)?;
    Ok(ExitCode::SUCCESS)
}

/// The base profile's `shell` is the default command inside the sandbox.
fn resolve_shell(sandbox_base: &Path) -> Result<PathBuf> {
    let shell = sandbox_base.join("shell");
    fs::canonicalize(&shell).map_err(|error| {
        Error::from_io(
            &format!("base profile has no usable shell ({})", shell.display()),
            &error,
        )
    })
}
