#!/usr/bin/env nu
#
# podman-nix-dev.nu — run `nix develop` for the flake in the current directory
# inside a disposable rootless Podman container on native Linux.
#
# Strategy:
#   * The container is disposable (`--rm`) and uses `--userns=keep-id` so files
#     you write into the checkout are owned by your host user.
#   * /nix/store and /nix/var/nix/daemon-socket are bind-mounted read-only at
#     the same paths, and the *host's* store-provided `nix` executable is
#     invoked inside the container with NIX_REMOTE=daemon. Nix's own Bash dev
#     shell runs normally inside the container.
#   * The current directory is bind-mounted read-write at /workspace and used
#     as the working directory.
#   * A fresh temporary directory on the host is bind-mounted as a writable,
#     disposable HOME inside the container.
#
# Options (CLI flags win over config files):
#
#   --image <name>         container image (default: podman-nix-dev)
#   --mount <spec-or-list> extra bind mount(s); a list is passed as NUON text.
#                          spec: <host-path>:<container-path>[:ro]
#   --environment <K=V-or-record> extra environment variable(s); a record is
#                          passed as NUON text.
#   --home-dir <path>      container path of the disposable HOME
#                          (default: /home/nixdev)
#   --tools-flake <path>   user tools flake; must expose packages.<system>.sandboxBase
#   --config <path>        use an explicit config file (disables discovery)
#   --no-config            ignore all config files
#
# Config files (NUON), discovered in this order, project overrides user:
#   1. ./.podman-nix-dev.nuon
#   2. $XDG_CONFIG_HOME/podman-nix-dev/config.nuon   (default ~/.config/...)
#
#   {
#     image: "my/base:1"
#     home-dir: "/home/nixdev"
#     tools-flake: "~/.config/podman-nix-dev/tools"
#     mounts: ["~/.pi:/home/nixdev/.pi", "/some/dir:/ro-view:ro"]
#     env: { SOME_KEY: "value" }
#   }
#
# Precedence: CLI flags > project config > user config > PODMAN_NIX_DEV_IMAGE
# (image only) > built-in defaults. The shared tools flake is user-level only;
# `mounts` lists are concatenated, `env` records are merged (later source wins).
#
# Usage (the `--` separates the launcher flags from `nix develop`'s args):
#   nu podman-nix-dev.nu --                                  # default dev shell
#   nu podman-nix-dev.nu -- .#myshell                        # named dev shell
#   nu podman-nix-dev.nu --mount ~/.pi:/home/nixdev/.pi -- --command pi
#   nu podman-nix-dev.nu --tools-flake ~/.config/podman-nix-dev/tools --
#   nu podman-nix-dev.nu -- --command sh -c 'echo hi'        # non-interactive
#
# Everything after `--` is forwarded to `nix develop` unchanged. Podman is
# invoked directly with an argument list (no Bash wrapper). The launcher's
# exit status is the exit status of `nix develop`. No sudo, no privileged
# mode, no host relabeling, no trusted-users changes.

# ---------------------------------------------------------------------------
# Helpers (also used by test/tests.nu via `source`)
# ---------------------------------------------------------------------------

# Parse a mount spec "<host>:<container>[:ro]" (or "<container>[:ro]" for an
# anonymous volume). Returns {host, container, mode} with host null for
# anonymous volumes and mode "ro"/"rw".
def parse-mount [spec: string] {
  let trimmed = $spec | str trim
  if $trimmed == "" {
    error make {msg: "empty mount spec"}
  }
  let parts = $trimmed | split row ":"
  let last = $parts | last
  let has_mode = (($last == "ro") or ($last == "rw"))
  let mode = (if $has_mode { $last } else { "rw" })
  let body = (if $has_mode {
    if ($parts | length) == 1 {
      error make {msg: $"mount spec ($spec) has a mode but no path"}
    }
    $parts | first (($parts | length) - 1)
  } else {
    $parts
  })
  if ($body | length) >= 2 {
    let host = ($body | first)
    let container = $body | skip 1 | str join ":"
    if not (($host | str starts-with "/") or ($host | str starts-with "~")) {
      error make {msg: $"host path in mount spec ($spec) must be absolute or start with ~"}
    }
    if $container == "" {
      error make {msg: $"empty container path in mount spec ($spec)"}
    }
    {host: $host, container: $container, mode: $mode}
  } else if ($body | length) == 1 {
    {host: null, container: ($body | first), mode: $mode}
  } else {
    error make {msg: $"unparsable mount spec: ($spec)"}
  }
}

# Expand ~ in a host path.
def expand-host-path [p: string] {
  $p | path expand
}

# Test a path as a regular executable file, following store symlinks.
def is-executable-file [p: string] {
  let regular = (^test -f $p | complete)
  let executable = (^test -x $p | complete)
  $regular.exit_code == 0 and $executable.exit_code == 0
}

def string-list [value: any] {
  if $value == null {
    []
  } else if (($value | describe) | str starts-with "list<") {
    $value
  } else if (($value | describe) == "string") {
    let parsed = (try { $value | from nuon } catch { null })
    if (($parsed | describe) | str starts-with "list<") { $parsed } else { [$value] }
  } else {
    [$value | into string]
  }
}

def environment-specs [value: any] {
  if $value == null { return [] }
  let parsed = if (($value | describe) == "string") {
    let decoded = (try { $value | from nuon } catch { $value })
    if $decoded == null { $value } else { $decoded }
  } else { $value }
  if (($parsed | describe) | str starts-with "record") {
    $parsed | columns | each { |key| $"($key)=($parsed | get $key | into string)" }
  } else if (($parsed | describe) | str starts-with "list<") {
    $parsed | each { |item| $item | into string }
  } else {
    [$parsed | into string]
  }
}

def env-spec-value [specs: list, key: string] {
  let values = $specs
    | where { |spec| ($spec | split row "=" | first) == $key }
    | each { |spec| $spec | split row "=" | skip 1 | str join "=" }
  if ($values | is-empty) { null } else { $values | last }
}

# Validate one config file's content (any NUON value) and normalize it to
# {image, home-dir, tools-flake, mounts, env}.
def normalize-config [cfg: any, where: string] {
  if not (($cfg | describe) | str starts-with "record") {
    error make {msg: $"config file ($where) must contain a NUON record, got: ($cfg | describe)"}
  }
  for k in ($cfg | columns) {
    if not (($k == "image") or ($k == "home-dir") or ($k == "tools-flake") or ($k == "mounts") or ($k == "env")) {
      print -e $"warning: unknown key '($k)' in config file ($where); ignoring"
    }
  }
  let image = ($cfg.image? | default null)
  if $image != null and ($image | describe) != "string" {
    error make {msg: $"config file ($where): 'image' must be a string"}
  }
  let home_dir = ($cfg."home-dir"? | default null)
  if $home_dir != null and ($home_dir | describe) != "string" {
    error make {msg: $"config file ($where): 'home-dir' must be a string"}
  }
  let tools_flake = ($cfg."tools-flake"? | default null)
  if $tools_flake != null and ($tools_flake | describe) != "string" {
    error make {msg: $"config file ($where): 'tools-flake' must be a string path"}
  }
  let mounts = ($cfg.mounts? | default [])
  if not (($mounts | describe) | str starts-with "list") {
    error make {msg: $"config file ($where): 'mounts' must be a list of '<host>:<container>[:ro]' strings"}
  }
  for m in $mounts {
    if ($m | describe) != "string" {
      error make {msg: $"config file ($where): 'mounts' entries must be strings, got: ($m | describe)"}
    }
  }
  let env_rec = ($cfg.env? | default {})
  if not (($env_rec | describe) | str starts-with "record") {
    error make {msg: $"config file ($where): 'env' must be a record of KEY = value"}
  }
  {
    image: $image
    home-dir: $home_dir
    tools-flake: $tools_flake
    mounts: $mounts
    env: $env_rec
  }
}

# Load and merge the discovered config files. Returns normalized settings,
# with image, home-dir, and tools-flake possibly null.
def load-configs [explicit?: string, no_config?: bool] {
  let empty = {image: null, home-dir: null, tools-flake: null, mounts: [], env: {}}
  let no_config = ($no_config | default false)
  if $no_config {
    $empty
  } else if $explicit != null {
    let p = ($explicit | path expand)
    if not ($p | path exists) {
      error make {msg: $"config file not found: ($p)"}
    }
    let cfg = (open --raw $p | from nuon)
    normalize-config $cfg $p
  } else {
    let xdg = ($env.XDG_CONFIG_HOME? | default ($nu.home-dir | path join ".config"))
    let user_path = ($xdg | path join "podman-nix-dev" | path join "config.nuon")
    let proj_path = ($env.PWD | path join ".podman-nix-dev.nuon")

    let user_cfg = (if ($user_path | path exists) {
      let c = (open --raw $user_path | from nuon)
      print -e $"using user config: ($user_path)"
      normalize-config $c $user_path
    } else { $empty })

    let proj_cfg = (if ($proj_path | path exists) {
      let c = (open --raw $proj_path | from nuon)
      print -e $"using project config: ($proj_path)"
      normalize-config $c $proj_path
    } else { $empty })
    if $proj_cfg."tools-flake"? != null {
      print -e $"warning: 'tools-flake' is user-level only; ignoring it in project config ($proj_path)"
    }

    {
      image: ($proj_cfg.image? | default $user_cfg.image?)
      home-dir: ($proj_cfg."home-dir"? | default $user_cfg."home-dir"?)
      # Shared tools must not vary according to the checked-out project.
      tools-flake: ($user_cfg."tools-flake"? | default null)
      mounts: ($user_cfg.mounts? | append $proj_cfg.mounts?)
      env: ($user_cfg.env? | merge $proj_cfg.env?)
    }
  }
}

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------
def main [
  --image: string,
  --mount: any,
  --environment: any,
  --home-dir: string,
  --tools-flake: string,
  --config: string,
  --no-config,
  ...nix_args: any
] {
  # Arguments that Nushell parses as non-strings (numbers, booleans, ...)
  # are converted back to the text the user typed. Quoted arguments already
  # arrive as strings and pass through unchanged.
  let nix_args = $nix_args | each { |a| $a | into string }

  # ---------------------------------------------------------------------
  # Options: flags > config > environment > defaults
  # ---------------------------------------------------------------------
  let cfg = load-configs ($config) $no_config

  let image_flag = ($image | default "") | str trim
  let image = if $image_flag != "" {
    $image_flag
  } else if $cfg.image? != null {
    ($cfg.image? | str trim)
  } else {
    ($env.podman_nix_dev_image? | default "") | str trim
  }
  let image = (if $image == "" { "podman-nix-dev" } else { $image })

  let home_dir_flag = ($home_dir | default "") | str trim
  let home_dir = if $home_dir_flag != "" {
    $home_dir_flag
  } else if $cfg."home-dir"? != null {
    ($cfg."home-dir"? | str trim)
  } else {
    "/home/nixdev"
  }
  if not ($home_dir | str starts-with "/") {
    print -e $"error: --home-dir / 'home-dir' must be an absolute container path, got: ($home_dir)"
    exit 2
  }

  # The shared tools flake is user-level; project config cannot replace it.
  let tools_flake_flag = ($tools_flake | default "") | str trim
  let tools_flake_cfg = $cfg."tools-flake"? | default null
  let tools_flake = if $tools_flake_flag != "" {
    $tools_flake_flag
  } else {
    $tools_flake_cfg
  }
  let tools_flake = if $tools_flake == null { null } else { $tools_flake | path expand }
  if $tools_flake != null and not ($tools_flake | path exists) {
    print -e $"error: tools flake path does not exist: ($tools_flake)"
    exit 2
  }

  # Mounts: user config + project config (already concatenated), then flags.
  let mounts = ($cfg.mounts? | append (string-list $mount)) | each { |m| parse-mount $m }
  for m in $mounts {
    if $m.host != null {
      let host = (expand-host-path $m.host)
      if not ($host | path exists) {
        print -e $"warning: host path for mount ($m.host) does not exist; podman will create it"
      }
    }
  }

  # Environment: config record, then --environment value/record, then defaults
  # (the fixed set is appended last so it always wins).
  let env_specs = ($cfg.env? | columns | each { |k|
    $"($k)=($cfg.env? | get $k | into string)"
  })
  let env_specs = $env_specs | append (environment-specs $environment)

  # ---------------------------------------------------------------------
  # Resolve the host `nix` executable into the store
  # ---------------------------------------------------------------------
  let nix_candidates = which nix
  if ($nix_candidates | is-empty) {
    print -e "error: no 'nix' executable was found on the host PATH."
    exit 127
  }
  let nix_real = (^readlink -f ($nix_candidates | first | get path) | str trim)
  if not ($nix_real | str starts-with "/nix/store/") {
    print -e ($"error: host 'nix' resolved to ($nix_real), which is not inside /nix/store. podman-nix-dev bind-mounts /nix/store read-only, so the nix executable and its dependencies must live in the store to be usable inside the container.")
    exit 127
  }

  # ---------------------------------------------------------------------
  # Make sure the nix daemon socket is present
  # ---------------------------------------------------------------------
  let sock_dir = "/nix/var/nix/daemon-socket"
  if not ($sock_dir | path exists) {
    print -e "error: nix daemon socket directory not found: /nix/var/nix/daemon-socket. The launcher relies on a local nix daemon (NIX_REMOTE=daemon). Install one (e.g. 'systemctl enable --now nix-daemon' on the host, or run 'nix-daemon &' as root) and try again."
    exit 2
  }
  let sockets = (try {
    ls $sock_dir | where type == "socket"
  } catch {
    []
  })
  if ($sockets | is-empty) {
    print -e "error: no nix daemon socket found in /nix/var/nix/daemon-socket. The directory exists but contains no socket — is the daemon running? Start it (e.g. 'systemctl enable --now nix-daemon' or 'nix-daemon &') and try again."
    exit 2
  }

  # ---------------------------------------------------------------------
  # Build the user tools flake on the host. The stable out-link is a GC root;
  # repeated builds reuse the realized output when the flake is unchanged.
  # ---------------------------------------------------------------------
  let sandbox_base = if $tools_flake == null {
    null
  } else {
    let cache_home = ($env.XDG_CACHE_HOME? | default ($nu.home-dir | path join ".cache")) | path expand
    let flake_key = $tools_flake | hash sha256
    let out_link = ($cache_home | path join "podman-nix-dev" | path join $"sandboxBase-($flake_key)")
    mkdir ($out_link | path dirname)
    let build_args = [
      "build"
      "--extra-experimental-features"
      "nix-command flakes"
      "--quiet"
      "--out-link"
      $out_link
      $"($tools_flake)#sandboxBase"
    ]
    let build = (with-env {NIX_REMOTE: "daemon"} {
      ^$nix_real ...$build_args | complete
    })
    if $build.exit_code != 0 {
      if $build.stdout != "" { print -e $build.stdout }
      if $build.stderr != "" { print -e $build.stderr }
      print -e $"error: failed to build sandboxBase from tools flake ($tools_flake)"
      exit $build.exit_code
    }
    if $build.stderr != "" { print -e $build.stderr }
    let resolved_link = (^readlink -f $out_link | complete)
    if $resolved_link.exit_code != 0 {
      print -e $"error: could not resolve tools flake output link: ($out_link)"
      if $resolved_link.stderr != "" { print -e $resolved_link.stderr }
      exit 2
    }
    let output = $resolved_link.stdout | str trim
    if not ($output | str starts-with "/nix/store/") {
      print -e $"error: tools flake output did not resolve into /nix/store: ($output)"
      exit 2
    }
    let bin = ($output | path join "bin")
    if ($bin | path type) != "dir" {
      print -e $"error: tools flake output ($output) has no bin/ directory; expected packages.<system>.sandboxBase to expose tools in bin/"
      exit 2
    }
    let enter = ($output | path join "enter")
    let entrypoint = if ($enter | path exists) {
      if not (is-executable-file $enter) {
        print -e $"error: tools flake output ($output) has an `enter` path that is not an executable regular file"
        exit 2
      }
      $enter
    } else { null }
    let certs = ($output | path join "etc" | path join "ssl" | path join "certs")
    let certs = if ($certs | path type) == "dir" { $certs } else { null }
    {bin: $bin, entrypoint: $entrypoint, certs: $certs}
  }

  let sandbox_base_bin = if $sandbox_base == null { null } else { $sandbox_base.bin }
  let sandbox_entrypoint = if $sandbox_base == null { null } else { $sandbox_base.entrypoint }
  let sandbox_certs = if $sandbox_base == null { null } else { $sandbox_base.certs }

  # Prefer the profile's CA bundle when it exposes one. With no runtime
  # entrypoint, fall back to a host CA bundle mounted under /tmp so scratch
  # still supports TLS for Nix and common tools.
  let profile_ca_candidates = if $sandbox_certs == null { [] } else {
    ["ca-bundle.crt", "ca-certificates.crt", "cert.pem"]
      | each { |name| $sandbox_certs | path join $name }
      | where { |p| ($p | path exists) and (($p | path type) != "dir") }
  }
  let profile_ca_bundle = if ($profile_ca_candidates | is-empty) { null } else { $profile_ca_candidates | first }
  let host_ca_candidates = [
    ($env.NIX_SSL_CERT_FILE? | default "")
    ($env.SSL_CERT_FILE? | default "")
    "/etc/ssl/certs/ca-certificates.crt"
    "/etc/ssl/certs/ca-bundle.crt"
    "/etc/ssl/cert.pem"
    "/etc/pki/tls/certs/ca-bundle.crt"
  ]
    | uniq
    | where { |p| $p != "" and ($p | path exists) and (($p | path type) != "dir") }
    | each { |p| $p | path expand }
  let host_ca_bundle = if ($host_ca_candidates | is-empty) { null } else { $host_ca_candidates | first }
  let use_host_ca = $sandbox_entrypoint == null and $profile_ca_bundle == null and $host_ca_bundle != null
  let ca_bundle_path = if $profile_ca_bundle != null {
    $"/etc/ssl/certs/($profile_ca_bundle | path basename)"
  } else if $use_host_ca {
    "/tmp/podman-nix-dev-ca-bundle.crt"
  } else {
    null
  }
  let explicit_ssl = env-spec-value $env_specs "SSL_CERT_FILE"
  let explicit_nix_ssl = env-spec-value $env_specs "NIX_SSL_CERT_FILE"
  let explicit_node_ca = env-spec-value $env_specs "NODE_EXTRA_CA_CERTS"
  let has_explicit_ca_env = $explicit_ssl != null or $explicit_nix_ssl != null or $explicit_node_ca != null
  if $sandbox_entrypoint == null and $ca_bundle_path == null and not $has_explicit_ca_env {
    print -e "warning: no CA certificate bundle found; HTTPS flake fetches may fail (configure a tools flake with cacert or set SSL_CERT_FILE)"
  }

  # ---------------------------------------------------------------------
  # Writable, disposable HOME (fresh host temp dir, removed after the run)
  # ---------------------------------------------------------------------
  let home_host = (^mktemp -d | str trim)

  # ---------------------------------------------------------------------
  # Podman argument list (no shell string interpolation, no wrapper)
  # ---------------------------------------------------------------------
  let nix_bin_dir = $nix_real | path dirname
  let path_value = if $sandbox_base_bin == null {
    $"($nix_bin_dir):/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
  } else {
    $"($nix_bin_dir):($sandbox_base_bin):/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
  }
  # An optional `enter` executable opts the profile into the scratch-compatible
  # runtime contract and exposes its bin tree at conventional FHS paths. CA
  # bundle handling is independent of the entrypoint.
  let sandbox_mount_args = if $sandbox_entrypoint != null {
    [
      $"--volume=($sandbox_base_bin):/bin:ro"
      $"--volume=($sandbox_base_bin):/usr/bin:ro"
    ]
  } else { [] }
  let cert_mount_args = if $sandbox_certs != null {
    [$"--volume=($sandbox_certs):/etc/ssl/certs:ro"]
  } else { [] }
  let cert_mount_args = if $use_host_ca {
    $cert_mount_args | append $"--volume=($host_ca_bundle):/tmp/podman-nix-dev-ca-bundle.crt:ro"
  } else { $cert_mount_args }
  let ssl_default = if $explicit_ssl != null { null } else { $explicit_nix_ssl | default $ca_bundle_path }
  let nix_ssl_default = if $explicit_nix_ssl != null { null } else { $explicit_ssl | default $ca_bundle_path }
  let node_ca_default = if $explicit_node_ca != null {
    null
  } else {
    $explicit_nix_ssl | default ($explicit_ssl | default $ca_bundle_path)
  }
  let ca_env_specs = [
    (if $ssl_default == null { null } else { $"SSL_CERT_FILE=($ssl_default)" })
    (if $nix_ssl_default == null { null } else { $"NIX_SSL_CERT_FILE=($nix_ssl_default)" })
    (if $node_ca_default == null { null } else { $"NODE_EXTRA_CA_CERTS=($node_ca_default)" })
  ] | compact
  let env_specs = $env_specs | append $ca_env_specs
  let entrypoint_args = if $sandbox_entrypoint != null {
    [$"--entrypoint=($sandbox_entrypoint)"]
  } else { [] }
  let interactive = is-terminal

  let mount_args = $mounts | each { |m|
    if $m.host == null {
      $"--volume=($m.container):($m.mode)"
    } else {
      $"--volume=((expand-host-path $m.host)):($m.container):($m.mode)"
    }
  }
  let env_args = $env_specs | each { |e| $"--env=($e)" }

  let podman_args = [
    "run"
    "--userns=keep-id"
    "--rm"
    "--pull=never"
    "--workdir=/workspace"
    "--tmpfs=/tmp:rw,nosuid,nodev,mode=1777"
    $"--volume=($env.PWD):/workspace"
    "--volume=/nix/store:/nix/store:ro"
    $"--volume=($sock_dir):($sock_dir):ro"
    $"--volume=($home_host):($home_dir)"
  ]
  let podman_args = $podman_args
    | append $sandbox_mount_args
    | append $cert_mount_args
    | append $mount_args
    | append $env_args
    | append [
      "--env=NIX_REMOTE=daemon"
      "--env=NIX_EXTRA_EXPERIMENTAL_FEATURES=nix-command flakes"
      $"--env=HOME=($home_dir)"
      $"--env=PATH=($path_value)"
    ]

  # -it only when actually attached to a terminal; non-interactive runs must
  # not get a forced TTY. Forward caller arguments to `nix develop` unchanged.
  # The TTY flags must come before the image name: everything after the image
  # is the container command.
  let podman_args = $podman_args
    | append (if $interactive { ["-it", "-e", "TERM"] } else { [] })
    | append $entrypoint_args
    | append [$image, $nix_real, "develop"]
    | append $nix_args

  # ---------------------------------------------------------------------
  # Run
  # ---------------------------------------------------------------------
  let rc = (if $interactive {
      # Live I/O. On failure Nushell aborts the script with podman's exit
      # code, which is exactly what we want.
      ^podman ...$podman_args
      0
    } else {
      let out = ^podman ...$podman_args | complete
      if $out.stdout != "" { print $out.stdout }
      if $out.stderr != "" { $out.stderr | print -e }
      $out.exit_code
    })

  # Clean up the disposable HOME (skipped if podman failed interactively).
  rm -rf $home_host

  if $rc != 0 {
    exit $rc
  }
}
