//! The bubblewrap invocation.
//!
//! Everything here is pure string building so the exact argument vector can be
//! asserted in tests; running it is the job of the effects layer.
//!
//! `bwrap` starts with an empty tmpfs root, which is the equivalent of the
//! `FROM scratch` image this launcher used to run. Everything the sandbox sees
//! is a bind mount assembled here.
//!
//! The user namespace is created by `unshare` before `bwrap` starts: container
//! root maps to a subordinate ID, so the root-owned activation phase can write
//! inside the sandbox, and the payload later runs as the invoking user with no
//! capabilities at all.

use crate::config::Config;
use crate::mount::{Mode, Mount};
use crate::userns::Identity;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

pub const DAEMON_SOCKET: &str = "/nix/var/nix/daemon-socket";
const WORKSPACE: &str = "/workspace";
/// Stable sandbox path for the base profile, like NixOS's
/// `/run/current-system/sw`.
const PROFILE: &str = "/run/nwrap/profile";
const PROFILE_BIN: &str = "/run/nwrap/profile/bin";
/// Mount points whose ancestors the payload must be able to traverse.
/// Bubblewrap creates missing parents as mode 0700, which would lock out the
/// unprivileged payload, so they are created explicitly with normal modes.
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

/// Host and profile locations that the sandbox is assembled from.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Base profile directory from `config.toml` with `bin`, `etc`, `activate`,
    /// `enter`, `entry` and `shell`.
    pub sandbox_base: PathBuf,
    /// Target of `sandboxBase/shell`; the default command inside the sandbox.
    pub shell: PathBuf,
    /// Host home path, also the sandbox `$HOME` mount destination.
    pub home: PathBuf,
    /// Throwaway host directory mounted at `home`.
    pub sandbox_home: PathBuf,
    /// Current working directory, mounted read-write.
    pub workspace: PathBuf,
    /// Sandbox path for `workspace`: the same host path when it is below
    /// `home`, otherwise `/workspace`.
    pub workspace_target: PathBuf,
}

/// Two arguments that belong together, such as `--tmpfs /tmp`.
fn option(flag: &str, value: impl fmt::Display) -> [String; 2] {
    [flag.to_string(), value.to_string()]
}

/// A bind mount, which bubblewrap spells as three arguments.
fn bind(flag: &str, source: impl fmt::Display, target: impl fmt::Display) -> [String; 3] {
    [flag.to_string(), source.to_string(), target.to_string()]
}

/// `--symlink TARGET LINK`, which creates `LINK` in the new root pointing at
/// `TARGET`. Missing parents are created by bubblewrap.
fn symlink(target: impl fmt::Display, link: impl fmt::Display) -> [String; 3] {
    [
        "--symlink".to_string(),
        target.to_string(),
        link.to_string(),
    ]
}

/// `--perms PERMS --dir PATH`.
fn dir(perms: &str, path: impl fmt::Display) -> [String; 4] {
    [
        "--perms".to_string(),
        perms.to_string(),
        "--dir".to_string(),
        path.to_string(),
    ]
}

fn environment(key: &str, value: impl fmt::Display) -> [String; 3] {
    ["--setenv".to_string(), key.to_string(), value.to_string()]
}

fn mount_args(mount: &Mount) -> Vec<String> {
    let flag = match mount.mode {
        Mode::ReadWrite => "--bind",
        Mode::ReadOnly => "--ro-bind",
    };
    bind(flag, &mount.host, &mount.container).to_vec()
}

/// `--dir` arguments for the ancestors of a user mount, added once each.
///
/// Bubblewrap creates missing mount destinations itself, but as sandbox root
/// and with modes the unprivileged payload cannot traverse. Creating the
/// parents explicitly keeps nested destinations usable.
fn nesting_dirs(container: &str, known: &mut HashSet<String>) -> Vec<String> {
    let mut args = Vec::new();
    let parts: Vec<&str> = container
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let mut prefix = String::new();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        prefix.push('/');
        prefix.push_str(part);
        if known.insert(prefix.clone()) {
            args.extend(dir("1777", &prefix));
        }
    }
    args
}

/// Mount points the root tmpfs needs before anything is mounted over them.
fn root_dirs() -> Vec<String> {
    let mut args = dir("1777", "/tmp").to_vec();
    for path in MOUNT_DIRS {
        args.extend(dir("0755", path));
    }
    args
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

pub fn run_argv(
    config: &Config,
    layout: &Layout,
    ids: &Identity,
    interactive: bool,
    term: Option<&str>,
) -> Vec<String> {
    // The user namespace already exists, so no `--unshare-user` here.
    // Every other namespace is private: the payload gets its own pid, ipc, uts
    // and cgroup view, and `--die-with-parent` stops it when the launcher dies.
    // Networking and the mount table stay shared with the sandbox root.
    let mut argv: Vec<String> = [
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--die-with-parent",
    ]
    .map(str::to_string)
    .to_vec();

    argv.extend(option("--tmpfs", "/"));
    argv.extend(option("--proc", "/proc"));
    argv.extend(option("--dev", "/dev"));
    argv.extend(root_dirs());
    let mut known_dirs: HashSet<String> = ["/tmp".to_string()]
        .into_iter()
        .chain(MOUNT_DIRS.iter().map(|path| (*path).to_string()))
        .chain([
            layout.home.display().to_string(),
            layout.workspace_target.display().to_string(),
        ])
        .collect();
    let home = layout.home.display().to_string();
    argv.extend(nesting_dirs(&home, &mut known_dirs));
    argv.extend(option("--chdir", layout.workspace_target.display()));

    argv.extend(bind("--ro-bind", "/nix/store", "/nix/store"));
    argv.extend(bind("--ro-bind", DAEMON_SOCKET, DAEMON_SOCKET));
    argv.extend(bind(
        "--bind",
        layout.sandbox_home.display(),
        layout.home.display(),
    ));
    argv.extend(bind(
        "--bind",
        layout.workspace.display(),
        layout.workspace_target.display(),
    ));
    // The whole profile is visible, not just its `bin`: the activation script
    // symlinks `etc` entries into the sandbox `/etc` at run time.
    argv.extend(bind("--ro-bind", layout.sandbox_base.display(), PROFILE));
    // NixOS has exactly two FHS entry points because shebangs hardcode them;
    // the rest of `/bin` and `/usr/bin` stays absent.
    argv.extend(symlink(format!("{PROFILE_BIN}/sh"), "/bin/sh"));
    argv.extend(symlink(format!("{PROFILE_BIN}/env"), "/usr/bin/env"));
    // Mount the host copies when they exist so name resolution behaves the
    // same as on the host. Activation leaves them alone because they already
    // exist by the time it runs.
    argv.extend(bind("--ro-bind-try", "/etc/hosts", "/etc/hosts"));
    argv.extend(bind(
        "--ro-bind-try",
        "/etc/resolv.conf",
        "/etc/resolv.conf",
    ));
    for mount in &config.mounts {
        argv.extend(nesting_dirs(mount.container(), &mut known_dirs));
        argv.extend(mount_args(mount));
    }

    // The host environment is not inherited: only what the config, `--env`,
    // and the launcher itself set reaches the payload.
    argv.push("--clearenv".to_string());
    for (key, value) in &config.env {
        argv.extend(environment(key, value));
    }
    // Read by the profile's `entry` script, which runs activation as root and
    // then drops to this user for the payload.
    argv.extend(environment("NWRAP_UID", ids.uid));
    argv.extend(environment("NWRAP_GID", ids.gid));
    argv.extend(environment("NWRAP_USER", &ids.name));
    argv.extend(environment("HOME", layout.home.display()));
    argv.extend(environment("PATH", PROFILE_BIN));

    if interactive {
        // Forward the terminal type so that tools inside the sandbox can pick
        // colours and cursor behaviour.
        if let Some(term) = term {
            argv.extend(environment("TERM", term));
        }
    }

    argv.push("--".to_string());
    argv.push(layout.sandbox_base.join("entry").display().to_string());
    if config.command.is_empty() {
        argv.push(layout.shell.display().to_string());
    } else {
        argv.extend(config.command.iter().cloned());
    }
    argv
}

/// `unshare` arguments that create the namespace and map the two identities.
/// Automatic mappings let util-linux/libsubid handle named, numeric, and NSS
/// subordinate-ID configurations. Explicit mappings preserve the invoking IDs.
fn user_namespace_args(ids: &Identity) -> Vec<String> {
    [
        "--map-auto".to_string(),
        format!("--map-user={}", ids.uid),
        format!("--map-group={}", ids.gid),
        // Enter as container root so the `entry` script can activate.
        "--setuid=0".to_string(),
        "--setgid=0".to_string(),
        "--".to_string(),
    ]
    .to_vec()
}

/// Create missing bind sources. Bubblewrap fails on a missing source, so the
/// launcher has to create it before the run.
pub fn ensure_mount_sources(config: &Config) -> Result<()> {
    for mount in &config.mounts {
        let path = Path::new(&mount.host);
        if path.exists() {
            continue;
        }
        eprintln!("creating missing mount source {}", path.display());
        fs::create_dir_all(path)
            .with_context(|| format!("cannot create mount source {}", path.display()))?;
    }
    Ok(())
}

/// Create host-backed mount destinations as the invoking user. Bubblewrap would
/// otherwise create them as sandbox root, fail beneath read-only binds, and
/// leave host files and directories owned by the subordinate ID.
pub fn prepare_mount_destinations(config: &Config, layout: &Layout) -> Result<()> {
    // Container prefix -> host directory backing it. A later outer mount hides
    // both its predecessors and any nested mounts.
    let mut bases = vec![
        (
            layout.home.display().to_string(),
            layout.sandbox_home.clone(),
        ),
        (
            layout.workspace_target.display().to_string(),
            layout.workspace.clone(),
        ),
    ];
    if let Ok(relative) = layout.workspace_target.strip_prefix(&layout.home)
        && !relative.as_os_str().is_empty()
    {
        create_mount_destination(&layout.sandbox_home.join(relative), true)?;
    }
    for mount in &config.mounts {
        let container = Path::new(mount.container());
        if let Some((base, host_base)) = bases
            .iter()
            .filter(|(base, _)| container.starts_with(base))
            .max_by_key(|(base, _)| base.len())
        {
            let relative = container.strip_prefix(base).unwrap_or(Path::new(""));
            let host = host_base.join(relative);
            create_mount_destination(&host, Path::new(&mount.host).is_dir())?;
        }
        // A later outer mount hides both its predecessors and any nested mounts.
        bases.retain(|(base, _)| !Path::new(base).starts_with(container));
        bases.push((mount.container().to_string(), PathBuf::from(&mount.host)));
    }
    Ok(())
}

fn create_mount_destination(host: &Path, directory: bool) -> Result<()> {
    let result = if directory {
        fs::create_dir_all(host)
    } else if host.exists() {
        Ok(())
    } else {
        host.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| {
                fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(host)
                    .map(|_| ())
            })
    };
    result.with_context(|| format!("cannot create mount destination {}", host.display()))
}

/// Run `bwrap` inside the prepared user namespace.
pub fn run(layout: &Layout, ids: &Identity, argv: &[String]) -> Result<ExitCode> {
    let status = Command::new(layout.sandbox_base.join("bin/unshare"))
        .args(user_namespace_args(ids))
        .arg(layout.sandbox_base.join("bin/bwrap"))
        .args(argv)
        .status()
        .context("cannot run the sandbox")?;
    Ok(ExitCode::from(status_code(status)))
}

/// Status a child process implies for us: its exit code, or `128 + signal`
/// when it was killed (the shell convention the README documents).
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

    const IDS: Identity = Identity {
        uid: 1000,
        gid: 100,
        name: String::new(),
    };

    fn layout() -> Layout {
        Layout {
            sandbox_base: PathBuf::from("/nix/store/base-profile"),
            shell: PathBuf::from("/nix/store/bash/bin/bash"),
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
                    host: "/home/u/.pi".to_string(),
                    container: "/home/nixdev/.pi".to_string(),
                    mode: Mode::ReadWrite,
                },
                Mount {
                    host: "/host/scratch".to_string(),
                    container: "/scratch".to_string(),
                    mode: Mode::ReadOnly,
                },
                Mount {
                    host: "/cache".to_string(),
                    container: "/cache".to_string(),
                    mode: Mode::ReadWrite,
                },
            ],
            env: [("EDITOR".to_string(), "hx".to_string())]
                .into_iter()
                .collect(),
            command: command.iter().map(|value| (*value).to_string()).collect(),
        }
    }

    fn argv_of(command: &[&str]) -> Vec<String> {
        run_argv(&plan(command), &layout(), &IDS, false, None)
    }

    /// The root layout: namespaces, the empty root, and the directories the
    /// unprivileged payload must be able to traverse.
    #[test]
    fn argv_starts_with_the_scratch_root() {
        let owned = argv_of(&["nix", "develop"]);
        let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
        let split = argv
            .iter()
            .position(|arg| *arg == "--chdir")
            .expect("--chdir");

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
    fn argv_continues_with_mounts_and_environment() {
        let owned = argv_of(&["nix", "develop"]);
        let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
        let split = argv
            .iter()
            .position(|arg| *arg == "--chdir")
            .expect("--chdir");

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
                "--bind",
                "/home/u/.pi",
                "/home/nixdev/.pi",
                "--ro-bind",
                "/host/scratch",
                "/scratch",
                "--bind",
                "/cache",
                "/cache",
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
                "/nix/store/base-profile/entry",
                "nix",
                "develop",
            ]
        );
    }

    #[test]
    fn workspace_under_home_keeps_its_host_path() {
        assert_eq!(
            workspace_target(Path::new("/home/u/project"), Path::new("/home/u")),
            PathBuf::from("/home/u/project")
        );
    }

    #[test]
    fn workspace_home_itself_and_outside_paths_use_the_default() {
        assert_eq!(
            workspace_target(Path::new("/home/u"), Path::new("/home/u")),
            PathBuf::from("/workspace")
        );
        assert_eq!(
            workspace_target(Path::new("/srv/project"), Path::new("/home/u")),
            PathBuf::from("/workspace")
        );
        assert_eq!(
            workspace_target(Path::new("/home/user/project"), Path::new("/home/u")),
            PathBuf::from("/workspace")
        );
    }

    #[test]
    fn the_user_namespace_maps_container_root_and_the_user() {
        assert_eq!(
            user_namespace_args(&IDS),
            vec![
                "--map-auto",
                "--map-user=1000",
                "--map-group=100",
                "--setuid=0",
                "--setgid=0",
                "--",
            ]
        );
    }

    #[test]
    fn interactive_runs_get_the_terminal_type() {
        let argv = run_argv(&plan(&[]), &layout(), &IDS, true, Some("xterm-256color"));
        let term = argv
            .windows(3)
            .position(|window| window == ["--setenv", "TERM", "xterm-256color"])
            .expect("TERM passthrough");
        assert!(term < argv.iter().position(|arg| arg == "--").expect("--"));
        // No command means "start the configured shell".
        assert_eq!(
            argv.last().map(String::as_str),
            Some("/nix/store/bash/bin/bash")
        );
    }

    #[test]
    fn non_interactive_runs_do_not_forward_the_terminal_type() {
        let argv = run_argv(&plan(&[]), &layout(), &IDS, false, Some("xterm-256color"));
        assert!(!argv.iter().any(|arg| arg == "TERM"));
    }

    #[test]
    fn missing_mount_sources_are_created() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = root.path().join("nested/source");
        let config = Config {
            mounts: vec![Mount {
                host: source.to_string_lossy().into_owned(),
                container: "/data".to_string(),
                mode: Mode::ReadOnly,
            }],
            ..Config::default()
        };

        ensure_mount_sources(&config).expect("create the source");

        assert!(source.is_dir());
    }

    #[test]
    fn exit_codes_pass_through() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status_code(ExitStatus::from_raw(3 << 8)), 3);
    }

    #[test]
    fn signals_become_128_plus_the_signal() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status_code(ExitStatus::from_raw(9)), 137);
        assert_eq!(status_code(ExitStatus::from_raw(2)), 130);
    }
}
