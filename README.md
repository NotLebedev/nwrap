# podman-nix-dev

A Nushell launcher that runs `nix develop` for the current project inside a
small, disposable rootless Podman container. The container shares the host Nix
store and daemon; a single fixed tools flake supplies its shell, utilities,
certificates, and entrypoint.

## Fixed base

Build the repository image once:

```sh
podman build -t podman-nix-dev .
```

The image is always `podman-nix-dev` and is intentionally `FROM scratch`. The
launcher always builds this flake on the host:

```text
~/.config/podman-nix-dev/tools#sandboxBase
```

There are no image, base-flake, home-directory, or base-environment overrides.
The flake must expose `packages.<system>.sandboxBase` with:

- `bin/` — tools added to `PATH` and mounted at `/bin` and `/usr/bin`;
- `etc/ssl/certs/` — the CA certificate bundle, mounted at `/etc/ssl/certs`;
- executable `enter` — the container entrypoint.

The entrypoint is part of the required base contract, not optional. It sets
`SSL_CERT_FILE`, `NIX_SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS` to the flake's
CA bundle, sets `TMPDIR` to the container `HOME`, then `exec`s the requested
command. These base values are set unconditionally, after any user-provided
environment, so project settings cannot accidentally break the scratch
runtime.

A complete minimal flake shape is:

```nix
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { nixpkgs, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      eachSystem = nixpkgs.lib.genAttrs systems;
    in {
      packages = eachSystem (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          enter = pkgs.writeShellScript "podman-nix-dev-enter" ''
            set -euo pipefail
            export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
            export NIX_SSL_CERT_FILE="$SSL_CERT_FILE"
            export NODE_EXTRA_CA_CERTS="$SSL_CERT_FILE"
            export TMPDIR="$HOME"
            exec "$@"
          '';
        in {
          sandboxBase = pkgs.buildEnv {
            name = "podman-nix-dev-sandbox-base";
            paths = [ pkgs.bashInteractive pkgs.coreutils pkgs.findutils
                      pkgs.gnugrep pkgs.gnused pkgs.cacert pkgs.git
                      pkgs.direnv pkgs.pi-coding-agent ];
            pathsToLink = [ "/bin" "/etc/ssl/certs" ];
            postBuild = ''ln -s ${enter} "$out/enter"'';
          };
        });
    };
}
```

Pin the flake input in `flake.lock` so base tools do not drift unexpectedly.

`postBuild` creates the `enter` symlink while realizing the profile; the
symlinked script runs at container startup. The launcher keeps the profile
alive through `~/.cache/podman-nix-dev/sandboxBase`.

## Runtime

- The current project is mounted read-write at `/workspace`.
- `/nix/store` and `/nix/var/nix/daemon-socket` are mounted read-only. The
  launcher executes the host's store-provided `nix` binary with
  `NIX_REMOTE=daemon`.
- A fresh host temporary directory is mounted as `/home/nixdev`; `/tmp` is a
  writable `tmpfs`.
- `--userns=keep-id` keeps files written to the project owned by the host user.
- The entrypoint runs before `nix develop`; it uses `exec "$@"` to preserve
  arguments, signals, and exit status.
- `-it` is used only when stdin is a terminal.

## Usage

Run from the root of the project flake. Everything after `--` goes to
`nix develop` unchanged:

```sh
# Default or named shell
nu podman-nix-dev.nu --
nu podman-nix-dev.nu -- .#myshell

# Non-interactive commands
nu podman-nix-dev.nu -- --command nix store info
nu podman-nix-dev.nu -- --command sh -c 'echo "args with spaces survive"'

# Project-specific mounts and environment values
nu podman-nix-dev.nu --mount '["~/.pi:/home/nixdev/.pi" "/tmp/cache:/cache:ro"]' \
  --environment '{EDITOR: "vim"}' -- --command env
```

Launcher options are limited to project-specific settings:

| Option | Meaning |
|---|---|
| `--mount <spec-or-NUON-list>` | Extra bind mount(s), with specs `<host>:<container>[:ro]` |
| `--environment <NUON-record>` | Project environment values |
| `--config <file>` | Use this NUON file instead of discovered config files |
| `--no-config` | Ignore user/project mount and environment settings; the fixed base still loads |

The launcher reads user config from
`$XDG_CONFIG_HOME/podman-nix-dev/config.nuon` (default `~/.config/...`) and
project config from `./.podman-nix-dev.nuon`. Project mount lists are appended
to user mounts; project environment values override user values. These files
only configure `mounts` and `env`, for example:

```nuon
{
  mounts: ["~/.pi:/home/nixdev/.pi"]
  env: { EDITOR: "vim" }
}
```

## Tests

Run the standalone suite with Nushell:

```sh
nu test/tests.nu
```

Unit tests always run. Integration tests require rootless Podman, a store-based
host Nix installation with a running daemon, x86_64, and the fixed tools flake
at `~/.config/podman-nix-dev/tools`. Each integration test rebuilds the local
`scratch` image so stale image tags cannot hide changes. The suite covers daemon
access, `nix develop`, writable `/tmp`, project mounts and environment, base
runtime settings, and the fact that image/base settings are not configurable.

On the tested host, the suite passed **19/19**. The scratch image measured
1,231 bytes. A manual run also verified the global `pi` command, HTTPS through
`curl`, and an interactive PTY launch.
