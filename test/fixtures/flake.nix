{
  description = "Fixture flake for testing podman-nix-dev.nu";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux"; # pinned: Determinate Nix pure-eval blocks builtins.currentSystem
      makeShell = name: pkgs: pkgs.mkShell {
        name = name;
        shellHook = ''
          export FIXTURE_SHELL="${name}"
          echo "activated dev shell: ${name}"
        '';
      };
    in
    {
      devShells.${system} = {
        default = makeShell "default" nixpkgs.legacyPackages.${system};
        named = makeShell "named" nixpkgs.legacyPackages.${system};
      };
      packages.${system}.sandboxBase =
        let
          pkgs = nixpkgs.legacyPackages.${system};
          enter = pkgs.writeShellScript "fixture-sandbox-enter" ''
            set -euo pipefail
            export SSL_CERT_FILE="''${SSL_CERT_FILE:-${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt}"
            export NIX_SSL_CERT_FILE="''${NIX_SSL_CERT_FILE:-$SSL_CERT_FILE}"
            export NODE_EXTRA_CA_CERTS="''${NODE_EXTRA_CA_CERTS:-$NIX_SSL_CERT_FILE}"
            export TMPDIR="''${TMPDIR:-''${HOME:-/home/nixdev}}"
            export PODMAN_NIX_DEV_TEST_ENTRYPOINT=from-fixture-enter
            exec "$@"
          '';
        in pkgs.buildEnv {
          name = "podman-nix-dev-sandbox-base";
          paths = [
            pkgs.hello
            pkgs.bashInteractive
            pkgs.coreutils
            pkgs.findutils
            pkgs.gnugrep
            pkgs.gnused
            pkgs.cacert
          ];
          pathsToLink = [ "/bin" "/etc/ssl/certs" ];
          postBuild = ''ln -s ${enter} "$out/enter"'';
        };
    };
}
