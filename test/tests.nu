# test/tests.nu — standalone test suite for podman-nix-dev.nu (no nupm needed)
#
# Run from anywhere:
#   nu test/tests.nu
#
# Exit status: 0 if every test passed or was skipped, 1 if any test failed.
#
# The suite has two tiers:
#   * unit tests — always run (only need `nu` itself);
#   * integration tests — run only when the host has everything the launcher
#     needs (rootless podman, a store-provided `nix`, a running nix daemon,
#     x86_64 architecture, and the test container image). On a host missing
#     any of these, the integration tests print a SKIP line and do not fail.

use std/assert

# ---------------------------------------------------------------------------
# Environment
# ---------------------------------------------------------------------------
let repo_root = ($env.CURRENT_FILE | path expand | path dirname | path dirname)
let launcher = ($repo_root | path join "podman-nix-dev.nu")
let fixture = ($repo_root | path join "test" | path join "fixtures")
let nu_exe = (which nu | first | get path)
# `id` is coreutils; some minimal hosts lack it. Unit tests must not depend on it.
let host_uid = (try {
  ^id -u | str trim | into int
} catch {
  -1
})
let default_image = "podman-nix-dev"

def have [tool: string] {
  (which $tool | length) > 0
}

# Run the launcher in a child `nu` process with a NON-TTY stdin (so the
# launcher takes its non-interactive path and never forces a TTY), with the
# CWD set to $cwd (the fixture flake by default). $largs are launcher flags
# (before `--`), $args are the `nix develop` arguments (after `--`).
# Returns the `complete` record: {exit_code, stdout, stderr}.
def run-launcher [largs: list, args: list, cwd?: string] {
  let l = $largs | each { |x| $x | into string }
  let a = $args | each { |x| $x | into string }
  let dir = ($cwd | default $fixture)
  cd $dir
  let out = (open --raw /dev/null | ^$nu_exe --no-config-file $launcher ...$l "--" ...$a | complete)
  cd $repo_root
  $out
}

# null if the integration prerequisites are met, otherwise a skip reason.
def integration-gate [] {
  if not (have podman) {
    "podman not found on PATH"
  } else if not (have nix) {
    "nix not found on PATH"
  } else if not (^readlink -f (which nix | first | get path) | str trim | str starts-with "/nix/store/") {
    "host nix executable does not resolve into /nix/store"
  } else if not ("/nix/var/nix/daemon-socket" | path exists) {
    "nix daemon socket directory /nix/var/nix/daemon-socket missing"
  } else if (ls "/nix/var/nix/daemon-socket" | where type == "socket" | length) == 0 {
    "no running nix daemon socket found"
  } else if $nu.os-info.arch != "x86_64" {
    $"fixture flake is pinned to x86_64-linux, host arch is ($nu.os-info.arch)"
  } else if not (($nu.home-dir | path join ".config" | path join "podman-nix-dev" | path join "tools" | path join "flake.nix") | path exists) {
    "fixed base tools flake is missing from ~/.config/podman-nix-dev/tools"
  } else {
    null
  }
}

# Refresh the default test image so a stale tag from a previous Containerfile
# (for example the former Alpine image) cannot mask the current definition.
# Returns null on success or a skip reason otherwise.
def ensure-image [] {
  print $"building test image ($default_image)..."
  let b = (cd $repo_root; ^podman build -t $default_image "." | complete)
  if $b.exit_code != 0 {
    $"could not build image ($default_image): ($b.stderr)"
  } else {
    null
  }
}

# ---------------------------------------------------------------------------
# Unit tests (always run)
# ---------------------------------------------------------------------------
def test-01-launcher-parses [] {
  let out = (^nu --no-config-file -c $"source ($launcher)" | complete)
  assert ($out.exit_code == 0) $"launcher script must parse and load, got: ($out.stderr)"
  "pass"
}

def test-02-non-store-nix-is-rejected [] {
  if not (have mktemp) or not (have chmod) {
    print "SKIP: mktemp/chmod not available on this host"
    return "skip"
  }
  # A host `nix` that does not resolve into /nix/store must be rejected
  # before any container is started (exit 127 + clear message).
  let d = (^mktemp -d | str trim)
  let fake = ($d | path join "nix")
  "#!/bin/sh\nexit 3\n" | save $fake
  ^chmod +x $fake | complete | ignore
  # `PATH` is a list in Nushell; prepend the fake bin dir as a list.
  let out = (with-env {PATH: ([$d] | append $env.PATH)} { run-launcher [] [] })
  rm -rf $d
  assert equal $out.exit_code 127
  assert str contains $out.stderr "not inside /nix/store"
  "pass"
}

# ---------------------------------------------------------------------------
# Integration tests (skipped when the host lacks the prerequisites)
# ---------------------------------------------------------------------------
def test-03-image-environment-cannot-override-base [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = (with-env {PODMAN_NIX_DEV_IMAGE: "alpine:3.22"} {
    run-launcher [] ["--command", "sh", "-c", 'test ! -e /etc/alpine-release && echo scratch']
  })
  assert ($out.exit_code == 0) $"fixed scratch image failed: ($out.stderr)"
  assert str contains $out.stdout "scratch"
  "pass"
}

def test-04-store-info-reaches-daemon [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = run-launcher [] ["--command", "nix", "store", "info"]
  assert ($out.exit_code == 0) $"nix store info failed in container: ($out.stderr)"
  # `nix store info` writes its report to stderr.
  assert str contains $out.stderr "Store URL: daemon"
  # The container client is expected to be an untrusted daemon client.
  assert str contains $out.stderr "Trusted: 0"
  "pass"
}

def test-05-default-dev-shell-activates [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = run-launcher ["--no-config"] ["--command", "sh", "-c", 'printf "shell=%s cwd=%s uid=%s" "$FIXTURE_SHELL" "$(pwd)" "$(id -u)"; test -w /tmp; test "$(stat -f -c %T /tmp)" = tmpfs; test -r "$SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NIX_SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NODE_EXTRA_CA_CERTS"']
  assert ($out.exit_code == 0) $"nix develop failed: ($out.stderr)"
  let line = ($out.stdout | lines | where $it =~ "^shell=" | first)
  assert ($line != null) $"missing shell report line in: ($out.stdout)"
  assert equal $line $"shell=default cwd=/workspace uid=($host_uid)"
  "pass"
}

def test-06-named-dev-shell-activates [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = run-launcher [] [".#named", "--command", "sh", "-c", 'echo "shell=$FIXTURE_SHELL"']
  assert ($out.exit_code == 0) $"nix develop .#named failed: ($out.stderr)"
  assert str contains $out.stdout "shell=named"
  "pass"
}

def test-07-written-file-owned-by-invoking-user [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  if $host_uid == -1 { print "SKIP: id(1) not available"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let f = ($fixture | path join "podman-nix-dev-test-written.txt")
  ^rm -f $f | complete | ignore
  let out = run-launcher [] ["--command", "sh", "-c", "echo written-from-container > podman-nix-dev-test-written.txt"]
  assert ($out.exit_code == 0) $"write command failed: ($out.stderr)"
  assert ($f | path exists) "file written in the container is not visible on the host"
  let uid = (^stat -c %u $f | str trim | into int)
  assert equal $uid $host_uid
  ^rm -f $f | complete | ignore
  "pass"
}

def test-08-argument-with-spaces-and-nonzero-exit [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = run-launcher [] ["--command", "sh", "-c", 'echo "got: hello world this has spaces"; exit 7']
  assert equal $out.exit_code 7
  assert str contains $out.stdout "got: hello world this has spaces"
  "pass"
}

def test-09-failed-nix-develop-propagates [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = run-launcher [] [".#doesnotexist", "--command", "true"]
  assert ($out.exit_code != 0) "expected nonzero exit for an unknown dev shell"
  assert str contains ($out.stdout + $out.stderr) "does not provide attribute"
  "pass"
}

def test-10-image-config-cannot-override-base [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }
  let d = (^mktemp -d | str trim)
  let cfg_path = ($d | path join "cfg.nuon")
  {image: "alpine:3.22"} | to nuon | save $cfg_path
  let out = run-launcher ["--config", $cfg_path] ["--command", "sh", "-c", 'test ! -e /etc/alpine-release && echo scratch']
  rm -rf $d
  assert ($out.exit_code == 0) $"fixed scratch image failed: ($out.stderr)"
  assert str contains $out.stdout "scratch"
  "pass"
}

# ---------------------------------------------------------------------------
# Configuration & mounts tests
# ---------------------------------------------------------------------------
def test-11-parse-mount [] {
  let nuon1 = (^$nu_exe --no-config-file -c $"source ($launcher); parse-mount '~/.pi:/home/nixdev/.pi' | to nuon" | complete)
  assert equal $nuon1.exit_code 0
  let m1 = ($nuon1.stdout | from nuon)
  assert equal $m1.host "~/.pi"
  assert equal $m1.container "/home/nixdev/.pi"
  assert equal $m1.mode "rw"

  let nuon2 = (^$nu_exe --no-config-file -c $"source ($launcher); parse-mount '/data:/ro-view:ro' | to nuon" | complete)
  let m2 = ($nuon2.stdout | from nuon)
  assert equal $m2.host "/data"
  assert equal $m2.container "/ro-view"
  assert equal $m2.mode "ro"

  # container path containing a colon (after the host)
  let nuon3 = (^$nu_exe --no-config-file -c $"source ($launcher); parse-mount '/a:/b:c:ro' | to nuon" | complete)
  let m3 = ($nuon3.stdout | from nuon)
  assert equal $m3.container "/b:c"
  assert equal $m3.mode "ro"

  # relative host path must be rejected
  let bad = (^$nu_exe --no-config-file -c $"source ($launcher); parse-mount 'relative/path:/x'" | complete)
  assert ($bad.exit_code != 0) "relative host path must be rejected"
  assert str contains $bad.stderr "must be absolute"

  # anonymous volume (container path only)
  let nuon4 = (^$nu_exe --no-config-file -c $"source ($launcher); parse-mount 'tmpvol:ro' | to nuon" | complete)
  let m4 = ($nuon4.stdout | from nuon)
  assert equal $m4.host null
  assert equal $m4.container "tmpvol"
  assert equal $m4.mode "ro"
  "pass"
}

def test-12-config-discovery-and-merge [] {
  let d = (^mktemp -d | str trim)   # fake project dir
  let xdg = (^mktemp -d | str trim)  # fake XDG_CONFIG_HOME
  let user_dir = ($xdg | path join "podman-nix-dev")
  mkdir $user_dir
  '{
    mounts: ["/u:/u:ro"]
    env: { U: "u", BOTH: "user" }
  }' | save ($user_dir | path join "config.nuon")
  '{
    mounts: ["/p:/p:rw"]
    env: { BOTH: "proj", P: "p" }
  }' | save ($d | path join ".podman-nix-dev.nuon")

  let out = (with-env {XDG_CONFIG_HOME: $xdg} {
    ^$nu_exe --no-config-file -c $"cd ($d); source ($launcher); load-configs | to nuon" | complete
  })
  rm -rf $d $xdg
  assert equal $out.exit_code 0
  let cfg = ($out.stdout | from nuon)
  # Mounts concatenate and project environment values override user values.
  assert equal $cfg.mounts ["/u:/u:ro", "/p:/p:rw"]
  assert equal $cfg.env.BOTH "proj"
  assert equal $cfg.env.U "u"
  assert equal $cfg.env.P "p"
  "pass"
}

def test-13-mount-flag-read-write [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }
  let d = (^mktemp -d | str trim)
  "marker-flag" | save ($d | path join "marker.txt")
  let mount_list = $"[($d):/extra:rw ($d):/extra-ro:ro]"
  let out = run-launcher ["--mount", $mount_list] ["--command", "sh", "-c", "cat /extra/marker.txt && cat /extra-ro/marker.txt && echo inner > /extra/inner.txt"]
  let f = ($d | path join "inner.txt")
  let landed = ($f | path exists)
  let content = (if $landed { $f | open | str trim } else { "" })
  rm -rf $d
  assert ($out.exit_code == 0) $"mount flag run failed: ($out.stderr)"
  assert str contains $out.stdout "marker-flag"
  assert $landed "file written through the mount must land on the host"
  assert equal $content "inner"
  "pass"
}

def test-14-config-file-mounts-and-env [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }
  let d = (^mktemp -d | str trim)
  "marker-cfg" | save ($d | path join "m.txt")
  let cfg_path = ($d | path join "cfg.nuon")
  {mounts: [$"($d):/cfgextra:rw"], env: {FROM_CONFIG: "config-value"}} | to nuon | save $cfg_path
  let out = run-launcher ["--config", $cfg_path] ["--command", "sh", "-c", "cat /cfgextra/m.txt && echo cfg=$FROM_CONFIG"]
  rm -rf $d
  assert ($out.exit_code == 0) $"config run failed: ($out.stderr)"
  assert str contains $out.stdout "marker-cfg"
  assert str contains $out.stdout "cfg=config-value"
  "pass"
}

def test-15-environment-flag-and-ro-mount [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }
  let d = (^mktemp -d | str trim)
  "ro-data" | save ($d | path join "ro.txt")
  let env_record = {FLAG_ENV: "from-flag"} | to nuon
  let out = (run-launcher
    ["--environment", $env_record, "--mount", $"($d):/ro:ro"]
    ["--command", "sh", "-c", 'echo "env=$FLAG_ENV"; cat /ro/ro.txt; touch /ro/x 2>/dev/null && echo writable || echo ro-denied'])
  rm -rf $d
  assert ($out.exit_code == 0) $"run failed: ($out.stderr)"
  assert str contains $out.stdout "env=from-flag"
  assert str contains $out.stdout "ro-data"
  assert str contains $out.stdout "ro-denied"
  assert (not ($out.stdout | str contains "writable"))
  "pass"
}

def test-16-base-environment-cannot-be-overridden [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let env_record = {TMPDIR: "/not-tmp", SSL_CERT_FILE: "/tmp/invalid-ca", NIX_SSL_CERT_FILE: "/tmp/invalid-ca", NODE_EXTRA_CA_CERTS: "/tmp/invalid-ca"} | to nuon
  let out = (run-launcher ["--environment", $env_record]
    ["--command", "sh", "-c", 'set -e; printf "tmpdir=%s\\ncert=%s\\n" "$TMPDIR" "$SSL_CERT_FILE"; case "$TMPDIR" in /tmp/*) ;; *) exit 11 ;; esac; test -r "$SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NIX_SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NODE_EXTRA_CA_CERTS"; case "$SSL_CERT_FILE" in /nix/store/*) ;; *) exit 12 ;; esac; echo fixed-base-env'])
  assert ($out.exit_code == 0) $"base environment failed: ($out.stderr)"
  assert str contains $out.stdout "fixed-base-env"
  assert str contains $out.stdout "tmpdir=/tmp/"
  assert str contains $out.stdout "cert=/nix/store/"
  "pass"
}

def test-17-base-profile-provides-scratch-runtime [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out_link = ($nu.home-dir | path join ".cache" | path join "podman-nix-dev" | path join "sandboxBase")
  let probe = 'set -e; command -v git; command -v pi; pi --version; printf "tmpdir=%s\\ncert=%s\\n" "$TMPDIR" "$SSL_CERT_FILE"; case "$TMPDIR" in /tmp/*) ;; *) exit 11 ;; esac; test -r "$SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NIX_SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NODE_EXTRA_CA_CERTS"; test -x /bin/sh; test -x /usr/bin/env; test -d /etc/ssl/certs; test -w /tmp; echo scratch-runtime=ok'
  let out = run-launcher ["--no-config"] ["--command", "sh", "-c", $probe]
  assert ($out.exit_code == 0) $"fixed base profile failed: ($out.stderr)"
  assert str contains $out.stdout "scratch-runtime=ok"
  assert str contains $out.stdout "tmpdir=/tmp/"
  assert str contains $out.stdout "cert=/nix/store/"
  assert (($out_link | path exists)) "base profile should be retained by its fixed cache out-link"
  "pass"
}

def test-18-no-config-ignores-project-config [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }
  let xdg = (^mktemp -d | str trim)
  let workspace = ($xdg | path join "project")
  let project_config = ($workspace | path join ".podman-nix-dev.nuon")
  let user_dir = ($xdg | path join "podman-nix-dev")
  mkdir $workspace
  mkdir $user_dir
  for file in ["flake.nix", "flake.lock"] {
    open --raw ($fixture | path join $file) | save ($workspace | path join $file)
  }
  try {
    {env: {FROM_CONFIG: "should-not-appear"}} | to nuon | save $project_config
    {env: {FROM_USER_CONFIG: "should-not-appear"}} | to nuon | save ($user_dir | path join "config.nuon")
    let out = (with-env {XDG_CONFIG_HOME: $xdg} {
      run-launcher ["--no-config"] ["--command", "sh", "-c", 'test -z "$FROM_CONFIG" && test -z "$FROM_USER_CONFIG" && command -v git >/dev/null && echo config-absent-base-present'] $workspace
    })
    assert ($out.exit_code == 0) $"run failed: ($out.stderr)"
    assert str contains $out.stdout "config-absent-base-present"
  } finally {
    rm -rf $xdg
  }
  "pass"
}

def test-19-config-cannot-override-base-settings [] {
  let source_command = $"source '($launcher)'"
  let test_command = 'normalize-config {image: "alpine:3.22", "home-dir": "/tmp", "tools-flake": "/tmp/other", mounts: [], env: {}} test | to nuon'
  let command = [$source_command, $test_command] | str join "; "
  let out = (^$nu_exe --no-config-file -c $command | complete)
  assert equal $out.exit_code 0
  assert equal ($out.stdout | from nuon) {mounts: [], env: {}}
  "pass"
}

def test-20-build-sandbox-helper [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }
  let d = (^mktemp -d | str trim)
  let out_link = ($d | path join "sandboxBase")
  let build = (with-env {NIX_REMOTE: "daemon"} {
    ^nix build --extra-experimental-features "nix-command flakes" --quiet --out-link $out_link $"($fixture)#sandboxBase" | complete
  })
  if $build.exit_code != 0 {
    rm -rf $d
    error make {msg: $"buildSandbox fixture failed: ($build.stderr)"}
  }
  let profile = ^readlink -f $out_link | str trim
  assert (($profile | path join "bin" | path join "hello") | path exists) "buildSandbox should add caller packages"
  assert (($profile | path join "etc" | path join "ssl" | path join "certs") | path exists) "buildSandbox should expose CA certificates"
  let enter = $profile | path join "enter"
  let probe = 'set -e; test "$TMPDIR" = /tmp; test "$FIXTURE_BASE_ENV" = from-build-sandbox; test -r "$SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NIX_SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NODE_EXTRA_CA_CERTS"; echo build-sandbox-env=ok'
  let out = (with-env {TMPDIR: "/not-tmp", SSL_CERT_FILE: "/tmp/invalid-ca", FIXTURE_BASE_ENV: "overridden"} {
    ^$enter /bin/sh -c $probe | complete
  })
  rm -rf $d
  assert equal $out.exit_code 0 $"buildSandbox entrypoint failed: ($out.stderr)"
  assert str contains $out.stdout "build-sandbox-env=ok"

  "pass"
}

# ---------------------------------------------------------------------------
# Runner
# ---------------------------------------------------------------------------
def main [] {
  let tests = [
    {name: "01 launcher parses",                    run: {|| test-01-launcher-parses}}
    {name: "02 non-store nix is rejected",          run: {|| test-02-non-store-nix-is-rejected}}
    {name: "03 image env cannot override base",     run: {|| test-03-image-environment-cannot-override-base}}
    {name: "04 store info reaches daemon",          run: {|| test-04-store-info-reaches-daemon}}
    {name: "05 default dev shell activates",        run: {|| test-05-default-dev-shell-activates}}
    {name: "06 named dev shell activates",          run: {|| test-06-named-dev-shell-activates}}
    {name: "07 written file owned by user",         run: {|| test-07-written-file-owned-by-invoking-user}}
    {name: "08 spaces in args + nonzero exit",      run: {|| test-08-argument-with-spaces-and-nonzero-exit}}
    {name: "09 failed nix develop propagates",      run: {|| test-09-failed-nix-develop-propagates}}
    {name: "10 image config cannot override base", run: {|| test-10-image-config-cannot-override-base}}
    {name: "11 parse-mount",                        run: {|| test-11-parse-mount}}
    {name: "12 config discovery and merge",         run: {|| test-12-config-discovery-and-merge}}
    {name: "13 --mount flag read-write",            run: {|| test-13-mount-flag-read-write}}
    {name: "14 config file mounts and env",         run: {|| test-14-config-file-mounts-and-env}}
    {name: "15 --environment + ro mount",           run: {|| test-15-environment-flag-and-ro-mount}}
    {name: "16 base environment is fixed",         run: {|| test-16-base-environment-cannot-be-overridden}}
    {name: "17 base profile provides runtime",     run: {|| test-17-base-profile-provides-scratch-runtime}}
    {name: "18 --no-config ignores config",        run: {|| test-18-no-config-ignores-project-config}}
    {name: "19 config cannot override base",       run: {|| test-19-config-cannot-override-base-settings}}
    {name: "20 buildSandbox helper",                run: {|| test-20-build-sandbox-helper}}
  ]

  let results = $tests | each { |t|
    print $"--- ($t.name)"
    let start = (date now)
    let r = (try {
      do $t.run
    } catch { |e|
      print $"FAIL ($t.name):"
      print $e
      "fail"
    })
    let elapsed = ((date now) - $start)
    print $"($t.name): ($r | str uppercase) in ($elapsed)"
    {name: $t.name, result: $r}
  }

  let passed = ($results | where result == "pass" | length)
  let skipped = ($results | where result == "skip" | length)
  let failed = ($results | where result == "fail" | length)
  print $"----"
  print $"($passed) passed, ($skipped) skipped, ($failed) failed"
  if $failed > 0 { exit 1 }
}
