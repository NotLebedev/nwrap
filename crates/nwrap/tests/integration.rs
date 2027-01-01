//! End-to-end tests.
//!
//! The fast tests run everywhere. The rest are `#[ignore]`d because they need
//! bubblewrap, a store-based `nix` with a running daemon, and `x86_64`; run
//! them with `just test-integration`. When a prerequisite is missing they print
//! a SKIP line and pass, so a host without the sandbox can still run the suite.
//!
//! Fixtures live alongside this test; see `fixtures/README.md`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::env;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};

use tempfile::{TempDir, tempdir};

fn repo() -> &'static Path {
    // The launcher package lives two levels below the workspace root.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("workspace root")
}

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
    let config = dir.path().join("config.json");
    fs::write(
        &config,
        r#"{"base": "/nix/store/base", "image": "alpine:3.22"}"#,
    )
    .expect("write config");

    let out = Command::new(bin_path())
        .args(["--config", path_str(&config), "--", "true"])
        .output()
        .expect("run nwrap");

    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("unknown field `image`"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn cli_cannot_override_the_fixed_environment() {
    let dir = tempdir().expect("temp dir");
    let config = dir.path().join("config.json");
    fs::write(&config, r#"{"base":"/custom/profile"}"#).expect("write config");
    let out = Command::new(bin_path())
        .args(["--config", path_str(&config), "--env", "NIX_REMOTE=local"])
        .output()
        .expect("run nwrap");

    assert_exit(&out, 1);
    let err = stderr(&out);
    assert!(err.contains("`NIX_REMOTE` is reserved by nwrap"), "{err}");
}

#[test]
fn invalid_trusted_directories_are_config_errors_even_with_override() {
    let dir = tempdir().expect("temp dir");
    let config = dir.path().join("config.json");
    for (pattern, reason) in [
        ("relative/*", "must be absolute"),
        ("/bad[", "invalid trusted_directories pattern"),
    ] {
        fs::write(
            &config,
            serde_json::json!({"base": "/nix/store/base", "trusted_directories": [pattern]})
                .to_string(),
        )
        .expect("write config");
        let out = Command::new(bin_path())
            .args([
                "--config",
                path_str(&config),
                "--allow-untrusted-workspace",
                "--",
                "true",
            ])
            .output()
            .expect("run nwrap");
        assert_exit(&out, 1);
        let err = stderr(&out);
        assert!(err.contains(reason) && err.contains(pattern), "{err}");
    }
}

// ---------------------------------------------------------------------------
// Base profile and activation
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn nix_daemon_is_reachable_from_inside() {
    let Some(run) = SandboxRun::start() else {
        return;
    };

    let out = run.nwrap(&["--", "nix", "store", "info", "--json"]);

    assert_exit(&out, 0);
    let info: serde_json::Value = serde_json::from_slice(&out.stdout).expect("daemon info JSON");
    assert_eq!(info["url"], "daemon");
    assert_eq!(info["trusted"], false);
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn nix_trust_preflight_gates_payload() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let profiles = build_fixture("probeFixtures");
    let config = run.tmp.path().join("probe.json");
    let payload = concat!(
        "set -e; ",
        "{ id -u; id -G; stat -c '%d:%i' \"$NIX_DAEMON_SOCKET_PATH\"; } > payload-context; ",
        "touch payload-ran"
    );
    for (profile, refusal) in [
        ("untrusted", None),
        ("trusted", Some("daemon trusts this user")),
        ("unknown", Some("did not report")),
        ("missing", Some("did not report")),
        ("notBoolean", Some("did not report")),
        ("malformed", Some("could not read")),
        ("multiple", Some("did not report")),
        ("commandError", Some("could not query")),
        ("timedOut", Some("trust check timed out")),
    ] {
        let base = profiles.join(profile);
        fs::write(&config, serde_json::json!({"base": base}).to_string()).expect("write config");
        for mode in ["--no-containers", "--containers"] {
            let out = run.nwrap(&[
                mode,
                "--allow-untrusted-workspace",
                "--config",
                path_str(&config),
                "--",
                "sh",
                "-c",
                payload,
            ]);
            let marker = run.workspace.path().join("payload-ran");
            if let Some(reason) = refusal {
                assert_exit(&out, 2);
                let err = stderr(&out);
                assert!(
                    err.contains("nwrap: not safe to run on this host:"),
                    "{err}"
                );
                assert!(err.contains(reason), "{err}");
                assert!(!marker.exists(), "{profile} {mode} launched the payload");
            } else {
                assert_exit(&out, 0);
                assert!(stderr(&out).contains("fixture warning"));
                let context = |file| fs::read(run.workspace.path().join(file)).expect("context");
                assert_eq!(context("probe-context"), context("payload-context"));
                fs::remove_file(marker).expect("remove payload marker");
            }
        }
    }
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn base_profile_supplies_tools_and_environment() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let probe = concat!(
        "set -e; ",
        "command -v hello; ",
        "test \"$(command -v nix)\" = /run/nwrap/profile/bin/nix; ",
        "test \"$NIX_REMOTE\" = daemon; ",
        "test \"$TMPDIR\" = /tmp; ",
        "test \"$NIX_CONFIG\" = 'experimental-features = nix-command flakes'; ",
        "test -s /etc/containers/policy.json; ",
        "grep -Fq 'docker.io/library/alpine' /etc/containers/registries.conf.d/000-shortnames.conf; ",
        "test -L /bin/sh; ",
        "test -L /usr/bin/env; ",
        "test \"$(readlink -f /usr/bin/env)\" = \"$(readlink -f \"$(command -v env)\")\"; ",
        "printf '#!/usr/bin/env bash\\necho shebang-ok\\n' > /tmp/probe; ",
        "chmod +x /tmp/probe; ",
        "test \"$(/tmp/probe)\" = shebang-ok; ",
        "case \":$PATH:\" in *:/run/nwrap/profile/bin:*) ;; *) exit 1;; esac; ",
        "test -w /tmp"
    );

    let out = run.sh(probe);

    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("/run/nwrap/profile/bin/hello"),
        "{}",
        stdout(&out)
    );
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn clients_discover_the_profile_ca_bundle() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let out = run.sh(r#"
        set -eu
        test -z "${SSL_CERT_FILE+x}${NIX_SSL_CERT_FILE+x}${NODE_EXTRA_CA_CERTS+x}"
        bundle=/etc/ssl/certs/ca-certificates.crt
        test -s "$bundle"
        test "$bundle" -ef /etc/ssl/certs/ca-bundle.crt
        test "$bundle" -ef /etc/pki/tls/certs/ca-bundle.crt
        test -s /etc/ssl/trust-source/ca-bundle.trust.p11-kit
        test "$(nix config show ssl-cert-file)" = "$bundle"

        # Verify one root against OpenSSL's default CA file, offline and independent of the clock.
        openssl x509 -in "$bundle" | openssl verify -no-CApath -no-CAstore -no_check_time
    "#);
    assert_exit(&out, 0);
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn activation_runs_as_root_before_the_payload() {
    let Some(run) = SandboxRun::start() else {
        return;
    };

    let probe = r#"
        set -eu
        test "$PAYLOAD_ONLY" = visible
        test "$(cat /etc/nwrap-activation)" = 'first second'
        test "$(cat /run/nwrap/activation-id)" = 0:0
        for field in CapInh CapPrm CapEff CapBnd CapAmb; do
            grep -Eq "^$field:[[:space:]]*0+$" /run/nwrap/activation-status
        done
        grep -Eq '^NoNewPrivs:[[:space:]]*1$' /run/nwrap/activation-status

        test "$(id -u)" -ne 0
        test "$(id -g)" -ne 0
        grep -q ":x:$(id -u):$(id -g):" /etc/passwd
        grep -Eq '^CapEff:[[:space:]]*0+$' /proc/self/status
        grep -Eq '^NoNewPrivs:[[:space:]]*1$' /proc/self/status
        test -d /root
        test ! -w /root
        test ! -w /etc
    "#;
    // Restrictive host permissions must not leak into the generated /etc files.
    let out = Command::new("sh")
        .current_dir(run.workspace.path())
        .env("HOME", &run.sandbox.home)
        .env("XDG_CONFIG_HOME", run.sandbox.home.join(".config"))
        .env("XDG_CACHE_HOME", run.sandbox.home.join(".cache"))
        .env("TMPDIR", run.tmp.path())
        .stdin(Stdio::null())
        .args(["-c", "umask 077; exec \"$@\"", "sh"])
        .arg(bin_path())
        .args(["--env", "PAYLOAD_ONLY=visible", "--", "sh", "-c"])
        .arg(probe)
        .output()
        .expect("run nwrap under umask 077");

    assert_exit(&out, 0);
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn activation_failure_stops_before_the_payload() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let base = build_fixture("failingActivation");
    let config = run.tmp.path().join("failure.json");
    fs::write(&config, serde_json::json!({"base": base}).to_string()).expect("write config");
    let out = run.nwrap(&[
        "--allow-untrusted-workspace",
        "--config",
        path_str(&config),
        "--",
        "touch",
        "payload-ran",
    ]);
    assert_exit(&out, 66);
    assert!(stderr(&out).contains("fixture activation failed"));
    assert_eq!(stdout(&out), "");
    assert!(!run.workspace.path().join("payload-ran").exists());
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn existing_root_mount_does_not_break_activation() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let root_host = tempdir().expect("host directory for /root");
    let mount = format!("{}:/root", root_host.path().display());

    let out = run.nwrap(&["--mount", &mount, "--", "true"]);

    assert_exit(&out, 0);
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn base_profile_shell_is_the_configured_interpreter() {
    let Some(run) = SandboxRun::start() else {
        return;
    };

    // The fixture config selects zsh through `fixtures/build-sandbox`.
    let shell =
        fs::canonicalize(run.sandbox.base.join("shell")).expect("resolve the base shell link");
    assert!(shell.starts_with("/nix/store"), "{}", shell.display());
    assert_eq!(shell.file_name().and_then(|n| n.to_str()), Some("zsh"));
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn runtime_mounts_and_nested_user_namespaces_work() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let tun_check = if Path::new("/dev/net/tun").exists() {
        "test -c /dev/net/tun; "
    } else {
        ""
    };

    let probe = format!(
        concat!(
            "set -e; ",
            "test -x /run/nwrap/helper; ",
            "test -x /run/nwrap/shim; ",
            "test \"$(readlink /run/nwrap/bin/newuidmap)\" = /run/nwrap/shim; ",
            "test \"$(readlink /run/nwrap/bin/newgidmap)\" = /run/nwrap/shim; ",
            "test \"$(command -v newuidmap)\" = /run/nwrap/bin/newuidmap; ",
            "test \"$(command -v newgidmap)\" = /run/nwrap/bin/newgidmap; ",
            "test -S /run/nwrap/newuidmap.sock; ",
            "test \"$(stat -c %a /run/nwrap/newuidmap.sock)\" = 666; ",
            "if /run/nwrap/helper --broker extra 2>/tmp/broker-args.err; then exit 1; fi; ",
            "grep -Fq 'takes no arguments' /tmp/broker-args.err; ",
            "test -d /sys/fs/cgroup; ",
            "test \"$(stat -c %a /dev/shm)\" = 1777; ",
            "test \"$(stat -c %a /var/tmp)\" = 1777; ",
            "test \"$(cut -d: -f1 /etc/subuid | sort -u)\" = \"$(id -un)\"; ",
            "test \"$(cut -d: -f1 /etc/subgid | sort -u)\" = \"$(id -un)\"; ",
            "{}",
            "uid_start=$(cut -d: -f2 /etc/subuid | head -n1); ",
            "gid_start=$(cut -d: -f2 /etc/subgid | head -n1); ",
            "unshare --user --map-users=0:$(id -u):1 --map-users=1:$uid_start:1 ",
            "--map-groups=0:$(id -g):1 --map-groups=1:$gid_start:1 -- ",
            "sh -ec 'test \"$(id -u)\" = 0; test \"$(id -g)\" = 0; ",
            "cat /proc/self/uid_map /proc/self/gid_map' > /tmp/nested-maps; ",
            "test \"$(grep -Ec '^[[:space:]]*1[[:space:]]+[1-9][0-9]*[[:space:]]+1$' ",
            "/tmp/nested-maps)\" = 2"
        ),
        tun_check,
    );
    let out = run.nwrap(&["--containers", "--", "sh", "-c", &probe]);
    assert_exit(&out, 0);
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn default_mode_excludes_container_support() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let probe = concat!(
        "set -e; ",
        "test ! -e /run/nwrap/helper; ",
        "test ! -e /run/nwrap/shim; ",
        "test ! -e /run/nwrap/bin; ",
        "test ! -e /run/nwrap/newuidmap.sock; ",
        "test ! -e /etc/subuid; ",
        "test ! -e /etc/subgid; ",
        "test ! -e /sys/fs/cgroup; ",
        "test ! -e /var/tmp; ",
        "test ! -e /dev/net/tun; ",
        "case \":$PATH:\" in *:/run/nwrap/bin:*) exit 1;; esac"
    );
    let out = run.sh(probe);
    assert_exit(&out, 0);
}

// ---------------------------------------------------------------------------
// Running commands
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn command_arguments_and_exit_code_are_preserved() {
    let Some(run) = SandboxRun::start() else {
        return;
    };

    let out = run.nwrap(&[
        "--",
        "sh",
        "-c",
        r#"printf "%s|" "$@"; exit 42"#,
        "sh",
        "one",
        "--",
        "two words",
    ]);

    assert_exit(&out, 42);
    assert_eq!(stdout(&out), "one|--|two words|");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn files_written_in_the_workspace_belong_to_the_user() {
    let Some(run) = SandboxRun::start() else {
        return;
    };

    let out = run.sh(": > created");
    assert_exit(&out, 0);

    let owner = fs::metadata(run.workspace.path().join("created"))
        .expect("created file metadata")
        .uid();
    let host_owner = fs::metadata(run.workspace.path())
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
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let host = tempdir().expect("host directory");
    fs::write(host.path().join("input.txt"), "from the host").expect("write the input file");
    let mount = format!("{}:/data", host.path().display());

    let out = run.nwrap(&[
        "--mount",
        &mount,
        "--",
        "sh",
        "-c",
        "cat /data/input.txt; echo created > /data/output.txt",
    ]);

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "from the host");
    let written = fs::read_to_string(host.path().join("output.txt")).expect("read output file");
    assert_eq!(written, "created\n");
}

/// Nested destinations inside the disposable home are created automatically,
/// whereas mounting a non-existent host source fails instead of creating it.
#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn nested_mount_destinations_are_usable() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let host = tempdir().expect("host directory");
    let home = path_str(&run.sandbox.home);
    let deep = format!("{home}/nested/deep");
    let mount = format!("{}:{deep}", host.path().display());
    let config_file = host.path().join("config");
    fs::write(&config_file, "mounted file").expect("write mount source");
    let file_mount = format!("{}:{home}/nested/config:ro", config_file.display());
    let out = run.nwrap(&[
        "--mount",
        &mount,
        "--mount",
        &file_mount,
        "--",
        "sh",
        "-ec",
        r#"echo mounted > "$HOME/nested/deep/file"
           test "$(cat "$HOME/nested/config")" = 'mounted file'
           mkdir "$HOME/nested/sibling""#,
    ]);

    assert_exit(&out, 0);
    let written = fs::read_to_string(host.path().join("file")).expect("read the mounted file");
    assert_eq!(written, "mounted\n");

    let missing = format!("{home}/nested/missing");
    let out = run.nwrap(&["--mount", &missing, "--", "true"]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("mount source is not accessible"),
        "{}",
        stderr(&out)
    );
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn mount_flag_can_mount_read_only() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let mount = format!("{}:/mounted:ro", fixture("mount").display());

    let out = run.nwrap(&[
        "--mount",
        &mount,
        "--",
        "sh",
        "-c",
        "cat /mounted/hello.txt; ! echo denied > /mounted/denied",
    ]);

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "hello from the fixture\n");
}

#[test]
#[ignore = "needs rootless OverlayFS, a store-based nix with a running daemon, and x86_64"]
fn temporary_overlay_changes_are_discarded() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let host = tempdir().expect("host directory");
    let input = host.path().join("input.txt");
    let deleted = host.path().join("delete.txt");
    let created = host.path().join("created.txt");
    fs::write(&input, "original").expect("write input file");
    fs::write(&deleted, "keep on host").expect("write file to delete in overlay");
    let before = fs::metadata(host.path()).expect("lower directory metadata");
    let mount = format!(
        "{}:{}/.agent:ro+w",
        host.path().display(),
        run.sandbox.home.display()
    );

    let out = run.nwrap(&[
        "--no-containers",
        "--mount",
        &mount,
        "--",
        "sh",
        "-ec",
        r#"cd "$HOME/.agent"
           test "$(cat input.txt)" = original
           printf updated > input.txt
           test "$(cat input.txt)" = updated
           rm delete.txt
           test ! -e delete.txt
           touch new.txt
           mv new.txt created.txt
           test -f created.txt"#,
    ]);
    assert_exit(&out, 0);
    assert_eq!(fs::read_to_string(input).unwrap(), "original");
    assert_eq!(fs::read_to_string(deleted).unwrap(), "keep on host");
    assert!(!created.exists());
    let after = fs::metadata(host.path()).expect("lower directory metadata after sandbox");
    assert_eq!(
        (after.uid(), after.gid(), after.mode()),
        (before.uid(), before.gid(), before.mode())
    );

    let config = run.tmp.path().join("overlay.json");
    fs::write(
        &config,
        serde_json::json!({"base": run.sandbox.base, "mounts": [mount]}).to_string(),
    )
    .expect("write overlay config");
    let out = run.nwrap(&[
        "--containers",
        "--allow-untrusted-workspace",
        "--config",
        path_str(&config),
        "--",
        "sh",
        "-ec",
        r#"cd "$HOME/.agent"
           test "$(cat input.txt)" = original
           test -f delete.txt
           test ! -e created.txt"#,
    ]);
    assert_exit(&out, 0);
}

#[test]
#[ignore = "needs rootless OverlayFS, a store-based nix with a running daemon, and x86_64"]
fn temporary_overlay_preserves_mount_order_and_hides_storage() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let host = tempdir().expect("host directory");
    for subdir in ["view", "covered", "lower", "replacement"] {
        fs::create_dir(host.path().join(subdir)).expect("create mount directory");
    }
    fs::write(host.path().join("lower/config"), "lower").unwrap();
    fs::write(host.path().join("config"), "mounted").unwrap();
    fs::write(host.path().join("replacement/sentinel"), "replacement").unwrap();
    let lower = host.path().join("lower");
    let replacement = host.path().join("replacement");
    let out = run.nwrap(&[
        "-m",
        &format!("{}:/outer:ro", host.path().display()),
        "-m",
        &format!("{}:/outer/view/./:ro+w", lower.display()),
        "-m",
        &format!(
            "{}:/outer/view/config:ro",
            host.path().join("config").display()
        ),
        "-m",
        &format!("{}:/outer/covered:ro+w", lower.display()),
        "-m",
        &format!("{}:/outer/covered:ro", replacement.display()),
        "-m",
        &format!("{}:/base-overlay:ro+w", run.sandbox.base.display()),
        "--",
        "sh",
        "-ec",
        r#"test "$(cat /outer/view/config)" = mounted
           touch /outer/view/created
           test "$(cat /outer/covered/sentinel)" = replacement
           test "$(stat -c '%u:%g %a' /outer/view)" = "$(id -u):$(id -g) 700"
           test "$(stat -c '%u:%g %a' /base-overlay)" = "$(id -u):$(id -g) 700"
           test -x /base-overlay/bin/sh
           touch /base-overlay/created
           for scratch in /tmp-overlay*; do test ! -e "$scratch"; done"#,
    ]);
    assert_exit(&out, 0);
    assert!(!lower.join("created").exists());
    assert_eq!(
        fs::read_to_string(replacement.join("sentinel")).unwrap(),
        "replacement"
    );
    assert!(!run.sandbox.base.join("created").exists());
}

#[test]
#[ignore = "needs rootless OverlayFS, a store-based nix with a running daemon, and x86_64"]
fn temporary_overlay_rejects_unreadable_or_unsearchable_lower() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let lower = tempdir().expect("host directory");
    let mount = format!("{}:/data:ro+w", lower.path().display());
    for mode in [0o000, 0o300, 0o600] {
        fs::set_permissions(lower.path(), fs::Permissions::from_mode(mode)).unwrap();
        let out = run.nwrap(&["-m", &mount, "--", "sh", "-c", "touch payload-ran"]);
        assert_exit(&out, 1);
        assert!(stderr(&out).contains("lower directory must be readable and searchable"));
        assert!(!run.workspace.path().join("payload-ran").exists());
        assert_eq!(fs::metadata(lower.path()).unwrap().mode() & 0o777, mode);
    }
    fs::set_permissions(lower.path(), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn single_path_mount_uses_the_same_host_path() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let host = tempdir().expect("host directory");
    fs::write(host.path().join("input.txt"), "from the host").expect("write the input file");
    let mount = path_str(host.path());

    let out = run.nwrap(&[
        "--mount",
        mount,
        "--",
        "sh",
        "-c",
        r#"cat "$1/input.txt"; echo created > "$1/output.txt""#,
        "sh",
        mount,
    ]);

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "from the host");
    let written = fs::read_to_string(host.path().join("output.txt")).expect("read output file");
    assert_eq!(written, "created\n");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn single_path_mount_can_be_read_only() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let host = tempdir().expect("host directory");
    fs::write(host.path().join("input.txt"), "from the host").expect("write the input file");
    let host_path = path_str(host.path());
    let mount = format!("{host_path}:ro");

    let out = run.nwrap(&[
        "--mount",
        &mount,
        "--",
        "sh",
        "-c",
        r#"cat "$1/input.txt" && ! echo denied > "$1/denied""#,
        "sh",
        host_path,
    ]);

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "from the host");
    assert!(!host.path().join("denied").exists());
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn writable_file_and_directory_mounts_work_below_a_read_only_mount() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let outer = tempdir().expect("outer source");
    let inner = tempdir().expect("inner source");
    let file_dir = tempdir().expect("file source directory");
    let file = file_dir.path().join("config");
    fs::write(&file, "before").expect("write file source");

    // Pre-existing target stubs inside the outer mount allow shadowing without
    // nwrap mutating the host directory.
    fs::create_dir(outer.path().join("inner")).expect("pre-create outer/inner");
    fs::write(outer.path().join("config"), "placeholder").expect("pre-create outer/config");

    let outer_mount = format!("{}:/outer:ro", outer.path().display());
    let inner_mount = format!("{}:/outer/inner", inner.path().display());
    let file_mount = format!("{}:/outer/config", file.display());

    let out = run.nwrap(&[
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
    ]);

    assert_exit(&out, 0);
    assert!(inner.path().join("new").exists());
    assert_eq!(fs::read_to_string(file).expect("read file source"), "after");

    // A nested mount whose target does NOT already exist inside the host mount
    // is rejected instead of mutating the outer host directory.
    let missing_mount = format!("{}:/outer/not-there", inner.path().display());
    let out = run.nwrap(&[
        "--mount",
        &outer_mount,
        "--mount",
        &missing_mount,
        "--",
        "true",
    ]);
    assert_exit(&out, 1);
    assert!(
        stderr(&out).contains("does not exist inside mounted host path"),
        "{}",
        stderr(&out)
    );
    assert!(!outer.path().join("not-there").exists());
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn environment_flag_sets_payload_variables_including_ca_overrides() {
    let Some(run) = SandboxRun::start() else {
        return;
    };

    let out = run.nwrap(&[
        "--env",
        "GREETING=hello",
        "--env",
        "uid=payload",
        "--env",
        "SSL_CERT_FILE=/custom.pem",
        "--env",
        "NIX_SSL_CERT_FILE=/nix.pem",
        "--env",
        "NODE_EXTRA_CA_CERTS=/node.pem",
        "--",
        "sh",
        "-c",
        r#"printf "%s" "$GREETING $uid $SSL_CERT_FILE $NIX_SSL_CERT_FILE $NODE_EXTRA_CA_CERTS""#,
    ]);

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "hello payload /custom.pem /nix.pem /node.pem");
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn config_flag_uses_the_given_file() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let dir = tempdir().expect("config directory");
    let config = dir.path().join("my-config.json");
    fs::write(
        &config,
        format!(
            r#"{{"base": "{}", "env": {{"GREETING": "from-config"}}}}"#,
            run.sandbox.base.display()
        ),
    )
    .expect("write the config");

    let out = run.nwrap(&[
        "--allow-untrusted-workspace",
        "--config",
        path_str(&config),
        "--",
        "sh",
        "-c",
        r#"printf "%s" "$GREETING""#,
    ]);

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "from-config");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn user_config_is_discovered() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let home = home_with_config(&run.sandbox.base);

    // The fixture config sets GREETING and mounts `fixtures/mount` at
    // /mounted read-only.
    let out = run_with_home(
        home.path(),
        run.workspace.path(),
        run.tmp.path(),
        &[
            "--allow-untrusted-workspace",
            "--",
            "sh",
            "-c",
            r#"printf "%s|%s" "$GREETING" "$(cat /mounted/hello.txt)""#,
        ],
    );

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), "from-user-config|hello from the fixture");
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn automatic_workspace_bind_requires_trust() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let root = run
        .workspace
        .path()
        .canonicalize()
        .expect("resolved test root");
    let projects = root.join("src");
    let project = projects.join("demo");
    let child = project.join("subdir");
    let outside = root.join("outside");
    let alias = projects.join("alias");
    fs::create_dir_all(&child).expect("create project tree");
    fs::create_dir(&outside).expect("create unlisted directory");
    std::os::unix::fs::symlink(&outside, &alias).expect("link to unlisted directory");

    let config = run.tmp.path().join("workspace.json");
    let set_patterns = |patterns: &[String]| {
        fs::write(
            &config,
            serde_json::json!({"base": run.sandbox.base, "trusted_directories": patterns})
                .to_string(),
        )
        .expect("write config");
    };
    let launch = |cwd: &Path, allow: bool| {
        let mut args = vec!["--config", path_str(&config)];
        if allow {
            args.push("--allow-untrusted-workspace");
        }
        args.extend(["--", "touch", "payload-ran"]);
        run.nwrap_in(cwd, &args)
    };
    let assert_refused = |cwd: &Path, resolved: &Path| {
        let out = launch(cwd, false);
        assert_exit(&out, 1);
        let err = stderr(&out);
        assert!(err.contains(&format!("{resolved:?}")), "{err}");
        assert!(err.contains("--allow-untrusted-workspace"), "{err}");
        assert!(!resolved.join("payload-ran").exists());
    };
    let prefix = glob::Pattern::escape(path_str(&projects));
    set_patterns(&[format!("{prefix}/*")]);
    assert_exit(&launch(&project, false), 0);
    assert!(project.join("payload-ran").is_file());
    assert_refused(&root, &root);
    assert_refused(&projects, &projects);
    assert_refused(&child, &child);
    assert_refused(&alias, &outside);

    set_patterns(&[format!("{prefix}/**/*")]);
    assert_exit(&launch(&child, false), 0);
    assert!(child.join("payload-ran").is_file());

    set_patterns(&[]);
    assert_refused(&outside, &outside);
    assert_exit(&launch(&outside, true), 0);
    let marker = outside.join("payload-ran");
    assert!(marker.is_file());
    fs::remove_file(marker).expect("remove marker from the allowed run");
    assert_refused(&outside, &outside);
}

// ---------------------------------------------------------------------------
// Disposable home
// ---------------------------------------------------------------------------

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn sandbox_home_and_user_match_the_host() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let user = host_username();

    let out = run.sh(
        r#"printf '%s|%s|%s' "$HOME" "$(id -un)" "$(grep "^$(id -un):" /etc/passwd | cut -d: -f6)""#,
    );

    assert_exit(&out, 0);
    let home = path_str(&run.sandbox.home);
    assert_eq!(stdout(&out), format!("{home}|{user}|{home}"));
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn workspace_inside_home_keeps_its_host_path() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let project = run.sandbox.home.join("projects/demo");
    fs::create_dir_all(&project).expect("create project directory");

    let out = run.nwrap_in(
        &project,
        &[
            "--",
            "sh",
            "-c",
            r#"printf '%s' "$PWD"; echo data > marker.txt"#,
        ],
    );

    assert_exit(&out, 0);
    assert_eq!(stdout(&out), path_str(&project));
    assert_eq!(
        fs::read_to_string(project.join("marker.txt")).expect("read workspace file"),
        "data\n"
    );
}

#[test]
#[ignore = "needs bubblewrap, a store-based nix with a running daemon, and x86_64"]
fn sandbox_home_is_private_tmpfs_and_starts_fresh() {
    let Some(run) = SandboxRun::start() else {
        return;
    };
    let out = run.sh(r#"test "$(stat -f -c %T "$HOME")" = tmpfs &&
           test "$(stat -c '%u:%g:%a' "$HOME")" = "$(id -u):$(id -g):700" &&
           touch "$HOME/marker""#);
    assert_exit(&out, 0);
    assert!(!run.sandbox.home.join("marker").exists());
    assert_exit(&run.sh(r#"test ! -e "$HOME/marker""#), 0);
    assert!(
        fs::read_dir(run.tmp.path())
            .expect("read host TMPDIR")
            .next()
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// One shared sandbox: a private HOME holding a config that points at the
/// fixture base profile.
struct Sandbox {
    root: TempDir,
    home: PathBuf,
    base: PathBuf,
}

impl Sandbox {
    fn start() -> Self {
        let root = tempdir().expect("sandbox root");
        let home = root.path().join("home");
        let base = build_fixture("sandboxBase");
        let config = home.join(".config/nwrap/config.json");
        fs::create_dir_all(config.parent().expect("config parent"))
            .expect("create config directory");
        let resolved = root.path().canonicalize().expect("resolved sandbox root");
        let pattern = format!("{}/**/*", glob::Pattern::escape(path_str(&resolved)));
        fs::write(
            &config,
            serde_json::json!({"base": base, "trusted_directories": [pattern]}).to_string(),
        )
        .expect("write config");

        let sandbox = Self { root, home, base };
        let tmp = sandbox.home.join("warm-up");
        fs::create_dir_all(&tmp).expect("create the warm-up TMPDIR");
        let workspace = tempfile::tempdir_in(sandbox.root.path()).expect("warm-up workspace");
        let warm_up = run_with_home(&sandbox.home, workspace.path(), &tmp, &["--", "true"]);
        assert!(
            warm_up.status.success(),
            "warm-up run failed: {}",
            stderr(&warm_up)
        );
        sandbox
    }
}

/// Per-test context: holds the serialization lock, a fresh `TMPDIR`, and a
/// fresh workspace directory against the shared [`Sandbox`].
struct SandboxRun {
    sandbox: &'static Sandbox,
    _guard: MutexGuard<'static, ()>,
    tmp: TempDir,
    workspace: TempDir,
}

impl SandboxRun {
    fn start() -> Option<Self> {
        let sandbox = sandbox()?;
        let guard = SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(Self {
            sandbox,
            _guard: guard,
            tmp: tempdir().expect("temp dir"),
            workspace: tempfile::tempdir_in(sandbox.root.path()).expect("workspace"),
        })
    }

    fn nwrap(&self, args: &[&str]) -> Output {
        self.nwrap_in(self.workspace.path(), args)
    }

    fn nwrap_in(&self, cwd: &Path, args: &[&str]) -> Output {
        run_with_home(&self.sandbox.home, cwd, self.tmp.path(), args)
    }

    fn sh(&self, script: &str) -> Output {
        self.nwrap(&["--", "sh", "-c", script])
    }
}

/// Build an output from `fixtures/build-sandbox` against this checkout.
fn build_fixture(output: &str) -> PathBuf {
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
        .arg(format!("path:{}", repo().display()))
        .arg("--print-out-paths")
        .arg(format!(
            "path:{}#{output}",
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

fn run_with_home(home: &Path, cwd: &Path, tmp: &Path, args: &[&str]) -> Output {
    Command::new(bin_path())
        .current_dir(cwd)
        .env("PWD", cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("TMPDIR", tmp)
        .stdin(Stdio::null())
        .args(args)
        .output()
        .expect("run nwrap")
}

fn sandbox() -> Option<&'static Sandbox> {
    SANDBOX
        .get_or_init(|| {
            if let Some(reason) = nix_gate().or_else(userns_gate) {
                eprintln!("SKIP: {reason}");
                return None;
            }
            Some(Sandbox::start())
        })
        .as_ref()
}

/// The root mapping needs the privileged map helpers and a subordinate range
/// for the invoking user; without them the sandbox cannot start at all.
fn userns_gate() -> Option<String> {
    let terminal_setting = "/proc/sys/dev/tty/legacy_tiocsti";
    if !fs::read_to_string(terminal_setting).is_ok_and(|value| value.trim() == "0") {
        return Some(format!("{terminal_setting} must be readable and set to 0"));
    }

    for helper in ["newuidmap", "newgidmap"] {
        if which::which(helper).is_err() {
            return Some(format!("{helper} not found on PATH"));
        }
    }

    let name = host_username();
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
    let Ok(nix) = which::which("nix") else {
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
    let socket = "/nix/var/nix/daemon-socket/socket";
    if !fs::metadata(socket).is_ok_and(|meta| meta.file_type().is_socket()) {
        return Some(format!("no Nix daemon socket at {socket}"));
    }
    if env::consts::ARCH != "x86_64" {
        return Some(format!(
            "the fixtures are written for x86_64-linux, this host is {}",
            env::consts::ARCH
        ));
    }
    None
}

fn host_username() -> String {
    uzers::get_current_username()
        .map(|name| name.to_string_lossy().into_owned())
        .expect("read the host user name")
}

/// A HOME that has a user config fixture pointing at the shared base profile.
fn home_with_config(base: &Path) -> TempDir {
    let home = tempdir().expect("user home");
    copy_text_tree(&fixture("home"), home.path(), base);
    home
}

/// Copy a fixture tree, substituting the placeholders documented in
/// `fixtures/README.md` so the fixtures work in a checkout anywhere.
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
            let text = fs::read_to_string(&from)
                .expect("read a fixture file")
                .replace("@BASE_PROFILE@", path_str(base))
                .replace("@MOUNT_FIXTURE@", path_str(&fixture("mount")));
            fs::write(&to, text).expect("write a fixture file");
        }
    }
}

fn assert_exit(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{}", stderr(output));
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(relative)
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 fixture path")
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nwrap"))
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
