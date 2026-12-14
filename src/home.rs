//! The disposable sandbox home.
//!
//! Activation runs as container root first, but the payload and everything it
//! creates run as the invoking user, so `TempDir` can remove the leftovers
//! without help.

use std::path::Path;

use crate::error::{Error, Result};

pub struct SandboxHome {
    dir: tempfile::TempDir,
}

impl SandboxHome {
    pub fn create() -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("nwrap-home.")
            .tempdir()
            .map_err(|error| Error::from_io("cannot create a temporary home directory", &error))?;
        Ok(Self { dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}
