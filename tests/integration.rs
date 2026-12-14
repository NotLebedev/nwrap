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
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};

use tempfile::{TempDir, tempdir};

const REPO: &str = env!("CARGO_MANIFEST_DIR");

static SANDBOX: OnceLock<Option<Sandbox>> = OnceLock::new();
/// `bwrap` and `nix build` share the base profile out-link, so runs are
/// serialized instead of racing.
static SERIAL: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Fast tests
// ---------------------------------------------------------------------------

#[test]
fn host_nix_outside_the_store_is_rejected() {
    let bin = tempdir().expect("temp dir");
    let fake = bin.path().join("nix");
    fs::write(&fake, "#!/bin/sh\nexit 3\n").expect("write fake nix");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))
        .expect("make the fake nix executable");

    let out = Command::new(bin_path())
        .env("PATH", bin.path())
        .args(["--no-config", "--", "true"])
        .output()
        .expect("run nwrap");

    assert_eq!(out.status.code(), Some(127), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("is not inside /nix/store"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn unknown_config_keys_are_rejected() {
    let dir = tempdir().expect("temp dir");
    let config = dir.path().join("config.toml");
    fs::write(&config, "image = \"alpine:3.22\"\n").expect("write config");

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
// The base profile the launcher builds from the tools flake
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
        &["--no-config", "--", "nix", "store", "info"],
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
        "test \"$FIXTURE_BASE_ENV\" = from-base-profile; ",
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

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &["--no-config", "--", "sh", "-c", probe],
    );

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
        .args([
            "-c",
            "umask 077; exec \"$1\" --no-config -- sh -c \"$2\"",
            "sh",
        ])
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
            &["--no-config", "--mount", mount, "--", "true"],
        );
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn base_profile_shell_is_the_configured_interpreter() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    let out = sandbox.run(workspace.path(), tmp.path(), &["--no-config", "--", "true"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // The tools fixture selects zsh; the profile exposes it as `shell`.
    let link = sandbox.home.join(".cache/nwrap/out_link/shell");
    let shell = fs::canonicalize(&link).expect("resolve the base shell link");
    assert!(shell.starts_with("/nix/store"), "{}", shell.display());
    assert_eq!(
        shell.file_name().and_then(|name| name.to_str()),
        Some("zsh")
    );
}

#[test]
#[ignore = "needs a store-based nix with a running daemon, and x86_64"]
fn build_sandbox_adds_packages_and_environment() {
    if let Some(reason) = nix_gate() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _guard = serialize();

    // `tests/fixtures/build-sandbox` calls lib.buildSandbox with `hello`, zsh,
    // and FIXTURE_BASE_ENV=from-build-sandbox.
    let dir = tempdir().expect("temp dir");
    let out_link = dir.path().join("sandboxBase");
    let build = Command::new("nix")
        .args([
            "build",
            "--extra-experimental-features",
            "nix-command flakes",
            "--quiet",
        ])
        .args(["--no-write-lock-file", "--override-input", "sandboxLib"])
        .arg(format!("path:{REPO}"))
        .arg("--out-link")
        .arg(&out_link)
        .arg(format!(
            "path:{}#sandboxBase",
            fixture("build-sandbox").display()
        ))
        .env("NIX_REMOTE", "daemon")
        .output()
        .expect("run nix build");
    assert!(build.status.success(), "{}", stderr(&build));

    let profile = fs::canonicalize(&out_link).expect("resolve the profile");
    assert!(
        profile.join("bin/hello").exists(),
        "the extra package is missing"
    );
    let shell = fs::canonicalize(profile.join("shell")).expect("resolve the shell link");
    assert_eq!(
        shell.file_name().and_then(|name| name.to_str()),
        Some("zsh")
    );

    let probe = concat!(
        "set -e; ",
        "test \"$TMPDIR\" = /tmp; ",
        "test \"$FIXTURE_BASE_ENV\" = from-build-sandbox"
    );
    let enter = Command::new(profile.join("enter"))
        .args(["/bin/sh", "-c", probe])
        .env("TMPDIR", "/not-tmp")
        .env("FIXTURE_BASE_ENV", "overridden")
        .output()
        .expect("run the entrypoint");
    assert_eq!(enter.status.code(), Some(0), "{}", stderr(&enter));
}

#[test]
#[ignore = "needs a store-based nix with a running daemon, and x86_64"]
fn non_executable_activation_is_a_build_error() {
    if let Some(reason) = nix_gate() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _guard = serialize();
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
        .arg(format!(
            "path:{}#invalidActivation",
            fixture("build-sandbox").display()
        ))
        .env("NIX_REMOTE", "daemon")
        .output()
        .expect("run nix build");

    assert!(!build.status.success());
    assert!(
        stderr(&build).contains("must be an executable regular file"),
        "{}",
        stderr(&build)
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
            "--no-config",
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
        &["--no-config", "--", "sh", "-c", ": > created"],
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
            "--no-config",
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
    let mount = format!("{}:/home/nixdev/nested/deep", host.path().display());

    let out = sandbox.run(
        workspace.path(),
        tmp.path(),
        &[
            "--no-config",
            "--mount",
            &mount,
            "--mount",
            "/home/nixdev/nested/anon",
            "--",
            "sh",
            "-c",
            "echo mounted > /home/nixdev/nested/deep/file; echo volume > /home/nixdev/nested/anon/file; test -s /home/nixdev/nested/anon/file",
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
            "--no-config",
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
            "--no-config",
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
        &["--no-config", "--mount", "/scratch:ro", "--", "true"],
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
            "--no-config",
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
            "--no-config",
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
            "--no-config",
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
    fs::write(&config, "[env]\nGREETING = \"from-config\"\n").expect("write the config");

    fs::write(
        workspace.path().join(".nwrap.toml"),
        "[env]\nGREETING = \"from-project\"\n",
    )
    .expect("write the project config");

    // `--config` replaces every discovered file, so the project config above
    // must be ignored and the value can only come from the given file.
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
    let Some(_sandbox) = sandbox() else { return };
    let _guard = serialize();
    let home = home_with_config();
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
fn project_config_overrides_the_user_config() {
    let Some(_sandbox) = sandbox() else { return };
    let _guard = serialize();
    let home = home_with_config();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    fs::write(
        workspace.path().join(".nwrap.toml"),
        "[env]\nGREETING = \"from-project\"\n",
    )
    .expect("write the project config");

    let out = run_with_home(
        home.path(),
        workspace.path(),
        tmp.path(),
        &["--", "sh", "-c", r#"printf "%s" "$GREETING""#],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "from-project");
    let stderr = stderr(&out);
    assert!(stderr.contains("Loading local config from "), "{stderr}");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn no_config_ignores_discovered_config() {
    let Some(_sandbox) = sandbox() else { return };
    let _guard = serialize();
    let home = home_with_config();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    fs::write(
        workspace.path().join(".nwrap.toml"),
        "[env]\nGREETING = \"from-project\"\n",
    )
    .expect("write the project config");

    let out = run_with_home(
        home.path(),
        workspace.path(),
        tmp.path(),
        &[
            "--no-config",
            "--",
            "sh",
            "-c",
            r#"printf "greeting=%s" "$GREETING"; test ! -e /mounted"#,
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "greeting=");
    assert!(
        stderr(&out).contains("not loading config from files"),
        "{}",
        stderr(&out)
    );
}

// ---------------------------------------------------------------------------
// Disposable home
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn sandbox_home_is_removed_after_the_run() {
    let Some(sandbox) = sandbox() else { return };
    let _guard = serialize();
    let tmp = tempdir().expect("temp dir");
    let workspace = tempdir().expect("workspace");
    fs::write(tmp.path().join("keep.txt"), "user data").expect("write the keep file");

    let out = sandbox.run(workspace.path(), tmp.path(), &["--no-config", "--", "true"]);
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

/// One shared sandbox: a private HOME holding only the tools flake fixture and
/// a warm base profile so the individual tests stay cheap.
struct Sandbox {
    _root: TempDir,
    home: PathBuf,
}

impl Sandbox {
    fn start() -> Self {
        let root = tempdir().expect("sandbox root");
        let home = root.path().join("home");
        copy_text_tree(
            &fixture("home/.config/nwrap/tools"),
            &home.join(".config/nwrap/tools"),
        );

        let sandbox = Self { _root: root, home };
        let tmp = sandbox.home.join("warm-up");
        fs::create_dir_all(&tmp).expect("create the warm-up TMPDIR");
        let warm_up = sandbox.run(Path::new(REPO), &tmp, &["--no-config", "--", "true"]);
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

/// A HOME that also has the user config fixture, for config discovery tests.
fn home_with_config() -> TempDir {
    let home = tempdir().expect("user home");
    copy_text_tree(&fixture("home"), home.path());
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
fn copy_text_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create a fixture directory");
    for entry in fs::read_dir(source)
        .expect("read a fixture directory")
        .flatten()
    {
        let from = entry.path();
        let to = target.join(entry.file_name());
        if entry.file_type().expect("fixture entry type").is_dir() {
            copy_text_tree(&from, &to);
        } else {
            let text = fs::read_to_string(&from).expect("read a fixture file");
            let text = text
                .replace("@SANDBOX_LIB@", REPO)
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
