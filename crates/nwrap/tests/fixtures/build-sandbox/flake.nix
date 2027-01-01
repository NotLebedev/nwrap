{
  description = "Fixture: a caller of lib.buildSandbox with extra packages and shell";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    sandboxLib.url = "path:@SANDBOX_LIB@";
    sandboxLib.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    { nixpkgs, sandboxLib, ... }:
    let
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      hook =
        name: script:
        pkgs.runCommand name { passthru.activation = pkgs.writeShellScript name script; } ''
          mkdir -p "$out"
        '';
      base =
        profilePkgs:
        sandboxLib.lib.buildSandbox {
          pkgs = profilePkgs;
          interactiveShell = pkgs.zsh;
          packages = [
            pkgs.hello
            pkgs.openssl
            # Deliberately reversed: activation follows package names, not list order.
            (hook "activation-second" ''
              printf ' second\n' >> /etc/nwrap-activation
            '')
            (hook "activation-first" ''
              set -eu
              test "$HOME" = /root
              test "$PATH" = /run/nwrap/profile/bin
              test -z "''${PAYLOAD_ONLY+x}"
              test -r /etc/ssl/certs/ca-certificates.crt
              grep -Fq "$NWRAP_USER:x:$NWRAP_UID:$NWRAP_GID::$NWRAP_HOME:" /etc/passwd
              grep -Fq "$NWRAP_USER:x:$NWRAP_GID:" /etc/group
              printf '%s:%s\n' "$(id -u)" "$(id -g)" > /run/nwrap/activation-id
              cat /proc/$$/status > /run/nwrap/activation-status
              printf first > /etc/nwrap-activation
            '')
          ];
        };
      probeBase = script: base (pkgs // { nix = pkgs.writeShellScriptBin "nix" script; });
    in
    {
      packages.x86_64-linux = {
        sandboxBase = base pkgs;
        failingActivation = sandboxLib.lib.buildSandbox {
          inherit pkgs;
          packages = [
            (hook "activation-failure" ''
              echo 'fixture activation failed'
              exit 42
            '')
          ];
        };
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
