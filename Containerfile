# The host-mounted Nix store and tools profile provide the runtime. Keep only
# the workspace mountpoint in the image; podman-nix-dev supplies /tmp at run time.
FROM scratch

WORKDIR /workspace
