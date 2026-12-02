//! Config files.
//!
//! Two TOML files can contribute mounts and environment variables: one in the
//! user's config directory and one in the project. Unknown keys are rejected so
//! that a typo cannot silently do nothing, and environment values must be
//! strings (podman would only stringify everything anyway).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::paths::PathContext;

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub mounts: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// The merged result of every config file that was read.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ConfigSet {
    pub mounts: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Messages describing what was loaded; printed by the caller, which keeps
    /// this module free of side effects beyond reading files.
    pub notices: Vec<String>,
}

impl ConfigSet {
    /// Fold one config file into this set: mounts append, environment keys from
    /// `config` overwrite earlier ones, and `notice` is recorded for printing.
    pub fn merge(&mut self, config: Config, notice: impl Into<String>) {
        self.mounts.extend(config.mounts);
        self.env.extend(config.env);
        self.notices.push(notice.into());
    }
}

pub fn parse_str(text: &str, path: &Path) -> Result<Config> {
    toml::from_str(text)
        .map_err(|error| Error::new(format!("config file ({}): {error}", path.display())))
}

fn read(path: &Path) -> Result<Config> {
    let text = fs::read_to_string(path)
        .map_err(|error| Error::from_io(&format!("cannot read {}", path.display()), &error))?;
    parse_str(&text, path)
}

/// Locations consulted when `--config` was not given.
pub struct Discovery {
    pub user: PathBuf,
    pub project: PathBuf,
}

pub fn discovery(ctx: &PathContext) -> Discovery {
    Discovery {
        user: ctx.config_home().join("podman-nix-dev").join("config.toml"),
        project: ctx.cwd().join(".podman-nix-dev.toml"),
    }
}

pub fn load(explicit: Option<&str>, no_config: bool, ctx: &PathContext) -> Result<ConfigSet> {
    if no_config {
        return Ok(ConfigSet::default());
    }
    if let Some(raw) = explicit {
        let path = ctx.expand(raw)?;
        let config = read(&path)?;
        return Ok(ConfigSet {
            mounts: config.mounts,
            env: config.env,
            notices: Vec::new(),
        });
    }

    let discovery = discovery(ctx);
    let mut merged = ConfigSet::default();
    for (kind, path) in [("user", &discovery.user), ("project", &discovery.project)] {
        if path.is_file() {
            merged.merge(
                read(path)?,
                format!("using {kind} config: {}", path.display()),
            );
        }
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn context(root: &Path) -> PathContext {
        PathContext::new(
            root.join("home"),
            root.join("project"),
            root.join("config-home"),
        )
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap_or(path)).expect("create parent directory");
        fs::write(path, text).expect("write file");
    }

    #[test]
    fn unknown_keys_are_errors() {
        let error = parse_str("image = \"alpine\"\n", Path::new("/cfg.toml")).err();
        assert!(
            error
                .as_ref()
                .is_some_and(|error| error.to_string().contains("unknown field")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn environment_values_must_be_strings() {
        assert!(parse_str("[env]\nPORT = 8080\n", Path::new("/cfg.toml")).is_err());
        assert!(parse_str("[env]\nPORT = \"8080\"\n", Path::new("/cfg.toml")).is_ok());
    }

    #[test]
    fn empty_config_is_allowed() {
        assert_eq!(
            parse_str("", Path::new("/cfg.toml")).ok(),
            Some(Config::default())
        );
    }

    #[test]
    fn user_and_project_configs_merge() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = context(root.path());
        let discovery = discovery(&ctx);
        write(
            &discovery.user,
            "mounts = [\"/u:/u:ro\"]\n[env]\nU = \"u\"\nBOTH = \"user\"\n",
        );
        write(
            &discovery.project,
            "mounts = [\"/p:/p:rw\"]\n[env]\nBOTH = \"proj\"\nP = \"p\"\n",
        );

        let loaded = load(None, false, &ctx).expect("load configs");

        assert_eq!(loaded.mounts, vec!["/u:/u:ro", "/p:/p:rw"]);
        assert_eq!(loaded.env.get("U").map(String::as_str), Some("u"));
        assert_eq!(loaded.env.get("P").map(String::as_str), Some("p"));
        assert_eq!(loaded.env.get("BOTH").map(String::as_str), Some("proj"));
        assert_eq!(
            loaded.notices,
            vec![
                format!("using user config: {}", discovery.user.display()),
                format!("using project config: {}", discovery.project.display()),
            ]
        );
    }

    #[test]
    fn missing_configs_are_not_an_error() {
        let root = tempfile::tempdir().expect("temp dir");
        assert_eq!(
            load(None, false, &context(root.path())).ok(),
            Some(ConfigSet::default())
        );
    }

    #[test]
    fn no_config_skips_discovery() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = context(root.path());
        write(&discovery(&ctx).project, "mounts = [\"/p:/p\"]\n");
        assert_eq!(load(None, true, &ctx).ok(), Some(ConfigSet::default()));
    }

    #[test]
    fn explicit_config_replaces_discovery() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = context(root.path());
        write(&discovery(&ctx).project, "mounts = [\"/p:/p\"]\n");
        write(
            &root.path().join("home/only.toml"),
            "mounts = [\"/o:/o\"]\n",
        );

        let loaded = load(Some("~/only.toml"), false, &ctx).expect("load configs");

        assert_eq!(loaded.mounts, vec!["/o:/o"]);
        assert_eq!(loaded.notices, Vec::<String>::new());
    }

    #[test]
    fn unreadable_explicit_config_is_an_error() {
        let root = tempfile::tempdir().expect("temp dir");
        let error = load(
            Some("/definitely/missing.toml"),
            false,
            &context(root.path()),
        );
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("cannot read")),
            "unexpected result: {error:?}"
        );
    }
}
