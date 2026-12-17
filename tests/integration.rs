//! End-to-end tests.
//!
//! The fast tests run everywhere. The rest are `#[ignore]`d because they need
//! bubblewrap, a store-based `nix` with a running daemon, and `x86_64`; run
//! them with `just test-integration`. When a prerequisite is missing they print
//! a SKIP line and pass, so a host without the sandbox can still run the suite.
//!
//! Every test sets up a directory, runs the launcher the way a user would, and
//! checks what the sandbox saw. Fixtures live in `tests/fixtures`; see
//! `tests/fixtures/README.md` for what each one is.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::env;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};

use tempfile::{TempDir, tempdir};

const REPO: &str = env!("CARGO_MANIFEST_DIR");

static SANDBOX: OnceLock<Option<Sandbox>> = OnceLock::new();
/// The shared sandbox config and the fixture base profile are reused, so runs
/// are serialized instead of racing.
static SERIAL: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Fast tests
// ---------------------------------------------------------------------------

#[test]
fn unknown_config_keys_are_rejected() {
    let dir = tempdir().expect("temp dir");
    let config = dir.path().join("config.toml");
    fs::write(
        &config,
        "base = \"/nix/store/base\"\nimage = \"alpine:3.22\"\n",
    )
    .expect("write config");

    let out = Command::new(bin_path())
        .args(["--config", path_str(&config), "--", "true"])
        .output()
        .expect("run nwrap");

    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("unknown field `image`"),
        "{}",
        stderr(&out)
    );
}

// ---------------------------------------------------------------------------
// The base profile configured in config.toml
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn nix_daemon_is_reachable_from_inside() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &["--", "nix", "store", "info"],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let stderr = stderr(&out);
    assert!(stderr.contains("Store URL: daemon"), "{stderr}");
    assert!(stderr.contains("Trusted: 0"), "{stderr}");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn base_profile_supplies_tools_and_environment() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    let probe = concat!(
        "set -e; ",
        "command -v hello; ",
        "test \"$(command -v nix)\" = /run/nwrap/profile/bin/nix; ",
        "test \"$NIX_REMOTE\" = daemon; ",
        "test \"$TMPDIR\" = /tmp; ",
        "test -d /etc/ssl/certs; ",
        "test -L /bin/sh; ",
        "test -L /usr/bin/env; ",
        "test \"$(readlink -f /usr/bin/env)\" = \"$(readlink -f \"$(command -v env)\")\"; ",
        "printf '#!/usr/bin/env bash\\necho shebang-ok\\n' > /tmp/probe; ",
        "chmod +x /tmp/probe; ",
        "test \"$(/tmp/probe)\" = shebang-ok; ",
        "case \":$PATH:\" in *:/run/nwrap/profile/bin:*) ;; *) exit 1;; esac; ",
        "test -w /tmp"
    );

    let out = sandbox.run(workspace.path(), tmp.path(), &["--", "sh", "-c", probe]);

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("/run/nwrap/profile/bin/hello"),
        "{}",
        stdout(&out)
    );
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn activation_runs_as_root_before_the_payload() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    // The fixture activation script records the identities it saw and writes to
    // the tmpfs `/etc`; the payload runs as the invoking user, has no
    // capabilities, and cannot undo any of it.
    let probe = concat!(
        "set -e; ",
        "test \"$(cat /run/nwrap/activation-id)\" = 0:0; ",
        "test \"$(id -u)\" -ne 0; ",
        "test \"$(id -g)\" -ne 0; ",
        "test \"$(cat /etc/nwrap-activation)\" = activated; ",
        "grep -q \":x:$(id -u):$(id -g):\" /etc/passwd; ",
        "grep -Eq '^CapEff:[[:space:]]*0+$' /proc/self/status; ",
        "grep -Eq '^NoNewPrivs:[[:space:]]*1$' /proc/self/status; ",
        "test -d /root; ",
        "! touch /root/nwrap-probe 2>/dev/null; ",
        "! touch /etc/nwrap-probe 2>/dev/null"
    );
    // Restrictive host permissions must not leak into the generated /etc files.
    let out = Command::new("sh")
        .current_dir(workspace.path())
        .env("HOME", &sandbox.home)
        .env("XDG_CONFIG_HOME", sandbox.home.join(".config"))
        .env("XDG_CACHE_HOME", sandbox.home.join(".cache"))
        .env("TMPDIR", tmp.path())
        .stdin(Stdio::null())
        .args(["-c", "umask 077; exec \"$1\" -- sh -c \"$2\"", "sh"])
        .arg(bin_path())
        .arg(probe)
        .output()
        .expect("run nwrap under umask 077");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn existing_root_mount_does_not_break_activation() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    for mount in ["/root", "/root/cache"] {
        let out = sandbox.run(
            workspace.path(),
            tmp.path(),
            &["--mount", mount, "--", "true"],
        );
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn base_profile_shell_is_the_configured_interpreter() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();

    // The fixture config selects zsh through the base profile built from
    // `tests/fixtures/build-sandbox`.
    let shell = fs::canonicalize(sandbox.base.join("shell")).expect("resolve the base shell link");
    assert!(shell.starts_with("/nix/store"), "{}", shell.display());
    assert_eq!(
        shell.file_name().and_then(|name| name.to_str()),
        Some("zsh")
    );
}

// ---------------------------------------------------------------------------
// Running commands
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn command_arguments_and_exit_code_are_preserved() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    // The user passes arguments containing a space, and the command fails.
    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--",
            "sh",
            "-c",
            r#"printf "%s|" "$@"; exit 42"#,
            "sh",
            "one",
            "two words",
        ],
    );

    assert_eq!(out.status.code(), Some(42), "{}", stderr(&out));
    assert_eq!(stdout(&out), "one|two words|");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn files_written_in_the_workspace_belong_to_the_user() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &["--", "sh", "-c", ": > created"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let created = workspace.path().join("created");
    let owner = fs::metadata(&created).expect("created file metadata").uid();
    let host_owner = fs::metadata(workspace.path())
        .expect("workspace metadata")
        .uid();
    assert_eq!(owner, host_owner, "the file must belong to the host user");
}

// ---------------------------------------------------------------------------
// Mounts and environment
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn mount_flag_adds_a_read_write_mount() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let host = tempdir().expect("host directory");
    fs::write(host.path().join("input.txt"), "from the host").expect("write the input file");
    let mount = format!("{}:/data", host.path().display());

    let out = sandbox.run(
        Path::new(REPO),
        tmp.path(),
        &[
            "--mount",
            &mount,
            "--",
            "sh",
            "-c",
            "cat /data/input.txt; echo created > /data/output.txt",
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "from the host");
    let written = fs::read_to_string(host.path().join("output.txt")).expect("read the output file");
    assert_eq!(written, "created\n");
}

/// Nested destinations are reachable even though bubblewrap creates their
/// ancestors itself.
#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn nested_mount_destinations_are_usable() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let host = tempdir().expect("host directory");
    let workspace = tempdir().expect("workspace");
    let home = path_str(&sandbox.home);
    let deep = format!("{home}/nested/deep");
    let anon = format!("{home}/nested/anon");
    let mount = format!("{}:{deep}", host.path().display());
    let probe =
        format!("echo mounted > {deep}/file; echo volume > {anon}/file; test -s {anon}/file");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--mount", &mount, "--mount", &anon, "--", "sh", "-c", &probe,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let written = fs::read_to_string(host.path().join("file")).expect("read the mounted file");
    assert_eq!(
        written,
        "mounted
"
    );
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn mount_flag_can_mount_read_only() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let mount = format!("{}:/mounted:ro", fixture("mount").display());
    let workspace = tempdir().expect("workspace");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--mount",
            &mount,
            "--",
            "sh",
            "-c",
            "cat /mounted/hello.txt; ! echo denied > /mounted/denied",
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "hello from the fixture\n");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn anonymous_mount_is_an_empty_writable_directory() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--mount",
            "/scratch",
            "--",
            "sh",
            "-c",
            r#"test -z "$(ls -A /scratch)" && touch /scratch/file"#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn anonymous_mounts_reject_read_only() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &["--mount", "/scratch:ro", "--", "true"],
    );

    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("cannot be read-only"),
        "{}",
        stderr(&out)
    );
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn anonymous_tmpfs_hides_the_host_directory() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    let outer = tempdir().expect("outer source");
    fs::create_dir(outer.path().join("scratch")).expect("create host scratch");
    fs::write(outer.path().join("scratch/secret"), "host").expect("write host secret");
    let outer_mount = format!("{}:/outer:ro", outer.path().display());
    let shadowed = tempdir().expect("shadowed source");
    let shadowed_mount = format!("{}:/outer/scratch/old", shadowed.path().display());
    let file_dir = tempdir().expect("file source directory");
    let file = file_dir.path().join("config");
    fs::write(&file, "before").expect("write file source");
    let file_mount = format!("{}:/outer/scratch/old/config", file.display());

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--mount",
            &outer_mount,
            "--mount",
            &shadowed_mount,
            "--mount",
            "/outer/scratch",
            "--mount",
            &file_mount,
            "--",
            "sh",
            "-c",
            r#"test ! -e /outer/scratch/secret && test "$(stat -c %a /outer/scratch)" = 1777 && touch /outer/scratch/new && printf after > /outer/scratch/old/config"#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!outer.path().join("scratch/new").exists());
    assert!(!outer.path().join("scratch/old/config").exists());
    assert!(!shadowed.path().join("config").exists());
    assert_eq!(fs::read_to_string(file).expect("read file source"), "after");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn writable_file_and_directory_mounts_work_below_a_read_only_mount() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    let outer = tempdir().expect("outer source");
    let inner = tempdir().expect("inner source");
    let file_dir = tempdir().expect("file source directory");
    let file = file_dir.path().join("config");
    fs::write(&file, "before").expect("write file source");
    let outer_mount = format!("{}:/outer:ro", outer.path().display());
    let inner_mount = format!("{}:/outer/inner", inner.path().display());
    let file_mount = format!("{}:/outer/config", file.display());

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--mount",
            &outer_mount,
            "--mount",
            &inner_mount,
            "--mount",
            &file_mount,
            "--",
            "sh",
            "-c",
            "touch /outer/inner/new && printf after > /outer/config",
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(inner.path().join("new").exists());
    assert_eq!(fs::read_to_string(file).expect("read file source"), "after");
    let owner = fs::metadata(workspace.path()).expect("workspace metadata");
    for destination in [outer.path().join("inner"), outer.path().join("config")] {
        let metadata = fs::metadata(&destination).expect("mount destination metadata");
        assert_eq!(metadata.uid(), owner.uid());
        assert_eq!(metadata.gid(), owner.gid());
    }
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn environment_flag_sets_a_variable() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--env",
            "GREETING=hello",
            "--",
            "sh",
            "-c",
            r#"printf "%s" "$GREETING""#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "hello");
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn config_flag_uses_the_given_file() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    let dir = tempdir().expect("config directory");
    let config = dir.path().join("my-config.toml");
    fs::write(
        &config,
        format!(
            "base = \"{}\"\n[env]\nGREETING = \"from-config\"\n",
            sandbox.base.display()
        ),
    )
    .expect("write the config");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--config",
            path_str(&config),
            "--",
            "sh",
            "-c",
            r#"printf "%s" "$GREETING""#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "from-config");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn user_config_is_discovered() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let home = home_with_config(&sandbox.base);
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");

    // The fixture config sets GREETING and mounts `tests/fixtures/mount` at
    // /mounted read-only.
    let out = run_with_home(
        home.path(),
        workspace.path(),
        tmp.path(),
        &[
            "--",
            "sh",
            "-c",
            r#"printf "%s|%s" "$GREETING" "$(cat /mounted/hello.txt)""#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "from-user-config|hello from the fixture");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn config_rejects_base_reserved_environment() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    let dir = tempdir().expect("config directory");
    let config = dir.path().join("bad.toml");
    fs::write(
        &config,
        format!(
            "base = \"{}\"\n[env]\nHOME = \"/tmp\"\n",
            sandbox.base.display()
        ),
    )
    .expect("write the config");

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &["--config", path_str(&config), "--", "true"],
    );

    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("set by the sandbox base"),
        "{}",
        stderr(&out)
    );
}

// ---------------------------------------------------------------------------
// Disposable home
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn sandbox_home_and_user_match_the_host() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    let user = Command::new("id")
        .arg("-un")
        .output()
        .expect("read the host user name");
    let user = String::from_utf8_lossy(&user.stdout).trim().to_owned();

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--",
            "sh",
            "-c",
            r#"printf '%s|%s|%s' "$HOME" "$(id -un)" "$(grep "^$(id -un):" /etc/passwd | cut -d: -f6)""#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let home = path_str(&sandbox.home);
    assert_eq!(stdout(&out), format!("{home}|{user}|{home}"));
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn workspace_inside_home_keeps_its_host_path() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let project = sandbox.home.join("projects/demo");
    fs::create_dir_all(&project).expect("create project directory");

    let out = sandbox.run(
        &project,
        tmp.path(),
        &[
            "--",
            "sh",
            "-c",
            r#"printf '%s' "$PWD"; echo data > marker.txt"#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), path_str(&project));
    assert_eq!(
        fs::read_to_string(project.join("marker.txt")).expect("read workspace file"),
        "data\n"
    );
}
#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn sandbox_home_is_removed_after_the_run() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    fs::write(tmp.path().join("keep.txt"), "user data").expect("write the keep file");

    let out = sandbox.run(workspace.path(), tmp.path(), &["--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let mut leftovers = Vec::new();
    for entry in fs::read_dir(tmp.path())
        .expect("read the temp dir")
        .flatten()
    {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("nwrap-home.") {
            leftovers.push(name);
        }
    }
    assert!(
        leftovers.is_empty(),
        "disposable homes left behind: {leftovers:?}"
    );
    assert!(
        tmp.path().join("keep.txt").exists(),
        "only the disposable home may be removed"
    );
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// One shared sandbox: a private HOME holding a config that points at the
/// fixture base profile.
struct Sandbox {
    _root: TempDir,
    home: PathBuf,
    base: PathBuf,
}

impl Sandbox {
    fn start() -> Self {
        let root = tempdir().expect("sandbox root");
        let home = root.path().join("home");
        let base = build_fixture_base();
        let config = home.join(".config/nwrap/config.toml");
        fs::create_dir_all(config.parent().expect("config parent"))
            .expect("create config directory");
        fs::write(&config, format!("base = \"{}\"\n", base.display())).expect("write config");

        let sandbox = Self {
            _root: root,
            home,
            base,
        };
        let tmp = sandbox.home.join("warm-up");
        fs::create_dir_all(&tmp).expect("create the warm-up TMPDIR");
        let warm_up = sandbox.run(Path::new(REPO), &tmp, &["--", "true"]);
        assert!(
            warm_up.status.success(),
            "warm-up run failed: {}",
            stderr(&warm_up)
        );
        sandbox
    }

    fn run(&self, cwd: &Path, tmp: &Path, args: &[&str]) -> Output {
        run_with_home(&self.home, cwd, tmp, args)
    }
}

/// Build the profile from `tests/fixtures/build-sandbox` against this checkout.
fn build_fixture_base() -> PathBuf {
    let build = Command::new("nix")
        .args([
            "build",
            "--extra-experimental-features",
            "nix-command flakes",
            "--no-link",
            "--no-write-lock-file",
            "--override-input",
            "sandboxLib",
        ])
        .arg(format!("path:{REPO}"))
        .arg("--print-out-paths")
        .arg(format!(
            "path:{}#sandboxBase",
            fixture("build-sandbox").display()
        ))
        .env("NIX_REMOTE", "daemon")
        .output()
        .expect("run nix build");
    assert!(build.status.success(), "{}", stderr(&build));
    let path = PathBuf::from(stdout(&build).trim());
    fs::canonicalize(&path)
        .unwrap_or_else(|error| panic!("cannot resolve {}: {error}", path.display()))
}

/// Run the launcher with a HOME other than the shared sandbox one.
fn run_with_home(home: &Path, cwd: &Path, tmp: &Path, args: &[&str]) -> Output {
    launcher(home, cwd, tmp)
        .args(args)
        .output()
        .expect("run nwrap")
}

fn sandbox() -> Option<&'static Sandbox> {
    SANDBOX
        .get_or_init(|| {
            let reason = gate();
            if let Some(reason) = reason {
                eprintln!("SKIP: {reason}");
                return None;
            }
            Some(Sandbox::start())
        })
        .as_ref()
}

fn gate() -> Option<String> {
    nix_gate().or_else(userns_gate)
}

/// The root mapping needs the privileged map helpers and a subordinate range
/// for the invoking user; without them the sandbox cannot start at all.
fn userns_gate() -> Option<String> {
    for helper in ["newuidmap", "newgidmap"] {
        if which(helper).is_none() {
            return Some(format!("{helper} not found on PATH"));
        }
    }

    let output = Command::new("id").arg("-un").output().ok()?;
    if !output.status.success() {
        return Some("cannot determine the invoking user name".to_owned());
    }
    let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    for path in ["/etc/subuid", "/etc/subgid"] {
        let Ok(contents) = fs::read_to_string(path) else {
            return Some(format!("cannot read {path}"));
        };
        let found = contents.lines().any(|line| {
            let mut fields = line.split(':');
            fields.next() == Some(name.as_str())
                && fields.next().is_some()
                && fields
                    .next()
                    .and_then(|count| count.trim().parse::<u32>().ok())
                    .is_some_and(|count| count > 0)
        });
        if !found {
            return Some(format!("no subordinate ID for {name} in {path}"));
        }
    }
    None
}

fn nix_gate() -> Option<String> {
    let Some(nix) = which("nix") else {
        return Some("nix not found on PATH".to_owned());
    };
    let Ok(resolved) = fs::canonicalize(&nix) else {
        return Some(format!("cannot resolve {}", nix.display()));
    };
    if !resolved.starts_with("/nix/store") {
        return Some(format!(
            "host nix resolves to {}, not /nix/store",
            resolved.display()
        ));
    }
    let daemon = fs::read_dir("/nix/var/nix/daemon-socket").is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_type().is_ok_and(|kind| kind.is_socket()))
    });
    if !daemon {
        return Some("no running nix daemon socket in /nix/var/nix/daemon-socket".to_owned());
    }
    if env::consts::ARCH != "x86_64" {
        return Some(format!(
            "the fixtures are written for x86_64-linux, this host is {}",
            env::consts::ARCH
        ));
    }
    None
}

/// A HOME that has a user config fixture pointing at the shared base profile.
fn home_with_config(base: &Path) -> TempDir {
    let home = tempdir().expect("user home");
    copy_text_tree(&fixture("home"), home.path(), base);
    home
}

/// A run-shaped launcher: non-TTY stdin, the given HOME, its own TMPDIR, and
/// XDG directories kept inside that HOME so runs do not share state.
fn launcher(home: &Path, cwd: &Path, tmp: &Path) -> Command {
    let mut command = Command::new(bin_path());
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("TMPDIR", tmp)
        .stdin(Stdio::null());
    command
}

/// Copy a fixture tree, substituting the placeholders documented in
/// `tests/fixtures/README.md` so the fixtures work in a checkout anywhere.
fn copy_text_tree(source: &Path, target: &Path, base: &Path) {
    fs::create_dir_all(target).expect("create a fixture directory");
    for entry in fs::read_dir(source)
        .expect("read a fixture directory")
        .flatten()
    {
        let from = entry.path();
        let to = target.join(entry.file_name());
        if entry.file_type().expect("fixture entry type").is_dir() {
            copy_text_tree(&from, &to, base);
        } else {
            let text = fs::read_to_string(&from).expect("read a fixture file");
            let text = text
                .replace("@BASE_PROFILE@", path_str(base))
                .replace("@MOUNT_FIXTURE@", path_str(&fixture("mount")));
            fs::write(&to, text).expect("write a fixture file");
        }
    }
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(REPO).join("tests/fixtures").join(relative)
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 fixture path")
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nwrap"))
}

fn serialize() -> MutexGuard<'static, ()> {
    // A panicking test poisons the lock; that must not fail the rest.
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn which(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
