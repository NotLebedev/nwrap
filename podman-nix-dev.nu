#!/usr/bin/env nu
#
# podman-nix-dev.nu — run a command in a disposable rootless Podman container
# on native Linux, or open the configured interactive shell.
#
# Strategy:
#   * The container is disposable (`--rm`) and uses `--userns=keep-id` so files
#     you write into the checkout are owned by your host user.
#   * A fixed user tools flake is built on the host. Its `enter` wrapper,
#     utilities, and CA bundle provide the scratch runtime.
#   * /nix/store and /nix/var/nix/daemon-socket are bind-mounted read-only at
#     the same paths. The host's store-provided `nix` is on PATH for commands
#     that explicitly invoke it, using NIX_REMOTE=daemon.
#   * The current directory is bind-mounted read-write at /workspace and used
#     as the working directory.
#   * A fresh temporary directory on the host is bind-mounted as a writable,
#     disposable HOME; Podman provides a separate writable /tmp tmpfs.
#
# Options:
#   --mount <spec-or-list> extra bind mount(s); a list is passed as NUON text.
#                          spec: <host-path>:<container-path>[:ro]
#   --environment <NUON-record> project environment values
#   --config <path>        use an explicit config file instead of discovery
#   --no-config            ignore project/user mount and environment settings
#
# Config files contain only project-specific mounts and environment settings:
#   { mounts: ["~/.pi:/home/nixdev/.pi"], env: { EDITOR: "vim" } }
# The shared base tools flake and scratch runtime are fixed by this launcher.
#
# Usage (the `--` separates launcher options from the container command):
#   nu podman-nix-dev.nu --                                  # configured shell
#   nu podman-nix-dev.nu -- git status
#   nu podman-nix-dev.nu -- sh -c 'echo hi'
#   nu podman-nix-dev.nu -- nix develop                      # opt in explicitly
#
# Everything after `--` is executed directly in the container. With no command,
# the shell selected by the base flake is started. The entrypoint sets the base
# runtime environment once before executing the command. Podman is invoked
# directly with an argument list (no Bash wrapper); the command's exit status is
# returned. No sudo, no privileged mode, no host relabeling, no
# trusted-users changes.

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
  let env_rec = if (($value | describe) == "string") { $value | from nuon } else { $value }
  if not (($env_rec | describe) | str starts-with "record") {
    error make {msg: "--environment expects a NUON record of KEY: VALUE pairs"}
  }
  $env_rec | columns | each { |key| $"($key)=($env_rec | get $key | into string)" }
}

# Config files contain only project/user mounts and environment settings.
def normalize-config [cfg: any, where: string] {
  if not (($cfg | describe) | str starts-with "record") {
    error make {msg: $"config file ($where) must contain a NUON record"}
  }
  let mounts = $cfg.mounts? | default []
  let env_rec = $cfg.env? | default {}
  if not (($mounts | describe) | str starts-with "list") {
    error make {msg: $"config file ($where): 'mounts' must be a list"}
  }
  if not (($env_rec | describe) | str starts-with "record") {
    error make {msg: $"config file ($where): 'env' must be a record"}
  }
  {mounts: $mounts, env: $env_rec}
}

def load-configs [explicit?: string, no_config?: bool] {
  let empty = {mounts: [], env: {}}
  if $no_config == true {
    $empty
  } else if $explicit != null {
    let path = $explicit | path expand
    normalize-config (open --raw $path | from nuon) $path
  } else {
    let xdg = $env.XDG_CONFIG_HOME? | default ($nu.home-dir | path join ".config")
    let user_path = $xdg | path join "podman-nix-dev" | path join "config.nuon"
    let project_path = $env.PWD | path join ".podman-nix-dev.nuon"
    let user = if ($user_path | path exists) {
      print -e $"using user config: ($user_path)"
      normalize-config (open --raw $user_path | from nuon) $user_path
    } else { $empty }
    let project = if ($project_path | path exists) {
      print -e $"using project config: ($project_path)"
      normalize-config (open --raw $project_path | from nuon) $project_path
    } else { $empty }
    {mounts: ($user.mounts | append $project.mounts), env: ($user.env | merge $project.env)}
  }
}

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------
def main [
  --mount: any,
  --environment: any,
  --config: string,
  --no-config,
  ...command_args: any
] {
  # Arguments that Nushell parses as non-strings (numbers, booleans, ...)
  # are converted back to the text the user typed. Quoted arguments already
  # arrive as strings and pass through unchanged.
  let command_args = $command_args | each { |a| $a | into string }

  # Runtime settings are project/user-specific; the base image and tools
  # profile are fixed by the launcher.
  let cfg = load-configs $config $no_config
  let mounts = ($cfg.mounts | append (string-list $mount)) | each { |m| parse-mount $m }
  for m in $mounts {
    if $m.host != null {
      let host = (expand-host-path $m.host)
      if not ($host | path exists) {
        print -e $"warning: host path for mount ($m.host) does not exist; podman will create it"
      }
    }
  }

  # Environment: user/project settings, then CLI values.
  let env_specs = ($cfg.env | columns | each { |k|
    $"($k)=($cfg.env | get $k | into string)"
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

  # Build the fixed base profile. Its stable out-link keeps it alive across GC.
  let base_flake = $nu.home-dir | path join ".config/podman-nix-dev/tools"
  let out_link = $nu.home-dir | path join ".cache/podman-nix-dev/sandboxBase"
  mkdir ($out_link | path dirname)
  let build = (with-env {NIX_REMOTE: "daemon"} {
    ^$nix_real build --extra-experimental-features "nix-command flakes" --quiet --out-link $out_link $"($base_flake)#sandboxBase" | complete
  })
  if $build.exit_code != 0 {
    if $build.stdout != "" { print -e $build.stdout }
    if $build.stderr != "" { print -e $build.stderr }
    exit $build.exit_code
  }
  let sandbox_base = ^readlink -f $out_link | str trim
  let sandbox_base_bin = $sandbox_base | path join "bin"
  let sandbox_entrypoint = $sandbox_base | path join "enter"
  let sandbox_shell = ^readlink -f ($sandbox_base | path join "shell") | str trim
  let sandbox_certs = $sandbox_base | path join "etc" | path join "ssl" | path join "certs"

  # ---------------------------------------------------------------------
  # Writable, disposable HOME (fresh host temp dir, removed after the run)
  # ---------------------------------------------------------------------
  let home_host = (^mktemp -d | str trim)
  let container_home = "/home/nixdev"

  # ---------------------------------------------------------------------
  # Pass each Podman option as a separate argument.
  # ---------------------------------------------------------------------
  let nix_bin_dir = $nix_real | path dirname
  let path_value = $"($nix_bin_dir):($sandbox_base_bin):/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
  let interactive = (is-terminal --stdin) and (is-terminal --stdout)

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
    $"--volume=($home_host):($container_home)"
    $"--volume=($sandbox_base_bin):/bin:ro"
    $"--volume=($sandbox_base_bin):/usr/bin:ro"
    $"--volume=($sandbox_certs):/etc/ssl/certs:ro"
  ]
  let podman_args = $podman_args
    | append $mount_args
    | append $env_args
    | append [
      "--env=NIX_REMOTE=daemon"
      "--env=NIX_EXTRA_EXPERIMENTAL_FEATURES=nix-command flakes"
      $"--env=HOME=($container_home)"
      $"--env=PATH=($path_value)"
    ]

  # -it only when stdin and stdout are terminals. The TTY flags must come
  # before the image name.
  let container_command = if ($command_args | is-empty) { [$sandbox_shell] } else { $command_args }
  let podman_args = $podman_args
    | append (if $interactive { ["-it", "-e", "TERM"] } else { [] })
    | append [$"--entrypoint=($sandbox_entrypoint)", "podman-nix-dev"]
    | append $container_command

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
  ^podman unshare rm -rf $home_host

  if $rc != 0 {
    exit $rc
  }
}
