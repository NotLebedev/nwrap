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

      # Runs as sandbox root before the payload; the integration test checks
      # which identities activation and the payload saw. `activation` is the
      # attribute `buildSandbox` looks for.
      fixture-activation = pkgs.runCommand "nwrap-fixture-activation" { } ''
        mkdir -p $out
      '' // {
        activation = pkgs.writeShellScript "nwrap-fixture-activation-script" ''
          echo "$(id -u):$(id -g)" > /run/nwrap/activation-id
          echo activated > /etc/nwrap-activation
        '';
      };
    in
    {
      packages.x86_64-linux.sandboxBase = sandboxLib.lib.buildSandbox {
        inherit pkgs;
        interactiveShell = pkgs.zsh;
        packages = [ pkgs.hello fixture-activation ];
        env = { FIXTURE_BASE_ENV = "from-base-profile"; };
      };
    };
}
