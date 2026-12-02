# Fixtures

Each directory is one scenario, set up the way a user would have it:

| Fixture | What it is |
|---|---|
| `home/` | A `$HOME` tree: the tools flake the launcher builds, and a user `config.toml` that mounts `mount/` read-only and sets `GREETING`. |
| `build-sandbox/` | A flake that calls `lib.buildSandbox` with an extra package (`hello`), an environment variable, and `zsh` as its shell. |
| `mount/` | A host directory with one file, for mount tests. |

The harness copies `home/` (or just `home/.config/podman-nix-dev/tools`) with two
placeholders substituted, so the fixtures work in a checkout anywhere:

| Placeholder | Replaced with |
|---|---|
| `@SANDBOX_LIB@` | the absolute path to this checkout |
| `@MOUNT_FIXTURE@` | the absolute path to `mount/` |
