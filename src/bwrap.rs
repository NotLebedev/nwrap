//! The bubblewrap invocation.
//!
//! Everything here is pure string building so the exact argument vector can be
//! asserted in tests; running it is the job of the effects layer.
//!
//! `bwrap` starts with an empty tmpfs root, which is the equivalent of the
//! `FROM scratch` image this launcher used to run. Everything the sandbox sees
//! is a bind mount assembled here.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::error::{Error, Result, status_code};
use crate::mount::{Mode, Mount};

pub const CONTAINER_HOME: &str = "/home/nixdev";
pub const DAEMON_SOCKET: &str = "/nix/var/nix/daemon-socket";
const WORKSPACE: &str = "/workspace";
/// Stable sandbox path for the base profile's tools, like NixOS's
/// `/run/current-system/sw/bin`.
const RUNTIME_BIN: &str = "/run/nwrap/bin";

/// Host and profile locations that the sandbox is assembled from.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Directory containing the resolved `nix` executable.
    pub nix_bin_dir: PathBuf,
    /// Built base profile (`sandboxBase`) with `bin`, `etc`, `enter` and
    /// `shell`.
    pub sandbox_base: PathBuf,
    /// Entries of `sandboxBase/etc`, each mounted read-only at `/etc/<name>`.
    pub etc_entries: Vec<String>,
    /// Target of `sandboxBase/shell`; the default command inside the sandbox.
    pub shell: PathBuf,
    /// Throwaway host directory mounted as the sandbox home.
    pub sandbox_home: PathBuf,
    /// Current working directory, mounted read-write.
    pub workspace: PathBuf,
}

impl Layout {
    /// The sandbox `PATH`: the store-provided `nix` and the base profile's
    /// tools. Nothing else exists in the empty root, so FHS directories such
    /// as `/usr/sbin` or `/usr/local/bin` would only add dead entries.
    fn path(&self) -> String {
        format!("{}:{}", self.nix_bin_dir.display(), RUNTIME_BIN)
    }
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

fn environment(key: &str, value: impl fmt::Display) -> [String; 3] {
    ["--setenv".to_string(), key.to_string(), value.to_string()]
}

fn mount_args(mount: &Mount) -> Vec<String> {
    match mount {
        Mount::Bind {
            host,
            container,
            mode: Mode::ReadWrite,
        } => bind("--bind", host, container).to_vec(),
        Mount::Bind {
            host,
            container,
            mode: Mode::ReadOnly,
        } => bind("--ro-bind", host, container).to_vec(),
        // The root is already a writable tmpfs, so an anonymous volume is just
        // an empty directory: no second tmpfs is needed.
        Mount::Anonymous { container } => option("--dir", container).to_vec(),
    }
}

pub fn run_argv(
    config: &Config,
    layout: &Layout,
    interactive: bool,
    term: Option<&str>,
) -> Vec<String> {
    // `--unshare-user` keeps files written inside owned by the invoking user,
    // `--unshare-pid` gives the payload its own process namespace, and
    // `--die-with-parent` stops the payload when the launcher dies.
    // Networking stays shared with the host.
    let mut argv: Vec<String> = ["--unshare-user", "--unshare-pid", "--die-with-parent"]
        .map(str::to_string)
        .to_vec();

    argv.extend(option("--tmpfs", "/"));
    argv.extend(option("--proc", "/proc"));
    argv.extend(option("--dev", "/dev"));
    // The root is already tmpfs; `/tmp` only needs to exist for `TMPDIR`.
    argv.extend(option("--dir", "/tmp"));
    argv.extend(option("--chdir", WORKSPACE));

    argv.extend(bind("--bind", layout.workspace.display(), WORKSPACE));
    argv.extend(bind("--ro-bind", "/nix/store", "/nix/store"));
    argv.extend(bind("--ro-bind", DAEMON_SOCKET, DAEMON_SOCKET));
    argv.extend(bind(
        "--bind",
        layout.sandbox_home.display(),
        CONTAINER_HOME,
    ));
    argv.extend(bind(
        "--ro-bind",
        layout.sandbox_base.join("bin").display(),
        RUNTIME_BIN,
    ));
    // NixOS has exactly two FHS entry points because shebangs hardcode them;
    // the rest of `/bin` and `/usr/bin` stays absent.
    argv.extend(symlink(format!("{RUNTIME_BIN}/sh"), "/bin/sh"));
    argv.extend(symlink(format!("{RUNTIME_BIN}/env"), "/usr/bin/env"));
    // Every entry of the profile's `etc` lands at the matching path, so
    // packages can ship configuration (the CA certificates by default).
    for name in &layout.etc_entries {
        let source = layout.sandbox_base.join("etc").join(name);
        argv.extend(bind("--ro-bind", source.display(), format!("/etc/{name}")));
    }
    // Mount the host copies when they exist so name resolution behaves the
    // same as on the host.
    argv.extend(bind("--ro-bind-try", "/etc/hosts", "/etc/hosts"));
    argv.extend(bind(
        "--ro-bind-try",
        "/etc/resolv.conf",
        "/etc/resolv.conf",
    ));

    for mount in &config.mounts {
        argv.extend(mount_args(mount));
    }

    // The host environment is not inherited: only what the config, `--env`,
    // and the launcher itself set reaches the payload.
    argv.push("--clearenv".to_string());
    for (key, value) in &config.env {
        argv.extend(environment(key, value));
    }
    for (key, value) in [
        ("NIX_REMOTE", "daemon"),
        ("NIX_EXTRA_EXPERIMENTAL_FEATURES", "nix-command flakes"),
        ("HOME", CONTAINER_HOME),
    ] {
        argv.extend(environment(key, value));
    }
    argv.extend(environment("PATH", layout.path()));

    if interactive {
        // Forward the terminal type so that tools inside the sandbox can pick
        // colours and cursor behaviour.
        if let Some(term) = term {
            argv.extend(environment("TERM", term));
        }
    }

    argv.push("--".to_string());
    argv.push(layout.sandbox_base.join("enter").display().to_string());
    if config.command.is_empty() {
        argv.push(layout.shell.display().to_string());
    } else {
        argv.extend(config.command.iter().cloned());
    }
    argv
}

/// Create missing bind sources. Bubblewrap fails on a missing source, so the
/// launcher has to create it before the run.
pub fn ensure_mount_sources(config: &Config) -> Result<()> {
    for mount in &config.mounts {
        let Mount::Bind { host, .. } = mount else {
            continue;
        };
        let path = Path::new(host);
        if path.exists() {
            continue;
        }
        fs::create_dir_all(path).map_err(|error| {
            Error::from_io(
                &format!("cannot create mount source {}", path.display()),
                &error,
            )
        })?;
    }
    Ok(())
}

/// Names of the entries in the base profile's `etc`, sorted so the argument
/// vector is deterministic. A profile without `etc` contributes nothing.
pub fn etc_entries(sandbox_base: &Path) -> Result<Vec<String>> {
    let etc = sandbox_base.join("etc");
    let entries = match fs::read_dir(&etc) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(Error::from_io(
                &format!("cannot read {}", etc.display()),
                &error,
            ));
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|error| Error::from_io(&format!("cannot read {}", etc.display()), &error))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

pub fn run(argv: &[String]) -> Result<()> {
    let status = Command::new("bwrap")
        .args(argv)
        .status()
        .map_err(|error| Error::from_io("cannot run bubblewrap", &error))?;
    if status.success() {
        Ok(())
    } else {
        // Nothing to add: bwrap already reported the failure itself.
        Err(Error::silent(status_code(status)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::mount::{Mode, Mount};

    fn layout() -> Layout {
        Layout {
            nix_bin_dir: PathBuf::from("/nix/store/nix-bin"),
            sandbox_base: PathBuf::from("/nix/store/base-profile"),
            etc_entries: vec!["ssl".to_string()],
            shell: PathBuf::from("/nix/store/bash/bin/bash"),
            sandbox_home: PathBuf::from("/tmp/home.abc"),
            workspace: PathBuf::from("/work/project"),
        }
    }

    fn plan(command: &[&str]) -> Config {
        Config {
            mounts: vec![
                Mount::Bind {
                    host: "/home/u/.pi".to_string(),
                    container: "/home/nixdev/.pi".to_string(),
                    mode: Mode::ReadWrite,
                },
                Mount::Bind {
                    host: "/host/scratch".to_string(),
                    container: "/scratch".to_string(),
                    mode: Mode::ReadOnly,
                },
                Mount::Anonymous {
                    container: "/cache".to_string(),
                },
            ],
            env: [("EDITOR".to_string(), "hx".to_string())]
                .into_iter()
                .collect(),
            command: command.iter().map(|value| (*value).to_string()).collect(),
        }
    }

    #[test]
    fn argv_has_the_documented_order() {
        assert_eq!(
            run_argv(&plan(&["nix", "develop"]), &layout(), false, None),
            vec![
                "--unshare-user",
                "--unshare-pid",
                "--die-with-parent",
                "--tmpfs",
                "/",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--dir",
                "/tmp",
                "--chdir",
                "/workspace",
                "--bind",
                "/work/project",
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
                "--ro-bind",
                "/nix/store/base-profile/bin",
                "/run/nwrap/bin",
                "--symlink",
                "/run/nwrap/bin/sh",
                "/bin/sh",
                "--symlink",
                "/run/nwrap/bin/env",
                "/usr/bin/env",
                "--ro-bind",
                "/nix/store/base-profile/etc/ssl",
                "/etc/ssl",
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
                "--dir",
                "/cache",
                "--clearenv",
                "--setenv",
                "EDITOR",
                "hx",
                "--setenv",
                "NIX_REMOTE",
                "daemon",
                "--setenv",
                "NIX_EXTRA_EXPERIMENTAL_FEATURES",
                "nix-command flakes",
                "--setenv",
                "HOME",
                "/home/nixdev",
                "--setenv",
                "PATH",
                "/nix/store/nix-bin:/run/nwrap/bin",
                "--",
                "/nix/store/base-profile/enter",
                "nix",
                "develop",
            ]
        );
    }

    #[test]
    fn interactive_runs_get_the_terminal_type() {
        let argv = run_argv(&plan(&[]), &layout(), true, Some("xterm-256color"));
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
        let argv = run_argv(&plan(&[]), &layout(), false, Some("xterm-256color"));
        assert!(!argv.iter().any(|arg| arg == "TERM"));
    }

    #[test]
    fn missing_mount_sources_are_created() {
        let root = tempfile::tempdir().expect("temp dir");
        let source = root.path().join("nested/source");
        let config = Config {
            mounts: vec![Mount::Bind {
                host: source.to_string_lossy().into_owned(),
                container: "/data".to_string(),
                mode: Mode::ReadOnly,
            }],
            ..Config::default()
        };

        ensure_mount_sources(&config).expect("create the source");

        assert!(source.is_dir());
    }
}
