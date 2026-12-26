# Configuration Guide

This guide covers mount rules, custom package activation scripts, environment
variable handling, exit codes, and standalone (non-Home Manager) usage.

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

Because `nwrap` mounts your working directory at its real host path whenever it
is strictly inside `$HOME`, mounting `${config.xdg.dataHome}/direnv` lets
`direnv` preserve its allowlist inside the sandbox without re-approving
projects.

## Bind mount rules

Mount specs are accepted in both `programs.nwrap.mounts` and `-m`/`--mount`:

- `HOST:CONTAINER` — bind `HOST` at `CONTAINER` read-write.
- `HOST:CONTAINER:ro` / `HOST:CONTAINER:rw` — bind with explicit mode.
- `CONTAINER` / `CONTAINER:ro` / `CONTAINER:rw` — shorthand where host and
  container paths are identical.

Rules and constraints:

- **Host paths**: configured mounts (`programs.nwrap.mounts`) must use absolute
  host paths. CLI `-m`/`--mount` host paths may be relative to the current
  directory.
- **Container paths**: always absolute, and cannot contain `:` or `..`.
- **No tilde expansion**: `nwrap` does not expand `~` — use
  `"${config.home.homeDirectory}/..."` in Nix or `"$HOME/..."` in the shell.
- **Sources must exist**: every host source path must already exist before
  launching. `nwrap` never creates files or directories outside its disposable
  home.
- **Mount-point creation**:
    - Inside the disposable `$HOME`, missing parent directories and mount-point
      stubs (empty file or directory matching the source type) are created
      automatically.
    - Inside another host bind mount (for example, nesting a mount inside your
      project directory), `nwrap` refuses to modify the host tree — the target
      path must already exist with the same type (file or directory).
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
  `HOME=/root`) plus `NWRAP_UID`, `NWRAP_GID`, and `NWRAP_USER` describing the
  invoking user.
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
4. Fixed variables exported by the base profile during entry.

Setting any variable listed in the base profile's `reserved-env` file via config
or `--env` is rejected before launch. For profiles built with
`lib.buildSandbox`, the reserved names are:

- `PATH`, `HOME`, `TMPDIR`
- `NWRAP_UID`, `NWRAP_GID`, `NWRAP_USER`
- `NIX_REMOTE`, `NIX_CONFIG`
- `SSL_CERT_FILE`, `NIX_SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`
- `__NIXOS_SET_ENVIRONMENT_DONE`, `__NIX_DARWIN_SET_ENVIRONMENT_DONE`,
  `__HM_SESS_VARS_SOURCED`

The sandbox `PATH` is `/run/nwrap/profile/bin`. When container support is
enabled (config `"containers": true` or `--containers`), it is
`/run/nwrap/bin:/run/nwrap/profile/bin`; the first directory contains the
`newuidmap`/`newgidmap` helper shims.

## Exit codes

| Code  | Meaning                                                           |
| ----- | ----------------------------------------------------------------- |
| `0`   | Command exited cleanly                                            |
| `1`   | Usage, config, mount, user-namespace, or I/O error                |
| `2`   | Nix daemon socket missing or unreachable                          |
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

Keep a GC root for the built profile, then create
`$XDG_CONFIG_HOME/nwrap/config.json` (default `~/.config/nwrap/config.json`) or
pass `--config <PATH>`:

```json
{
  "base": "/nix/store/…-nwrap-sandbox-base",
  "containers": false,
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
