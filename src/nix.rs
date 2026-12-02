//! Host nix: locating the executable, checking the daemon, and building the
//! base profile.
//!
//! The sandbox mounts `/nix/store` from the host read-only, so everything the
//! container runs has to be a store path already. That is why a `nix` from a
//! profile outside the store is rejected instead of quietly producing a
//! container where nothing works.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result, status_code};
use crate::podman::DAEMON_SOCKET;

pub const STORE: &str = "/nix/store";
/// Base flake that defines the tools every sandbox starts from.
///
/// It consumes this repository as a `path:` input, and Nix pins path inputs by
/// their NAR hash. Editing the repository therefore invalidates the base flake
/// until it is re-locked:
///
/// ```console
/// cd ~/.config/podman-nix-dev/tools && nix flake lock --update-input sandboxLib
/// ```
const BASE_FLAKE: &str = ".config/podman-nix-dev/tools";
/// Retained profile, so repeated runs do not rebuild the base.
const OUT_LINK: &str = ".cache/podman-nix-dev/sandboxBase";

pub fn find_executable() -> Result<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    find_in(&path)
}

/// Resolve the first executable `nix` on `path` and insist it lives in the
/// store. Split from [`find_executable`] so tests can supply their own search
/// path.
pub fn find_in(path: &OsStr) -> Result<PathBuf> {
    for dir in env::split_paths(path) {
        let candidate = dir.join("nix");
        let Ok(metadata) = fs::metadata(&candidate) else {
            continue;
        };
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            continue;
        }
        let resolved = fs::canonicalize(&candidate).map_err(|error| {
            Error::from_io(&format!("cannot resolve {}", candidate.display()), &error)
        })?;
        if resolved.starts_with(STORE) {
            return Ok(resolved);
        }
        return Err(Error::with_code(
            format!(
                "host 'nix' resolved to ({}), which is not inside {STORE}. \
                 podman-nix-dev bind-mounts {STORE} read-only, so the nix executable and \
                 its dependencies must live in the store to be usable inside the container.",
                resolved.display()
            ),
            127,
        ));
    }
    Err(Error::with_code(
        "no 'nix' executable was found on the host PATH.",
        127,
    ))
}

/// Fail early with a distinct status when the daemon everything relies on is
/// not running: the later `nix build` error would be much less obvious.
pub fn ensure_daemon() -> Result<()> {
    let entries = match fs::read_dir(DAEMON_SOCKET) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Error::with_code(
                format!(
                    "nix daemon socket directory not found: {DAEMON_SOCKET}. \
                     The launcher relies on a local nix daemon (NIX_REMOTE=daemon). \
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

/// Build (or reuse) the base profile and return the store path it points at.
///
/// Output is inherited rather than captured: on success `--quiet` keeps it
/// silent, and on failure nix's own message already explains what is wrong.
pub fn build_base_profile(home: &Path) -> Result<PathBuf> {
    let flake = home.join(BASE_FLAKE);
    let out_link = home.join(OUT_LINK);
    if let Some(parent) = out_link.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            Error::from_io(&format!("cannot create {}", parent.display()), &error)
        })?;
    }

    let status = Command::new("nix")
        .args(["build", "--extra-experimental-features"])
        .arg("nix-command flakes")
        .args(["--quiet", "--out-link"])
        .arg(&out_link)
        .arg(format!("{}#sandboxBase", flake.display()))
        .env("NIX_REMOTE", "daemon")
        .status()
        .map_err(|error| Error::from_io("cannot run the base profile build with nix", &error))?;
    if !status.success() {
        return Err(Error::silent(status_code(status)));
    }

    fs::canonicalize(&out_link).map_err(|error| {
        Error::from_io(
            &format!("cannot resolve the base profile {}", out_link.display()),
            &error,
        )
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn missing_nix_is_reported_with_127() {
        let error = find_in(OsStr::new("/nonexistent/bin")).err();
        assert!(
            error
                .as_ref()
                .is_some_and(|error| error.to_string().contains("no 'nix' executable")),
            "unexpected result: {error:?}"
        );
        assert_eq!(error.map(|error| error.code()), Some(127));
    }

    #[test]
    fn nix_outside_the_store_is_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let nix = root.path().join("nix");
        fs::write(&nix, "#!/bin/sh\n").expect("write fake nix");
        fs::set_permissions(&nix, fs::Permissions::from_mode(0o755)).expect("chmod");

        let error = find_in(root.path().as_os_str()).err();

        assert!(
            error
                .as_ref()
                .is_some_and(|error| error.to_string().contains("not inside /nix/store")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn non_executable_nix_is_skipped() {
        let root = tempfile::tempdir().expect("temp dir");
        let nix = root.path().join("nix");
        fs::write(&nix, "").expect("write fake nix");
        fs::set_permissions(&nix, fs::Permissions::from_mode(0o644)).expect("chmod");

        assert!(find_in(root.path().as_os_str()).is_err());
    }
}
