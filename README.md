# podman-nix-dev

A small Nushell launcher that runs an existing flake's `nix develop` inside a
disposable **rootless Podman** container on native Linux — no Bash wrapper, no
shell-string interpolation: Podman is invoked with a plain argument list. Nix
still starts its normal Bash dev shell; only the surrounding filesystem and
network namespace are the container's.

## Files

| File                 | Purpose                                                        |
|----------------------|----------------------------------------------------------------|
| `podman-nix-dev.nu`  | The launcher (Nushell).                                        |
| `Containerfile`      | Minimal generic base image: `alpine:3.22`. No Nix or Git; the base supplies CA certificates and minimal system utilities, while tools come from the host-built tools flake or project dev shell. |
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
  tools, followed by the image's system paths. `nix develop` can prepend its
  project-specific tools as usual.
- `-it` is added **only** when the launcher's stdin is a terminal; non-
  interactive runs never get a forced TTY.
- The base image is `alpine:3.22`; it provides a writable `/tmp`, CA
  certificates, and minimal BusyBox utilities without installing extra packages.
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
| `--mount <host>:<container>[:ro]` (repeatable) | `mounts` | extra bind mount; host path must be absolute or start with `~` |
| `--environment KEY=VALUE` (repeatable) | `env` | extra container environment variable |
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
collect tools. For example:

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
  x86_64, test image): daemon reachability with `Trusted: 0`, default and
  named dev shell activation, file ownership via keep-id, argument-with-
  spaces + nonzero exit status propagation, failed-`nix develop` propagation,
  user-configured tools-flake activation and precedence, `--no-config`, and
  `PODMAN_NIX_DEV_IMAGE` override.

If the `podman-nix-dev` image is not present, the suite builds it from the
repo's `Containerfile`; if that is not possible (e.g. no network) the
integration tests are skipped.

Note: the tests invoke the launcher in a child `nu` with a non-TTY stdin, so
they exercise the non-interactive path; the interactive (pty) path was
verified manually with `script -qec` (see below).

## Test timing

The whole suite runs in about 10 seconds. An earlier slow run was caused by
the missing-image test letting podman pull from the registry (it hung on
network); `--pull=never` removed that. The runner prints each test's duration.

## Tested on this host

Host: rootless podman 6.1.4 (uid 1000, subuid range configured), Determinate
Nix 3.24.3 / nix 2.35.6 with a local `nix-daemon` (`trusted-users = root`),
Nushell 0.116.1, x86_64-linux.

Fixture: the flake in `test/fixtures/` with two dev shells
(`default`, `named`) whose `shellHook` exports `FIXTURE_SHELL`, plus a
`sandboxBase` containing `hello` for the tools-flake test — an existing project
was not modified. (The fixture pins `system = "x86_64-linux"` because
Determinate Nix's default pure-eval makes `builtins.currentSystem`
unavailable; with plain Nix, `builtins.currentSystem` works as usual.)

Ran and passed:

1. **Daemon reachability** — `nu podman-nix-dev.nu -- --command nix store info`
   printed `Store URL: daemon`, `Trusted: 0` from inside the container.
2. **Default dev shell activation** — `--command sh -c '...'` ran with
   `FIXTURE_SHELL=default`, working directory `/workspace`, user `artemiy`.
3. **Named dev shell activation** — `.#named` activated
   (`FIXTURE_SHELL=named`), including a store build of the named shell's
   derivation via the daemon from inside the container.
4. **File ownership** — a file written inside the container appears on the
   host owned by `artemiy` (uid 1000), mode 644.
5. **Spaces + exit status** — `--command sh -c 'echo "got: hello world
   this has spaces"; exit 7'` printed the spaced string intact and the
   launcher exited with `7`.
6. **Interactive (real pty, via `script -qec`)** — the dev shell started a
   live Bash prompt inside the container, ran commands, and a file created in
   the shell was owned by the invoking user.
7. **Image override** — `PODMAN_NIX_DEV_IMAGE=debian:bookworm-slim` ran the
   same flow on the raw base image (proving the image name is used from the
   environment; the built image's CA bundle distinguishes it from the raw image).
8. **Tools flake** — the user-configured `sandboxBase` output exposed `hello`
   on the container `PATH`; a second launch resolved to the same rooted output,
   and a CLI override beat a bad user setting while a project setting was ignored.
9. **Non-store `nix` diagnostic** — with a non-store fake `nix` first on
   `PATH`, the launcher refused to start (exit 127) with the
   "not inside /nix/store" message.
10. **Failed `nix develop` propagation** — `.#doesnotexist` surfaced the nix
    error and the launcher exited non-zero.

Not runnable here: the *missing daemon socket* diagnostic was reviewed in
code but not exercised, since testing it requires hiding
`/nix/var/nix/daemon-socket` from the host (too invasive for this machine).
Everything else above was actually executed.
