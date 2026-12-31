//! Bubblewrap invocation: builds the `bwrap` argv and runs it inside an
//! `unshare` user namespace.
//!
//! `bwrap` starts with an empty tmpfs root (`--tmpfs /`), and everything the
//! sandbox sees is bind-mounted here. `unshare --map-auto` maps container root
//! to a subordinate ID for the activation phase, while preserving the invoking
//! UID/GID for bind-mounted files and the unprivileged payload.

use crate::config::Config;
use crate::mount::{Directory, HELPER_PATH, Layout, Mode, Mount, Plan, SHIM_DIR, Step};
use crate::userns::Identity;
use anyhow::{Context, Result};
use std::ffi::{OsStr, OsString};
use std::process::{Command, ExitCode, ExitStatus};

const PROFILE_BIN: &str = "/run/nwrap/profile/bin";
const PROFILE_ENTRY: &str = "/run/nwrap/profile/enter";
const PROFILE_SHELL: &str = "/run/nwrap/profile/shell";
const HELPER_ENTRY_FLAG: &str = "--entry";

#[derive(Default)]
struct Argv(Vec<OsString>);

impl Argv {
    fn push(&mut self, arg: impl AsRef<OsStr>) {
        self.0.push(arg.as_ref().to_os_string());
    }

    fn pair(&mut self, flag: &str, value: impl AsRef<OsStr>) {
        self.push(flag);
        self.push(value);
    }

    fn triple(&mut self, flag: &str, first: impl AsRef<OsStr>, second: impl AsRef<OsStr>) {
        self.push(flag);
        self.push(first);
        self.push(second);
    }

    fn directory(&mut self, flag: &str, dir: &Directory) {
        let Directory {
            target,
            permissions,
        } = dir;
        self.pair("--perms", format!("{permissions:04o}"));
        self.pair(flag, target);
    }

    fn setenv(&mut self, key: &str, value: impl AsRef<OsStr>) {
        self.triple("--setenv", key, value);
    }
}

pub fn run_argv(
    config: &Config,
    layout: &Layout,
    mounts: &Plan,
    ids: &Identity,
    interactive: bool,
    term: Option<&OsStr>,
) -> Vec<OsString> {
    let mut argv = Argv::default();
    for flag in [
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--die-with-parent",
    ] {
        argv.push(flag);
    }
    for step in mounts.steps() {
        match step {
            Step::Tmpfs(dir) => argv.directory("--tmpfs", dir),
            Step::Proc => argv.pair("--proc", "/proc"),
            Step::Dev => argv.pair("--dev", "/dev"),
            Step::Dir(dir) => argv.directory("--dir", dir),
            Step::Bind(Mount {
                host,
                container,
                mode,
            }) => match mode {
                Mode::ReadWrite => argv.triple("--bind", host, container),
                Mode::ReadOnly | Mode::OptionalReadOnly => {
                    argv.triple("--ro-bind", host, container);
                }
                Mode::TemporaryOverlay => {
                    argv.pair("--overlay-src", host);
                    argv.pair("--tmp-overlay", container);
                }
                Mode::OptionalDevice => argv.triple("--dev-bind", host, container),
            },
            Step::Data { fd, target } => {
                argv.pair("--perms", "0555");
                argv.triple("--ro-bind-data", fd.to_string(), target);
            }
            Step::Symlink { link_to, link_path } => argv.triple("--symlink", link_to, link_path),
        }
    }
    argv.pair("--chdir", &layout.workspace_target);
    push_environment(&mut argv, config, layout, ids, interactive, term);
    push_command(&mut argv, config, mounts, layout);
    argv.0
}

fn push_environment(
    argv: &mut Argv,
    config: &Config,
    layout: &Layout,
    ids: &Identity,
    interactive: bool,
    term: Option<&OsStr>,
) {
    // Do not inherit host env: only config, `--env`, and launcher vars pass through.
    argv.push("--clearenv");
    for (key, value) in &config.env {
        argv.setenv(key, value);
    }
    argv.setenv("NWRAP_UID", ids.uid.to_string());
    argv.setenv("NWRAP_GID", ids.gid.to_string());
    argv.setenv("NWRAP_USER", &ids.name);
    argv.setenv("HOME", &layout.home);
    let path = if config.containers {
        format!("{SHIM_DIR}:{PROFILE_BIN}")
    } else {
        PROFILE_BIN.to_owned()
    };
    argv.setenv("PATH", path);
    if interactive && let Some(term) = term {
        argv.setenv("TERM", term);
    }
}

fn push_command(argv: &mut Argv, config: &Config, mounts: &Plan, layout: &Layout) {
    argv.push("--");
    if config.containers {
        argv.push(HELPER_PATH);
        argv.push(HELPER_ENTRY_FLAG);
    } else {
        argv.push(PROFILE_ENTRY);
    }
    for dir in mounts.home_dirs(&layout.home) {
        argv.push(dir);
    }
    argv.push("--");
    for dir in mounts.overlay_dirs() {
        argv.push(dir);
    }
    argv.push("--");
    if config.command.is_empty() {
        argv.push(PROFILE_SHELL);
    } else {
        for arg in &config.command {
            argv.push(arg);
        }
    }
}

/// `unshare` arguments that create the user namespace and map container root
/// (subordinate ID) plus the invoking UID/GID.
fn user_namespace_args(ids: &Identity) -> [String; 6] {
    [
        "--map-auto".to_string(),
        format!("--map-user={}", ids.uid),
        format!("--map-group={}", ids.gid),
        "--setuid=0".to_string(),
        "--setgid=0".to_string(),
        "--".to_string(),
    ]
}

pub fn run(
    layout: &Layout,
    ids: &Identity,
    argv: &[OsString],
    containers: bool,
) -> Result<ExitCode> {
    let profile_unshare = layout.sandbox_base.join("bin/unshare");
    let profile_bwrap = layout.sandbox_base.join("bin/bwrap");
    let mut command = if containers {
        let exe = std::env::current_exe().context("cannot locate the nwrap executable")?;
        let shell = layout.sandbox_base.join("bin/sh");
        let mut command = Command::new(shell);
        command
            .arg("-c")
            .arg(r#"exec 3<"$1"; exec 4<"$2"; shift 2; exec "$@""#)
            .arg("sh")
            .arg(exe.with_file_name("nwrap-helper"))
            .arg(exe.with_file_name("nwrap-shim"))
            .arg(&profile_unshare);
        command
    } else {
        Command::new(&profile_unshare)
    };

    let status = command
        .args(user_namespace_args(ids))
        .arg(&profile_bwrap)
        .args(argv)
        .status()
        .with_context(|| format!("cannot run the sandbox via {}", profile_unshare.display()))?;
    Ok(ExitCode::from(status_code(status)))
}

/// Status a child process implies: its exit code, or `128 + signal` when killed.
fn status_code(status: ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;

    if let Some(code) = status.code() {
        return u8::try_from(code).unwrap_or(1);
    }
    status
        .signal()
        .and_then(|signal| u8::try_from(signal).ok())
        .map_or(1, |signal| 128_u8.saturating_add(signal))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use std::path::PathBuf;

    const IDS: Identity = Identity {
        uid: 1000,
        gid: 100,
        name: String::new(),
    };

    fn argv(containers: bool, command: &[&str], term: Option<&OsStr>) -> Vec<OsString> {
        argv_for_plan(containers, command, term, &Plan::default())
    }

    fn argv_for_plan(
        containers: bool,
        command: &[&str],
        term: Option<&OsStr>,
        mounts: &Plan,
    ) -> Vec<OsString> {
        let config = Config {
            containers,
            command: command.iter().map(|arg| (*arg).to_owned()).collect(),
            ..Config::default()
        };
        let layout = Layout {
            sandbox_base: PathBuf::from("/nix/store/base-profile"),
            home: PathBuf::from("/home/nixdev"),
            workspace: PathBuf::from("/work/project"),
            workspace_target: PathBuf::from("/workspace"),
        };
        run_argv(&config, &layout, mounts, &IDS, term.is_some(), term)
    }

    #[test]
    fn payload_args_follow_the_private_setup_args() {
        let base = argv(false, &["sh", "--", "-x"], None);
        let base_tail = ["--", PROFILE_ENTRY, "--", "--", "sh", "--", "-x"];
        assert!(base.ends_with(&base_tail.map(OsString::from)));
        let containers = argv(true, &["true"], None);
        let container_tail = ["--", HELPER_PATH, HELPER_ENTRY_FLAG, "--", "--", "true"];
        assert!(containers.ends_with(&container_tail.map(OsString::from)));
    }

    #[test]
    fn temporary_overlays_mount_in_order_but_only_visible_roots_are_passed_to_entry() {
        let plan = Plan::from_steps(
            [
                ("/home/nixdev/visible", Mode::TemporaryOverlay),
                ("/covered", Mode::TemporaryOverlay),
                ("/covered", Mode::ReadOnly),
            ]
            .into_iter()
            .map(|(target, mode)| {
                Step::Bind(crate::mount::Mount {
                    host: "/source".into(),
                    container: target.into(),
                    mode,
                })
            })
            .collect(),
        );
        let args = argv_for_plan(false, &["true"], None, &plan);
        let mounts = [
            "--overlay-src",
            "/source",
            "--tmp-overlay",
            "/home/nixdev/visible",
            "--overlay-src",
            "/source",
            "--tmp-overlay",
            "/covered",
            "--ro-bind",
            "/source",
            "/covered",
        ];
        assert!(args.windows(mounts.len()).any(|window| window == mounts));
        let tail = [
            "--",
            PROFILE_ENTRY,
            "--",
            "/home/nixdev/visible",
            "--",
            "true",
        ];
        assert!(args.ends_with(&tail.map(OsString::from)));
    }

    #[test]
    fn interactive_forwards_term_and_defaults_to_profile_shell() {
        let interactive = argv(false, &[], Some(OsStr::new("xterm-256color")));
        assert!(
            interactive
                .windows(3)
                .any(|w| w == ["--setenv", "TERM", "xterm-256color"])
        );
        assert_eq!(
            interactive.last().map(OsString::as_os_str),
            Some(OsStr::new(PROFILE_SHELL))
        );
        assert!(!argv(false, &[], None).contains(&OsString::from("TERM")));
    }

    #[test]
    fn user_namespace_and_status_codes() {
        use std::os::unix::process::ExitStatusExt;

        assert_eq!(
            user_namespace_args(&IDS),
            [
                "--map-auto",
                "--map-user=1000",
                "--map-group=100",
                "--setuid=0",
                "--setgid=0",
                "--",
            ]
        );
        assert_eq!(status_code(ExitStatus::from_raw(3 << 8)), 3);
        assert_eq!(status_code(ExitStatus::from_raw(9)), 137);
        assert_eq!(status_code(ExitStatus::from_raw(2)), 130);
    }
}
