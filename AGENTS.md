# AGENTS.md

## Workflow

- Read [the architecture guide](docs/architecture.md) before adding a module or making a significant change.
- Use the pinned dev shell (`direnv` or `nix develop`). Use the `justfile` recipes rather than ad hoc equivalents.
- Run `just check` for Rust changes. For sandbox runtime changes, run `RUST_TEST_NOCAPTURE=1 just test-integration` and report `SKIP:` results separately from passes.
- For Nix changes, run `nixfmt --check` on the changed files and `just nix-check`. Use `just nix-build` to verify packaging; Git-backed flake builds omit untracked files.
- The Nix flake ships the binaries and generates their config from the same
  revision. Update schemas and internal interfaces with their producers and
  consumers. No compatibility shims, fallbacks, or tests for old config
  versions or other mixed revisions.
- Keep user-facing docs and CLI help in sync with behavior changes.

## Reference

- [Architecture and development](docs/architecture.md)
- [User configuration](docs/configuration.md)
- [Container support](docs/containers.md)
