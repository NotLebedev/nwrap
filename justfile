set shell := ["bash", "-euo", "pipefail", "-c"]

# Everything CI and local development run goes through this file: one place to
# see the gates, no wrapper script duplicating cargo's flags.

default:
    @just --list

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

clippy:
    cargo clippy --all-targets --all-features -- -D warnings

test:
    cargo test --all-targets

check: fmt-check clippy test

build:
    cargo build

build-release:
    cargo build --release

run:
    cargo run -p nwrap --bin nwrap

nix-check:
    nix flake check

nix-build:
    nix build

# End-to-end tests: bubblewrap, a store-based nix with a running daemon.
# They skip themselves when a prerequisite is missing.
test-integration:
    cargo build --workspace --bins
    cargo test -p nwrap --test integration -- --ignored
