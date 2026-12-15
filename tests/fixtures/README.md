# Fixtures

Each directory is one scenario, set up the way a user would have it:

| Fixture | What it is |
|---|---|
| `home/` | A `$HOME` tree with a user `config.toml` that points at the base profile, mounts `mount/` read-only, and sets `GREETING`. |
| `build-sandbox/` | A flake that calls `lib.buildSandbox` with an extra package (`hello`), `zsh` as its shell, and a package carrying an activation script for the activation tests. |
| `mount/` | A host directory with one file, for mount tests. |

The harness copies `home/` with two placeholders substituted, so the fixtures
work in a checkout anywhere:

| Placeholder | Replaced with |
|---|---|
| `@BASE_PROFILE@` | the store path of the built `build-sandbox/` profile |
| `@MOUNT_FIXTURE@` | the absolute path to `mount/` |
