//! Configuration and environment variable loading.
//!
//! Reads `$XDG_CONFIG_HOME/nwrap/config.json` (or `--config`), applies CLI
//! overrides (mounts append, env values override), and rejects environment
//! variables reserved by the base profile's `reserved-env` file.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use glob::{MatchOptions, Pattern};
use serde::Deserialize;

use crate::cli::Options;
use crate::mount::{self, Mount};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    base: PathBuf,
    #[serde(default)]
    trusted_directories: Vec<String>,
    #[serde(default)]
    mounts: Vec<String>,
    #[serde(default)]
    containers: bool,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// The merged and validated result of the config file and CLI options.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Built base profile directory.
    pub base: PathBuf,
    /// Absolute glob patterns for the automatic workspace bind.
    pub trusted_directories: Vec<Pattern>,
    /// Mount points, in the order `bwrap` should receive them.
    pub mounts: Vec<Mount>,
    /// Environment variables; CLI values overwrite config values.
    pub env: BTreeMap<String, String>,
    /// Command to execute (CLI only).
    pub command: Vec<String>,
    /// Whether rootless container support is enabled.
    pub containers: bool,
}

impl Config {
    #[expect(
        clippy::unnecessary_debug_formatting,
        reason = "escape control characters in the path"
    )]
    pub fn check_workspace(&self, cwd: &Path, allow_untrusted: bool) -> Result<()> {
        let options = MatchOptions {
            require_literal_separator: true,
            ..MatchOptions::new()
        };
        if !allow_untrusted
            && !self
                .trusted_directories
                .iter()
                .any(|pattern| pattern.matches_path_with(cwd, options))
        {
            bail!(
                "refusing to mount working directory {cwd:?} read-write: not matched by \
                 trusted_directories; use --allow-untrusted-workspace to bypass for this run"
            );
        }
        Ok(())
    }
}

/// Parse `KEY=VALUE` for `--env` (used as a `clap` `value_parser`).
pub fn parse_env_assignment(spec: &str) -> std::result::Result<(String, String), String> {
    let Some((key, value)) = spec.split_once('=').filter(|(k, _)| !k.is_empty()) else {
        return Err(format!("expected KEY=VALUE, got ({spec})"));
    };
    validate_env_name(key).map_err(|err| err.to_string())?;
    Ok((key.to_string(), value.to_string()))
}

fn validate_env_name(key: &str) -> Result<()> {
    let mut chars = key.chars();
    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        bail!("`{key}` is not a valid environment variable name");
    }
    Ok(())
}

/// Read variable names the base profile forbids overriding (`<base>/reserved-env`).
/// Profiles without that file simply reserve nothing.
fn reserved_from_profile(base: &Path) -> Result<BTreeSet<String>> {
    let path = base.join("reserved-env");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

pub fn load(options: &Options, cwd: &Path, default_config: &Path) -> Result<Config> {
    let path = match &options.config {
        Some(custom) if custom.is_absolute() => custom.clone(),
        Some(custom) => cwd.join(custom),
        None => default_config.to_path_buf(),
    };
    let text =
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let raw: RawConfig =
        serde_json::from_str(&text).with_context(|| format!("config file ({})", path.display()))?;

    if !raw.base.is_absolute() {
        bail!(
            "config file ({}): base must be an absolute path",
            path.display()
        );
    }

    let trusted_directories = raw
        .trusted_directories
        .iter()
        .map(|pattern| {
            if !Path::new(pattern).is_absolute() {
                bail!("trusted_directories pattern {pattern:?} must be absolute");
            }
            Pattern::new(pattern)
                .with_context(|| format!("invalid trusted_directories pattern {pattern:?}"))
        })
        .collect::<Result<_>>()
        .with_context(|| format!("config file ({})", path.display()))?;

    let mut mounts = Vec::with_capacity(raw.mounts.len() + options.mounts.len());
    for spec in &raw.mounts {
        mounts.push(mount::parse_spec(spec, None)?);
    }
    for spec in &options.mounts {
        mounts.push(mount::parse_spec(spec, Some(cwd))?);
    }

    let mut env = BTreeMap::new();
    for (key, value) in raw.env {
        validate_env_name(&key)?;
        env.insert(key, value);
    }
    for (key, value) in &options.env {
        validate_env_name(key)?;
        env.insert(key.clone(), value.clone());
    }

    // Pin an existing profile generation before reading its metadata or running its tools.
    let base = match raw.base.canonicalize() {
        Ok(base) => base,
        // Missing profiles are reported by the host preflight.
        Err(err) if err.kind() == io::ErrorKind::NotFound => raw.base,
        Err(err) => {
            return Err(err).with_context(|| format!("cannot resolve {}", raw.base.display()));
        }
    };
    let reserved = reserved_from_profile(&base)?;
    for key in env.keys() {
        if reserved.contains(key) {
            bail!("`{key}` is set by the sandbox base and cannot be overridden");
        }
    }

    let containers = if options.containers {
        true
    } else if options.no_containers {
        false
    } else {
        raw.containers
    };

    Ok(Config {
        base,
        trusted_directories,
        mounts,
        env,
        command: options.command.clone(),
        containers,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::mount::Mode;

    fn test_paths(root: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        (
            root.path().join("project"),
            root.path().join(".config/nwrap/config.json"),
        )
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap_or(path)).expect("create parent");
        fs::write(path, text).expect("write file");
    }

    fn mount(host: &str, container: &str, mode: Mode) -> Mount {
        Mount {
            host: PathBuf::from(host),
            container: PathBuf::from(container),
            mode,
        }
    }

    fn assert_err<T: std::fmt::Debug>(result: &Result<T>, needle: &str) {
        assert!(
            result
                .as_ref()
                .is_err_and(|err| format!("{err:#}").contains(needle)),
            "expected error containing {needle:?}, got {result:?}"
        );
    }

    #[test]
    fn json_validation_rejects_unknown_keys_bad_types_and_missing_or_relative_base() {
        let root = tempfile::tempdir().expect("temp dir");
        let (cwd, cfg) = test_paths(&root);

        assert_err(&load(&Options::default(), &cwd, &cfg), "cannot read");

        for (json, needle) in [
            (
                r#"{"base": "/nix/store/base", "image": "alpine"}"#,
                "unknown field",
            ),
            (
                r#"{"base": "/nix/store/base", "env": {"PORT": 8080}}"#,
                "invalid type",
            ),
            (r"{}", "missing field `base`"),
            (
                r#"{"base": "relative/profile"}"#,
                "base must be an absolute path",
            ),
            (
                r#"{"base": "/nix/store/base", "mounts": ["data:/data"]}"#,
                "non-absolute host path",
            ),
            (
                r#"{"base": "/nix/store/base", "env": {"1BAD": "x"}}"#,
                "not a valid environment variable name",
            ),
        ] {
            write(&cfg, json);
            assert_err(&load(&Options::default(), &cwd, &cfg), needle);
        }
    }

    #[test]
    fn loads_config_and_applies_cli_overrides() {
        let root = tempfile::tempdir().expect("temp dir");
        let (cwd, cfg) = test_paths(&root);
        write(
            &cfg,
            r#"{"base": "/nix/store/base-profile", "mounts": ["/cfg:/cfg:ro+w"], "env": {"BOTH": "config", "ONLY_CONFIG": "1"}}"#,
        );

        let options = Options {
            mounts: vec!["/cli:/cli".to_string(), "data:/data:ro+w".to_string()],
            env: vec![
                ("BOTH".to_string(), "cli".to_string()),
                ("ONLY_CLI".to_string(), "1".to_string()),
            ],
            command: vec!["sh".to_string(), "-c".to_string()],
            ..Options::default()
        };

        let loaded = load(&options, &cwd, &cfg).expect("load config");
        assert_eq!(loaded.base, PathBuf::from("/nix/store/base-profile"));
        assert_eq!(
            loaded.mounts,
            vec![
                mount("/cfg", "/cfg", Mode::TemporaryOverlay),
                mount("/cli", "/cli", Mode::ReadWrite),
                mount(
                    &cwd.join("data").to_string_lossy(),
                    "/data",
                    Mode::TemporaryOverlay
                ),
            ]
        );
        assert_eq!(loaded.env["BOTH"], "cli");
        assert_eq!(loaded.env["ONLY_CONFIG"], "1");
        assert_eq!(loaded.env["ONLY_CLI"], "1");
        assert_eq!(loaded.command, vec!["sh", "-c"]);
    }

    #[test]
    fn explicit_config_path_resolves_against_cwd() {
        let root = tempfile::tempdir().expect("temp dir");
        let (cwd, cfg) = test_paths(&root);
        write(
            &cfg,
            r#"{"base": "/nix/store/user-base", "env": {"A": "user"}}"#,
        );
        write(
            &cwd.join("custom.json"),
            r#"{"base": "/nix/store/custom-base", "env": {"A": "custom"}}"#,
        );

        let options = Options {
            config: Some(PathBuf::from("custom.json")),
            ..Options::default()
        };
        let loaded = load(&options, &cwd, &cfg).expect("load custom config");
        assert_eq!(loaded.base, PathBuf::from("/nix/store/custom-base"));
        assert_eq!(loaded.env["A"], "custom");

        let missing = Options {
            config: Some(PathBuf::from("/definitely/missing.json")),
            ..Options::default()
        };
        assert_err(&load(&missing, &cwd, &cfg), "cannot read");
    }

    #[test]
    fn reserved_env_from_profile_is_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let (cwd, cfg) = test_paths(&root);
        let base = root.path().join("profile");
        write(&base.join("reserved-env"), "PATH\nHOME\nNWRAP_UID\n");
        write(
            &cfg,
            &format!(
                r#"{{"base": "{}", "env": {{"HOME": "/tmp"}}}}"#,
                base.display()
            ),
        );

        assert_err(
            &load(&Options::default(), &cwd, &cfg),
            "set by the sandbox base",
        );
    }

    #[test]
    fn env_assignment_parsing_and_validation() {
        assert_eq!(
            parse_env_assignment("URL=postgres://u:p@h/db?a=b"),
            Ok(("URL".to_string(), "postgres://u:p@h/db?a=b".to_string()))
        );
        assert_eq!(
            parse_env_assignment("EMPTY="),
            Ok(("EMPTY".to_string(), String::new()))
        );
        assert_eq!(
            parse_env_assignment("GOOD_NAME=1"),
            Ok(("GOOD_NAME".to_string(), "1".to_string()))
        );

        for bad in ["NOPE", "=value", "1BAD=1", "BAD-NAME=1"] {
            assert!(parse_env_assignment(bad).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn tilde_hosts_are_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let (cwd, cfg) = test_paths(&root);
        write(&cfg, r#"{"base": "/nix/store/base-profile"}"#);

        let options = Options {
            mounts: vec!["~/.pi:/home/nixdev/.pi".to_string()],
            ..Options::default()
        };
        assert_err(&load(&options, &cwd, &cfg), "~");
    }
    #[test]
    fn containers_config_default_and_cli_overrides() {
        let root = tempfile::tempdir().expect("temp dir");
        let (cwd, cfg) = test_paths(&root);

        write(&cfg, r#"{"base": "/nix/store/base-profile"}"#);
        let config = load(&Options::default(), &cwd, &cfg).expect("default config");
        assert!(!config.containers);

        write(
            &cfg,
            r#"{"base": "/nix/store/base-profile", "containers": true}"#,
        );
        let config = load(&Options::default(), &cwd, &cfg).expect("enabled config");
        assert!(config.containers);

        let disable = Options {
            no_containers: true,
            ..Options::default()
        };
        let config = load(&disable, &cwd, &cfg).expect("disable override");
        assert!(!config.containers);

        write(&cfg, r#"{"base": "/nix/store/base-profile"}"#);
        let enable = Options {
            containers: true,
            ..Options::default()
        };
        let config = load(&enable, &cwd, &cfg).expect("enable override");
        assert!(config.containers);
    }
}
