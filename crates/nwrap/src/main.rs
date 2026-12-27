//! Launcher for the bubblewrap/Nix sandbox: parses the CLI and the config
//! file, resolves them into a `Config`, and runs `bwrap` with the resolved
//! arguments.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

use bwrap::Layout;
use signal::IgnoreSigint;

mod bwrap;
mod cli;
mod config;
mod mount;
mod signal;
mod userns;
mod validate_host;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let options = match cli::parse() {
        Ok(options) => options,
        Err(code) => return Ok(code),
    };

    // On Linux current_dir uses getcwd, not the shell's possibly symlinked PWD.
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;
    let default_config = xdg::BaseDirectories::with_prefix("nwrap")
        .get_config_file("config.json")
        .context("could not find configuration directory")?;
    let config = config::load(&options, &cwd, &default_config)?;
    config.check_workspace(&cwd, options.allow_untrusted_workspace)?;

    let identity = userns::current()?;
    if let Err(error) = validate_host::check(&config.base) {
        eprintln!("nwrap: not safe to run on this host: {error:#}");
        return Ok(ExitCode::from(2));
    }
    let host_home = host_home()?;
    let workspace_target = bwrap::workspace_target(&cwd, &host_home);
    let sandbox_home = tempfile::Builder::new()
        .prefix("nwrap-home.")
        .tempdir()
        .context("cannot create a temporary home directory")?;
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    let layout = Layout {
        sandbox_base: config.base.clone(),
        home: host_home,
        sandbox_home: sandbox_home.path().to_path_buf(),
        workspace: cwd,
        workspace_target,
    };

    bwrap::validate_mounts(&config, &layout)?;

    let term = std::env::var_os("TERM");
    mount::prepare(
        &config.mounts,
        &layout.home,
        &layout.sandbox_home,
        &layout.workspace,
        &layout.workspace_target,
    )?;
    let argv = bwrap::run_argv(&config, &layout, &identity, interactive, term.as_deref());
    // The guard is dropped before `sandbox_home` is cleaned up, so a second
    // Ctrl-C during cleanup behaves normally again.
    let _sigint = interactive.then(IgnoreSigint::install).transpose()?;
    bwrap::run(&layout, &identity, &argv, config.containers)
}

/// The host home path becomes the sandbox HOME and the mount point for the
/// disposable home, so paths under it keep the same absolute location.
fn host_home() -> Result<PathBuf> {
    let home = std::env::home_dir().context("HOME is not set")?;
    if !home.is_absolute() || home == Path::new("/") {
        bail!(
            "HOME must be an absolute path other than /, got {}",
            home.display()
        );
    }
    Ok(home)
}
