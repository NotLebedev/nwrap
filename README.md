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

- `bin/` — tools added to `PATH` and mounted at `/run/nwrap/profile/bin`;
- `etc/` — symlinked into the sandbox's `/etc` at start-up (the CA
  certificates live in `etc/ssl/certs`);
- executable `entry` — the sandbox entrypoint, started as sandbox root;
- executable `enter` — exports the configured environment and `exec`s the
  payload as the invoking user;
- executable `shell` — the selected interactive shell, used if no command is
  given;
- `share/nwrap/activate/<name>` — activation scripts contributed by packages
  that declare an `activation` attribute; they run as sandbox root without
  capabilities, before the payload.

This repository exposes `lib.buildSandbox` for creating that profile. It owns
the common runtime packages, CA setup, activation, entrypoint, and shell link.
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

A package may carry an `activation` attribute pointing at a script. It is linked
into the profile's `share/nwrap/activate/`; the entrypoint runs it as sandbox
root before the payload. Activation runs with a fixed environment (`PATH` from
  the profile, `HOME=/root`) and zero capabilities, sees nothing of the
  configured environment, and writes its output to stderr.

## Runtime

- The current directory is mounted read-write at `/workspace` and used as the
  working directory.
- `/nix/store` and `/nix/var/nix/daemon-socket` are mounted read-only. The
  host's store-provided `nix` is on `PATH`, with `NIX_REMOTE=daemon`.
- A fresh host temporary directory is mounted as `/home/nixdev`. The disposable
  home is deleted after every run.
- `unshare` enters a user namespace in which the launcher is root: uid 0 maps
  to the first subordinate ID from `/etc/subuid`, and the invoking user is
  mapped back to its own uid. This needs the privileged `newuidmap` and
  `newgidmap` helpers and a subordinate ID range; without them the launcher
  exits with status 1.
- `entry` starts as sandbox root, links the profile's `etc/` entries into
  `/etc`, writes `/etc/passwd` and `/etc/group` for the two identities that
  exist in the namespace, runs activation scripts, then drops to the invoking
  user: files written to the project belong to the host user and the payload
  has no capabilities. An activation failure exits with status 66.
- `--unshare-pid` and `--die-with-parent` give the payload its own process
  namespace and stop it when the launcher dies; `--unshare-ipc`, `--unshare-uts`,
  and `--unshare-cgroup-try` hide the host IPC namespace, hostname, and cgroup
  view. Networking stays shared.
- The entrypoint runs once, then `exec`s the requested command (or the selected
  shell) to preserve arguments, signals, and exit status.
- `TERM` is forwarded only when both stdin and stdout are terminals; the
  launcher survives Ctrl-C to clean up afterwards.
- The environment is cleared with `--clearenv` and rebuilt: config and `--env`
  values first, then the base values, so mounts, config, and `--env` cannot
  repoint `TMPDIR`, the CA bundle, `HOME`, `PATH`, or the nix daemon settings.

### What is mounted

The sandbox root is a new tmpfs; every other path is assembled from the host or
the base profile. The `entry` script starts as sandbox root: it links the
profile's `etc/` entries into the tmpfs `/etc`, runs activation scripts, then
switches to the invoking user and `exec`s the payload.

| Path | Source | Access | Decided by |
|---|---|---|---|
| `/` | new empty tmpfs | rw | launcher |
| `/proc` | procfs | — | launcher |
| `/dev` | devtmpfs, includes `/dev/shm` | — | launcher |
| `/tmp` | directory in the root tmpfs, mode 1777 | rw | launcher |
| `/workspace` | current host directory | rw | launcher |
| `/nix/store` | host store | ro | launcher |
| `/nix/var/nix/daemon-socket` | host daemon socket | ro | launcher |
| `/home/nixdev` | fresh host temporary directory | rw | launcher |
| `/run/nwrap/profile` | base profile | ro | launcher |
| `/bin`, `/usr/bin` | empty directories | — | launcher |
| `/etc` | tmpfs, filled by activation | rw | launcher |
| `/bin/sh`, `/usr/bin/env` | links to `/run/nwrap/profile/bin/{sh,env}` | — | launcher |
| `/etc/hosts`, `/etc/resolv.conf` | host files, when they exist | ro | launcher |
| anonymous volume | empty directory, mode 1777 | rw | config, `--mount` |
| user mounts | host directory (rw/ro), or an empty directory (rw) | rw/ro | config, `--mount` |

Unlike an FHS system, the sandbox does not spread packages over `/bin` and
`/usr/bin`. The base profile's tools live at `/run/nwrap/profile/bin`, the
analogue of NixOS's `/run/current-system/sw/bin`, and that path is what `PATH`
contains alongside the store-provided `nix`. `/bin` and `/usr/bin` exist but
hold only the two compatibility links NixOS itself provides — `/bin/sh` and
`/usr/bin/env` — so `#!/bin/sh` and `#!/usr/bin/env` shebangs work.
`#!/bin/bash` does not; that path does not exist on NixOS either. Nix store
paths are hashed and cannot be merged into a single system directory; the
profile is the place where tools are collected, and FHS layouts are left to
`buildFHSEnv`-style environments.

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
| `--env <KEY=VALUE>` | Extra environment value, repeatable; names must be valid shell identifiers, and launcher-owned variables (`PATH`, `HOME`, `NWRAP_*`) are rejected |
| `--config <PATH>` | Use this TOML file instead of the discovered ones |
| `--no-config` | Ignore user and project config; the fixed base still loads |
| `-- <COMMAND>...` | Command to run in the sandbox (default: the base shell) |

On the command line, a mount host may be relative; it is resolved against the
working directory. In config files hosts must be absolute. Container paths are
always absolute, a container path may not contain `:`, and an anonymous volume
needs an absolute container path. `~` is never expanded by the launcher: it is
a shell feature, so write `"$HOME/..."` or let the shell expand an unquoted
`~`. A missing host path is created by the launcher before the run. Missing
parent directories of a destination are created as the invoking user inside the
mount that backs them, so nested destinations such as
`/home/nixdev/.cache/tool` are usable. An anonymous
volume (`CONTAINER`, optionally `:rw`) is an empty writable directory; `:ro` is
rejected because it would be an empty read-only directory with no purpose.
Activation packages are also merged into the profile, so their `bin/` and `etc/`
entries become part of the sandbox.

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
| `1` | Usage, config, mount, or I/O error; missing `newuidmap`/`newgidmap` or subordinate IDs |
| `2` | Nix daemon socket missing or not running |
| `66` | Activation failed |
| `127` | No `nix` on `PATH`, or it does not resolve into `/nix/store` |
| other | The exit status of the command, or `128 + signal` |

## Sandbox identity database

The sandbox has no NSS configuration of its own. Activation writes
`/etc/passwd` and `/etc/group` describing root and the invoking user (same uid
and gid as on the host, home `/home/nixdev`), so `id`, `getent`, and tools that
look up the current user work. There is no `/etc/gitconfig`: set
`user.email`/`user.name` in the repository config or in the disposable home.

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

The launcher needs privileged `newuidmap` and `newgidmap` helpers — setuid root,
or carrying `cap_setuid`/`cap_setgid` file capabilities as Determinate Nix ships
them — plus a subordinate ID range for the invoking user in `/etc/subuid` and
`/etc/subgid`. The user namespace maps uid 0 to the first subordinate ID, so one
ID is enough; a typical `user:100000:65536` entry works. `bwrap`, `unshare`, and
`setpriv` come from the base profile, not from the host `PATH`.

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
`--no-config`, home cleanup, activation running as sandbox root before the payload,
and `buildSandbox` itself.

The end-to-end tests are `#[ignore]`d and print a `SKIP:` line unless the host
has `bwrap`, privileged `newuidmap`/`newgidmap` with a subordinate ID range, a
store-based `nix` with a running daemon, and `x86_64`.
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

