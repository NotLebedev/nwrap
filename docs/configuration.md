# Configuration Guide

This guide covers mount rules, custom package activation scripts, environment
variable handling, exit codes, and standalone (non-Home Manager) usage.

## Requirements

- **Linux (`x86_64-linux`)** with the `dev.tty.legacy_tiocsti` sysctl present
  and set to `0`. The control was added in Linux 6.2; a backport works too.
  The setting disables legacy terminal input injection, not all terminal
  interactions.
  Directory handoff requires `openat2` (Linux 5.6); `:ro+w` also needs mount
  IDs from `statx` (Linux 5.8). These calls must be allowed by the host.
- **Working Linux namespaces**: user, mount, PID, IPC, and UTS. `unshare` and
  Bubblewrap verify these during startup. The user namespace needs subordinate
  UID/GID mappings and privileged `newuidmap` and `newgidmap` helpers (typically
  `/etc/subuid` and `/etc/subgid`).
- **A running multi-user Nix daemon** at `/nix/var/nix/daemon-socket/socket`.
  The daemon must report `trusted: false` when queried as the sandboxed user.
  If it trusts the user, check `trusted-users` for the user and any matching
  group. If nwrap cannot verify trust, it will not start the command.
  See the [Nix documentation on `trusted-users`](https://nix.dev/manual/nix/stable/command-ref/conf-file.html#conf-trusted-users).

On **NixOS**, normal users get subordinate IDs by default
(`users.users.<name>.isNormalUser = true` enables `autoSubUidGidRange`), and
`programs.shadow` provides the privileged mapping helpers. You can check the
basic host setup with:

```sh
cat /proc/sys/dev/tty/legacy_tiocsti # must print 0
test -S /nix/var/nix/daemon-socket/socket && echo "Nix daemon socket found"
command -v newuidmap newgidmap
grep "^$USER:" /etc/subuid /etc/subgid
```

These are quick checks; nwrap verifies real namespace setup and queries Nix
from inside the sandbox on every launch.

## Home Manager configuration

All common settings live under `programs.nwrap` when using
`nwrap.homeManagerModules.default`:

```nix
programs.nwrap = {
  enable = true;
  interactiveShell = pkgs.nushell;
  packages = with pkgs; [
    git
    direnv
    ripgrep
    fd
    jq
    curl
    helix
  ];
  trustedDirectories = [ "${config.home.homeDirectory}/src/*" ];
  mounts = [
    "${config.home.homeDirectory}/.pi"
    "${config.xdg.configHome}/helix"
    "${config.xdg.dataHome}/direnv"
  ];
  env = {
    EDITOR = "hx";
  };
};
```

## Automatic workspace mount

`nwrap` mounts your current directory read-write. It only starts if the
resolved path matches a pattern in `programs.nwrap.trustedDirectories` (JSON:
`trusted_directories`), or you pass `--allow-untrusted-workspace`. An empty or
missing list means you need the flag every time.

| Pattern | Where you can run `nwrap` |
| --- | --- |
| `/home/alice/src/demo` | Only in `demo` itself. |
| `/home/alice/src/*` | In a direct child of `src`, such as `src/demo`, but not in `src/demo/subdir`. |
| `/home/alice/src/**` | At any depth below `src`, including `src/demo/subdir`. |

Neither wildcard example allows starting in `src` itself. To allow that too,
add `/home/alice/src` as a separate entry.

Patterns must be absolute and are case-sensitive. If you enter a directory
through a symlink, nwrap matches the real path. JSON does not expand `~` or
environment variables. Invalid patterns are config errors; see the
[glob syntax reference](https://docs.rs/glob/latest/glob/struct.Pattern.html).

The patterns control where you can start nwrap, not which files it shares.
Starting in `src/demo` shares the whole `demo` directory, including its
subdirectories. Keep the list limited to directories you intend to share.

For a one-off run, use `nwrap --allow-untrusted-workspace -- <command>`.
This does not change your config or skip host checks. Explicit mounts are not
checked against this list.

If the workspace is a subdirectory of `$HOME`, nwrap mounts it at its original
path. This lets `direnv` reuse its allowlist if you explicitly mount
`${config.xdg.dataHome}/direnv`.

## Bind mount rules

Mount specs are accepted in both `programs.nwrap.mounts` and `-m`/`--mount`:

- `HOST:CONTAINER` — bind `HOST` at `CONTAINER` read-write.
- `HOST:CONTAINER:ro` / `HOST:CONTAINER:rw` — bind with explicit mode.
- `HOST:CONTAINER:ro+w` — show a host directory through a temporary writable
  overlay. Creates, edits, and deletions are discarded when the sandbox exits.
- `CONTAINER[:ro|rw|ro+w]` — shorthand where host and container paths are identical.

For example, `nwrap -m "$HOME/.pi:ro+w" -- pi` lets Pi update its files without
persisting those changes to the host. This requires a kernel with rootless
OverlayFS support and a base profile built with `lib.buildSandbox`. The source
must be a readable, searchable directory; the sandbox user owns the overlay
root (mode `0700`), but normal permissions still apply to entries from the source.
A separate read-write mount of the same host files remains read-write.
Keep the source path and permissions stable during startup: as with bind mounts,
the host check and Bubblewrap's open are separate operations.

Rules and constraints:

- **Host paths**: configured mounts (`programs.nwrap.mounts`) must use absolute
  host paths. CLI `-m`/`--mount` host paths may be relative to the current
  directory.
- **Container paths**: always absolute, and cannot contain `:` or `..`.
- **Reserved destinations**: mounts may not overlap `/nix/store`,
  `/nix/var/nix/daemon-socket`, or `/run/nwrap/profile`, including their parent
  directories and paths beneath them. Container mode also reserves `/proc`,
  `/run/nwrap`, `/etc/subuid`, and `/etc/subgid`.
- **No tilde expansion**: `nwrap` does not expand `~` — use
  `"${config.home.homeDirectory}/..."` in Nix or `"$HOME/..."` in the shell.
- **Sources must exist**: every host source path must already exist before
  launching.
- **Mount-point creation**:
    - In the sandbox's private filesystem (including the default `$HOME`),
      missing parent directories and mount points are created automatically.
    - Inside an earlier host-backed mount (for example, in the workspace), the
      destination must already exist and match the source type (file or
      directory). The path from the earlier mount to that destination may not
      cross a symlink. Don't rename or replace those targets during startup.
      For an earlier `:ro+w` mount, nested destinations may not cross a host
      submount: OverlayFS does not include those submounts in the view.
- **Order**: configured mounts are applied in order, followed by CLI `--mount`
  flags.

## Containers inside the sandbox

Rootless container runtime support (Podman) is controlled by the `containers`
option (`"containers": true` in the JSON config or `programs.nwrap.containers = true` in
Home Manager). `--containers` and `--no-containers` override the configured
value for one run; if both flags are passed, the last one wins. See
[containers.md](containers.md) for Podman configuration, storage persistence,
networking, the nested user-namespace helper architecture, and isolation
trade-offs.

## Custom activation scripts

When the sandbox starts, `nwrap` runs an activation step as sandbox root (with
all Linux capabilities dropped and `no-new-privs` set) before switching to your
host UID/GID. This step owns the tmpfs root, so it can populate `/etc`, `/run`,
or other tmpfs paths that your unprivileged payload can then read.

Any package in `programs.nwrap.packages` (or `lib.buildSandbox`'s `packages`)
can attach an executable script via an `activation` attribute:

```nix
let
  myEtcPackage =
    (pkgs.runCommand "nwrap-custom-etc" { } ''
      mkdir -p "$out"
    '')
    // {
      activation = pkgs.writeShellScript "nwrap-custom-etc-activate" ''
        set -eu
        cat > /etc/gitconfig <<'EOF'
        [safe]
          directory = *
        EOF
      '';
    };
in
{
  programs.nwrap.packages = [
    pkgs.git
    myEtcPackage
  ];
}
```

You can also ship static files under `$out/etc/` in a package without writing an
activation script at all: anything in the profile's `/etc/` directory is
automatically symlinked into `/etc/` during activation (without overwriting
host-mounted files such as `/etc/hosts` and `/etc/resolv.conf`).

**Activation script details:**

- **Validation**: `lib.buildSandbox` verifies at build time that every
  `package.activation` is an executable regular file.
- **Ordering**: scripts run in ascending `package.name` order, after profile
  `/etc/*` symlinks and `/etc/passwd`/`/etc/group` are created.
- **Environment**: scripts run with a clean environment (`PATH=/run/nwrap/profile/bin`,
  `HOME=/root`) plus `NWRAP_UID`, `NWRAP_GID`, `NWRAP_USER`, and `NWRAP_HOME`
  describing the invoking user and their sandbox home.
- **Output & failure**: stdout is redirected to stderr; a non-zero exit aborts
  sandbox startup with exit code `66`.
- **Permissions**: scripts run as container UID 0 with zero capabilities, so
  they can write to the tmpfs root (`/etc`, `/run`, etc.) but cannot bypass
  normal file permissions on host bind mounts.

## Environment variables

Inside the sandbox, the host environment is cleared (`bwrap --clearenv`) and
rebuilt from:

1. `TERM` from the host, only when both stdin and stdout are terminals.
2. Variables from `programs.nwrap.env`.
3. Variables from CLI `-e`/`--env KEY=VALUE` (overrides configured values).
4. Fixed variables set by `nwrap-enter` before the daemon check and payload.

Config and `--env` are trusted launcher input. Their variables intentionally
reach the trusted profile `enter` executable before it drops namespace-root
privileges, so custom entry scripts can receive settings this way. Package
activation scripts are separate and run with the clean environment described
above.

`nwrap` rejects attempts to set the following names via config or `--env`
before launch.

- `PATH`, `HOME`, `TMPDIR`
- `NWRAP_UID`, `NWRAP_GID`, `NWRAP_USER`
- `NIX_REMOTE`, `NIX_DAEMON_SOCKET_PATH`, `NIX_CONFIG`
- `__NIXOS_SET_ENVIRONMENT_DONE`, `__NIX_DARWIN_SET_ENVIRONMENT_DONE`,
  `__HM_SESS_VARS_SOURCED`

The sandbox `PATH` is `/run/nwrap/profile/bin`. When container support is
enabled (config `"containers": true` or `--containers`), it is
`/run/nwrap/bin:/run/nwrap/profile/bin`; the first directory contains the
`newuidmap`/`newgidmap` helper shims.

### CA certificates

`lib.buildSandbox` uses the profile's `pkgs.cacert`, not the host trust store.
Activation exposes the bundle at `/etc/ssl/certs/ca-certificates.crt`, with
aliases at `/etc/ssl/certs/ca-bundle.crt` and `/etc/pki/tls/certs/ca-bundle.crt`,
and the p11-kit trust source at `/etc/ssl/trust-source`. These paths are
available before package hooks run.

`SSL_CERT_FILE`, `NIX_SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS` are unset by
default. You can set them through `env` or `--env` if an application needs a
custom bundle. Use a path accessible inside the sandbox.

## Exit codes

| Code  | Meaning                                                           |
| ----- | ----------------------------------------------------------------- |
| `0`   | Command exited cleanly                                            |
| `1`   | Usage, config, workspace, mount, user-namespace, or I/O error      |
| `2`   | Host preflight or Nix daemon trust check refused to launch         |
| `66`  | Sandbox activation script failed                                  |
| other | Exit status of the command (`128 + signal` if killed by a signal) |

## Standalone setup (without Home Manager)

If you don't use Home Manager, build `nwrap` (`nix build`) and a base profile
with `lib.buildSandbox`:

```nix
nwrap.lib.buildSandbox {
  inherit pkgs;
  interactiveShell = pkgs.zsh; # optional; defaults to pkgs.bashInteractive
  packages = with pkgs; [ git direnv ripgrep fd jq ];
}
```

If you upgrade `nwrap`, rebuild the profile with the matching `lib.buildSandbox`.
Older profiles without `enter` and `check-nix-and-exec` are rejected before launch.

Keep a GC root for the built profile, then create
`$XDG_CONFIG_HOME/nwrap/config.json` (default `~/.config/nwrap/config.json`) or
pass `--config <PATH>`:

```json
{
  "base": "/nix/store/…-nwrap-sandbox-base",
  "containers": false,
  "trusted_directories": ["/home/alice/src/*"],
  "mounts": [
    "/home/alice/.pi",
    "/srv/cache:/cache:ro"
  ],
  "env": {
    "EDITOR": "nvim"
  }
}
```

The JSON file must exist and is parsed strictly (unknown keys are rejected).
There is no project-local config file.
