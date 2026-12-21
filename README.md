# nwrap

A Rust launcher for running commands inside a small, disposable, rootless
[bubblewrap] sandbox. The sandbox shares the host Nix store and daemon. A
configured base profile provides its runtime, tools, certificates, and default
interactive shell. Project dev shells are opt-in: run `nix develop` explicitly
inside the sandbox when you want one.

[bubblewrap]: https://github.com/containers/bubblewrap

## Build

```sh
nix build            # ./result/bin/nwrap (LTO, stripped)
cargo build          # while working on the code
```

## Base profile

`bwrap` starts with an empty, writable tmpfs as its root, which plays the role
of the old `FROM scratch` image. Everything the sandbox sees is bind-mounted in
by the launcher; nothing is stored in an image and there is no image option.

The base profile is a store path recorded in `config.toml`:

```toml
base = "/nix/store/…-nwrap-sandbox-base"
```

`nwrap` does not build anything. It reads `base` and mounts that directory at
`/run/nwrap/profile`. The profile must contain:

- `bin/` — tools added to `PATH` and mounted at `/run/nwrap/profile/bin`;
- `etc/` — symlinked into the sandbox's `/etc` at start-up (the CA
  certificates live in `etc/ssl/certs`);
- `reserved-env` — optional list of environment variable names that the
  launcher must not let users override, one per line;
- executable `entry` — the sandbox entrypoint, started as sandbox root, runs
  activation, exports the fixed environment, and drops privileges to `exec` the
  payload;
- executable `shell` — the selected interactive shell, used if no command is
  given;

`lib.buildSandbox` creates that profile. It owns the common runtime packages,
CA setup, activation, entrypoint, and shell link. `interactiveShell` accepts a
Nix package and defaults to `pkgs.bashInteractive`; the selected executable is
linked as `$out/shell`. Callers provide only extra `packages`:

```nix
sandboxLib.lib.buildSandbox {
  inherit pkgs;
  interactiveShell = pkgs.zsh; # optional; defaults to Bash
  packages = with pkgs; [
    git direnv ripgrep fd jq curl tree neovim pi-coding-agent
  ];
}
```

`buildSandbox` always adds Bash, Nix, coreutils, findutils, GNU grep/sed, and
`cacert`. The generated `reserved-env` names the fixed runtime variables
(`PATH`, `NWRAP_UID`, `NWRAP_GID`, `NWRAP_USER`, `HOME`, `NIX_REMOTE`,
`NIX_CONFIG`, `SSL_CERT_FILE`, `NIX_SSL_CERT_FILE`,
`NODE_EXTRA_CA_CERTS`, `TMPDIR`), so `nwrap` rejects attempts to override them.

A package may carry an `activation` attribute pointing at a script. The activation
phase runs these scripts in package-name order as sandbox root before the payload.
It has a fixed environment (`PATH` from the profile, `HOME=/root`) and zero
capabilities, sees nothing of the configured environment, and writes its output to
stderr.

## Home Manager module

The flake exposes a Home Manager module (`homeManagerModules.default`) that
builds the base profile, installs `nwrap`, and writes
`~/.config/nwrap/config.toml`:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nwrap.url = "path:/path/to/docker-with-nix-sandbox";
  };

  outputs = { nixpkgs, home-manager, nwrap, ... }:
    home-manager.lib.homeManagerConfiguration {
      pkgs = import nixpkgs { system = "x86_64-linux"; };
      modules = [
        nwrap.homeManagerModules.default
        ({ config, pkgs, ... }: {
          programs.nwrap = {
            enable = true;
            interactiveShell = pkgs.zsh;
            packages = with pkgs; [
              git direnv ripgrep fd jq curl tree neovim pi-coding-agent
            ];
            mounts = [
              "${config.home.homeDirectory}/.pi:${config.home.homeDirectory}/.pi"
              "/srv/cache:/cache:ro"
            ];
            env = {
              EDITOR = "nvim";
            };
          };
        })
      ];
    };
```

`programs.nwrap` options:

| Option | Meaning |
|---|---|
| `enable` | Install `nwrap` and write the config file |
| `package` | The `nwrap` package from this flake (can be overridden) |
| `packages` | Extra packages added to the base profile |
| `interactiveShell` | Shell used when no command is given (default: Bash) |
| `mounts` | Bind mount specs in `HOST:CONTAINER[:ro\|rw]` form |
| `env` | Environment variables set inside the sandbox |

The generated config file is a store derivation whose text contains the base
profile path, so the Home Manager generation keeps the profile in its closure
and garbage collection cannot remove it. A hand-written `config.toml` can point
at any profile path you keep alive yourself.

## Runtime

- The current directory is mounted read-write at `/workspace` and used as the
  working directory. If it is strictly below the host `$HOME`, it is mounted at
  the same path and that path is used as the working directory instead.
- `/nix/store` and `/nix/var/nix/daemon-socket` are mounted read-only. The base
  profile provides `nix` on `PATH`, with `NIX_REMOTE=daemon`; the launcher checks
  that the daemon socket is reachable.
- The sandbox uses the host `$HOME` path for its `$HOME` and passwd entry, with
  the invoking user's name, uid, and gid. A fresh host temporary directory is
  mounted at that path and deleted after every run.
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
  values first, then the base values. Names owned by the base profile are
  rejected before the run.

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
| `/workspace` or the host path when below `$HOME` | current host directory | rw | launcher |
| `/nix/store` | host store | ro | launcher |
| `/nix/var/nix/daemon-socket` | host daemon socket | ro | launcher |
| host `$HOME` path | fresh host temporary directory | rw | launcher |
| `/run/nwrap/profile` | base profile | ro | launcher |
| `/bin`, `/usr/bin` | empty directories | — | launcher |
| `/etc` | tmpfs, filled by activation | rw | launcher |
| `/bin/sh`, `/usr/bin/env` | links to `/run/nwrap/profile/bin/{sh,env}` | — | launcher |
| `/etc/hosts`, `/etc/resolv.conf` | host files, when they exist | ro | launcher |
| user mounts | host file or directory (rw/ro) | rw/ro | config, `--mount` |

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

# Per-run mounts and environment values
nwrap --mount "$HOME/.pi" --mount '/tmp/cache:/cache:ro' \
  --env EDITOR=vim -- env
```

| Option | Meaning |
|---|---|
| `-m`, `--mount <SPEC>` | Extra bind mount, repeatable: `HOST:CONTAINER[:ro\|rw]`, or `CONTAINER[:ro\|rw]` to mount the same host path at the same location |
| `-e`, `--env <KEY=VALUE>` | Extra environment value, repeatable; names must be valid shell identifiers, and names reserved by the base profile are rejected |
| `--config <PATH>` | Use this TOML file instead of `$XDG_CONFIG_HOME/nwrap/config.toml` |
| `-- <COMMAND>...` | Command to run in the sandbox (default: the base shell) |

On the command line, a mount host may be relative; it is resolved against the
working directory. In config files hosts must be absolute. Container paths are
always absolute and may not contain `:`. A single-path spec (`CONTAINER[:ro|rw]`)
mounts the host path at the same location, so `--mount /tmp/cache` is equivalent
to `--mount /tmp/cache:/tmp/cache` and `--mount /tmp/cache:ro` mounts it
read-only. `~` is never expanded by the launcher: it is a shell feature, so write
`"$HOME/..."` or let the shell expand an unquoted `~`. Every mount source must
already exist on the host; `nwrap` never creates files or directories outside
its disposable home. Missing mount-point destinations inside the disposable home
are created as the invoking user (so nested destinations such as
`/home/<user>/.cache/tool` work); nesting inside a real host mount requires the
target path to already exist with the same type (directory or file).
Activation packages are also merged into the profile, so their `bin/` and `etc/`
entries become part of the sandbox.

## Configuration

The launcher reads `$XDG_CONFIG_HOME/nwrap/config.toml` (default
`~/.config/nwrap/config.toml`). The file must exist; a missing file is an
error. `--config` uses a different file instead. `--mount` and `--env` are
applied after the config file: mounts append and environment values override.

```toml
# All three keys are optional except base.
base = "/nix/store/…-nwrap-sandbox-base"
mounts = [
  "/home/<user>/.pi:/home/<user>/.pi",
  "/srv/cache:/cache:ro",
]

[env]
EDITOR = "nvim"
```

`base` must be an absolute path. Unknown keys, non-string values, and malformed
mount specs are errors, not warnings. There is no project-local config: the
config comes from Home Manager, a manual `config.toml`, or `--config`.

## Exit status

| Code | Meaning |
|---|---|
| `0` | Command (or shell) exited successfully |
| `1` | Usage, config, mount, or I/O error; missing `newuidmap`/`newgidmap` or subordinate IDs |
| `2` | Nix daemon socket missing or not running |
| `66` | Activation failed |
| other | The exit status of the command, or `128 + signal` |

## Sandbox identity database

The sandbox has no NSS configuration of its own. Activation writes
`/etc/passwd` and `/etc/group` describing root and the invoking user (same uid
and gid as on the host, home set to the host `$HOME`), so `id`, `getent`, and tools that
look up the current user work. There is no `/etc/gitconfig`: set
`user.email`/`user.name` in the repository config or in the disposable home.

## Caveats

The launcher needs privileged `newuidmap` and `newgidmap` helpers — setuid root,
or carrying `cap_setuid`/`cap_setgid` file capabilities as Determinate Nix ships
them — plus a subordinate ID range for the invoking user in `/etc/subuid` and
`/etc/subgid`. The user namespace maps uid 0 to the first subordinate ID, so one
ID is enough; a typical `user:100000:65536` entry works. `bwrap`, `unshare`, and
`setpriv` come from the base profile, not from the host `PATH`.

If you manage `config.toml` by hand, keep the base profile path alive yourself
(for example with a GC root). With the Home Manager module this is automatic:
the generated config derivation retains the profile.

## Tests

```sh
just test              # unit tests + the fast launcher tests
just test-integration  # the end-to-end sandbox tests
```

Unit tests cover mount/config/env parsing, mount destination checks, config
resolution, and the bwrap argv. `tests/integration.rs` adds a fast process-level test
(strict config) plus end-to-end tests: daemon access, the
base profile's tools and shell, user-owned files, argument and exit-status
fidelity, `--mount` (read-write and read-only), `--env`, config discovery and
`--config`, reserved environment rejection, home cleanup, activation running as
sandbox root before the payload, and building the fixture profile through
`lib.buildSandbox`.

The end-to-end tests are `#[ignore]`d and print a `SKIP:` line unless the host
has `bwrap`, privileged `newuidmap`/`newgidmap` with a subordinate ID range, a
store-based `nix` with a running daemon, and `x86_64`.
Fixtures live in `tests/fixtures` (see its `README.md`): `home/` is a mocked
`$HOME` holding a user `config.toml`, `build-sandbox/` is a flake calling
`lib.buildSandbox`, and `mount/` is a directory the mount tests bind into the
sandbox. Each test run evaluates the base profile against the working tree, so a
stale `sandboxLib` pin cannot hide a change: fixture flakes take `@SANDBOX_LIB@`
substituted with this checkout, and `buildSandbox` is built with
`--no-write-lock-file --override-input sandboxLib path:<checkout>`.

## Development

`nix develop` provides the Rust toolchain, `bwrap`, and `just`; `nix` comes
from the host `PATH`, as it does for the launcher itself. `just check`
runs formatting, Clippy (`-D warnings`), and the tests; `just nix-check` runs
the same gates through the flake, and `just nix-build` builds the release
binary.
