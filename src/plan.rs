//! The resolved sandbox plan: everything that the command line and the config
//! files ask for, with mounts already expanded and validated.
//!
//! Building this is pure apart from `exists()` checks used for warnings, which
//! makes it the module most of the behaviour tests target.

use std::path::PathBuf;

use crate::cli::Options;
use crate::config::ConfigSet;
use crate::envs;
use crate::error::Result;
use crate::mount::{self, Mode};
use crate::paths::PathContext;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMount {
    /// `None` for anonymous volumes.
    pub host: Option<PathBuf>,
    pub container: String,
    pub mode: Mode,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub mounts: Vec<ResolvedMount>,
    /// In the order podman should receive them; later entries win.
    pub env: Vec<(String, String)>,
    pub command: Vec<String>,
    /// Config discovery messages and warnings, ready to be printed.
    pub notices: Vec<String>,
}

impl Plan {
    pub fn resolve(options: &Options, configs: &ConfigSet, ctx: &PathContext) -> Result<Self> {
        let mut plan = Self {
            notices: configs.notices.clone(),
            ..Self::default()
        };

        for spec in configs.mounts.iter().chain(&options.mounts) {
            let parsed = mount::parse_spec(spec)?;
            let host = match &parsed.host {
                Some(raw) => {
                    let expanded = ctx.expand(raw)?;
                    if !expanded.exists() {
                        plan.notices.push(format!(
                            "warning: host path for mount ({raw}) does not exist; podman will create it"
                        ));
                    }
                    Some(expanded)
                }
                None => None,
            };
            plan.mounts.push(ResolvedMount {
                host,
                container: parsed.container,
                mode: parsed.mode,
            });
        }

        plan.env = envs::from_config(&configs.env);
        for spec in &options.env {
            plan.env.push(envs::parse_assignment(spec)?);
        }

        plan.command.clone_from(&options.command);
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use std::fs;
    use std::path::Path;

    fn context(root: &Path) -> PathContext {
        PathContext::new(root.join("home"), root.join("project"), root.join("config"))
    }

    fn options(mounts: &[&str], env: &[&str]) -> Options {
        Options {
            mounts: mounts.iter().map(|value| (*value).to_string()).collect(),
            env: env.iter().map(|value| (*value).to_string()).collect(),
            config: None,
            no_config: false,
            command: vec!["nix".to_string(), "develop".to_string()],
        }
    }

    fn config(mounts: &[&str], env: &[(&str, &str)]) -> ConfigSet {
        ConfigSet {
            mounts: mounts.iter().map(|value| (*value).to_string()).collect(),
            env: env
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
            notices: vec!["using project config: /project/.podman-nix-dev.toml".to_string()],
        }
    }

    #[test]
    fn config_mounts_come_before_command_line_mounts() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = context(root.path());
        let plan = Plan::resolve(
            &options(&["/cli:/cli"], &[]),
            &config(&["/cfg:/cfg:ro"], &[]),
            &ctx,
        )
        .expect("resolve plan");

        assert_eq!(plan.mounts.len(), 2);
        assert_eq!(plan.mounts[0].host, Some(PathBuf::from("/cfg")));
        assert_eq!(plan.mounts[0].mode, Mode::ReadOnly);
        assert_eq!(plan.mounts[1].host, Some(PathBuf::from("/cli")));
        assert_eq!(
            plan.notices,
            vec![
                "using project config: /project/.podman-nix-dev.toml".to_string(),
                "warning: host path for mount (/cfg) does not exist; podman will create it"
                    .to_string(),
                "warning: host path for mount (/cli) does not exist; podman will create it"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn command_line_environment_comes_last() {
        let root = tempfile::tempdir().expect("temp dir");
        let plan = Plan::resolve(
            &options(&[], &["BOTH=cli", "ONLY_CLI=1"]),
            &config(&[], &[("BOTH", "config"), ("ONLY_CONFIG", "1")]),
            &context(root.path()),
        )
        .expect("resolve plan");

        assert_eq!(
            plan.env,
            vec![
                ("BOTH".to_string(), "config".to_string()),
                ("ONLY_CONFIG".to_string(), "1".to_string()),
                ("BOTH".to_string(), "cli".to_string()),
                ("ONLY_CLI".to_string(), "1".to_string()),
            ]
        );
    }

    #[test]
    fn existing_hosts_produce_no_warning() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = context(root.path());
        let data = root.path().join("data");
        fs::create_dir(&data).expect("create data dir");
        let spec = format!("{}:/data", data.display());

        let plan = Plan::resolve(&options(&[&spec], &[]), &ConfigSet::default(), &ctx)
            .expect("resolve plan");

        assert_eq!(plan.mounts[0].host.as_deref(), Some(data.as_path()));
        assert_eq!(plan.notices, Vec::<String>::new());
    }

    #[test]
    fn tilde_hosts_are_expanded() {
        let root = tempfile::tempdir().expect("temp dir");
        let ctx = context(root.path());
        fs::create_dir_all(root.path().join("home/.pi")).expect("create home dir");

        let plan = Plan::resolve(
            &options(&["~/.pi:/home/nixdev/.pi"], &[]),
            &ConfigSet::default(),
            &ctx,
        )
        .expect("resolve plan");

        assert_eq!(plan.mounts[0].host, Some(root.path().join("home/.pi")));
    }

    #[test]
    fn invalid_mount_specs_fail_resolution() {
        let root = tempfile::tempdir().expect("temp dir");
        let error = Plan::resolve(
            &options(&["relative:/x"], &[]),
            &ConfigSet::default(),
            &context(root.path()),
        );
        assert!(
            error
                .as_ref()
                .is_err_and(|error| error.to_string().contains("must be absolute")),
            "unexpected result: {error:?}"
        );
    }

    #[test]
    fn command_is_taken_from_the_options() {
        let root = tempfile::tempdir().expect("temp dir");
        let plan = Plan::resolve(
            &options(&[], &[]),
            &ConfigSet::default(),
            &context(root.path()),
        )
        .expect("resolve plan");
        assert_eq!(plan.command, vec!["nix", "develop"]);
    }
}
