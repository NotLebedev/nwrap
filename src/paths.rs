//! Turning user-supplied paths into paths the launcher can use.
//!
//! Only `~` and relative paths are handled. Symlinks are left alone and `..` is
//! not collapsed: podman and the kernel resolve those, and rewriting them here
//! would produce mount strings that no longer match what the user typed.

use std::env;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

#[derive(Debug, Clone)]
pub struct PathContext {
    home: PathBuf,
    cwd: PathBuf,
    config_home: PathBuf,
}

impl PathContext {
    #[cfg(test)]
    pub fn new(home: PathBuf, cwd: PathBuf, config_home: PathBuf) -> Self {
        Self {
            home,
            cwd,
            config_home,
        }
    }

    pub fn from_env() -> Result<Self> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| Error::new("HOME is not set, so `~` cannot be expanded"))?;
        let cwd = env::current_dir()
            .map_err(|error| Error::from_io("cannot determine the current directory", &error))?;
        let config_home = env::var_os("XDG_CONFIG_HOME").map_or_else(
            || home.join(".config"),
            |value| {
                let value = PathBuf::from(value);
                if value.is_absolute() {
                    value
                } else {
                    cwd.join(value)
                }
            },
        );
        Ok(Self {
            home,
            cwd,
            config_home,
        })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn config_home(&self) -> &Path {
        &self.config_home
    }

    /// Expand `~` and make `raw` absolute against the working directory.
    pub fn expand(&self, raw: &str) -> Result<PathBuf> {
        if raw.is_empty() {
            return Err(Error::new("empty path"));
        }
        if raw == "~" {
            return Ok(self.home.clone());
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            return Ok(self.home.join(rest));
        }
        if raw.starts_with('~') {
            return Err(Error::new(format!(
                "cannot expand `{raw}`: only `~` and `~/...` are supported"
            )));
        }
        if Path::new(raw).is_absolute() {
            return Ok(PathBuf::from(raw));
        }
        Ok(self.cwd.join(raw))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn context() -> PathContext {
        PathContext::new(
            PathBuf::from("/home/nixdev"),
            PathBuf::from("/work/project"),
            PathBuf::from("/home/nixdev/.config"),
        )
    }

    #[test]
    fn expands_tilde_to_the_home_directory() {
        assert_eq!(
            context().expand("~").ok(),
            Some(PathBuf::from("/home/nixdev"))
        );
        assert_eq!(
            context().expand("~/.pi").ok(),
            Some(PathBuf::from("/home/nixdev/.pi"))
        );
    }

    #[test]
    fn absolute_paths_pass_through_untouched() {
        // `..` is deliberately not normalized; podman resolves it.
        assert_eq!(
            context().expand("/data/../cache").ok(),
            Some(PathBuf::from("/data/../cache"))
        );
    }

    #[test]
    fn relative_paths_are_taken_from_the_working_directory() {
        assert_eq!(
            context().expand("fixtures").ok(),
            Some(PathBuf::from("/work/project/fixtures"))
        );
    }

    #[test]
    fn other_users_homes_are_rejected() {
        let error = context().expand("~other/data").err();
        assert!(
            error
                .as_ref()
                .is_some_and(|error| error.to_string().contains("only `~`")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn empty_paths_are_rejected() {
        assert!(context().expand("").is_err());
    }
}
