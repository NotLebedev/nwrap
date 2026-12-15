//! Host nix daemon check.
//!
//! The sandbox gets its `nix` from the base profile and shares the host store
//! and daemon through the mounted socket. Fail early with a distinct status
//! when that socket is missing instead of letting later nix errors speak.

use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;

use crate::bwrap::DAEMON_SOCKET;
use crate::error::{Error, Result};

/// Fail early with a distinct status when the daemon everything relies on is
/// not running: the later nix error would be much less obvious.
pub fn ensure_daemon() -> Result<()> {
    let entries = match fs::read_dir(DAEMON_SOCKET) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::with_code(
                format!(
                    "nix daemon socket directory not found: {DAEMON_SOCKET}. \
                     The sandbox relies on a local nix daemon (NIX_REMOTE=daemon). \
                     Install one (e.g. 'systemctl enable --now nix-daemon' on the host, \
                     or run 'nix-daemon &' as root) and try again."
                ),
                2,
            ));
        }
        Err(error) => {
            return Err(Error::from_io(
                &format!("cannot read {DAEMON_SOCKET}"),
                &error,
            ));
        }
    };

    let has_socket = entries.flatten().any(|entry| {
        entry
            .file_type()
            .is_ok_and(|file_type| file_type.is_socket())
    });
    if has_socket {
        return Ok(());
    }
    Err(Error::with_code(
        format!(
            "no nix daemon socket found in {DAEMON_SOCKET}. The directory exists but \
             contains no socket — is the daemon running? Start it (e.g. 'systemctl \
             enable --now nix-daemon' or 'nix-daemon &') and try again."
        ),
        2,
    ))
}
