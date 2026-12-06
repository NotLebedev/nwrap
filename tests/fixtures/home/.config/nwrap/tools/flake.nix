{
  description = "Tools flake fixture: the base profile the launcher builds";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    # The test harness replaces this with the absolute path to its checkout, so
    # the base profile is always built from the working tree.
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
        env = { FIXTURE_BASE_ENV = "from-base-profile"; };
      };
    };
}
