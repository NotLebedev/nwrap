//! The disposable container home.
//!
//! Cleanup needs `podman unshare`: with `--userns=keep-id`, processes that run
//! as root inside the container map to a subuid outside, so the files they
//! create cannot be removed by the invoking user directly.

use std::path::Path;
use std::process::Command;

use crate::error::{Error, Result};

pub struct SandboxHome {
    dir: tempfile::TempDir,
}

impl SandboxHome {
    pub fn create() -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("podman-nix-dev-home.")
            .tempdir()
            .map_err(|error| Error::from_io("cannot create a temporary home directory", &error))?;
        Ok(Self { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for SandboxHome {
    fn drop(&mut self) {
        // Best effort, like the Nushell version: a leftover directory is not
        // worth turning a successful run into a failure report.
        let _ = Command::new("podman")
            .args(["unshare", "rm", "-rf"])
            .arg(self.dir.path())
            .status();
        // `TempDir` then tries a plain removal, which succeeds when nothing
        // inside was created by the container root.
    }
}
