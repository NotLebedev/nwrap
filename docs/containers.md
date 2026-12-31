# Containers inside the sandbox

`nwrap` can run rootless container runtimes such as Podman without mounting the
host Podman socket. Container support is disabled by default: enable it in
config with `"containers": true` (Home Manager: `programs.nwrap.containers =
true;`) or per run with `--containers`. `--no-containers` overrides a
config-enabled setting; if both CLI flags are passed, the last one wins.
When disabled the sandbox has no container-specific mounts, helper binaries,
shims, or subordinate-ID files.

```sh
nwrap --containers -- podman run --rm alpine id
```

## What container support adds

| Need | Provided when container support is enabled |
|---|---|
| cgroup inspection | host `/sys/fs/cgroup` read-only when present |
| shared-memory locks | fresh tmpfs `/dev/shm` mode `1777` |
| rootless networking | host `/dev/net/tun` device bind when present |
| temporary storage | writable `/var/tmp` mode `1777` |
| subordinate IDs | `/etc/subuid` and `/etc/subgid` generated from the invoking user's mapped ranges |
| ID mapping | `/run/nwrap/helper` broker, `/run/nwrap/shim`, and `newuidmap`/`newgidmap` symlinks |

When container support is enabled, `PATH` becomes
`/run/nwrap/bin:/run/nwrap/profile/bin`; otherwise it is
`/run/nwrap/profile/bin`. The base profile itself is unchanged: Podman is an
extra package (`programs.nwrap.packages = [ pkgs.podman ];` or
`lib.buildSandbox { packages = [ pkgs.podman ]; }`).

## Podman configuration

Add Podman to the sandbox packages. This works on NixOS and other Linux hosts
without mounting the host's `/etc/containers`:

```nix
programs.nwrap.packages = [ pkgs.podman ];
programs.nwrap.containers = true; # optional; use --containers for one run instead
```

Profiles built with `lib.buildSandbox` include the same default image signature
policy and short-name aliases NixOS uses. For example, `alpine` resolves to
`docker.io/library/alpine`. The default policy does not require image signatures.
These are just config files: they're present even when container support is off,
so `--containers` also works with a profile that defaults to off.

Podman picks its own storage and runtime defaults. nwrap does not copy host
registry search lists, storage settings, or paths to host helper programs.

For a different policy or a registry mirror, set
`programs.nwrap.containersConfig = ./containers;` (or `containersConfig` in
`lib.buildSandbox`). The directory replaces the defaults, so include
`policy.json` and any other files you want Podman to use. Do not put credentials
there: the directory goes in the Nix store. An explicit mount at
`/etc/containers` still takes precedence if you need one.
If you were mounting the host config just to make Podman work, you can drop
that mount after rebuilding the profile.

The outer sandbox still needs host subordinate-ID allocations even when
container support is off. In container mode nwrap generates `/etc/subuid` and
`/etc/subgid` from the actual outer maps. Don't mount the whole of `/etc`: nwrap
needs its own `/etc` to create those files.

The first mapped subordinate UID and GID back nwrap's setup identity and are
not available to nested containers. For example, a mapped block of 65,536
subordinate IDs leaves 65,535 for nested use, plus the invoking user's own
mapping. Workloads that need the full previous range may need a larger
allocation; changing the ranges can also affect persistent container storage.

### Keep images between runs

By default, rootless Podman uses `~/.local/share/containers/storage` inside
nwrap's disposable tmpfs home. That store disappears when the sandbox exits.
Large images can consume RAM and swap; for persistence or disk-backed storage,
give nwrap its own writable store. Create `~/.local/share/nwrap/podman-storage`
on the host first:

```nix
programs.nwrap.mounts = let
  home = config.home.homeDirectory;
in [
  "${home}/.local/share/nwrap/podman-storage:${home}/.local/share/containers/storage:rw"
];
```

This keeps the sandbox's store separate from your regular Podman store. Runs
that mount the same directory still share its contents. If you use a custom
Podman storage path, adjust the mount target to match.

**Don't mount your regular `~/.local/share/containers` just to reuse the cache.**
[Podman's store](https://docs.podman.io/en/stable/markdown/podman.1.html) holds
more than downloaded images. It can also contain private images, stopped
containers, and named volumes. For example, a local Postgres database may live
in a named volume there. Sharing the store can let the agent read that data,
change it, or delete it. Changes can affect anything else using that same store,
including Podman on the host. Other Linux accounts normally have separate
rootless stores; they aren't affected unless they share the mounted storage.

### Share settings only if needed

You don't need to mount `~/.config/containers` to keep images. Use
`containersConfig` for sandbox-specific settings. If you do want to reuse a
host setting, mount only the file you need, such as `registries.conf`, with
`:ro`. This stops the sandbox from editing the host file, not reading it.
Avoid mounting the whole directory: it can contain a persistent
[`auth.json`](https://github.com/containers/image/blob/main/docs/containers-auth.json.5.md)
with registry credentials, which would still be readable on a read-only mount.

### Networking

Container networking uses `/dev/net/tun` when present. If the host has no TUN
device, rootless networking is unavailable; use `--network=none` or provide an
appropriate device mount. `XDG_RUNTIME_DIR` is not inherited from the host;
Podman uses a writable fallback inside the sandbox.

Do not mount the host Podman socket as a substitute. A host socket lets sandbox
containers ask the host daemon to access host paths outside the sandbox, and
breaks workspace path assumptions for directories mounted at `/workspace`.

## Architecture

With container support enabled, the launcher passes two sibling binaries from the `nwrap`
package into the sandbox on inherited file descriptors:

```text
host nwrap
  +-- nwrap-helper (fd 3 -> /run/nwrap/helper)
  +-- nwrap-shim   (fd 4 -> /run/nwrap/shim)
  `-- host unshare --map-auto --map-user=<uid> --map-group=<gid> --setuid=0 --setgid=0
        `-- bwrap ... -- /run/nwrap/helper --entry <private-home-dirs...> -- <overlay-dirs...> -- <payload...>
              `-- /run/nwrap/profile/enter
                    |-- activate (capabilities dropped)
                    `-- payload as <uid>/<gid> (capabilities cleared)
                          `-- podman
                                `-- /run/nwrap/bin/newuidmap -> /run/nwrap/shim
                                      `-- broker (outer-root child)
```

1. The host launcher opens `nwrap-helper` on fd 3 and `nwrap-shim` on fd 4
   through the base profile's `bin/sh`, then execs `unshare` and `bwrap`.
   Without container support the launcher invokes `unshare` directly. See the
   [launch pipeline](architecture.md#namespaces-privileges-and-activation).
2. `bwrap` mounts the helper and shim read-only from those file descriptors at
   `/run/nwrap/helper` and `/run/nwrap/shim`. The entry helper runs as root in
   the outer sandbox user namespace (host subordinate UID/GID, not host root).
3. The helper creates the guest subid files and the `newuidmap` and `newgidmap`
   symlinks, then starts `/run/nwrap/helper --broker` in a separate process group.
   The broker confirms readiness on a private channel after opening the public
   socket and setting its mode to `0666`. Only then does the helper exec
   `/run/nwrap/profile/enter`. If setup fails or readiness takes more than five
   seconds, nwrap reports the error and does not run the payload.
4. The profile entry gives the invoking user ownership of verified private tmpfs
   home directories and visible `--tmp-overlay` roots, runs activation with all
   capabilities dropped, then drops to the invoking user's UID/GID with no
   capabilities and `no-new-privs`.
5. When Podman (or another nested runtime) calls `newuidmap`/`newgidmap`, the
   shim parses the standard arguments and sends one newline-terminated JSON
   request over the Unix socket. The broker replies with `OK` or `ERR <message>`,
   also ending with a newline. It serves one request at a time. Requests are
   limited to 32 KiB, replies to 2 KiB, and each side gives the request and reply
   a shared five-second I/O deadline.
6. The broker reads the sandbox parent user namespace's
   `/proc/self/{uid,gid}_map`, translates the requested host subordinate IDs
   into parent-namespace IDs, verifies that every requested range is covered,
   and writes the result to `/proc/<pid>/{uid,gid}_map` in one write. It never
   writes `deny` to `setgroups`, so nested containers retain supplementary
   group setup. Example translation for a user whose host range is
   `100000:65536`:

   ```text
   requested uid: 0 1000 1, 1 100001 65535
   written uid:   0 1000 1, 1 1 999, 1000 1001 64536
   ```

   The broker runs only inside the outer sandbox user namespace and needs no
   host-root privileges. UID/GID 0 in that namespace are reserved for nwrap
   setup and are never advertised or delegated.

### Socket and process boundaries

- The broker is a child of the entry helper inside the outer sandbox user
  namespace. It shares the sandbox mount, PID, IPC, UTS, and cgroup namespaces
  and sees the sandbox root filesystem, not the host filesystem.
- `/run/nwrap/newuidmap.sock` lives on the sandbox `/run` tmpfs, not on the
  host `/run`. The broker allows the invoking user's self-map and the usable
  subordinate ranges, excluding the setup identity.
- Programs within one nwrap run share the broker. It does not check that the
  target PID belongs to the caller; nwrap does not isolate those programs from
  one another.
- The shim has no capabilities; the broker has only the capabilities of
  namespace root inside the outer sandbox namespace.
- `nwrap` itself is not exposed to the payload; only the narrow helper and shim
  binaries are mounted when container support is enabled.
## Isolation trade-offs

Container support is deliberately opt-in because enabling it expands the
sandbox's attack surface:

- `/sys/fs/cgroup` read-only exposes host cgroup metadata, but cannot write
  cgroup controls.
- `/dev/net/tun` is a real host device node, broadening the reachable kernel
  surface (networking is already shared) and enabling nested container
  networking. Omit it on hosts without TUN or use `--network=none`.
- `/etc/subuid` and `/etc/subgid` expose only the invoking user's ranges, not
  every account on the host.
- `/dev/shm` is a private tmpfs and `/var/tmp` is a private directory on the
  root tmpfs; neither exposes the host filesystem.
- `/run/nwrap` contains the mounted helper/shim binaries, the shim symlinks, and
  the socket. The socket is world-accessible inside the sandbox because the
  payload user is not root; its authority is limited to the sandbox's delegated
  ID ranges as described above.
- `/etc/containers` comes from the sandbox profile by default. It does not
  expose the host's config or container data.
