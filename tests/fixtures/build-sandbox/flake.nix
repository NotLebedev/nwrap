{
  description = "Fixture: a caller of lib.buildSandbox with an extra package and shell";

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
        packages = [
          pkgs.hello
          ((pkgs.runCommand "activation-fixture" { } ''
            mkdir -p "$out"
          '') // {
            activation = pkgs.writeShellScript "activation-fixture-script" ''
              set -eu
              printf '%s:%s\n' "$(id -u)" "$(id -g)" > /run/nwrap/activation-id
              printf 'activated\n' > /etc/nwrap-activation
            '';
          })
        ];
      };
    };
}
