# nwrap

A Rust launcher for running commands inside a small, disposable, rootless
[bubblewrap] sandbox. The sandbox shares the host Nix store and daemon. A fixed
user tools flake provides its runtime, tools, certificates, and default
interactive shell. Project dev shells are opt-in: run `nix develop` explicitly
inside the sandbox when you want one.

[bubblewrap]: https://github.com/containers/bubblewrap

## Build

```sh
nix build            # ./result/bin/nwrap (LTO, stripped)
cargo build          # while working on the code
```

## Fixed base

`bwrap` starts with an empty, writable tmpfs as its root, which plays the role
of the old `FROM scratch` image. Everything the sandbox sees is bind-mounted in
by the launcher; nothing is stored in an image and there is no image option. At
start-up the launcher builds this host flake:

```text
$XDG_CONFIG_HOME/nwrap/tools#sandboxBase
```

`XDG_CONFIG_HOME` defaults to `~/.config`, so the usual location is
`~/.config/nwrap/tools`.

There are no base-flake, home-directory, or base-environment overrides. The
flake must expose `packages.<system>.sandboxBase` with:

- `bin/` — tools added to `PATH` and mounted at `/run/nwrap/bin`;
- `etc/` — mounted under `/etc` entry by entry (the CA certificates live in
  `etc/ssl/certs`);
- executable `enter` — the sandbox entrypoint;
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
- A fresh host temporary directory is mounted as `/home/nixdev`. The disposable
  home is deleted after every run.
- `--unshare-user` keeps the invoking uid inside, so files written to the
  project belong to the host user.
- `--unshare-pid` and `--die-with-parent` give the payload its own process
  namespace and stop it when the launcher dies. Networking stays shared.
- The entrypoint runs once, then `exec`s the requested command (or the selected
  shell) to preserve arguments, signals, and exit status.
- `TERM` is forwarded only when both stdin and stdout are terminals; the
  launcher survives Ctrl-C to clean up afterwards.
- The environment is cleared with `--clearenv` and rebuilt: config and `--env`
  values first, then the base values, so mounts, config, and `--env` cannot
  repoint `TMPDIR`, the CA bundle, `HOME`, `PATH`, or the nix daemon settings.

### What is mounted

The sandbox root is a new tmpfs; every other path is assembled from the host or
the base profile. The entrypoint only sets environment variables, then `exec`s
the command — it creates no files or symlinks.

| Path | Source | Access | Decided by |
|---|---|---|---|
| `/` | new empty tmpfs | rw | launcher |
| `/proc` | procfs | — | launcher |
| `/dev` | devtmpfs, includes `/dev/shm` | — | launcher |
| `/tmp` | plain directory in the root tmpfs | rw | launcher |
| `/workspace` | current host directory | rw | launcher |
| `/nix/store` | host store | ro | launcher |
| `/nix/var/nix/daemon-socket` | host daemon socket | ro | launcher |
| `/home/nixdev` | fresh host temporary directory | rw | launcher |
| `/run/nwrap/bin` | base profile `bin/` | ro | launcher |
| `/etc/*` | base profile `etc/*`, one bind per entry | ro | launcher |
| `/bin/sh`, `/usr/bin/env` | links to `/run/nwrap/bin/{sh,env}` | — | launcher |
| `/etc/hosts`, `/etc/resolv.conf` | host files, when they exist | ro | launcher |
| user mounts | host directory (rw/ro), or an empty directory (rw) | rw/ro | config, `--mount` |

Unlike an FHS system, the sandbox does not spread packages over `/bin` and
`/usr/bin`. The base profile's tools live at `/run/nwrap/bin`, the analogue of
NixOS's `/run/current-system/sw/bin`, and that path is what `PATH` contains
alongside the store-provided `nix`. The only FHS entries are the two
compatibility links NixOS itself provides — `/bin/sh` and `/usr/bin/env` — so
`#!/bin/sh` and `#!/usr/bin/env` shebangs work. `#!/bin/bash` does not; that
path does not exist on NixOS either. Nix store paths are hashed and cannot be
merged into a single system directory; the profile is the place where tools are
collected, and FHS layouts are left to `buildFHSEnv`-style environments.

## Usage

Run from the project directory you want mounted at `/workspace`. Everything
after `--` is executed directly in the sandbox; with no command the configured
interactive shell starts:

```sh
# Open the configured interactive shell
nwrap

# Run commands directly, preserving arguments
nwrap -- git status
nwrap -- sh -c 'echo "args with spaces survive"'
nwrap -- pi --version

# Opt into this project's devShell explicitly
nwrap -- nix develop --command sh -c 'echo in devShell'

# Project-specific mounts and environment values
nwrap --mount "$HOME/.pi:/home/nixdev/.pi" --mount '/tmp/cache:/cache:ro' \
  --env EDITOR=vim -- env
```

| Option | Meaning |
|---|---|
| `--mount <SPEC>` | Extra bind mount, repeatable: `HOST:CONTAINER[:ro\|rw]`, or `CONTAINER[:rw]` for an anonymous volume |
| `--env <KEY=VALUE>` | Extra environment value, repeatable |
| `--config <PATH>` | Use this TOML file instead of the discovered ones |
| `--no-config` | Ignore user and project config; the fixed base still loads |
| `-- <COMMAND>...` | Command to run in the sandbox (default: the base shell) |

On the command line, a mount host may be relative; it is resolved against the
working directory. In config files hosts must be absolute. Container paths are
always absolute, a container path may not contain `:`, and an anonymous volume
needs an absolute container path. `~` is never expanded by the launcher: it is
a shell feature, so write `"$HOME/..."` or let the shell expand an unquoted
`~`. A missing host path is created by the launcher before the run. An anonymous
volume (`CONTAINER`, optionally `:rw`) is an empty writable directory; `:ro` is
rejected because it would be an empty read-only directory with no purpose.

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

The launcher needs `bwrap` on `PATH`. It is provided by the `flake.nix`
devShell and must be installed alongside the package when the binary is
deployed on its own.

## Tests

```sh
just test              # unit tests + the fast launcher tests
just test-integration  # the end-to-end sandbox tests
```

Unit tests cover mount/config/env parsing, config resolution, the bwrap argv,
and nix discovery. `tests/integration.rs` adds two fast process-level tests
(missing store `nix`, strict config) plus end-to-end tests: daemon access, the
base profile's tools and shell, user-owned files, argument and exit-status
fidelity, `--mount` (read-write and read-only), `--env`, the config sources,
`--no-config`, home cleanup, and `buildSandbox` itself.

The end-to-end tests are `#[ignore]`d and print a `SKIP:` line unless the host
has `bwrap`, a store-based `nix` with a running daemon, and `x86_64`.
Fixtures live in `tests/fixtures` (see its `README.md`): `home/` is a mocked
`$HOME` holding the tools flake and a user `config.toml`, `build-sandbox/` is a
flake calling `lib.buildSandbox`, and `mount/` is a directory the mount tests
bind into the sandbox. Each test run evaluates the base profile against the
working tree, so a stale `sandboxLib` pin cannot hide a change: fixture flakes
take `@SANDBOX_LIB@` substituted with this checkout, and `buildSandbox` is
built with `--no-write-lock-file --override-input sandboxLib path:<checkout>`.

## Development

`nix develop` provides the Rust toolchain, `bwrap`, and `just`; `nix` comes
from the host `PATH`, as it does for the launcher itself. `just check`
runs formatting, Clippy (`-D warnings`), and the tests; `just nix-check` runs
the same gates through the flake, and `just nix-build` builds the release
binary.
