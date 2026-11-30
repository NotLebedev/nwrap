{
  description = "Fixture flake for testing podman-nix-dev.nu";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    sandboxLib.url = "path:../..";
    sandboxLib.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { self, nixpkgs, sandboxLib }:
    let
      system = "x86_64-linux"; # pinned: Determinate Nix pure-eval blocks builtins.currentSystem
      pkgs = nixpkgs.legacyPackages.${system};
      makeShell = name: pkgs.mkShell {
        name = name;
        shellHook = ''
          export FIXTURE_SHELL="${name}"
          echo "activated dev shell: ${name}"
        '';
      };
    in
    {
      devShells.${system} = {
        default = makeShell "default";
        named = makeShell "named";
      };

      packages.${system}.sandboxBase = sandboxLib.lib.buildSandbox {
        inherit pkgs;
        interactiveShell = pkgs.zsh;
        packages = [ pkgs.hello ];
        env = {
          FIXTURE_BASE_ENV = "from-build-sandbox";
        };
      };
    };
}
