# podman-nix-dev

A Nushell launcher for running commands inside a small, disposable, rootless
Podman container. The container shares the host Nix store and daemon. A fixed
user tools flake provides its runtime, tools, certificates, and default
interactive shell. Project dev shells are opt-in: run `nix develop` explicitly
inside the container when you want one.

## Fixed base

Build the repository image once:

```sh
podman build -t podman-nix-dev .
```

The image is always `podman-nix-dev` and is intentionally `FROM scratch`. The
launcher always builds this host flake:

```text
~/.config/podman-nix-dev/tools#sandboxBase
```

There are no image, base-flake, home-directory, or base-environment overrides.
The flake must expose `packages.<system>.sandboxBase` with:

- `bin/` — tools added to `PATH` and mounted at `/bin` and `/usr/bin`;
- `etc/ssl/certs/` — the CA certificates, mounted at `/etc/ssl/certs`;
- executable `enter` — the container entrypoint;
- executable `shell` — the selected interactive shell, used if no command is given.

The repository root flake exposes `lib.buildSandbox` for creating this profile,
and a default development shell with Nushell, Nix, and Podman. The helper owns
the common runtime packages, CA setup, entrypoint, and shell link. Its
`interactiveShell` option accepts a Nix package and defaults to
`pkgs.bashInteractive`. The selected executable is linked as `$out/shell`.

The user tools flake only declares its additional packages, environment, and
optional shell selection:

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
            interactiveShell = pkgs.zsh; # optional; defaults to Bash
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
`cacert`; callers provide only extra `packages`, optional `interactiveShell`,
and custom `env`. Entrypoint environment values initialize the command; a
command or shell startup file may change them. Pin nixpkgs in `flake.lock` so
tools do not drift unexpectedly. After changing this repository's helper,
refresh the local `sandboxLib` input in the tools flake:

```sh
cd ~/.config/podman-nix-dev/tools && nix flake update sandboxLib
```

The launcher retains the built profile through
`~/.cache/podman-nix-dev/sandboxBase`.

## Runtime

- The current directory is mounted read-write at `/workspace` and used as the
  working directory.
- `/nix/store` and `/nix/var/nix/daemon-socket` are mounted read-only. The
  host's store-provided `nix` binary is on `PATH` for commands that explicitly
  invoke it, with `NIX_REMOTE=daemon`.
- A fresh host temporary directory is mounted as `/home/nixdev`; `/tmp` is a
  writable `tmpfs`. The entrypoint sets `TMPDIR=/tmp` before starting the
  command.
- `--userns=keep-id` keeps files written to the project owned by the host user.
- The entrypoint runs once, then `exec`s the requested command (or selected
  shell) to preserve arguments, signals, and exit status.
- `-it` is used only when both stdin and stdout are terminals.

## Usage

Run from the project directory you want mounted at `/workspace`. Everything
after `--` is executed directly in the container; with no command, the
interactive shell selected by the base flake is started:

```sh
# Open the configured interactive shell
nu podman-nix-dev.nu --

# Run commands directly, preserving arguments
nu podman-nix-dev.nu -- git status
nu podman-nix-dev.nu -- sh -c 'echo "args with spaces survive"'
nu podman-nix-dev.nu -- pi --version

# Opt into this project's devShell explicitly
nu podman-nix-dev.nu -- nix develop --command sh -c 'echo in devShell'

# Project-specific mounts and environment values
nu podman-nix-dev.nu --mount '["~/.pi:/home/nixdev/.pi" "/tmp/cache:/cache:ro"]' \
  --environment '{EDITOR: "vim"}' -- env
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
access, direct command execution, the selected shell, writable `/tmp`, project
mounts and environment, base runtime settings, the reusable `buildSandbox`
helper, and the fact that image/base settings are not configurable.
