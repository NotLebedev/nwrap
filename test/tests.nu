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
def test-03-missing-image-fails-cleanly [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  # No image required here; a clearly-missing localhost image must make the
  # run fail without hanging on a pull attempt.
  let out = (with-env {PODMAN_NIX_DEV_IMAGE: "localhost/definitely-missing-image:12345"} {
    run-launcher [] ["--command", "true"]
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

def test-10-image-name-overridable [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let alternate = "alpine:3.22"
  if (^podman image exists $alternate | complete | get exit_code) != 0 {
    print $"SKIP: alternate image ($alternate) not present and not pulled"
    return "skip"
  }
  # The default image is scratch; the override must select the Alpine image.
  let in_built = run-launcher [] ["--command", "sh", "-c", 'test ! -e /etc/alpine-release && echo scratch']
  assert ($in_built.exit_code == 0) $"default scratch image failed: ($in_built.stderr)"
  assert str contains $in_built.stdout "scratch"
  let in_alternate = (with-env {PODMAN_NIX_DEV_IMAGE: $alternate} {
    run-launcher [] ["--command", "sh", "-c", 'test -e /etc/alpine-release && echo alpine']
  })
  assert ($in_alternate.exit_code == 0) $"image override failed: ($in_alternate.stderr)"
  assert str contains $in_alternate.stdout "alpine"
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
    image: "user-image"
    tools-flake: "/user/tools"
    mounts: ["/u:/u:ro"]
    env: { U: "u", BOTH: "user" }
  }' | save ($user_dir | path join "config.nuon")
  '{
    image: "proj-image"
    tools-flake: "/project/tools"
    mounts: ["/p:/p:rw"]
    env: { BOTH: "proj", P: "p" }
  }' | save ($d | path join ".podman-nix-dev.nuon")

  let out = (with-env {XDG_CONFIG_HOME: $xdg} {
    ^$nu_exe --no-config-file -c $"cd ($d); source ($launcher); load-configs | to nuon" | complete
  })
  rm -rf $d $xdg
  assert equal $out.exit_code 0
  let cfg = ($out.stdout | from nuon)
  # project wins for image/env keys; mounts concatenate (user then project)
  assert equal $cfg.image "proj-image"
  assert equal $cfg."tools-flake" "/user/tools"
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
  let out = (run-launcher
    ["--environment", "FLAG_ENV=from-flag", "--mount", $"($d):/ro:ro"]
    ["--command", "sh", "-c", 'echo "env=$FLAG_ENV"; cat /ro/ro.txt; touch /ro/x 2>/dev/null && echo writable || echo ro-denied'])
  rm -rf $d
  assert ($out.exit_code == 0) $"run failed: ($out.stderr)"
  assert str contains $out.stdout "env=from-flag"
  assert str contains $out.stdout "ro-data"
  assert str contains $out.stdout "ro-denied"
  assert (not ($out.stdout | str contains "writable"))
  "pass"
}

def test-16-image-flag-overrides-config [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  let alternate = "alpine:3.22"
  if (^podman image exists $alternate | complete | get exit_code) != 0 {
    print $"SKIP: alternate image ($alternate) not present"
    return "skip"
  }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }
  let d = (^mktemp -d | str trim)
  let cfg_path = ($d | path join "cfg.nuon")
  {image: "podman-nix-dev"} | to nuon | save $cfg_path
  let out = (run-launcher ["--config", $cfg_path, "--image", $alternate]
    ["--command", "sh", "-c", 'test -e /etc/alpine-release && echo alpine'])
  rm -rf $d
  assert ($out.exit_code == 0) $"run failed: ($out.stderr)"
  assert str contains $out.stdout "alpine"
  "pass"
}

def test-17-tools-flake-adds-sandbox-base-tools [] {
  let gate = integration-gate
  if $gate != null { print $"SKIP: ($gate)"; return "skip" }
  let img = ensure-image
  if $img != null { print $"SKIP: ($img)"; return "skip" }
  if not (have mktemp) { print "SKIP: mktemp not available"; return "skip" }

  let cache = (^mktemp -d | str trim)
  let workspace = ($cache | path join "project")
  mkdir $workspace
  for file in ["flake.nix", "flake.lock"] {
    open --raw ($fixture | path join $file) | save ($workspace | path join $file)
  }
  let config_dir = ($cache | path join "podman-nix-dev")
  let user_config = ($config_dir | path join "config.nuon")
  let project_config = ($workspace | path join ".podman-nix-dev.nuon")
  let invalid_flake = ($cache | path join "invalid-tools-flake")
  let flake_key = $fixture | hash sha256
  let linked_output = ($config_dir | path join $"sandboxBase-($flake_key)")
  mkdir $config_dir
  mkdir $invalid_flake
  try {
    {"tools-flake": $fixture} | to nuon | save $user_config
    {"tools-flake": $invalid_flake} | to nuon | save $project_config
    let probe = 'command -v hello && hello; printf "entrypoint=%s\\n" "$PODMAN_NIX_DEV_TEST_ENTRYPOINT"; printf "tmpdir=%s\\n" "$TMPDIR"; printf "cert=%s\\n" "$SSL_CERT_FILE"; test -r "$SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NIX_SSL_CERT_FILE"; test "$SSL_CERT_FILE" = "$NODE_EXTRA_CA_CERTS"; test -x /bin/sh; test -x /usr/bin/env; test -d /etc/ssl/certs; test -d /tmp; test -w /tmp; case "$TMPDIR" in "$HOME"/*|/tmp|/tmp/*) ;; *) exit 11 ;; esac; echo fhs-paths=ok'
    let first = (with-env {XDG_CACHE_HOME: $cache, XDG_CONFIG_HOME: $cache} {
      run-launcher [] ["--command", "sh", "-c", $probe] $workspace
    })
    let first_path = (^readlink -f $linked_output | str trim)
    let explicit_ca = ($first_path | path join "etc" | path join "ssl" | path join "certs" | path join "ca-bundle.crt")

    # CLI must override a bad user setting; project setting stays ignored.
    {"tools-flake": $invalid_flake} | to nuon | save -f $user_config
    let env_record = {TMPDIR: "/tmp", SSL_CERT_FILE: $explicit_ca} | to nuon
    let second = (with-env {XDG_CACHE_HOME: $cache, XDG_CONFIG_HOME: $cache} {
      run-launcher ["--tools-flake", $fixture, "--environment", $env_record] ["--command", "sh", "-c", $probe] $workspace
    })
    let second_path = (^readlink -f $linked_output | str trim)
    let link_exists = ($linked_output | path exists)

    assert ($first.exit_code == 0) $"user-config tools flake run failed: ($first.stderr)"
    assert ($second.exit_code == 0) $"CLI tools flake override failed: ($second.stderr)"
    assert str contains $first.stdout "/nix/store/"
    assert str contains $first.stdout "Hello, world!"
    assert str contains $first.stdout "entrypoint=from-fixture-enter"
    assert str contains $first.stdout "tmpdir=/home/nixdev"
    assert str contains $first.stdout "cert=/etc/ssl/certs/ca-bundle.crt"
    assert str contains $first.stdout "fhs-paths=ok"
    assert str contains $second.stdout "tmpdir=/tmp"
    assert str contains $second.stdout $"cert=($explicit_ca)"
    assert equal $first_path $second_path
    assert $link_exists "tools output should be retained through a cache out-link"
  } finally {
    rm -rf $cache
  }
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
    {"tools-flake": $fixture} | to nuon | save ($user_dir | path join "config.nuon")
    let out = (with-env {XDG_CONFIG_HOME: $xdg} {
      run-launcher ["--no-config"] ["--command", "sh", "-c", 'test -z "$FROM_CONFIG" && ! command -v hello >/dev/null 2>&1 && echo config-absent || echo config-leaked'] $workspace
    })
    assert ($out.exit_code == 0) $"run failed: ($out.stderr)"
    assert str contains $out.stdout "config-absent"
  } finally {
    rm -rf $xdg
  }
  "pass"
}

def test-19-missing-tools-flake-is-rejected [] {
  let missing = "/definitely-not-a-podman-nix-dev-tools-flake"
  let out = run-launcher ["--tools-flake", $missing] ["--command", "true"]
  assert equal $out.exit_code 2
  assert str contains $out.stderr "tools flake path does not exist"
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
    {name: "11 parse-mount",                        run: {|| test-11-parse-mount}}
    {name: "12 config discovery and merge",         run: {|| test-12-config-discovery-and-merge}}
    {name: "13 --mount flag read-write",            run: {|| test-13-mount-flag-read-write}}
    {name: "14 config file mounts and env",         run: {|| test-14-config-file-mounts-and-env}}
    {name: "15 --environment + ro mount",           run: {|| test-15-environment-flag-and-ro-mount}}
    {name: "16 --image flag overrides config",      run: {|| test-16-image-flag-overrides-config}}
    {name: "17 tools flake provides base tools",   run: {|| test-17-tools-flake-adds-sandbox-base-tools}}
    {name: "18 --no-config ignores config",        run: {|| test-18-no-config-ignores-project-config}}
    {name: "19 missing tools flake is rejected",   run: {|| test-19-missing-tools-flake-is-rejected}}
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
