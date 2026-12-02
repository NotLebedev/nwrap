//! The podman invocation.
//!
//! Everything here is pure string building so the exact argument vector can be
//! asserted in tests; running it is the job of the effects layer.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result, status_code};
use crate::plan::Plan;

pub const IMAGE: &str = "podman-nix-dev";
pub const CONTAINER_HOME: &str = "/home/nixdev";
pub const DAEMON_SOCKET: &str = "/nix/var/nix/daemon-socket";
const WORKSPACE: &str = "/workspace";
const REST_OF_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Host and profile locations that the sandbox is assembled from.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Directory containing the resolved `nix` executable.
    pub nix_bin_dir: PathBuf,
    /// Built base profile (`sandboxBase`) with `bin`, `etc/ssl/certs`, `enter`
    /// and `shell`.
    pub sandbox_base: PathBuf,
    /// Target of `sandboxBase/shell`; the default command inside the container.
    pub shell: PathBuf,
    /// Throwaway host directory mounted as the container home.
    pub sandbox_home: PathBuf,
    /// Current working directory, mounted read-write.
    pub workspace: PathBuf,
}

impl Layout {
    fn path(&self) -> String {
        format!(
            "{}:{}:{REST_OF_PATH}",
            self.nix_bin_dir.display(),
            self.sandbox_base.join("bin").display()
        )
    }

    fn base_volume(&self, subpath: &str, target: &str, mode: &str) -> String {
        format!(
            "--volume={}:{target}:{mode}",
            self.sandbox_base.join(subpath).display()
        )
    }
}

fn mount_arg(host: Option<&Path>, container: &str, mode: &str) -> String {
    host.map_or_else(
        || format!("--volume={container}:{mode}"),
        |host| format!("--volume={}:{container}:{mode}", host.display()),
    )
}

pub fn run_argv(plan: &Plan, layout: &Layout, interactive: bool) -> Vec<String> {
    let mut argv = vec![
        "run".to_string(),
        "--userns=keep-id".to_string(),
        "--rm".to_string(),
        "--pull=never".to_string(),
        format!("--workdir={WORKSPACE}"),
        "--tmpfs=/tmp:rw,nosuid,nodev,mode=1777".to_string(),
        format!("--volume={}:{WORKSPACE}", layout.workspace.display()),
        "--volume=/nix/store:/nix/store:ro".to_string(),
        format!("--volume={DAEMON_SOCKET}:{DAEMON_SOCKET}:ro"),
        format!(
            "--volume={}:{CONTAINER_HOME}",
            layout.sandbox_home.display()
        ),
        layout.base_volume("bin", "/bin", "ro"),
        layout.base_volume("bin", "/usr/bin", "ro"),
        layout.base_volume("etc/ssl/certs", "/etc/ssl/certs", "ro"),
    ];

    argv.extend(
        plan.mounts
            .iter()
            .map(|mount| mount_arg(mount.host.as_deref(), &mount.container, mount.mode.as_str())),
    );
    argv.extend(
        plan.env
            .iter()
            .map(|(key, value)| format!("--env={key}={value}")),
    );
    argv.push("--env=NIX_REMOTE=daemon".to_string());
    argv.push("--env=NIX_EXTRA_EXPERIMENTAL_FEATURES=nix-command flakes".to_string());
    argv.push(format!("--env=HOME={CONTAINER_HOME}"));
    argv.push(format!("--env=PATH={}", layout.path()));

    if interactive {
        // Forward the terminal type so that tools inside the container can pick
        // colours and cursor behaviour.
        argv.extend(["-it", "-e", "TERM"].map(str::to_string));
    }

    argv.push(format!(
        "--entrypoint={}",
        layout.sandbox_base.join("enter").display()
    ));
    argv.push(IMAGE.to_string());
    if plan.command.is_empty() {
        argv.push(layout.shell.display().to_string());
    } else {
        argv.extend(plan.command.iter().cloned());
    }
    argv
}

pub fn run(argv: &[String]) -> Result<()> {
    let status = Command::new("podman")
        .args(argv)
        .status()
        .map_err(|error| Error::from_io("cannot run podman", &error))?;
    if status.success() {
        Ok(())
    } else {
        // Nothing to add: podman already reported the failure itself.
        Err(Error::silent(status_code(status)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::mount::Mode;
    use crate::plan::ResolvedMount;

    fn layout() -> Layout {
        Layout {
            nix_bin_dir: PathBuf::from("/nix/store/nix-bin"),
            sandbox_base: PathBuf::from("/nix/store/base-profile"),
            shell: PathBuf::from("/nix/store/bash/bin/bash"),
            sandbox_home: PathBuf::from("/tmp/home.abc"),
            workspace: PathBuf::from("/work/project"),
        }
    }

    fn plan(command: &[&str]) -> Plan {
        Plan {
            mounts: vec![
                ResolvedMount {
                    host: Some(PathBuf::from("/home/u/.pi")),
                    container: "/home/nixdev/.pi".to_string(),
                    mode: Mode::ReadWrite,
                },
                ResolvedMount {
                    host: None,
                    container: "/scratch".to_string(),
                    mode: Mode::ReadOnly,
                },
            ],
            env: vec![("EDITOR".to_string(), "hx".to_string())],
            command: command.iter().map(|value| (*value).to_string()).collect(),
            notices: Vec::new(),
        }
    }

    #[test]
    fn argv_has_the_documented_order() {
        assert_eq!(
            run_argv(&plan(&["nix", "develop"]), &layout(), false),
            vec![
                "run",
                "--userns=keep-id",
                "--rm",
                "--pull=never",
                "--workdir=/workspace",
                "--tmpfs=/tmp:rw,nosuid,nodev,mode=1777",
                "--volume=/work/project:/workspace",
                "--volume=/nix/store:/nix/store:ro",
                "--volume=/nix/var/nix/daemon-socket:/nix/var/nix/daemon-socket:ro",
                "--volume=/tmp/home.abc:/home/nixdev",
                "--volume=/nix/store/base-profile/bin:/bin:ro",
                "--volume=/nix/store/base-profile/bin:/usr/bin:ro",
                "--volume=/nix/store/base-profile/etc/ssl/certs:/etc/ssl/certs:ro",
                "--volume=/home/u/.pi:/home/nixdev/.pi:rw",
                "--volume=/scratch:ro",
                "--env=EDITOR=hx",
                "--env=NIX_REMOTE=daemon",
                "--env=NIX_EXTRA_EXPERIMENTAL_FEATURES=nix-command flakes",
                "--env=HOME=/home/nixdev",
                "--env=PATH=/nix/store/nix-bin:/nix/store/base-profile/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "--entrypoint=/nix/store/base-profile/enter",
                "podman-nix-dev",
                "nix",
                "develop",
            ]
        );
    }

    #[test]
    fn interactive_runs_get_a_tty_and_term_passthrough() {
        let argv = run_argv(&plan(&[]), &layout(), true);
        let tty = argv.iter().position(|arg| arg == "-it").expect("tty flag");
        assert_eq!(argv[tty + 1], "-e");
        assert_eq!(argv[tty + 2], "TERM");
        // No command means "start the configured shell".
        assert_eq!(
            argv.last().map(String::as_str),
            Some("/nix/store/bash/bin/bash")
        );
    }
}
