# Small generic base image. Alpine supplies the standard temporary directory,
# CA bundle, and minimal system utilities; project/global tools come from Nix.
FROM alpine:3.22

WORKDIR /workspace
