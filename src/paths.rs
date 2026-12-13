//! Locations used by the launcher: configuration discovery and the working
//! directory.
//!
//! Command-line paths may be relative: they are resolved against the working
//! directory. `~` is never expanded here; the shell must have expanded it first.
//! Config files only accept absolute paths: `~` and relative paths are rejected
//! because they must not depend on the user or working directory.
//! Symlinks and `..` are left alone: `bwrap` and the kernel resolve those, and
//! rewriting them would produce mount strings that no longer match what the
//! user typed.

use std::env;
use std::path::{Path, PathBuf};

#[cfg(test)]
use tempfile::TempDir;

use crate::error::{Error, Result};

#[derive(Debug, Clone)]
pub struct PathContext {
    cwd: PathBuf,
    config: PathBuf,
    local_config: PathBuf,
    flake: PathBuf,
    out_link: PathBuf,
}

impl PathContext {
    #[cfg(test)]
    pub fn test_new(temp_dir: &TempDir) -> Self {
        let root = temp_dir.path();
        Self {
            cwd: root.join("project"),
            config: root.join(".config/nwrap/config.toml"),
            local_config: root.join("project/.nwrap.toml"),
            flake: root.join(".config/nwrap/tools"),
            out_link: root.join(".cache/nwrap/out_link"),
        }
    }

    pub fn from_env() -> Result<Self> {
        let cwd = env::current_dir()
            .map_err(|error| Error::from_io("cannot determine the current directory", &error))?;

        let project_dirs = xdg::BaseDirectories::with_prefix("nwrap");

        let config = project_dirs.get_config_file("config.toml");
        let local_config = cwd.join(".nwrap.toml");
        let flake = project_dirs.get_config_file("tools");
        let out_link = project_dirs.get_cache_file("out_link");

        let (Some(config), Some(flake), Some(out_link)) = (config, flake, out_link) else {
            return Err(Error::new("could not find configuration directory"));
        };

        Ok(Self {
            cwd,
            config,
            local_config,
            flake,
            out_link,
        })
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn config(&self) -> &Path {
        &self.config
    }

    pub fn local_config(&self) -> &Path {
        &self.local_config
    }

    pub fn flake(&self) -> &Path {
        &self.flake
    }

    pub fn out_link(&self) -> &Path {
        &self.out_link
    }
}
