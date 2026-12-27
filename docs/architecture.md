# Architecture & Development

This document covers the internal sandbox design, the base profile contract,
and how to build and test `nwrap`.

## Sandbox filesystem layout

`bwrap` starts with an empty writable tmpfs as `/`. Nothing is baked into a
container image. The launcher builds one ordered mount plan and uses it to
check destinations and generate Bubblewrap arguments. Activation populates the
remaining files.

| Path | Source | Access | Managed by |
|---|---|---|---|
| `/` | fresh tmpfs | rw | launcher |
| `/proc` | procfs | — | launcher |
| `/dev` | minimal devices from Bubblewrap | — | launcher |
| `/tmp` | directory in root tmpfs (`1777`) | rw | launcher |
| `/workspace` *(or host path when strictly below `$HOME`)* | current directory, after the trusted-directory check | rw | launcher |
| host `$HOME` path | private directory in root tmpfs (`0700`) | rw | launcher + profile entry |
| `/nix/store` | host Nix store | ro | launcher |
| `/nix/var/nix/daemon-socket` | host Nix daemon socket | ro | launcher |
| `/run/nwrap/profile` | configured base profile | ro | launcher |
| `/bin/sh`, `/usr/bin/env` | symlinks to `/run/nwrap/profile/bin/{sh,env}` | — | launcher |
| `/etc` | directory in root tmpfs, populated by activation | rw | launcher + activation |
| `/etc/hosts`, `/etc/resolv.conf` | host files (when present) | ro | launcher |
| user mounts | host files or directories | rw/ro | config, `--mount` |

When container support is enabled (config `"containers": true` or `--containers`),
additional paths are available: `/etc/subuid` and `/etc/subgid`,
`/run/nwrap/helper`, `/run/nwrap/shim`, `/run/nwrap/bin/{newuidmap,newgidmap}`,
`/run/nwrap/newuidmap.sock`, `/dev/shm`, `/sys/fs/cgroup`, `/dev/net/tun`, and
`/var/tmp`. See [containers.md](containers.md).

Unlike an FHS layout, packages are not merged into `/bin` or `/usr/bin`. Tools
live under `/run/nwrap/profile/bin` (analogous to NixOS's
`/run/current-system/sw/bin`), and only `/bin/sh` and `/usr/bin/env` are linked
for shebang compatibility.

## Namespaces, privileges, and activation

1. `unshare --user --map-auto` enters a user namespace where container uid 0
   maps to the invoking user's first subordinate ID (`/etc/subuid`,
   `/etc/subgid`) and the invoking user maps back to their own host UID/GID.
   This requires privileged `newuidmap` and `newgidmap` helpers.
2. `bwrap` adds PID, IPC, UTS, and (where supported) cgroup namespaces with
   `--die-with-parent`, leaving networking shared.
3. The environment is cleared (`--clearenv`) and rebuilt from config/`--env`
   variables (plus `TERM` when both stdin and stdout are terminals).
4. With container support enabled, the launcher opens the sibling binaries
   from its own install directory and mounts them at `/run/nwrap/helper` and
   `/run/nwrap/shim`. `bwrap` then executes
   `/run/nwrap/helper --entry <private-home-dirs> -- <payload>`. The helper:
   - writes the guest subordinate-ID files from the actual outer maps;
   - creates `/run/nwrap/bin/newuidmap` and `/run/nwrap/bin/newgidmap` symlinks
     to `/run/nwrap/shim`;
   - starts `/run/nwrap/helper --broker` in the background. The broker reads the
     outer namespace's `/proc/self/{uid,gid}_map`, binds
     `/run/nwrap/newuidmap.sock` mode `0666`, and serves mapping requests from
     the shim, translating host subordinate IDs into parent sandbox namespace
     IDs and writing `/proc/<pid>/{uid,gid}_map` (never denying `setgroups`);
   - waits for the broker to confirm readiness on a private channel. The broker
     runs in its own process group so Ctrl-C in the payload does not kill it.
     If setup fails, nwrap reports the error and does not start the payload;
     otherwise the helper execs `/run/nwrap/profile/enter` with those arguments.
   Without container support, `bwrap` execs `/run/nwrap/profile/enter` directly;
   the helper, shim, socket, guest subid files, and container mounts are
   absent. See [containers.md](containers.md) for the full container-support
   architecture and isolation trade-offs.
5. `/run/nwrap/profile/enter` starts as container root:
   - Verifies that the listed private home directories still live on the root
     tmpfs and gives the invoking UID/GID ownership of just those directories.
     It does not recursively change ownership or touch host-backed mounts.
   - Runs `/run/nwrap/profile/activate` via `setpriv` with zero capabilities,
     `no-new-privs`, and a fixed environment (`PATH="$profile/bin"`,
     `HOME=/root`), redirecting output to stderr. Failure exits with code `66`.
   - Activation symlinks `$profile/etc/*` into `/etc` (without overwriting host
     mounts like `/etc/hosts`), writes minimal `/etc/passwd` and `/etc/group`
     entries for `root` and the invoking user (no NSS config or `/etc/gitconfig`
     is provided), and executes any package `activation` scripts in
     package-name order.
   - As the last startup step, `enter` switches to the invoking UID/GID with
     `setpriv` and runs the profile's `check-nix-and-exec` script with the
     payload's credentials, cleared capabilities, and `no-new-privs`. It
     queries the fixed local Nix daemon socket, ignoring client configuration.
     Nix has five seconds to respond, with one extra second to force
     termination. Only a JSON boolean `trusted: false` lets the script exec
     the command or default shell.

Before namespace setup, the launcher checks the host terminal setting, the
canonical Nix daemon socket, the base profile, and the mapping helpers. `unshare`
and Bubblewrap then exercise the required kernel features directly. Their errors
abort startup before activation or the payload. Cgroup isolation is best-effort;
container-only mounts and the mapping broker are only set up in container mode.

## Base profile contract

`nwrap` does not build anything itself; it mounts the directory from `base` in
`config.json` at `/run/nwrap/profile` and expects:

- `bin/` — tools added to `PATH`, including `bwrap`, `unshare`, `setpriv`, `sh`,
  `env`, and `nix`. With container support enabled, the launcher invokes `bin/sh`
  to open the helper and shim binaries on fds 3 and 4; without it, it runs
  `bin/unshare` directly.
- `etc/` — entries symlinked into `/etc` during activation (e.g.,
  `etc/ssl/certs`).
- `enter` — executable sandbox entrypoint. Its arguments are private HOME
  directories, a `--` separator, and the payload command and arguments.
- `check-nix-and-exec` — executable invoked by `enter` after dropping
  privileges. It execs the command only after verifying daemon trust.
- `shell` — executable (or symlink to executable) default interactive shell.
- `reserved-env` *(optional)* — newline-separated variable names that users may
  not override via config or `--env`.

Older standalone profiles without `enter` and `check-nix-and-exec` must be
rebuilt with the current `lib.buildSandbox`.

`lib.buildSandbox` (`lib/build-sandbox.nix`) produces a conformant profile
containing Bash, bubblewrap, Nix, coreutils, findutils, GNU grep/sed, `cacert`,
`util-linux`, any caller-supplied `packages`, and `interactiveShell`. Any
package in `packages` may define an `activation` attribute pointing to an
executable script (validated at build time and run during activation).

Fixed variables listed in `reserved-env` by `lib.buildSandbox`: `PATH`, `HOME`,
`NWRAP_UID`, `NWRAP_GID`, `NWRAP_USER`, `NIX_REMOTE`, `NIX_DAEMON_SOCKET_PATH`,
`NIX_CONFIG`, `SSL_CERT_FILE`, `NIX_SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `TMPDIR`,
`__NIXOS_SET_ENVIRONMENT_DONE`, `__NIX_DARWIN_SET_ENVIRONMENT_DONE`, and
`__HM_SESS_VARS_SOURCED`. At runtime `PATH` is
`/run/nwrap/profile/bin`, or `/run/nwrap/bin:/run/nwrap/profile/bin` when
container support is enabled.

## Development & testing

`crates/nwrap` builds the launcher. `crates/nwrap-containers` builds the
mapping helper and shim; its Rust library is shared only by those two binaries.
The launcher and container tools have no Rust dependency on each other. The
Nix package installs all three executables together in `bin/`, where the
launcher can find its siblings when container support is enabled.

Enter the dev shell with `nix develop` (provides the pinned Rust toolchain,
`bubblewrap`, and `just`; `nix` comes from the host `PATH`).

```sh
just check             # cargo fmt --check, clippy -D warnings, unit + fast tests
just test-integration  # end-to-end sandbox tests (requires bwrap, userns, nix daemon, x86_64)
just nix-check         # run flake checks (format, lints, tests)
just nix-build         # build ./result/bin/nwrap (LTO, stripped)
```

`just test-integration` builds all three binaries, then runs the launcher’s
end-to-end tests in `crates/nwrap/tests/integration.rs`. The tests are ignored by
default and print a `SKIP:` line if host prerequisites are missing. See
[`crates/nwrap/tests/fixtures/README.md`](../crates/nwrap/tests/fixtures/README.md)
for the fixtures. Each integration run builds the `build-sandbox` fixture with
`--override-input sandboxLib path:<checkout>` so changes to
`lib/build-sandbox.nix` are tested directly against the working tree.
