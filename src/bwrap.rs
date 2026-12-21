//! Bubblewrap invocation: builds the `bwrap` argv and runs it inside an
//! `unshare` user namespace.
//!
//! `bwrap` starts with an empty tmpfs root (`--tmpfs /`), and everything the
//! sandbox sees is bind-mounted here. `unshare --map-auto` maps container root
//! to a subordinate ID for the activation phase, while preserving the invoking
//! UID/GID for bind-mounted files and the unprivileged payload.

use crate::config::Config;
use crate::mount::Mode;
use crate::userns::Identity;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

pub const DAEMON_SOCKET: &str = "/nix/var/nix/daemon-socket";
const WORKSPACE: &str = "/workspace";
/// Stable sandbox path for the base profile, like NixOS's `/run/current-system/sw`.
const PROFILE: &str = "/run/nwrap/profile";
const PROFILE_BIN: &str = "/run/nwrap/profile/bin";
const PROFILE_ENTRY: &str = "/run/nwrap/profile/entry";
const PROFILE_SHELL: &str = "/run/nwrap/profile/shell";

/// Mount points whose ancestors the payload must be able to traverse.
/// Bubblewrap creates missing parents as mode 0700, which would lock out the
/// unprivileged payload, so they are created explicitly with mode 0755.
const MOUNT_DIRS: &[&str] = &[
    "/bin",
    "/usr",
    "/usr/bin",
    "/etc",
    "/home",
    "/run",
    "/run/nwrap",
    "/nix",
    "/nix/var",
    "/nix/var/nix",
];

/// Host and sandbox locations the invocation is assembled from.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Base profile directory from `config.toml` (`bin`, `etc`, `activate`, `entry`, `shell`).
    pub sandbox_base: PathBuf,
    /// Host home path, also the sandbox `$HOME` mount destination.
    pub home: PathBuf,
    /// Throwaway host directory mounted at `home`.
    pub sandbox_home: PathBuf,
    /// Current working directory, mounted read-write.
    pub workspace: PathBuf,
    /// Sandbox path for `workspace`: the same host path when strictly below
    /// `home`, otherwise `/workspace`.
    pub workspace_target: PathBuf,
}

/// Choose where the working directory is mounted. A directory strictly below
/// the host home keeps its host path; the home directory itself is not used as
/// a target because that would replace the disposable home with the real one.
pub fn workspace_target(workspace: &Path, home: &Path) -> PathBuf {
    match workspace.strip_prefix(home) {
        Ok(relative) if !relative.as_os_str().is_empty() => workspace.to_path_buf(),
        _ => PathBuf::from(WORKSPACE),
    }
}

struct Argv(Vec<OsString>);

impl Argv {
    fn new() -> Self {
        Self(Vec::new())
    }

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

    fn dir(&mut self, perms: &str, path: impl AsRef<OsStr>) {
        self.pair("--perms", perms);
        self.pair("--dir", path);
    }

    fn setenv(&mut self, key: &str, value: impl AsRef<OsStr>) {
        self.triple("--setenv", key, value);
    }
}

/// Create `0755` ancestor directories on the root tmpfs for `target`, skipping
/// already-created dirs and anything inside an existing mount root (so `--dir`
/// never touches a host-backed mount).
fn push_tmpfs_ancestors(
    argv: &mut Argv,
    target: &Path,
    known_dirs: &mut HashSet<PathBuf>,
    mounted: &[PathBuf],
) {
    let mut ancestors: Vec<&Path> = target.ancestors().skip(1).collect();
    ancestors.reverse();
    for dir in ancestors {
        if dir == Path::new("/") {
            continue;
        }
        if mounted.iter().any(|root| dir.starts_with(root)) {
            continue;
        }
        if known_dirs.insert(dir.to_path_buf()) {
            argv.dir("0755", dir);
        }
    }
}

pub fn run_argv(
    config: &Config,
    layout: &Layout,
    ids: &Identity,
    interactive: bool,
    term: Option<&OsStr>,
) -> Vec<OsString> {
    let mut argv = Argv::new();

    // The user namespace already exists, so no `--unshare-user` here.
    for flag in [
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--die-with-parent",
    ] {
        argv.push(flag);
    }

    argv.pair("--tmpfs", "/");
    argv.pair("--proc", "/proc");
    argv.pair("--dev", "/dev");
    argv.dir("1777", "/tmp");
    for path in MOUNT_DIRS {
        argv.dir("0755", path);
    }

    let mut known_dirs: HashSet<PathBuf> = ["/tmp"]
        .into_iter()
        .chain(MOUNT_DIRS.iter().copied())
        .map(PathBuf::from)
        .collect();
    let mut mounted = Vec::new();

    push_tmpfs_ancestors(&mut argv, &layout.home, &mut known_dirs, &mounted);
    argv.pair("--chdir", &layout.workspace_target);

    argv.triple("--ro-bind", "/nix/store", "/nix/store");
    argv.triple("--ro-bind", DAEMON_SOCKET, DAEMON_SOCKET);
    argv.triple("--bind", &layout.sandbox_home, &layout.home);
    mounted.push(layout.home.clone());
    argv.triple("--bind", &layout.workspace, &layout.workspace_target);
    mounted.push(layout.workspace_target.clone());
    argv.triple("--ro-bind", &layout.sandbox_base, PROFILE);
    mounted.push(PathBuf::from(PROFILE));

    // NixOS has exactly two FHS entry points because shebangs hardcode them.
    argv.triple("--symlink", format!("{PROFILE_BIN}/sh"), "/bin/sh");
    argv.triple("--symlink", format!("{PROFILE_BIN}/env"), "/usr/bin/env");
    argv.triple("--ro-bind-try", "/etc/hosts", "/etc/hosts");
    argv.triple("--ro-bind-try", "/etc/resolv.conf", "/etc/resolv.conf");

    for mount in &config.mounts {
        push_tmpfs_ancestors(&mut argv, &mount.container, &mut known_dirs, &mounted);
        let flag = match mount.mode {
            Mode::ReadWrite => "--bind",
            Mode::ReadOnly => "--ro-bind",
        };
        argv.triple(flag, &mount.host, &mount.container);
        mounted.push(mount.container.clone());
    }

    // Do not inherit host env: only config, `--env`, and launcher vars pass through.
    argv.push("--clearenv");
    for (key, value) in &config.env {
        argv.setenv(key, value);
    }
    argv.setenv("NWRAP_UID", ids.uid.to_string());
    argv.setenv("NWRAP_GID", ids.gid.to_string());
    argv.setenv("NWRAP_USER", &ids.name);
    argv.setenv("HOME", &layout.home);
    argv.setenv("PATH", PROFILE_BIN);
    if interactive && let Some(term) = term {
        argv.setenv("TERM", term);
    }

    argv.push("--");
    argv.push(PROFILE_ENTRY);
    if config.command.is_empty() {
        argv.push(PROFILE_SHELL);
    } else {
        for arg in &config.command {
            argv.push(arg);
        }
    }
    argv.0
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

/// Run `bwrap` inside the prepared user namespace.
pub fn run(layout: &Layout, ids: &Identity, argv: &[OsString]) -> Result<ExitCode> {
    let status = Command::new(layout.sandbox_base.join("bin/unshare"))
        .args(user_namespace_args(ids))
        .arg(layout.sandbox_base.join("bin/bwrap"))
        .args(argv)
        .status()
        .context("cannot run the sandbox")?;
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
    use crate::mount::Mount;

    const IDS: Identity = Identity {
        uid: 1000,
        gid: 100,
        name: String::new(),
    };

    fn layout() -> Layout {
        Layout {
            sandbox_base: PathBuf::from("/nix/store/base-profile"),
            home: PathBuf::from("/home/nixdev"),
            sandbox_home: PathBuf::from("/tmp/home.abc"),
            workspace: PathBuf::from("/work/project"),
            workspace_target: PathBuf::from("/workspace"),
        }
    }

    fn plan(command: &[&str]) -> Config {
        Config {
            base: PathBuf::from("/nix/store/base-profile"),
            mounts: vec![
                Mount {
                    host: PathBuf::from("/home/u/.pi"),
                    container: PathBuf::from("/home/nixdev/.pi"),
                    mode: Mode::ReadWrite,
                },
                Mount {
                    host: PathBuf::from("/host/scratch"),
                    container: PathBuf::from("/scratch"),
                    mode: Mode::ReadOnly,
                },
                Mount {
                    host: PathBuf::from("/cache"),
                    container: PathBuf::from("/opt/nested/cache"),
                    mode: Mode::ReadWrite,
                },
                Mount {
                    host: PathBuf::from("/shadow"),
                    container: PathBuf::from("/opt/nested/cache/sub/item"),
                    mode: Mode::ReadOnly,
                },
            ],
            env: [("EDITOR".to_string(), "hx".to_string())]
                .into_iter()
                .collect(),
            command: command.iter().map(|value| (*value).to_string()).collect(),
        }
    }

    fn argv_strs(argv: &[OsString]) -> Vec<&str> {
        argv.iter().map(|arg| arg.to_str().unwrap()).collect()
    }

    #[test]
    fn argv_starts_with_namespaces_and_root_tmpfs() {
        let owned = run_argv(&plan(&["nix", "develop"]), &layout(), &IDS, false, None);
        let argv = argv_strs(&owned);
        let split = argv.iter().position(|arg| *arg == "--chdir").unwrap();
        assert_eq!(
            &argv[..split],
            [
                "--unshare-pid",
                "--unshare-ipc",
                "--unshare-uts",
                "--unshare-cgroup-try",
                "--die-with-parent",
                "--tmpfs",
                "/",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--perms",
                "1777",
                "--dir",
                "/tmp",
                "--perms",
                "0755",
                "--dir",
                "/bin",
                "--perms",
                "0755",
                "--dir",
                "/usr",
                "--perms",
                "0755",
                "--dir",
                "/usr/bin",
                "--perms",
                "0755",
                "--dir",
                "/etc",
                "--perms",
                "0755",
                "--dir",
                "/home",
                "--perms",
                "0755",
                "--dir",
                "/run",
                "--perms",
                "0755",
                "--dir",
                "/run/nwrap",
                "--perms",
                "0755",
                "--dir",
                "/nix",
                "--perms",
                "0755",
                "--dir",
                "/nix/var",
                "--perms",
                "0755",
                "--dir",
                "/nix/var/nix",
            ]
        );
    }

    #[test]
    fn argv_mounts_ancestors_and_environment() {
        let owned = run_argv(&plan(&["nix", "develop"]), &layout(), &IDS, false, None);
        let argv = argv_strs(&owned);
        let split = argv.iter().position(|arg| *arg == "--chdir").unwrap();
        assert_eq!(
            &argv[split..],
            [
                "--chdir",
                "/workspace",
                "--ro-bind",
                "/nix/store",
                "/nix/store",
                "--ro-bind",
                "/nix/var/nix/daemon-socket",
                "/nix/var/nix/daemon-socket",
                "--bind",
                "/tmp/home.abc",
                "/home/nixdev",
                "--bind",
                "/work/project",
                "/workspace",
                "--ro-bind",
                "/nix/store/base-profile",
                "/run/nwrap/profile",
                "--symlink",
                "/run/nwrap/profile/bin/sh",
                "/bin/sh",
                "--symlink",
                "/run/nwrap/profile/bin/env",
                "/usr/bin/env",
                "--ro-bind-try",
                "/etc/hosts",
                "/etc/hosts",
                "--ro-bind-try",
                "/etc/resolv.conf",
                "/etc/resolv.conf",
                // Inside disposable home: no `--dir` emitted (home is mounted).
                "--bind",
                "/home/u/.pi",
                "/home/nixdev/.pi",
                "--ro-bind",
                "/host/scratch",
                "/scratch",
                // Tmpfs ancestors get 0755, not 1777.
                "--perms",
                "0755",
                "--dir",
                "/opt",
                "--perms",
                "0755",
                "--dir",
                "/opt/nested",
                "--bind",
                "/cache",
                "/opt/nested/cache",
                // Nested inside an earlier host mount: no `--dir` emitted for /sub.
                "--ro-bind",
                "/shadow",
                "/opt/nested/cache/sub/item",
                "--clearenv",
                "--setenv",
                "EDITOR",
                "hx",
                "--setenv",
                "NWRAP_UID",
                "1000",
                "--setenv",
                "NWRAP_GID",
                "100",
                "--setenv",
                "NWRAP_USER",
                "",
                "--setenv",
                "HOME",
                "/home/nixdev",
                "--setenv",
                "PATH",
                "/run/nwrap/profile/bin",
                "--",
                "/run/nwrap/profile/entry",
                "nix",
                "develop",
            ]
        );
    }

    #[test]
    fn workspace_target_rules() {
        assert_eq!(
            workspace_target(Path::new("/home/u/project"), Path::new("/home/u")),
            PathBuf::from("/home/u/project")
        );
        for ws in ["/home/u", "/srv/project", "/home/user/project"] {
            assert_eq!(
                workspace_target(Path::new(ws), Path::new("/home/u")),
                PathBuf::from("/workspace")
            );
        }
    }

    #[test]
    fn interactive_forwards_term_and_defaults_to_profile_shell() {
        let term = OsStr::new("xterm-256color");
        let interactive = run_argv(&plan(&[]), &layout(), &IDS, true, Some(term));
        let argv = argv_strs(&interactive);
        assert!(
            argv.windows(3)
                .any(|w| w == ["--setenv", "TERM", "xterm-256color"])
        );
        assert_eq!(argv.last().copied(), Some("/run/nwrap/profile/shell"));

        let non_interactive = run_argv(&plan(&[]), &layout(), &IDS, false, Some(term));
        assert!(!argv_strs(&non_interactive).contains(&"TERM"));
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
