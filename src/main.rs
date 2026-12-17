//! Launcher for the bubblewrap/Nix sandbox: parses the CLI and the config
//! file, resolves them into a `Config`, and runs `bwrap` with the resolved
//! arguments.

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
mod userns;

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

    let reserved = envs::reserved_from_profile(&config.base)?;
    envs::validate_reserved(&config.env, &reserved)?;

    nix::ensure_daemon()?;

    // The sandbox identities are environment prerequisites; check them before
    // touching the base profile.
    let identity = userns::current()?;
    userns::ensure_helpers()?;

    let sandbox_base = config.base.clone();
    let shell = resolve_shell(&sandbox_base)?;
    let host_home = host_home()?;
    let workspace_target = bwrap::workspace_target(paths.cwd(), &host_home);
    let sandbox_home = SandboxHome::create()?;
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    let layout = Layout {
        sandbox_base,
        shell,
        home: host_home,
        sandbox_home: sandbox_home.path().to_path_buf(),
        workspace: paths.cwd().to_path_buf(),
        workspace_target,
    };

    let term = std::env::var("TERM").ok();
    bwrap::ensure_mount_sources(&config)?;
    bwrap::prepare_mount_destinations(&config, &layout)?;
    let argv = bwrap::run_argv(&config, &layout, &identity, interactive, term.as_deref());
    // The guard is dropped before the home is cleaned up, so a second Ctrl-C
    // during cleanup behaves normally again.
    let _sigint = interactive.then(IgnoreSigint::install).transpose()?;
    bwrap::run(&layout, &identity, &argv)?;
    Ok(ExitCode::SUCCESS)
}

/// The base profile's `shell` is the default command inside the sandbox.
fn resolve_shell(sandbox_base: &Path) -> Result<PathBuf> {
    if !sandbox_base.is_dir() {
        return Err(Error::new(format!(
            "base profile is not a directory: {}",
            sandbox_base.display()
        )));
    }
    let shell = sandbox_base.join("shell");
    fs::canonicalize(&shell).map_err(|error| {
        Error::from_io(
            &format!("base profile has no usable shell ({})", shell.display()),
            &error,
        )
    })
}

/// The host home path becomes the sandbox HOME and the mount point for the
/// disposable home, so paths under it keep the same absolute location.
fn host_home() -> Result<PathBuf> {
    let home = std::env::home_dir().ok_or_else(|| Error::new("HOME is not set"))?;
    if !home.is_absolute() || home == Path::new("/") {
        return Err(Error::new(format!(
            "HOME must be an absolute path other than /, got {}",
            home.display()
        )));
    }
    Ok(home)
}
