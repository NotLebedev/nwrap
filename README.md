# podman-nix-dev

A Rust launcher for running commands inside a small, disposable, rootless
Podman container. The container shares the host Nix store and daemon. A fixed
user tools flake provides its runtime, tools, certificates, and default
interactive shell. Project dev shells are opt-in: run `nix develop` explicitly
inside the container when you want one.

## Build

```sh
nix build            # ./result/bin/podman-nix-dev (LTO, stripped)
cargo build          # while working on the code
```

## Fixed base

Build the repository image once (the launcher never builds it):

```sh
podman build -t podman-nix-dev .
```

The image is always `podman-nix-dev` and is intentionally `FROM scratch`; there
is no image option, environment variable, or config key for it. At start-up the
launcher builds this host flake:

```text
$XDG_CONFIG_HOME/nwrap/tools#sandboxBase
```

`XDG_CONFIG_HOME` defaults to `~/.config`, so the usual location is
`~/.config/nwrap/tools`.

There are no base-flake, home-directory, or base-environment overrides. The
flake must expose `packages.<system>.sandboxBase` with:

- `bin/` — tools added to `PATH` and mounted at `/bin` and `/usr/bin`;
- `etc/ssl/certs/` — the CA certificates, mounted at `/etc/ssl/certs`;
- executable `enter` — the container entrypoint;
- executable `shell` — the selected interactive shell, used if no command is given.

This repository exposes `lib.buildSandbox` for creating that profile. It owns
the common runtime packages, CA setup, entrypoint, and shell link.
`interactiveShell` accepts a Nix package and defaults to `pkgs.bashInteractive`;
the selected executable is linked as `$out/shell`. Callers provide only extra
`packages` and `env`:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    sandboxLib.url = "path:/path/to/docker-with-nix-sandbox";
    sandboxLib.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, sandboxLib, ... }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
    in {
      packages.x86_64-linux.sandboxBase =
        sandboxLib.lib.buildSandbox {
          inherit pkgs;
          interactiveShell = pkgs.zsh; # optional; defaults to Bash
          packages = with pkgs; [
            git direnv ripgrep fd jq curl tree neovim pi-coding-agent
          ];
          env = { EDITOR = "nvim"; };
        };
    };
}
```

`buildSandbox` always adds Bash, coreutils, findutils, GNU grep/sed, and
`cacert`; it refuses to override `PATH` or the fixed runtime variables
(`HOME`, `NIX_REMOTE`, `NIX_EXTRA_EXPERIMENTAL_FEATURES`, `SSL_CERT_FILE`,
`NIX_SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `TMPDIR`). Pin nixpkgs in
`flake.lock` so tools do not drift. The built profile is retained through
`$XDG_CACHE_HOME/nwrap/out_link` (`~/.cache/nwrap/out_link` by default).

## Runtime

- The current directory is mounted read-write at `/workspace` and used as the
  working directory.
- `/nix/store` and `/nix/var/nix/daemon-socket` are mounted read-only. The
  host's store-provided `nix` is on `PATH`, with `NIX_REMOTE=daemon`.
- A fresh host temporary directory is mounted as `/home/nixdev`; `/tmp` is a
  writable `tmpfs`. The disposable home is deleted after every run, including
  root-owned leftovers, via `podman unshare`.
- `--userns=keep-id` keeps files written to the project owned by the host user.
- The entrypoint runs once, then `exec`s the requested command (or the selected
  shell) to preserve arguments, signals, and exit status.
- `-it` is used only when both stdin and stdout are terminals; the launcher
  survives Ctrl-C to clean up afterwards.
- The base environment is applied last, so mounts, config, and `--env` cannot
  repoint `TMPDIR`, the CA bundle, `HOME`, `PATH`, or the nix daemon settings.

## Usage

Run from the project directory you want mounted at `/workspace`. Everything
after `--` is executed directly in the container; with no command the
configured interactive shell starts:

```sh
# Open the configured interactive shell
podman-nix-dev

# Run commands directly, preserving arguments
podman-nix-dev -- git status
podman-nix-dev -- sh -c 'echo "args with spaces survive"'
podman-nix-dev -- pi --version

# Opt into this project's devShell explicitly
podman-nix-dev -- nix develop --command sh -c 'echo in devShell'

# Project-specific mounts and environment values
podman-nix-dev --mount "$HOME/.pi:/home/nixdev/.pi" --mount '/tmp/cache:/cache:ro' \
  --env EDITOR=vim -- env
```

| Option | Meaning |
|---|---|
| `--mount <SPEC>` | Extra bind mount, repeatable: `HOST:CONTAINER[:ro\|rw]`, or `CONTAINER[:ro\|rw]` for an anonymous volume |
| `--env <KEY=VALUE>` | Extra environment value, repeatable |
| `--config <PATH>` | Use this TOML file instead of the discovered ones |
| `--no-config` | Ignore user and project config; the fixed base still loads |
| `-- <COMMAND>...` | Command to run in the container (default: the base shell) |

On the command line, a mount host may be relative; it is resolved against the
working directory. In config files hosts must be absolute. Container paths are
always absolute, a container path may not contain `:`, and an anonymous volume
needs an absolute container path. `~` is never expanded by the launcher: it is
a shell feature, so write `"$HOME/..."` or let the shell expand an unquoted
`~`. A missing host path is left to Podman, which creates it.

## Configuration

The launcher reads `$XDG_CONFIG_HOME/nwrap/config.toml` (default
`~/.config/nwrap/config.toml`) and `./.nwrap.toml`. The user config must exist;
a missing file is an error. The project file is optional. Project mounts are
appended to user mounts; project environment values override user values;
`--mount`/`--env` come last. `--config` replaces both discovered files.
Informational messages (`not loading config from files`, `Loading local
config from …`, and environment overrides) go to stderr; stdout is reserved for
the command.

```toml
# User or project configuration: only these two keys exist.
mounts = [
  "/home/<user>/.pi:/home/nixdev/.pi",
  "/srv/cache:/cache:ro",
]

[env]
EDITOR = "nvim"
```

Unknown keys, non-string values, and malformed mount specs are errors, not
warnings.

## Exit status

| Code | Meaning |
|---|---|
| `0` | Command (or shell) exited successfully |
| `1` | Usage, config, mount, or I/O error |
| `2` | Nix daemon socket missing or not running |
| `127` | No `nix` on `PATH`, or it does not resolve into `/nix/store` |
| other | The exit status of the command, or `128 + signal` |

## Caveats

The tools flake consumes this repository as a `path:` input, and Nix pins path
inputs by NAR hash. Editing the checkout therefore breaks the next start with:

```text
error: NAR hash mismatch in input 'path:/path/to/docker-with-nix-sandbox?narHash=…'
```

Refresh the input, then retry:

```sh
cd ~/.config/nwrap/tools && nix flake lock --update-input sandboxLib
```

## Tests

```sh
just test              # unit tests + the fast launcher tests
just test-integration  # the end-to-end sandbox tests
```

Unit tests cover mount/config/env parsing, config resolution, the podman argv,
and nix discovery. `tests/integration.rs` adds two fast process-level tests
(missing store `nix`, strict config) plus end-to-end tests: daemon access, the
base profile's tools and shell, user-owned files, argument and exit-status
fidelity, `--mount` (read-write and read-only), `--env`, the config sources,
`--no-config`, home cleanup, and `buildSandbox` itself.

The end-to-end tests are `#[ignore]`d and print a `SKIP:` line unless the host
has rootless Podman, a store-based `nix` with a running daemon, and `x86_64`.
Fixtures live in `tests/fixtures` (see its `README.md`): `home/` is a mocked
`$HOME` holding the tools flake and a user `config.toml`, `build-sandbox/` is a
flake calling `lib.buildSandbox`, and `mount/` is a directory the mount tests
bind into the container. Each test run builds the image from the current
`Containerfile` and evaluates
the base profile against the working tree, so neither a stale image tag nor a
stale `sandboxLib` pin can hide a change: fixture flakes take `@SANDBOX_LIB@`
substituted with this checkout, and `buildSandbox` is built with
`--no-write-lock-file --override-input sandboxLib path:<checkout>`.

## Development

`nix develop` provides the Rust toolchain and `just`; `nix` and `podman` come
from the host `PATH`, as they do for the launcher itself. `just check`
runs formatting, Clippy (`-D warnings`), and the tests; `just nix-check` runs
the same gates through the flake, and `just nix-build` builds the release
binary.
