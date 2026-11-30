{
  pkgs,
  packages ? [ ],
  env ? { },
  interactiveShell ? pkgs.bashInteractive,
}:
let
  lib = pkgs.lib;
  caBundle = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
  fixedEnv = {
    HOME = "/home/nixdev";
    NIX_REMOTE = "daemon";
    NIX_EXTRA_EXPERIMENTAL_FEATURES = "nix-command flakes";
    SSL_CERT_FILE = caBundle;
    NIX_SSL_CERT_FILE = caBundle;
    NODE_EXTRA_CA_CERTS = caBundle;
    TMPDIR = "/tmp";
  };
  reservedEnv = [ "PATH" ] ++ builtins.attrNames fixedEnv;
  customEnv =
    if !builtins.isAttrs env then
      throw "buildSandbox: env must be an attribute set"
    else
      let
        names = builtins.attrNames env;
        invalidNames = builtins.filter (name: builtins.match "[A-Za-z_][A-Za-z0-9_]*" name == null) names;
        reservedNames = builtins.filter (name: builtins.elem name reservedEnv) names;
      in
      if invalidNames != [ ] then
        throw "buildSandbox: invalid environment variable names: ${builtins.concatStringsSep ", " invalidNames}"
      else if reservedNames != [ ] then
        throw "buildSandbox: env cannot set launcher-owned variables: ${builtins.concatStringsSep ", " reservedNames}"
      else
        env;
  exports =
    values:
    lib.mapAttrsToList (name: value: "export ${name}=${lib.escapeShellArg (toString value)}") values;
  shellExe = lib.getExe interactiveShell;
  enter = pkgs.writeShellScript "podman-nix-dev-enter" ''
    set -euo pipefail
    ${builtins.concatStringsSep "\n" (exports customEnv)}
    ${builtins.concatStringsSep "\n" (exports fixedEnv)}
    exec "$@"
  '';
in
pkgs.buildEnv {
  name = "podman-nix-dev-sandbox-base";
  paths = [
    pkgs.bashInteractive
    pkgs.coreutils-full
    pkgs.findutils
    pkgs.gnugrep
    pkgs.gnused
    pkgs.cacert
  ]
  ++ packages
  ++ [ interactiveShell ];
  pathsToLink = [
    "/bin"
    "/etc/ssl/certs"
  ];
  postBuild = ''
    ln -s ${enter} "$out/enter"
    ln -s ${shellExe} "$out/shell"
  '';
}
