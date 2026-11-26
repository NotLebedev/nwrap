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
# Usage (the `--` keeps Nushell from parsing `nix develop`'s flags):
#   nu podman-nix-dev.nu --                           # interactive default dev shell
#   nu podman-nix-dev.nu -- .#myshell                 # interactive named dev shell
#   nu podman-nix-dev.nu -- --command sh -c 'echo hi' # non-interactive
#
# Every argument after the script is forwarded unchanged to `nix develop`.
# Podman is invoked directly with an argument list (no Bash wrapper).
#
# The container image defaults to "podman-nix-dev"; override it with the
# PODMAN_NIX_DEV_IMAGE environment variable:
#   PODMAN_NIX_DEV_IMAGE=my/base:1 nu podman-nix-dev.nu -- .#myshell
#
# Exit status is the exit status of `nix develop`.

def main [...nix_args: any] {
  # Arguments that Nushell parses as non-strings (numbers, booleans, ...)
  # are converted back to the text the user typed. Quoted arguments already
  # arrive as strings and pass through unchanged.
  let nix_args = $nix_args | each { |a| $a | into string }
  # ---------------------------------------------------------------------
  # Container image (overridable)
  # ---------------------------------------------------------------------
  let image_env = $env.podman_nix_dev_image?
  let image = if $image_env == null {
    "podman-nix-dev"
  } else if ($image_env | str trim | is-empty) {
    "podman-nix-dev"
  } else {
    $image_env | str trim
  }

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
  # Writable, disposable HOME (fresh host temp dir, removed after the run)
  # ---------------------------------------------------------------------
  let home_host = (^mktemp -d | str trim)

  # ---------------------------------------------------------------------
  # Podman argument list (no shell string interpolation, no wrapper)
  # ---------------------------------------------------------------------
  let nix_bin_dir = $nix_real | path dirname
  let interactive = is-terminal

  let podman_args = [
    "run"
    "--userns=keep-id"
    "--rm"
    "--workdir=/workspace"
    $"--volume=($env.PWD):/workspace"
    "--volume=/nix/store:/nix/store:ro"
    $"--volume=($sock_dir):($sock_dir):ro"
    $"--volume=($home_host):/home/nixdev"
    "--env=NIX_REMOTE=daemon"
    "--env=NIX_EXTRA_EXPERIMENTAL_FEATURES=nix-command flakes"
    "--env=HOME=/home/nixdev"
    $"--env=PATH=($nix_bin_dir):/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
  ]

  # -it only when actually attached to a terminal; non-interactive runs must
  # not get a forced TTY. Forward caller arguments to `nix develop` unchanged.
  # The TTY flags must come before the image name: everything after the image
  # is the container command.
  let podman_args = $podman_args
    | append (if $interactive { ["-it", "-e", "TERM"] } else { [] })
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
