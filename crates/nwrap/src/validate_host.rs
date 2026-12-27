//! Host prerequisites that can be checked before setting up the sandbox.
//!
//! The real `unshare` and Bubblewrap startup check that the required ID
//! mappings, namespaces, and mounts work. Nix daemon trust is checked later,
//! inside the sandbox with the payload's credentials.

use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::mount::NIX_DAEMON_DIR;
use crate::userns;

const LEGACY_TIOCSTI: &str = "/proc/sys/dev/tty/legacy_tiocsti";

pub fn check(base: &Path) -> Result<()> {
    check_terminal()?;
    check_daemon_socket()?;
    check_base_profile(base)?;
    userns::ensure_helpers()
}

fn check_terminal() -> Result<()> {
    let value = fs::read_to_string(LEGACY_TIOCSTI).with_context(|| {
        format!(
            "cannot verify dev.tty.legacy_tiocsti=0 at {LEGACY_TIOCSTI}; nwrap requires a kernel with the Linux 6.2 TIOCSTI control or a backport"
        )
    })?;
    ensure!(
        value.trim() == "0",
        "dev.tty.legacy_tiocsti must be 0, found {:?}",
        value.trim()
    );
    Ok(())
}

fn check_daemon_socket() -> Result<()> {
    let path = Path::new(NIX_DAEMON_DIR).join("socket");
    let metadata = fs::metadata(&path).with_context(|| {
        format!(
            "cannot access the local Nix daemon socket at {}; is nix-daemon running?",
            path.display()
        )
    })?;
    ensure!(
        metadata.file_type().is_socket(),
        "the local Nix daemon socket {} is not a Unix socket",
        path.display()
    );
    Ok(())
}

fn check_base_profile(base: &Path) -> Result<()> {
    ensure!(
        base.is_dir(),
        "base profile is not a directory: {}",
        base.display()
    );
    let shell = base.join("shell");
    fs::metadata(&shell)
        .with_context(|| format!("base profile has no usable shell ({})", shell.display()))?;
    for script in ["enter", "check-nix-and-exec"] {
        let path = base.join(script);
        ensure!(
            fs::metadata(&path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0),
            "base profile has no executable {}: rebuild it with the current lib.buildSandbox",
            path.display()
        );
    }
    Ok(())
}
