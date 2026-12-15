//! Config file loading.
//!
//! The config file is `$XDG_CONFIG_HOME/nwrap/config.toml` (or the file given
//! with `--config`). Command-line options are applied on top: mounts append,
//! and later environment values override earlier ones. The base profile path is
//! required and comes only from the config file.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::mount::{self, Mount};
use crate::paths::PathContext;
use crate::{cli, envs};

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ParsedConfig {
    base: PathBuf,
    #[serde(default)]
    mounts: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// The merged result of the config file and command-line options.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Built base profile directory.
    pub base: PathBuf,
    /// Mount points, in the order `bwrap` should receive them.
    pub mounts: Vec<Mount>,
    /// Environment variables; command-line values overwrite config ones.
    pub env: BTreeMap<String, String>,
    /// Command to execute. Comes only from the command line.
    pub command: Vec<String>,
}

impl Config {
    fn add_env(&mut self, (key, value): (String, String)) -> Result<()> {
        envs::validate(&key)?;
        if let Some(old) = self.env.insert(key.clone(), value.clone()) {
            eprintln!("environment variable {key} overridden {old} -> {value}");
        }
        Ok(())
    }

    fn merge_options(&mut self, options: &cli::Options, cwd: &Path) -> Result<()> {
        for spec in &options.mounts {
            self.mounts.push(mount::parse_spec(spec, Some(cwd))?);
        }

        for spec in &options.env {
            self.add_env(envs::parse_assignment(spec)?)?;
        }

        self.command.clone_from(&options.command);

        Ok(())
    }
}

fn parse_str(text: &str, path: &Path) -> Result<ParsedConfig> {
    toml::from_str(text)
        .map_err(|error| Error::new(format!("config file ({}): {error}", path.display())))
}

fn read(path: &Path) -> Result<ParsedConfig> {
    let text = fs::read_to_string(path)
        .map_err(|error| Error::from_io(&format!("cannot read {}", path.display()), &error))?;
    parse_str(&text, path)
}

fn config_path(ctx: &PathContext, options: &cli::Options) -> Result<PathBuf> {
    match &options.config {
        Some(custom_config) => {
            let raw_path = PathBuf::from(custom_config);
            std::path::absolute(raw_path)
                .map_err(|error| Error::from_io("failed to resolve custom config path", &error))
        }
        None => Ok(ctx.config().to_path_buf()),
    }
}

pub fn load(options: &cli::Options, ctx: &PathContext) -> Result<Config> {
    let path = config_path(ctx, options)?;
    let parsed = read(&path)?;

    if !parsed.base.is_absolute() {
        return Err(Error::new(format!(
            "config file ({}): base must be an absolute path",
            path.display()
        )));
    }

    let mut config = Config {
        base: parsed.base,
        ..Config::default()
    };

    for spec in &parsed.mounts {
        config.mounts.push(mount::parse_spec(spec, None)?);
    }
    for (key, value) in parsed.env {
        config.add_env((key, value))?;
    }

    config.merge_options(options, ctx.cwd())?;

    Ok(config)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use super::*;
    use crate::mount::Mode;

    fn options() -> cli::Options {
        cli::Options {
            mounts: Vec::new(),
            env: Vec::new(),
            config: None,
            command: Vec::new(),
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap_or(path)).expect("create parent directory");
        fs::write(path, text).expect("write file");
    }

    fn mount(host: &str, container: &str, mode: Mode) -> Mount {
        Mount::Bind {
            host: host.to_string(),
            container: container.to_string(),
            mode,
        }
    }

    #[test]
    fn unknown_keys_are_errors() {
        let error = parse_str(
            "base = \"/nix/store/base\"\nimage = \"alpine\"",
            Path::new("/cfg.toml"),
        )
        .err();
        assert!(
            error
                .as_ref()
                .is_some_and(|error| error.to_string().contains("unknown field")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn environment_values_must_be_strings() {
        assert!(
            parse_str(
                "base = \"/nix/store/base\"\n[env]\nPORT = 8080\n",
                Path::new("/cfg.toml")
            )
            .is_err()
        );
        assert!(
            parse_str(
                r#"base = "/nix/store/base"
[env]
PORT = "8080"
"#,
                Path::new("/cfg.toml")
            )
            .is_ok()
        );
    }

    #[test]
    fn base_is_required() {
        let error = parse_str("", Path::new("/cfg.toml")).err();
        assert!(
            error
                .as_ref()
                .is_some_and(|error| error.to_string().contains("missing field `base`")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn base_must_be_absolute() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(ctx.config(), "base = \"relative/profile\"\n");

        let error = load(&options(), &ctx);

        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("base must be an absolute path")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn config_file_sets_base_mounts_and_env() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(
            ctx.config(),
            r#"base = "/nix/store/base-profile"
mounts = ["/u:/u:ro"]
[env]
U = "u"
"#,
        );

        let loaded = load(&options(), &ctx).expect("load config");

        assert_eq!(loaded.base, PathBuf::from("/nix/store/base-profile"));
        assert_eq!(loaded.mounts, vec![mount("/u", "/u", Mode::ReadOnly)]);
        assert_eq!(loaded.env.get("U").map(String::as_str), Some("u"));
    }

    #[test]
    fn missing_user_config_is_an_error() {
        let root = tempfile::tempdir().expect("temp dir");
        let error = load(&options(), &PathContext::test_new(&root));
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("cannot read")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn explicit_config_path_is_used() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(
            ctx.config(),
            r#"base = "/nix/store/user-base"
[env]
A = "user"
"#,
        );
        let custom = root.path().join("custom.toml");
        write(
            &custom,
            r#"base = "/nix/store/custom-base"
mounts = ["/o:/o"]
[env]
A = "custom"
"#,
        );

        let mut options = options();
        options.config = Some(custom.to_string_lossy().into_owned());

        let loaded = load(&options, &ctx).expect("load config");

        assert_eq!(loaded.base, PathBuf::from("/nix/store/custom-base"));
        assert_eq!(loaded.mounts, vec![mount("/o", "/o", Mode::ReadWrite)]);
        assert_eq!(loaded.env.get("A").map(String::as_str), Some("custom"));
    }

    #[test]
    fn unreadable_explicit_config_is_an_error() {
        let root = tempfile::tempdir().expect("temp dir");
        let mut options = options();
        options.config = Some("/definitely/missing.toml".to_string());

        let error = load(&options, &PathContext::test_new(&root));

        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("cannot read")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn command_line_options_come_last() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(
            ctx.config(),
            r#"base = "/nix/store/base-profile"
mounts = ["/cfg:/cfg:ro"]
[env]
BOTH = "config"
ONLY_CONFIG = "1"
"#,
        );

        let mut options = options();
        options.mounts = vec!["/cli:/cli".to_string()];
        options.env = vec!["BOTH=cli".to_string(), "ONLY_CLI=1".to_string()];
        options.command = vec!["sh".to_string(), "-c".to_string()];

        let loaded = load(&options, &ctx).expect("load config");

        assert_eq!(
            loaded.mounts,
            vec![
                mount("/cfg", "/cfg", Mode::ReadOnly),
                mount("/cli", "/cli", Mode::ReadWrite),
            ]
        );
        assert_eq!(loaded.env.get("BOTH").map(String::as_str), Some("cli"));
        assert_eq!(loaded.env.get("ONLY_CONFIG").map(String::as_str), Some("1"));
        assert_eq!(loaded.env.get("ONLY_CLI").map(String::as_str), Some("1"));
        assert_eq!(loaded.command, vec!["sh", "-c"]);
    }

    #[test]
    fn relative_mounts_are_rejected_in_config_files() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(
            ctx.config(),
            "base = \"/nix/store/base-profile\"\nmounts = [\"data:/data\"]\n",
        );

        let error = load(&options(), &ctx);

        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("non-absolute host path")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn relative_hosts_on_the_command_line_are_expanded() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(ctx.config(), "base = \"/nix/store/base-profile\"\n");

        let mut options = options();
        options.mounts = vec!["data:/data".to_string()];

        let loaded = load(&options, &ctx).expect("load config");

        let Mount::Bind { host, .. } = &loaded.mounts[0] else {
            panic!("expected a bind mount");
        };
        let expected = ctx.cwd().join("data");
        assert_eq!(host, &expected.to_string_lossy().into_owned());
    }

    #[test]
    fn tilde_hosts_are_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(ctx.config(), "base = \"/nix/store/base-profile\"\n");

        let mut options = options();
        options.mounts = vec!["~/.pi:/home/nixdev/.pi".to_string()];

        let error = load(&options, &ctx);

        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains('~')),
            "unexpected result: {error:?}"
        );
    }
}
