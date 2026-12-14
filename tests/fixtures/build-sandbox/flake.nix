{
  description = "Fixture: a caller of lib.buildSandbox with an extra package, variable, and shell";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    sandboxLib.url = "path:@SANDBOX_LIB@";
    sandboxLib.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, sandboxLib, ... }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
    in
    {
      packages.x86_64-linux.sandboxBase = sandboxLib.lib.buildSandbox {
        inherit pkgs;
        interactiveShell = pkgs.zsh;
        packages = [ pkgs.hello ];
        env = { FIXTURE_BASE_ENV = "from-build-sandbox"; };
      };
      packages.x86_64-linux.invalidActivation = sandboxLib.lib.buildSandbox {
        inherit pkgs;
        packages = [
          (pkgs.hello // {
            activation = pkgs.writeText "invalid-activation" "echo not executable";
          })
        ];
      };
    };
}
