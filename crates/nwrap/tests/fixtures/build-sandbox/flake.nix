{
  description = "Fixture: a caller of lib.buildSandbox with an extra package and shell";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    sandboxLib.url = "path:@SANDBOX_LIB@";
    sandboxLib.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    { nixpkgs, sandboxLib, ... }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      base =
        profilePkgs:
        sandboxLib.lib.buildSandbox {
          pkgs = profilePkgs;
          interactiveShell = pkgs.zsh;
          packages = [
            pkgs.hello
            (
              (pkgs.runCommand "activation-fixture" { } ''
                mkdir -p "$out"
              '')
              // {
                activation = pkgs.writeShellScript "activation-fixture-script" ''
                  set -eu
                  printf '%s:%s\n' "$(id -u)" "$(id -g)" > /run/nwrap/activation-id
                  printf 'activated\n' > /etc/nwrap-activation
                '';
              }
            )
          ];
        };
      probeBase = script: base (pkgs // { nix = pkgs.writeShellScriptBin "nix" script; });
    in
    {
      packages.x86_64-linux = {
        sandboxBase = base pkgs;
        probeFixtures = pkgs.linkFarm "nwrap-nix-probe-fixtures" (
          builtins.mapAttrs (_: probeBase) {
            untrusted = ''
              set -eu
              test "$NIX_CONF_DIR" = /dev/null
              test "$NIX_USER_CONF_FILES" = /dev/null
              test -z "''${NIX_CONFIG+x}"
              test -r /etc/nwrap-activation
              test -S "$NIX_DAEMON_SOCKET_PATH"
              ${pkgs.coreutils-full}/bin/id -u > /workspace/probe-context
              ${pkgs.coreutils-full}/bin/id -G >> /workspace/probe-context
              ${pkgs.coreutils-full}/bin/stat -c '%d:%i' "$NIX_DAEMON_SOCKET_PATH" >> /workspace/probe-context
              echo 'fixture warning' >&2
              echo '{"trusted":false}'
            '';
            trusted = ''echo '{"trusted":true}' '';
            unknown = ''echo '{"trusted":null}' '';
            missing = "echo '{}'";
            notBoolean = ''echo '{"trusted":"false"}' '';
            malformed = "echo 'not JSON'";
            multiple = ''
              echo '{"trusted":false}'
              echo '{"trusted":true}'
            '';
            commandError = ''
              echo '{"trusted":false}'
              exit 1
            '';
            timedOut = "exec ${pkgs.coreutils-full}/bin/sleep 30";
          }
        );
      };
    };
}
