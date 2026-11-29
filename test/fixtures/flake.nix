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
        let pkgs = nixpkgs.legacyPackages.${system};
        in pkgs.buildEnv {
          name = "podman-nix-dev-sandbox-base";
          paths = [ pkgs.hello ];
          pathsToLink = [ "/bin" ];
        };
    };
}
