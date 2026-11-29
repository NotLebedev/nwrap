# Minimal generic base image for podman-nix-dev.nu.
#
# No Nix is installed here: the launcher bind-mounts the host /nix/store
# read-only and runs the host's store-provided `nix` executable inside the
# container. Project tools come from the flake's dev shell, which Nix
# activates with its normal Bash dev shell.
FROM debian:bookworm-slim

# CA certificates for HTTPS to substituters, registries, and tools. Other
# command-line tools (including Git) come from the host-built tools flake.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# The launcher sets HOME to a writable, disposable bind mount and runs
# everything under /workspace (the read-write project checkout).
WORKDIR /workspace
