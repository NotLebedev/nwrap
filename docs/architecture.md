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
| user mounts | host paths; `ro+w` adds a private tmpfs upper layer | rw/ro/ro+w | config, `--mount` |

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

1. On the host, `nwrap` loads the config and CLI, resolves the base profile,
   checks host prerequisites (terminal, Nix daemon socket and mapping helpers),
   and validates one ordered mount plan. It translates that plan into Bubblewrap
   arguments. In container mode, it starts the profile's `bin/sh` to open the
   installed `nwrap-helper` and `nwrap-shim` on fds 3 and 4, then exec `unshare`.
   Otherwise it starts the profile's `bin/unshare` directly.
2. `unshare --map-auto --map-user=UID --map-group=GID --setuid=0 --setgid=0`
   uses `newuidmap` and `newgidmap` to set up the outer user namespace. Namespace
   root maps to the first host subordinate UID/GID, not host root, while the
   invoking UID/GID still maps to itself. `unshare` execs the profile's `bwrap`
   directly.
3. `bwrap` adds PID, IPC, UTS, and (where supported) cgroup namespaces with
   `--die-with-parent`, leaving networking shared.
   It applies the ordered mount plan and clears the environment (`--clearenv`),
   rebuilding it from config and `--env` variables (plus `TERM` when stdin and
   stdout are terminals).
   Config and `--env` are trusted input: the variables intentionally reach the
   trusted profile entrypoint before it drops privileges. Activation separately
   runs with a fixed environment.
4. In container mode, `bwrap` mounts the inherited binaries read-only at
   `/run/nwrap/helper` and `/run/nwrap/shim`, then runs
   `/run/nwrap/helper --entry <private-home-dirs...> -- <overlay-dirs...> -- <payload...>`.
   The helper:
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
   - Opens each private home directory with `openat2` from `/`, refusing
     symlinks and mount crossings (`RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`).
     `fchown` transfers only the opened directory, never its contents.
   - Verifies each listed temporary overlay root and hands it to the invoking
     UID/GID with mode `0700`. See [Temporary overlays](#temporary-overlays).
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

Namespace setup and mount errors abort launch before activation or the payload.
Cgroup isolation is best-effort; the mapping broker and container-only mounts
are only set up in container mode.

### Where scripts belong

Use Rust for code that runs with namespace capabilities. Avoid Bash and other
interpreted scripts in that phase unless there's a compelling reason; document
any exception here. In particular, keep filesystem checks and ownership changes
on the same open file descriptor rather than passing paths between tools.

Short scripts are appropriate after dropping capabilities, including `/etc`
setup, package hooks, and the daemon check. Keep package hooks in the separate
capability-free activation process. They're trusted to modify the writable
sandbox configuration, including replacing symlinks in `/etc`.

## Temporary overlays

1. **Plan on the host.** The launcher checks that each `:ro+w` source is a
   directory the invoking user can read and search. As with ordinary binds,
   the source can change between validation and Bubblewrap opening it. Each
   overlay emits `--overlay-src HOST --tmp-overlay DEST` in plan order.
2. **Mount in Bubblewrap.** Bubblewrap creates the overlay with a private tmpfs
   for its upper layer and work directory. Neither backing directory is exposed
   in the sandbox. Later binds can mount inside an overlay or cover it entirely;
   the launcher passes only uncovered roots to `enter`.
3. **Hand off in `enter`.** Before activation, `enter` opens the destination
   with `openat2` forbidding symlinks. It verifies root ownership and a different
   device from the parent, then obtains the mount ID from the FD with `statx`.
   `findmnt` matches that ID and the normalized destination in procfs without
   re-resolving the path. It must report an overlay rooted at `/` with the
   temporary upper directory expected from `--tmp-overlay`. If any
   check fails, launch stops. Otherwise it gives the invoking UID/GID ownership
   and sets mode `0700` through the same FD, then closes it. A host-backed
   ancestor moving during startup cannot redirect those changes. The handoff
   affects only the overlay's upper root, not the host directory. Existing
   lower entries retain their permissions; changes made through the overlay
   are discarded when the sandbox exits.

## Base profile contract

`nwrap` does not build anything itself; it mounts the directory from `base` in
`config.json` at `/run/nwrap/profile` and expects:

- `bin/` — tools added to `PATH`, including `bwrap`, `unshare`, `setpriv`, `sh`,
  `env`, and `nix`. With container support enabled, the launcher invokes `bin/sh`
  to open the helper and shim binaries on fds 3 and 4; without it, it runs
  `bin/unshare` directly.
- `etc/` — entries symlinked into `/etc` during activation (e.g.,
  `etc/ssl/certs`).
- `enter` — trusted executable sandbox entrypoint. Its argument order is
  `<private-home-dirs...> -- <overlay-dirs...> -- <payload...>`.
  The Rust entrypoint reads `enter.json` from the read-only profile for the
  absolute `setpriv` and `findmnt` paths and the fixed payload environment.
- `activate` — capability-free setup program run before switching to the user.
- `check-nix-and-exec` — executable invoked by `enter` after dropping
  privileges. It execs the command only after verifying daemon trust.
- `shell` — executable (or symlink to executable) default interactive shell.
- `reserved-env` *(optional)* — newline-separated variable names that users may
  not override via config or `--env`.

The launcher, base profile, and helpers are designed to run from the same
revision. Rebuild the base profile alongside the launcher with the current
`lib.buildSandbox`; internal interfaces are not compatible across revisions.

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

`crates/nwrap` builds the user-facing CLI and launch planner. Keep helper
protocols in sibling executables rather than adding hidden launcher modes.
`crates/nwrap-containers` builds the mapping helper and shim and contains a Rust
library shared only by those two binaries. The Nix package installs these three
executables in `bin/`; the launcher finds the helper and shim next to itself.
`crates/nwrap-enter` builds the shared entrypoint for both modes. The package
keeps it in `libexec/nwrap-enter`, and `lib.buildSandbox` installs it as `enter`
in the profile, not on the user's `PATH`.

Enter the dev shell with `nix develop` (provides the pinned Rust toolchain,
`bubblewrap`, and `just`; `nix` comes from the host `PATH`).

```sh
just check             # cargo fmt --check, clippy -D warnings, unit + fast tests
just test-integration  # end-to-end sandbox tests (requires bwrap, userns, nix daemon, x86_64)
just nix-check         # run flake checks (format, lints, tests)
just nix-build         # build ./result/bin/nwrap (LTO, stripped)
```

Register new profile shell scripts in `shellScripts` in `lib/build-sandbox.nix`.
That set drives both installation and the `shellcheck` flake check, which
`just nix-check` runs on the generated scripts for the default profile.

`just test-integration` builds all workspace binaries, then runs the launcher’s
end-to-end tests in `crates/nwrap/tests/integration.rs`. The tests are ignored by
default and print a `SKIP:` line if host prerequisites are missing. See
[`crates/nwrap/tests/fixtures/README.md`](../crates/nwrap/tests/fixtures/README.md)
for the fixtures. Each integration run builds the `build-sandbox` fixture with
`--override-input sandboxLib path:<checkout>` so changes to
`lib/build-sandbox.nix` are tested directly against the working tree.
