# Fixtures

Each directory is one scenario, set up the way a user would have it:

| Fixture | What it is |
|---|---|
| `home/` | A `$HOME` tree with a user `config.json` that points at the base profile, mounts `mount/` read-only, and sets `GREETING`. |
| `build-sandbox/` | A flake that calls `lib.buildSandbox` with extra packages (`hello` and `openssl`), `zsh` as its shell, and two activation hooks in reverse package-name order. |
| `mount/` | A host directory with one file, for mount tests. |

`build-sandbox/` also exports `failingActivation`, whose hook prints a diagnostic
and exits nonzero, and `probeFixtures`, which substitutes a test Nix executable
to exercise trust-check results without changing host daemon settings.

The harness copies `home/` with two placeholders substituted, so the fixtures
work in a checkout anywhere:

| Placeholder | Replaced with |
|---|---|
| `@BASE_PROFILE@` | the store path of the built `build-sandbox/` profile |
| `@MOUNT_FIXTURE@` | the absolute path to `mount/` |
