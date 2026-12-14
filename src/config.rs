//! Config files loading
//!
//! Order is `$XDG_CONFIG_HOME/nwrap/config.toml` (or the file given with
//! `--config`) -> local `.nwrap.toml` -> command-line options. A later source
//! overrides earlier environment values; mounts append. `--config` replaces
//! both discovered files.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::mount::{self, Mount};
use crate::paths::PathContext;
use crate::{cli, envs};

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ParsedConfig {
    #[serde(default)]
    pub mounts: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// The merged result of every config source that was read.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Mount points, in the order `bwrap` should receive them.
    pub mounts: Vec<Mount>,
    /// Environment variables; later sources overwrite earlier ones.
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

    fn merge(&mut self, config: ParsedConfig) -> Result<()> {
        for spec in config.mounts {
            self.mounts.push(mount::parse_spec(spec.as_str(), None)?);
        }

        for entry in config.env {
            self.add_env(entry)?;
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

/// Locations consulted when `--config` was not given.
struct Discovery {
    user: PathBuf,
    project: PathBuf,
}

fn discovery(ctx: &PathContext, options: &cli::Options) -> Result<Discovery> {
    let user = match &options.config {
        Some(custom_config) => {
            let raw_path = PathBuf::from(custom_config);
            std::path::absolute(raw_path)
                .map_err(|error| Error::from_io("failed to resolve custom config path", &error))?
        }
        None => ctx.config().to_path_buf(),
    };

    Ok(Discovery {
        user,
        project: ctx.local_config().to_path_buf(),
    })
}

pub fn load(options: &cli::Options, ctx: &PathContext) -> Result<Config> {
    let mut config = Config::default();

    if options.no_config {
        eprintln!("not loading config from files");
    } else {
        let discovery = discovery(ctx, options)?;

        config.merge(read(&discovery.user)?)?;

        // `--config` replaces both discovered files, so the project one is not
        // consulted in that case.
        if options.config.is_none() && discovery.project.exists() {
            eprintln!(
                "Loading local config from {}",
                discovery.project.to_string_lossy()
            );
            config.merge(read(&discovery.project)?)?;
        }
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
            no_config: false,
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
        let error = parse_str(r#"image = "alpine""#, Path::new("/cfg.toml")).err();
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
                r"[env]
PORT = 8080
",
                Path::new("/cfg.toml")
            )
            .is_err()
        );
        assert!(
            parse_str(
                r#"[env]
PORT = "8080"
"#,
                Path::new("/cfg.toml")
            )
            .is_ok()
        );
    }

    #[test]
    fn empty_config_is_allowed() {
        assert_eq!(
            parse_str("", Path::new("/cfg.toml")).ok(),
            Some(ParsedConfig::default())
        );
    }

    #[test]
    fn user_and_project_configs_merge() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        let discovered = discovery(&ctx, &options()).expect("discover configs");
        write(
            &discovered.user,
            r#"mounts = ["/u:/u:ro"]
[env]
U = "u"
BOTH = "user"
"#,
        );
        write(
            &discovered.project,
            r#"mounts = ["/p:/p:rw"]
[env]
BOTH = "proj"
P = "p"
"#,
        );

        let loaded = load(&options(), &ctx).expect("load configs");

        assert_eq!(
            loaded.mounts,
            vec![
                mount("/u", "/u", Mode::ReadOnly),
                mount("/p", "/p", Mode::ReadWrite),
            ]
        );
        assert_eq!(loaded.env.get("U").map(String::as_str), Some("u"));
        assert_eq!(loaded.env.get("P").map(String::as_str), Some("p"));
        assert_eq!(loaded.env.get("BOTH").map(String::as_str), Some("proj"));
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
    fn missing_project_config_is_not_an_error() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        let discovered = discovery(&ctx, &options()).expect("discover configs");
        write(
            &discovered.user,
            r#"[env]
U = "u"
"#,
        );

        let loaded = load(&options(), &ctx).expect("load configs");

        assert_eq!(loaded.env.get("U").map(String::as_str), Some("u"));
        assert_eq!(loaded.mounts, Vec::new());
    }

    #[test]
    fn no_config_skips_discovery() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(ctx.local_config(), r#"mounts = ["/p:/p"]"#);

        let mut options = options();
        options.no_config = true;

        assert_eq!(load(&options, &ctx).ok(), Some(Config::default()));
    }

    #[test]
    fn explicit_config_replaces_discovery() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = PathContext::test_new(&root);
        write(
            ctx.config(),
            r#"mounts = ["/u:/u"]
[env]
A = "user"
"#,
        );
        write(
            ctx.local_config(),
            r#"mounts = ["/p:/p"]
[env]
A = "project"
"#,
        );
        let custom = root.path().join("custom.toml");
        write(
            &custom,
            r#"mounts = ["/o:/o"]
[env]
A = "custom"
"#,
        );

        let mut options = options();
        options.config = Some(custom.to_string_lossy().into_owned());

        let loaded = load(&options, &ctx).expect("load configs");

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
            r#"mounts = ["/cfg:/cfg:ro"]
[env]
BOTH = "config"
ONLY_CONFIG = "1"
"#,
        );

        let mut options = options();
        options.mounts = vec!["/cli:/cli".to_string()];
        options.env = vec!["BOTH=cli".to_string(), "ONLY_CLI=1".to_string()];
        options.command = vec!["sh".to_string(), "-c".to_string()];

        let loaded = load(&options, &ctx).expect("load configs");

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
        write(ctx.config(), r#"mounts = ["data:/data"]"#);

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

        let mut options = options();
        options.no_config = true;
        options.mounts = vec!["data:/data".to_string()];

        let loaded = load(&options, &ctx).expect("load configs");

        let Mount::Bind { host, .. } = &loaded.mounts[0] else {
            panic!("expected a bind mount");
        };
        let expected = ctx.cwd().join("data");
        assert_eq!(host, &expected.to_string_lossy().into_owned());
    }

    #[test]
    fn tilde_hosts_are_rejected() {
        let root = tempfile::tempdir().expect("temp dir");

        let mut options = options();
        options.no_config = true;
        options.mounts = vec!["~/.pi:/home/nixdev/.pi".to_string()];

        let error = load(&options, &PathContext::test_new(&root));

        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains('~')),
            "unexpected result: {error:?}"
        );
    }
}
