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

  # Packages that ship an `activation` script get it run as sandbox root before
  # the payload starts. Sorting by name keeps the order deterministic.
  activationPackages = lib.sort (
    left: right: left.name < right.name
  ) (
    builtins.filter (package: package ? activation && package.activation != null) packages
  );
  activationLinks = lib.concatMapStringsSep "\n" (
    package: ''
      if [ ! -f "${package.activation}" ] || [ ! -x "${package.activation}" ]; then
        echo "buildSandbox: activation ${package.name} must be an executable regular file" >&2
        exit 1
      fi
      if [ -e "$out/share/nwrap/activate/${package.name}" ] || [ -L "$out/share/nwrap/activate/${package.name}" ]; then
        echo "buildSandbox: two packages provide an activation script named ${package.name}" >&2
        exit 1
      fi
      ln -s ${package.activation} "$out/share/nwrap/activate/${package.name}"
    ''
  ) activationPackages;

  # Runs as container root without capabilities: make the profile's /etc entries
  # visible, provide the identity database the sandbox lacks, then run the
  # packages' activation scripts. It owns the tmpfs root, so it can write /etc
  # and /run. Elsewhere normal file permissions apply: without capabilities it
  # cannot bypass them, although world-writable files remain writable.
  activate = pkgs.writeShellScript "nwrap-activate" ''
    set -euo pipefail
    umask 0022
    mkdir -p -m 700 /root

    # Locate the profile through `$0`; embedding its store path here while the
    # profile links to this script would make the two derivations cyclic.
    profile=$(cd "$(dirname "$0")" && pwd -P)

    # The profile's /etc entries become symlinks in the tmpfs /etc, so packages
    # can ship configuration (the CA certificates by default). This happens
    # before the activation scripts, so they can neither replace nor remove a
    # profile entry. Mounts placed by the launcher win: /etc/hosts and
    # /etc/resolv.conf come from the host.
    for source in "$profile"/etc/*; do
      [ -e "$source" ] || continue
      name=$(basename "$source")
      if [ -e "/etc/$name" ] || [ -L "/etc/$name" ]; then
        continue
      fi
      ln -s "$source" "/etc/$name"
    done

    # The sandbox has no NSS database. Describe the only two identities that
    # exist inside the namespace, so `getent`, `git`, and friends work.
    if [ ! -e /etc/passwd ]; then
      printf 'root:x:0:0::/root:/run/nwrap/profile/bin/sh\n%s:x:%s:%s::${fixedEnv.HOME}:/run/nwrap/profile/bin/sh\n' \
        "''${NWRAP_USER:-nixdev}" "$NWRAP_UID" "$NWRAP_GID" > /etc/passwd
    fi
    if [ ! -e /etc/group ]; then
      printf 'root:x:0:\n%s:x:%s:\n' "''${NWRAP_USER:-nixdev}" "$NWRAP_GID" > /etc/group
    fi

    for script in "$profile"/share/nwrap/activate/*; do
      [ -x "$script" ] || continue
      "$script"
    done
  '';

  # Starts as root and leaves as the invoking user: the payload must never hold
  # capabilities, and must not be able to undo what activation did.
  entry = pkgs.writeShellScript "nwrap-entry" ''
    set -euo pipefail
    profile=$(cd "$(dirname "$0")" && pwd -P)
    uid=$NWRAP_UID
    gid=$NWRAP_GID

    # Activation runs with a fixed environment and no capabilities at all, so a
    # repository's configuration cannot steer it or bypass file permissions.
    # Its stdin/stdout stay apart from the payload's; a failure is reported with
    # its own exit code.
    if ! env -i PATH="$profile/bin" HOME=/root \
      NWRAP_UID="$uid" NWRAP_GID="$gid" NWRAP_USER="''${NWRAP_USER:-}" \
      ${lib.getExe' pkgs.util-linux "setpriv"} \
      --reuid 0 --regid 0 --clear-groups \
      --inh-caps=-all --ambient-caps=-all --bounding-set=-all --no-new-privs \
      "$profile"/activate </dev/null >&2; then
      exit 66
    fi

    unset NWRAP_UID NWRAP_GID NWRAP_USER
    exec "$profile"/bin/setpriv --reuid "$uid" --regid "$gid" --clear-groups \
      --bounding-set=-all --no-new-privs -- "$profile"/enter "$@"
  '';

  # Executes the payload as the invoking user with the configured environment.
  enter = pkgs.writeShellScript "nwrap-enter" ''
    set -euo pipefail
    ${builtins.concatStringsSep "\n" (exports customEnv)}
    ${builtins.concatStringsSep "\n" (exports fixedEnv)}
    exec "$@"
  '';

  self = pkgs.buildEnv {
    name = "nwrap-sandbox-base";
    paths = [
      pkgs.bashInteractive
      pkgs.bubblewrap
      pkgs.coreutils-full
      pkgs.findutils
      pkgs.gnugrep
      pkgs.gnused
      pkgs.cacert
      pkgs.util-linux
    ]
    ++ packages
    ++ [ interactiveShell ];
    pathsToLink = [
      "/bin"
      "/etc"
    ];
    postBuild = ''
      mkdir -p "$out/share/nwrap/activate"
      ${activationLinks}
      install -m755 ${activate} "$out/activate"
      install -m755 ${entry} "$out/entry"
      install -m755 ${enter} "$out/enter"
      ln -sf ${shellExe} "$out/shell"
    '';
  };
in
self
