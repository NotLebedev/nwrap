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

The root flake exposes `lib.buildSandbox`, which owns the common runtime
packages, CA setup, `/tmp` setting, and `enter` script. It also provides a
default development shell with Nushell, Nix, and Podman. The launcher invokes
`enter` once as the container entrypoint, before `nix develop`. Environment
values from the helper are initial values; a project `shellHook` or command may
change them afterward. The helper rejects `env` keys reserved for
launcher/runtime operation.

The user tools flake only declares its additional packages and environment:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Replace with the absolute path to this repository's checkout.
    sandboxLib.url = "path:/path/to/docker-with-nix-sandbox";
    sandboxLib.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, sandboxLib, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      eachSystem = nixpkgs.lib.genAttrs systems;
    in {
      packages = eachSystem (system:
        let pkgs = nixpkgs.legacyPackages.${system};
        in {
          sandboxBase = sandboxLib.lib.buildSandbox {
            inherit pkgs;
            packages = with pkgs; [
              git direnv ripgrep fd jq curl tree neovim pi-coding-agent
            ];
            env = { EDITOR = "nvim"; };
          };
        });
    };
}
```

`buildSandbox` always adds Bash, coreutils, findutils, GNU grep/sed, and
`cacert`; callers provide only their extra `packages` and custom `env`. Its
`env` values are set by the entrypoint before project shell activation. Pin
nixpkgs in `flake.lock` so base tools do not drift unexpectedly. After changing
this repository's helper,
refresh the local `sandboxLib` lock in the tools flake with
`nix flake update --flake ~/.config/podman-nix-dev/tools sandboxLib`.

The helper creates the `enter` symlink while realizing the profile; the
symlinked script runs at container startup. The launcher keeps the profile
alive through `~/.cache/podman-nix-dev/sandboxBase`.

## Runtime

- The current project is mounted read-write at `/workspace`.
- `/nix/store` and `/nix/var/nix/daemon-socket` are mounted read-only. The
  launcher executes the host's store-provided `nix` binary with
  `NIX_REMOTE=daemon`.
- A fresh host temporary directory is mounted as `/home/nixdev`; `/tmp` is a
  writable `tmpfs`. The entrypoint sets `TMPDIR=/tmp`; `nix develop` may use
  a private `/tmp/nix-shell.*` directory during shell activation and leave
  `TMPDIR` pointing there for the requested command.
- `--userns=keep-id` keeps files written to the project owned by the host user.
- The entrypoint runs once, before `nix develop`. The project `shellHook` may
  change environment values afterward. The entrypoint uses `exec "$@"` to
  preserve arguments, signals, and exit status.
- `-it` is used only when stdin is a terminal.

## Usage

Run from the root of the project flake. Everything after `--` is forwarded to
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
runtime settings, the reusable `buildSandbox` helper, and the fact that
image/base settings are not configurable.

On the tested host, the suite passed **20/20**. The scratch image measured
1,231 bytes. A manual run also verified the global `pi` command, HTTPS through
`curl`, and an interactive PTY launch.
