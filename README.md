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


## Setup (Home Manager)

See the [host requirements](docs/configuration.md#requirements) if startup fails.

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
            trustedDirectories = [ "${config.home.homeDirectory}/src/*" ];
            mounts = [
              # Same path; Pi's changes stay in this sandbox run
              "${config.home.homeDirectory}/.pi:ro+w"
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

Run `nwrap` from inside your project directory. It must match a configured
[`trustedDirectories` pattern](docs/configuration.md#automatic-workspace-mount),
or you can use `--allow-untrusted-workspace` to share it for one run.

```sh
# Start the configured interactive shell
nwrap

# Run a command directly (arguments and exit code are preserved)
nwrap -- git status
nwrap -- sh -c 'echo "hello from sandbox"'

# Enter the project's Nix devShell explicitly
nwrap -- nix develop --command sh -c 'cargo test'

# Add per-run mounts and environment variables
nwrap -m "$HOME/.pi:ro+w" -m /tmp/cache:/cache:ro -e EDITOR=vim -- env
```

### CLI flags

| Flag | Description |
|---|---|
| `--allow-untrusted-workspace` | Mount the resolved working directory read-write for this run even if it is not in the trusted list. |
| `-m`, `--mount <SPEC>` | Extra mount (repeatable). Forms: `HOST:CONTAINER[:ro\|rw\|ro+w]` or `CONTAINER[:ro\|rw\|ro+w]` (same path on host and in sandbox). Default is `rw`; `ro+w` gives a directory a temporary writable overlay. |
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
| `programs.nwrap.trustedDirectories` | list of strings | `[ ]` | Absolute glob patterns allowing the automatic read-write bind of the working directory. |
| `programs.nwrap.mounts` | list of strings | `[ ]` | Default mounts applied on every run (before CLI `--mount` flags). |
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
- **Workspace & disposable home**: the working directory is bind-mounted
  read-write after the trusted-directory check (at its real path if strictly
  inside `$HOME`, otherwise at `/workspace`). `$HOME` keeps its host path but
  starts empty on the sandbox's tmpfs. To keep files there between runs, write
  them to the workspace or to an explicit writable mount.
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
