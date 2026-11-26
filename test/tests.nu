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
# CWD set to $cwd (the fixture flake by default). Returns the `complete`
# record: {exit_code, stdout, stderr}.
def run-launcher [args: list, cwd?: string] {
  let a = $args | each { |x| $x | into string }
  let dir = ($cwd | default $fixture)
  cd $dir
  let out = (open --raw /dev/null | ^$nu_exe --no-config-file $launcher "--" ...$a | complete)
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
  } else {
    null
  }
}

# Ensure the default test image exists, building it if needed. Returns null
# on success or a skip reason otherwise.
def ensure-image [] {
  if (^podman image exists $default_image | complete | get exit_code) == 0 {
    null
  } else {
    print $"image ($default_image) not present, trying to build it..."
    let b = (cd $repo_root; ^podman build -t $default_image "." | complete)
    if $b.exit_code != 0 {
      $"could not build image ($default_image): ($b.stderr)"
    } else {
      null
    }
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
  let out = (with-env {PATH: ([$d] | append $env.PATH)} { run-launcher [] })
  rm -rf $d
  assert equal $out.exit_code 127
  assert str contains $out.stderr "not inside /nix/store"
  "pass"
}

# ---------------------------------------------------------------------------
# Integration tests (skipped when the host lacks the prerequisites)
# ---------------------------------------------------------------------------
def test-03-missing-image-fails-cleanly [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  # No image required here; a clearly-missing localhost image must make the
  # run fail without hanging on a pull attempt.
  let out = (with-env {PODMAN_NIX_DEV_IMAGE: "localhost/definitely-missing-image:12345"} {
    run-launcher ["--command", "true"]
  })
  assert ($out.exit_code != 0) "expected a nonzero exit for a missing image"
  assert str contains $out.stderr "image"
  "pass"
}

def test-04-store-info-reaches-daemon [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = run-launcher ["--command", "nix", "store", "info"]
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
  let out = run-launcher ["--command", "sh", "-c", 'printf "shell=%s cwd=%s uid=%s" "$FIXTURE_SHELL" "$(pwd)" "$(id -u)"']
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
  let out = run-launcher [".#named", "--command", "sh", "-c", 'echo "shell=$FIXTURE_SHELL"']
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
  let out = run-launcher ["--command", "sh", "-c", "echo written-from-container > podman-nix-dev-test-written.txt"]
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
  let out = run-launcher ["--command", "sh", "-c", 'echo "got: hello world this has spaces"; exit 7']
  assert equal $out.exit_code 7
  assert str contains $out.stdout "got: hello world this has spaces"
  "pass"
}

def test-09-failed-nix-develop-propagates [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let out = run-launcher [".#doesnotexist", "--command", "true"]
  assert ($out.exit_code != 0) "expected nonzero exit for an unknown dev shell"
  assert str contains ($out.stdout + $out.stderr) "does not provide attribute"
  "pass"
}

def test-10-image-name-overridable [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let raw = "debian:bookworm-slim"
  if (^podman image exists $raw | complete | get exit_code) != 0 {
    print $"SKIP: raw image ($raw) not present and not pulled"
    return "skip"
  }
  # The raw base image has no git, while the built test image does: the
  # differing answer proves PODMAN_NIX_DEV_IMAGE selected the other image.
  let in_built = run-launcher ["--command", "sh", "-c", 'command -v git >/dev/null 2>&1 && echo yes || echo no']
  assert str contains $in_built.stdout "yes"
  let in_raw = (with-env {PODMAN_NIX_DEV_IMAGE: "debian:bookworm-slim"} {
    run-launcher ["--command", "sh", "-c", 'command -v git >/dev/null 2>&1 && echo yes || echo no']
  })
  assert str contains $in_raw.stdout "no"
  "pass"
}

# ---------------------------------------------------------------------------
# Runner
# ---------------------------------------------------------------------------
def main [] {
  let tests = [
    {name: "01 launcher parses",                    run: {|| test-01-launcher-parses}}
    {name: "02 non-store nix is rejected",          run: {|| test-02-non-store-nix-is-rejected}}
    {name: "03 missing image fails cleanly",        run: {|| test-03-missing-image-fails-cleanly}}
    {name: "04 store info reaches daemon",          run: {|| test-04-store-info-reaches-daemon}}
    {name: "05 default dev shell activates",        run: {|| test-05-default-dev-shell-activates}}
    {name: "06 named dev shell activates",          run: {|| test-06-named-dev-shell-activates}}
    {name: "07 written file owned by user",         run: {|| test-07-written-file-owned-by-invoking-user}}
    {name: "08 spaces in args + nonzero exit",      run: {|| test-08-argument-with-spaces-and-nonzero-exit}}
    {name: "09 failed nix develop propagates",      run: {|| test-09-failed-nix-develop-propagates}}
    {name: "10 image name overridable",             run: {|| test-10-image-name-overridable}}
  ]

  let results = $tests | each { |t|
    print $"--- ($t.name)"
    let r = (try {
      do $t.run
    } catch { |e|
      print $"FAIL ($t.name):"
      print $e
      "fail"
    })
    print $"($t.name): ($r | str uppercase)"
    {name: $t.name, result: $r}
  }

  let passed = ($results | where result == "pass" | length)
  let skipped = ($results | where result == "skip" | length)
  let failed = ($results | where result == "fail" | length)
  print $"----"
  print $"($passed) passed, ($skipped) skipped, ($failed) failed"
  if $failed > 0 { exit 1 }
}
