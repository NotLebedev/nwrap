# podman-nix-dev

A small Nushell launcher that runs an existing flake's `nix develop` inside a
disposable **rootless Podman** container on native Linux. The launcher uses a
plain argument list with no shell-string interpolation; an optional Nix-built
entrypoint wrapper initializes a scratch container before `nix develop`. Nix
still starts its normal Bash dev shell; only the surrounding filesystem and
network namespace are the container's.

## Files

| File                 | Purpose                                                        |
|----------------------|----------------------------------------------------------------|
| `podman-nix-dev.nu`  | The launcher (Nushell).                                        |
| `Containerfile`      | Minimal `scratch` base with only `/workspace`; the launcher and tools flake provide writable temp space, certificates, and runtime utilities. |
| `test/`              | Standalone test suite (`nu test/tests.nu`) + fixture flake in `test/fixtures/`. |

## How it works

- `podman run --userns=keep-id --rm` — disposable container; files you write
  into the checkout are owned by your host user (via keep-id mapping).
- Bind mounts:
  - `<current directory>` → `/workspace` (read-write, working directory)
  - `/nix/store` → `/nix/store` (read-only)
  - `/nix/var/nix/daemon-socket` → `/nix/var/nix/daemon-socket` (read-only)
  - fresh `mktemp -d` host dir → `/home/nixdev` (writable, disposable `HOME`,
    removed after the run)
  - a writable `/tmp` tmpfs (`mode=1777`) for Nix and project tools
  - when the tools profile exposes an executable `enter`, its `/bin` is also
    mounted at `/bin` and `/usr/bin`
  - a tools profile's certificate directory is mounted at `/etc/ssl/certs`;
    without a profile CA bundle and runtime entrypoint, the host CA bundle is
    mounted at `/tmp/podman-nix-dev-ca-bundle.crt`
- The host `nix` executable is resolved with `readlink -f` and must live in
  `/nix/store` (otherwise the launcher refuses to start, with a message).
  That exact store path is then executed inside the container.
- If `tools-flake` is configured, the launcher builds its
  `packages.<system>.sandboxBase` output on the host before starting Podman.
  The output must contain `bin/`; its `/nix/store/.../bin` is added to the
  container `PATH`. A stable link under `$XDG_CACHE_HOME/podman-nix-dev/`
  (default `~/.cache/...`), keyed by the flake path, keeps the realized output
  rooted against garbage collection without different tool flakes racing on
  one link. Re-running the build reuses the output when the flake is unchanged.
  Remove stale `sandboxBase-*` links from this cache if you no longer need those
  garbage-collection roots.
- Container environment: `NIX_REMOTE=daemon`,
  `NIX_EXTRA_EXPERIMENTAL_FEATURES=nix-command flakes`, `HOME=/home/nixdev`,
  and a `PATH` with the host Nix directory first, then the optional sandbox
  tools, followed by conventional system paths. `nix develop` can prepend its
  project-specific tools as usual.
- `-it` is added **only** when the launcher's stdin is a terminal; non-
  interactive runs never get a forced TTY.
- The base image is `scratch`: it contains no shell, utilities, certificates,
  or `/tmp`. The launcher supplies `/tmp`. If the tools profile provides an
  executable `$sandboxBase/enter`, it is invoked as the container entrypoint
  before `nix develop`. That wrapper can initialize runtime environment and
  must `exec "$@"` to preserve argument boundaries and exit status. The profile
  is responsible for supplying the shell/utilities it needs, linking `/bin`,
  and providing a CA bundle when it uses an entrypoint. Without an entrypoint,
  the launcher exposes the profile CA bundle if available or mounts a host CA
  file, and defaults `SSL_CERT_FILE`, `NIX_SSL_CERT_FILE`, and
  `NODE_EXTRA_CA_CERTS` to it. The profile wrapper can set these variables and
  a default `TMPDIR`; use `:-` so explicit values are preserved. Profiles
  without `enter` remain supported; their tools are available through `PATH`
  without `/bin` and `/usr/bin` compatibility mounts.
- The launcher's exit status is the exit status of `nix develop`.
- No sudo, no privileged mode, no host relabeling, no `trusted-users` changes.
  (An untrusted daemon client is fine: `nix store info` shows `Trusted: 0`
  from inside the container.)

Diagnostics: if `/nix/var/nix/daemon-socket` is missing or contains no socket,
the launcher exits with a clear "is the daemon running?" message before
starting the container.

## Build

```sh
podman build -t podman-nix-dev .
```

The image name is overridable at run time:

```sh
PODMAN_NIX_DEV_IMAGE=my/base:1 nu podman-nix-dev.nu -- .#myshell
```

## Usage

Run from the root of the flake you want to develop. The `--` separates the
launcher from the arguments (otherwise Nushell would parse `nix develop`'s
flags itself). Everything after it is forwarded to `nix develop` **unchanged**,
including named shells and `--command` arguments containing spaces:

```sh
# interactive default dev shell
nu podman-nix-dev.nu --

# interactive named dev shell
nu podman-nix-dev.nu -- .#myshell

# non-interactive; no TTY is forced
nu podman-nix-dev.nu -- --command nix store info
nu podman-nix-dev.nu -- --command sh -c 'echo "args with spaces survive"; exit 7'

# mounts accept a NUON list; multiple environment values are a NUON record
nu podman-nix-dev.nu --mount '["~/.pi:/home/nixdev/.pi" "/tmp/cache:/cache:ro"]' --environment '{TMPDIR: "/tmp", EDITOR: "vim"}' -- --command env
```

## Options and configuration

Options can be given as flags or in NUON config files. Precedence: CLI flags >
project config (`./.podman-nix-dev.nuon`) > user config
(`$XDG_CONFIG_HOME/podman-nix-dev/config.nuon`, default `~/.config/...`) >
`PODMAN_NIX_DEV_IMAGE` (image only) > built-in defaults. `mounts` lists are
concatenated (user, then project, then flags); `env` records are merged.

| Flag | Config key | Meaning |
|------|------------|---------|
| `--image <name>` | `image` | container image (default `podman-nix-dev`) |
| `--mount <spec-or-NUON-list>` | `mounts` | one bind mount or a NUON list of mount specs; host paths must be absolute or start with `~` |
| `--environment <KEY=VALUE-or-NUON-record>` | `env` | one environment setting or a NUON record of settings |
| `--home-dir <path>` | `home-dir` | container path of the disposable HOME (default `/home/nixdev`) |
| `--tools-flake <path>` | `tools-flake` (user config only) | local flake exposing `packages.<system>.sandboxBase` |
| `--config <file>` | – | use this config file instead of discovery |
| `--no-config` | – | ignore all config files |

The shared tools flake is user-level configuration, not part of a project.
For example, configure its local path and mount the `pi` state directory:

```nuon
# ~/.config/podman-nix-dev/config.nuon
{
  tools-flake: "~/.config/podman-nix-dev/tools"
  mounts: ["~/.pi:/home/nixdev/.pi"]
}
```

The flake should expose a package for each target system. `sandboxBase` can
be any derivation with a `bin/` directory; `buildEnv` is a convenient way to
collect tools. The following example is PATH-only; a scratch-compatible profile
can additionally expose an executable `$sandboxBase/enter` as shown below.

```nix
{
  description = "Tools available in podman-nix-dev sandboxes";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      eachSystem = nixpkgs.lib.genAttrs systems;
    in {
      packages = eachSystem (system:
        let pkgs = nixpkgs.legacyPackages.${system};
        in {
          sandboxBase = pkgs.buildEnv {
            name = "podman-nix-dev-sandbox-base";
            paths = [
              pkgs.git
              pkgs.direnv
              pkgs.pi-coding-agent
            ];
            pathsToLink = [ "/bin" ];
          };
        });
    };
}
```

For runtime activation, generate the wrapper at build time and link it into
the profile root. At container startup, the launcher invokes it before
`nix develop`; with an `enter` file present it also mounts the profile's `bin/`
at `/bin` and `/usr/bin`, plus `etc/ssl/certs` when present:

```nix
let
  enter = pkgs.writeShellScript "podman-nix-dev-enter" ''
    set -euo pipefail
    export SSL_CERT_FILE="''${SSL_CERT_FILE:-${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt}"
    export NIX_SSL_CERT_FILE="''${NIX_SSL_CERT_FILE:-$SSL_CERT_FILE}"
    export NODE_EXTRA_CA_CERTS="''${NODE_EXTRA_CA_CERTS:-$NIX_SSL_CERT_FILE}"
    export TMPDIR="''${TMPDIR:-''${HOME:-/home/nixdev}}"
    exec "$@"
  '';
  sandboxBase = pkgs.buildEnv {
    name = "podman-nix-dev-sandbox-base";
    paths = [ pkgs.bashInteractive pkgs.coreutils pkgs.cacert pkgs.git ];
    pathsToLink = [ "/bin" "/etc/ssl/certs" ];
    postBuild = ''ln -s ${enter} "$out/enter"'';
  };
in sandboxBase
```

The `enter` wrapper is optional. Use `:-` defaults so explicitly provided
environment values are preserved, and use `exec "$@"` to preserve the exact
command and exit status. For scratch, include the shell and utilities your
projects/tests need in the profile. Profiles without `enter` remain supported
without `/bin` and `/usr/bin` compatibility mounts; their tools are still added
to `PATH`, and certificate setup is handled separately.

The launcher builds `<tools-flake>#sandboxBase` on the host using the flake
lock file and adds its `bin/` to the container `PATH`. It is built automatically
before launch; unchanged outputs are reused. `--tools-flake <path>` overrides the
user-configured flake for one invocation. The project config cannot change
this shared tools flake. For example, with the configuration above:

```sh
nu podman-nix-dev.nu -- --command pi
# or one-off:
nu podman-nix-dev.nu --tools-flake ~/.config/podman-nix-dev/tools -- --command pi
```

Containers are started with `--pull=never`: a missing image fails immediately
with `image not known` instead of attempting a registry pull. Build the image
first with `podman build -t podman-nix-dev .`.

## Tests

The suite is a plain standalone Nushell script using `std/assert` (no nupm
package required), following the "standalone tests" pattern from the
[Nushell testing chapter](https://www.nushell.sh/book/testing.html#standalone-tests):

tests.nu
├── test/fixtures/   # fixture flake (flake.nix + flake.lock), not a real project
└── test/tests.nu    # the suite

Run it (works from any directory):

```sh
nu test/tests.nu
```

Exit status is 0 when every test passed or was skipped, 1 on failure.

* **Unit tests** (always run, only need `nu`): the launcher parses; a host
  `nix` that does not resolve into `/nix/store` and a nonexistent tools-flake
  path are rejected before any container starts.
* **Integration tests** (skipped with a reason when the host lacks the
  prerequisites — rootless podman, store-provided `nix`, running nix daemon,
  x86_64, test image): daemon reachability with `Trusted: 0`, writable `/tmp`
  tmpfs, default and named dev shell activation, file ownership via keep-id,
  argument-with-spaces + nonzero exit status propagation, failed-`nix develop`
  propagation, user-configured tools-flake activation/entrypoint and
  certificate/TMPDIR defaults, `--no-config`, and image override.

Each integration test refreshes `podman-nix-dev` from the repo's `Containerfile`
so an old image tag cannot mask changes; if building it is not possible, that
test is skipped.

Note: the tests invoke the launcher in a child `nu` with a non-TTY stdin, so
they exercise the non-interactive path; the interactive (pty) path was
verified manually with `script -qec` (see below).

## Test timing

The whole suite runs in about 17 seconds on the tested host. Each integration
test refreshes the scratch image before launching so stale local tags do not
mask changes; the runner prints each test's duration. `--pull=never` ensures
missing images fail immediately rather than hanging on registry access.

## Tested on this host

Host: rootless podman 6.1.4 (uid 1000, subuid range configured), Determinate
Nix 3.24.3 / nix 2.35.6 with a local `nix-daemon` (`trusted-users = root`),
Nushell 0.116.1, x86_64-linux.

Ran `nu test/tests.nu`: **19 passed, 0 skipped, 0 failed**. Coverage includes
daemon access (`Trusted: 0`), writable `/tmp` tmpfs, host-CA fallback without
configuration, default and named dev shells, file ownership via keep-id,
spaces and exit-status forwarding, image overrides, and a tools-flake
entrypoint that sets cert/TMPDIR defaults and provides `/bin`, `/usr/bin`, and
`/etc/ssl/certs` paths. The suite refreshes
the `scratch` image from `Containerfile`; `podman image inspect` measured it
at 1,231 bytes on this host.

The user tools flake at `~/.config/podman-nix-dev/tools` was also exercised:
`pi --version` reported 1.6.1, HTTPS via `curl` returned HTTP/2 200, and
`nix store info` reported `Store URL: daemon`. A real-PTY run via
`script -qec` confirmed the wrapper is active in an interactive container and
Nix uses a temporary directory under `/home/nixdev`.

The test fixture pins `system = "x86_64-linux"` because Determinate Nix's
default pure-eval makes `builtins.currentSystem` unavailable; with plain Nix,
`builtins.currentSystem` works as usual. The missing-daemon-socket diagnostic
was reviewed in code but not exercised, since testing it requires hiding
`/nix/var/nix/daemon-socket` from the host.
