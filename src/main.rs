//! Launcher for the bubblewrap/Nix sandbox: parses the CLI and the config
//! file, resolves them into a `Config`, and runs `bwrap` with the resolved
//! arguments.

use std::fmt;
use std::fs;
use std::io::{self, IsTerminal};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

use nwrap::bwrap::{self, Layout};
use nwrap::config;
use nwrap::containers;
use nwrap::signal::IgnoreSigint;
use nwrap::{cli, mount, userns};

#[derive(Debug)]
struct ExitError {
    code: u8,
    message: String,
}

impl ExitError {
    fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for ExitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExitError {}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            error
                .downcast_ref::<ExitError>()
                .map_or(ExitCode::FAILURE, |err| ExitCode::from(err.code))
        }
    }
}

fn run() -> Result<ExitCode> {
    let options = match cli::parse() {
        Ok(options) => options,
        Err(code) => return Ok(code),
    };

    let cwd = std::env::current_dir().context("cannot determine the current directory")?;
    let default_config = xdg::BaseDirectories::with_prefix("nwrap")
        .get_config_file("config.json")
        .context("could not find configuration directory")?;
    let config = config::load(&options, &cwd, &default_config)?;

    ensure_nix_daemon()?;

    // The sandbox identities are environment prerequisites; check them before
    // touching the base profile.
    let identity = userns::current()?;
    userns::ensure_helpers()?;

    let sandbox_base = config.base.clone();
    ensure_base_profile(&sandbox_base)?;
    let host_home = host_home()?;
    let workspace_target = bwrap::workspace_target(&cwd, &host_home);
    let sandbox_home = tempfile::Builder::new()
        .prefix("nwrap-home.")
        .tempdir()
        .context("cannot create a temporary home directory")?;
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    let (guest_ids, _guest_ids_dir) = if config.containers {
        let (dir, ids) = containers::prepare_guest_ids(&identity)?;
        (Some(ids), Some(dir))
    } else {
        (None, None)
    };

    let layout = Layout {
        sandbox_base,
        home: host_home,
        sandbox_home: sandbox_home.path().to_path_buf(),
        workspace: cwd,
        workspace_target,
        guest_ids,
    };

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
    bwrap::run(&layout, &identity, &argv)
}

/// Fail early with exit status 2 when the host nix daemon socket is missing.
fn ensure_nix_daemon() -> Result<()> {
    let entries = match fs::read_dir(bwrap::DAEMON_SOCKET) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ExitError::new(
                2,
                format!(
                    "nix daemon socket directory not found: {}. \
                     The sandbox relies on a local nix daemon (NIX_REMOTE=daemon). \
                     Install one (e.g. 'systemctl enable --now nix-daemon' on the host, \
                     or run 'nix-daemon &' as root) and try again.",
                    bwrap::DAEMON_SOCKET
                ),
            )
            .into());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", bwrap::DAEMON_SOCKET));
        }
    };

    let has_socket = entries
        .flatten()
        .any(|entry| entry.file_type().is_ok_and(|kind| kind.is_socket()));
    if !has_socket {
        return Err(ExitError::new(
            2,
            format!(
                "no nix daemon socket found in {}. The directory exists but \
                 contains no socket — is the daemon running? Start it (e.g. 'systemctl \
                 enable --now nix-daemon' or 'nix-daemon &') and try again.",
                bwrap::DAEMON_SOCKET
            ),
        )
        .into());
    }
    Ok(())
}

/// Check that the configured base profile exists and provides `shell`.
fn ensure_base_profile(sandbox_base: &Path) -> Result<()> {
    if !sandbox_base.is_dir() {
        bail!(
            "base profile is not a directory: {}",
            sandbox_base.display()
        );
    }
    let shell = sandbox_base.join("shell");
    fs::metadata(&shell)
        .with_context(|| format!("base profile has no usable shell ({})", shell.display()))?;
    Ok(())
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
