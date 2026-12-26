# nwrap

Run coding agents and untrusted commands inside a fast, disposable Linux
sandbox — with your project directory mounted read-write and your host Nix
store and daemon ready to use.

## Why nwrap?

Running AI coding agents or unfamiliar project tooling usually forces an
awkward choice between running unsandboxed on your host or stuffing Nix into a
Docker/Podman container or VM. `nwrap` sits in the middle: it isolates the
process with rootless [bubblewrap], while sharing your host's Nix store and
daemon directly.

**Why share the host Nix store instead of running Nix in a container/VM?**

- **Instant startup**: no container image, VM boot, or filesystem copy — `nwrap`
  starts in milliseconds.
- **Zero duplicate store**: everything already in `/nix/store` (toolchains,
  compilers, `nix develop` dev shells) is available immediately, read-only.
- **Persistent build cache**: derivations fetched or built by an agent inside
  the sandbox go through the host Nix daemon and stay in your host store after
  the sandbox exits, rather than vanishing with a throwaway container.
- **Familiar workspace ergonomics**: files written in the current directory
  belong to your host user, your project keeps its real path when inside
  `$HOME` (so tools like `direnv` keep working), and `$HOME` is a fresh
  disposable directory deleted on exit.

**Trade-offs vs. full container/VM isolation:**

- **Not a VM**: shares the host kernel (same threat model as rootless Linux
  namespaces / bubblewrap) and shares host networking.
- **Shared Nix daemon**: commands inside the sandbox can ask the host Nix
  daemon to build or fetch derivations into `/nix/store` and can read any
  world-readable path already in `/nix/store` (don't store secrets in the Nix
  store).
- **Goal is blast-radius containment, not running hostile malware**: it keeps
  your real `$HOME`, SSH keys, credentials, and other projects out of reach
  while keeping the Nix workflow frictionless.

[bubblewrap]: https://github.com/containers/bubblewrap

## Requirements

- **Linux (`x86_64-linux`)** with a running multi-user Nix daemon
  (`/nix/var/nix/daemon-socket`).
- **Unprivileged user namespaces with subordinate UID/GID ranges**
  (`newuidmap`/`newgidmap` helpers and entries for your user in `/etc/subuid`
  and `/etc/subgid`).

On **NixOS**, both are enabled by default for every normal user
(`users.users.<name>.isNormalUser = true` sets `autoSubUidGidRange = true`, and
`programs.shadow` provides the privileged `newuidmap`/`newgidmap` wrappers).

You can verify a host satisfies the requirements with:

```sh
test -S /nix/var/nix/daemon-socket/socket && echo "nix daemon ok"
which newuidmap newgidmap
grep "^$USER:" /etc/subuid /etc/subgid
```

## Setup (Home Manager)

Add this flake to your inputs and enable `programs.nwrap`. The Home Manager
module builds your base sandbox profile, installs `nwrap`, writes its config,
and keeps the base profile rooted against Nix garbage collection.

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    home-manager.url = "github:nix-community/home-manager";
    nwrap.url = "github:NotLebedev/nwrap";
  };

  outputs = { nixpkgs, home-manager, nwrap, ... }:
    home-manager.lib.homeManagerConfiguration {
      pkgs = import nixpkgs { system = "x86_64-linux"; };
      modules = [
        nwrap.homeManagerModules.default
        ({ config, pkgs, ... }: {
          programs.nwrap = {
            enable = true;
            interactiveShell = pkgs.zsh; # optional; defaults to pkgs.bashInteractive
            packages = with pkgs; [
              git
              direnv
              ripgrep
              fd
              jq
              neovim
            ];
            mounts = [
              # Same path on host and in sandbox (rw by default)
              "${config.home.homeDirectory}/.pi"
              # Custom target path, read-only
              "/srv/cache:/cache:ro"
            ];
            env = {
              EDITOR = "nvim";
            };
          };
        })
      ];
    };
}
```

## Usage

Run `nwrap` from inside your project directory:

```sh
# Start the configured interactive shell
nwrap

# Run a command directly (arguments and exit code are preserved)
nwrap -- git status
nwrap -- sh -c 'echo "hello from sandbox"'

# Enter the project's Nix devShell explicitly
nwrap -- nix develop --command sh -c 'cargo test'

# Add per-run mounts and environment variables
nwrap -m "$HOME/.pi" -m /tmp/cache:/cache:ro -e EDITOR=vim -- env
```

### CLI flags

| Flag | Description |
|---|---|
| `-m`, `--mount <SPEC>` | Extra bind mount (repeatable). Forms: `HOST:CONTAINER[:ro\|rw]` or `CONTAINER[:ro\|rw]` (same path on host and in sandbox). Default mode is `rw`. |
| `-e`, `--env <KEY=VALUE>` | Extra environment variable (repeatable). Overrides configured values; names reserved by the base profile are rejected. |
| `--containers` | Enable rootless container runtime support for this run (overrides `containers` in config; helper/shim binaries, filtered subordinate IDs, and container mounts). |
| `--no-containers` | Disable rootless container runtime support for this run (overrides `containers` in config). |
| `--config <PATH>` | Alternate config file path (overrides the Home Manager-managed config). |
| `-- <COMMAND>...` | Command to run (defaults to `interactiveShell`). |

### Home Manager options

| Option | Type | Default | Description |
|---|---|---|---|
| `programs.nwrap.enable` | bool | `false` | Enable `nwrap` and generate its config. |
| `programs.nwrap.packages` | list of packages | `[ ]` | Extra packages installed into the sandbox base profile (may include `activation` scripts). |
| `programs.nwrap.interactiveShell` | package | `pkgs.bashInteractive` | Shell started when `nwrap` is invoked without a command. |
| `programs.nwrap.mounts` | list of strings | `[ ]` | Default bind mounts applied on every run (before CLI `--mount` flags). |
| `programs.nwrap.containers` | bool | `false` | Enable rootless container runtime support by default. CLI `--containers`/`--no-containers` overrides. |
| `programs.nwrap.env` | attrset of strings | `{ }` | Default environment variables set inside the sandbox (CLI `--env` overrides). |
| `programs.nwrap.package` | package | `nwrap` | Override the `nwrap` binary package. |

See [docs/configuration.md](docs/configuration.md) for mount rules, custom
package activation scripts, reserved environment variables, exit codes, and
standalone (non-Home Manager) usage.

### Rootless containers (optional)

Container runtime support is disabled by default. Enable it in config with
`"containers": true` (Home Manager: `programs.nwrap.containers = true;`) or per
run with `--containers`; `--no-containers` overrides a config-enabled setting.
If both CLI flags are passed, the last one wins.

Add `pkgs.podman` to the sandbox packages. The built-in profile supplies the
container image policy and common image aliases, so no host config mount is needed.

```sh
nwrap --containers -- podman run --rm alpine id
```

When disabled, Podman/other nested runtimes are unsupported and `nwrap` adds
no container-specific mounts, helper binaries, shims, or subordinate-ID files.
When enabled, `nwrap` provides rootless Podman support without mounting the
host Podman socket: a nested user-namespace broker translates the invoking
user's subordinate IDs, and the sandbox gains the runtime mounts container
tools need. See [docs/containers.md](docs/containers.md) for Podman
configuration, storage persistence, networking, architecture, and isolation
trade-offs.

## How it works (overview)

- **Empty tmpfs root**: `bwrap` starts from a fresh tmpfs `/` with `/proc`,
  `/dev`, `/tmp`, `/etc` (with host `/etc/hosts` and `/etc/resolv.conf` plus CA
  certs from the profile), and `/run/nwrap/profile`.
- **Workspace & disposable home**: your current directory is bind-mounted
  read-write (at its real path if strictly inside `$HOME`, otherwise at
  `/workspace`). `$HOME` is backed by a fresh temporary directory deleted when
  `nwrap` exits.
- **Shared Nix**: `/nix/store` and `/nix/var/nix/daemon-socket` are mounted
  read-only and `NIX_REMOTE=daemon` is set. Base tools live in
  `/run/nwrap/profile/bin` (with `/bin/sh` and `/usr/bin/env` symlinks).
- **Optional containers**: when container support is enabled (config
  `"containers": true` or `--containers`), a separate helper binary
  (`nwrap-helper`) starts a namespace broker and a separate shim
  (`nwrap-shim`) is exposed as `newuidmap`/`newgidmap`, allowing rootless
  Podman inside the sandbox. See [docs/containers.md](docs/containers.md).
- **Isolation**: runs in separate user, PID, IPC, UTS, and cgroup namespaces
  with networking shared. A brief capability-free activation step sets up
  `/etc/passwd`, `/etc/group`, and any package activation scripts as sandbox
  root before dropping to your host UID/GID with no capabilities.

See [docs/architecture.md](docs/architecture.md) for the full filesystem layout,
base profile contract, activation details, and development/testing guide, and
[docs/containers.md](docs/containers.md) for the container-support design.
