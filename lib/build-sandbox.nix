{
  pkgs,
  packages ? [ ],
  interactiveShell ? pkgs.bashInteractive,
  containersConfig ? null,
}:
let
  lib = pkgs.lib;
  caBundle = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
  daemonSocket = "/nix/var/nix/daemon-socket/socket";
  fixedEnv = {
    NIX_REMOTE = "daemon";
    NIX_DAEMON_SOCKET_PATH = daemonSocket;
    NIX_CONFIG = "experimental-features = nix-command flakes";
    SSL_CERT_FILE = caBundle;
    NIX_SSL_CERT_FILE = caBundle;
    NODE_EXTRA_CA_CERTS = caBundle;
    TMPDIR = "/tmp";
    # Prevent host session setup in interactive shells from replacing the
    # sandbox PATH with host-only directories.
    __NIXOS_SET_ENVIRONMENT_DONE = "1";
    __NIX_DARWIN_SET_ENVIRONMENT_DONE = "1";
    __HM_SESS_VARS_SOURCED = "1";
  };
  # The launcher rejects config and --env names listed in this file.
  reservedEnv = [
    "PATH"
    "HOME"
    "NWRAP_UID"
    "NWRAP_GID"
    "NWRAP_USER"
  ]
  ++ builtins.attrNames fixedEnv;
  exports =
    values:
    lib.mapAttrsToList (name: value: "export ${name}=${lib.escapeShellArg (toString value)}") values;
  shellExe = lib.getExe interactiveShell;

  # Use the same policy and short-name aliases as NixOS, without host settings.
  containerConfigFiles = pkgs.linkFarm "nwrap-container-config" (
    if containersConfig == null then
      {
        "etc/containers/policy.json" = "${pkgs.skopeo.policy}/default-policy.json";
        "etc/containers/registries.conf.d/000-shortnames.conf" = pkgs.containers-shortnames.shortnames;
      }
    else if builtins.isPath containersConfig || lib.types.pathInStore.check containersConfig then
      {
        "etc/containers" = containersConfig;
      }
    else
      throw "buildSandbox: containersConfig must be a Nix path or a store directory"
  );

  # Run package activation scripts in package-name order. Validate them while
  # building the profile so malformed packages do not fail only at startup.
  activationScripts = map (package: package.activation) (
    lib.sort (left: right: left.name < right.name) (
      builtins.filter (package: package ? activation && package.activation != null) packages
    )
  );
  activationChecks = ''
    for script in ${lib.escapeShellArgs activationScripts}; do
      if [ ! -f "$script" ] || [ ! -x "$script" ]; then
        echo "buildSandbox: activation $script must be an executable regular file" >&2
        exit 1
      fi
    done
  '';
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
      printf 'root:x:0:0::/root:/run/nwrap/profile/bin/sh\n%s:x:%s:%s::%s:/run/nwrap/profile/bin/sh\n' \
        "''${NWRAP_USER:-nixdev}" "$NWRAP_UID" "$NWRAP_GID" "''${NWRAP_HOME:-/home/nixdev}" > /etc/passwd
    fi
    if [ ! -e /etc/group ]; then
      printf 'root:x:0:\n%s:x:%s:\n' "''${NWRAP_USER:-nixdev}" "$NWRAP_GID" > /etc/group
    fi

    ${lib.concatMapStringsSep "\n" lib.escapeShellArg activationScripts}
  '';

  # Run by entry after dropping privileges, so the daemon sees the same
  # credentials and mounts here as it will see from the payload.
  checkNixAndExec = pkgs.writeShellScript "nwrap-check-nix-and-exec" ''
    set -eu
    refuse() {
      printf 'nwrap: not safe to run on this host: %s\n' "$1" >&2
      exit 2
    }

    # Ignore per-user and system Nix settings for this query. It must check
    # nwrap's shared daemon, even if the payload config selects another store.
    info=$(${lib.getExe' pkgs.coreutils-full "env"} -i \
      NIX_REMOTE=daemon NIX_DAEMON_SOCKET_PATH=${daemonSocket} \
      NIX_CONF_DIR=/dev/null NIX_USER_CONF_FILES=/dev/null \
      ${lib.getExe' pkgs.coreutils-full "timeout"} --kill-after=1s 5s \
      ${lib.getExe' pkgs.nix "nix"} --extra-experimental-features nix-command store info --json </dev/null) || {
      case $? in
        124|137) refuse 'Nix daemon trust check timed out' ;;
        *) refuse 'could not query the local Nix daemon' ;;
      esac
    }
    trust=$(printf '%s' "$info" | ${lib.getExe pkgs.jq} -cs \
      'if length == 1 and (.[0] | type) == "object" then .[0].trusted else null end') \
      || refuse 'could not read the Nix daemon trust result'
    case $trust in
      false) exec -- "$@" ;;
      true) refuse 'the local Nix daemon trusts this user; remove that trust before running nwrap' ;;
      *) refuse 'the local Nix daemon did not report whether this user is trusted' ;;
    esac
  '';
  # Start as namespace root after Bubblewrap sets up the mounts. Give the user
  # ownership of the listed private home directories and temporary overlay
  # roots, then run activation and drop privileges for the payload.
  enter = pkgs.writeShellScript "nwrap-enter" ''
    set -euo pipefail
    profile=$(cd "$(dirname "$0")" && pwd -P)
    uid=$NWRAP_UID
    gid=$NWRAP_GID
    home=$HOME

    # The launcher skips directories hidden by later binds. Before chowning
    # each remaining directory, check that it still lives on the root tmpfs.
    root_dev=$(${lib.getExe' pkgs.coreutils-full "stat"} -c %d /)
    while [ "$1" != -- ]; do
      if [ ! -d "$1" ] || [ -L "$1" ] ||
         [ "$(${lib.getExe' pkgs.coreutils-full "stat"} -c %d -- "$1")" != "$root_dev" ]; then
        printf 'nwrap: not a private home directory: %s\n' "$1" >&2
        exit 1
      fi
      ${lib.getExe' pkgs.coreutils-full "chown"} --no-dereference -- "$uid:$gid" "$1"
      shift
    done
    shift

    own_overlay() (
      [ -d "$1" ] && [ ! -L "$1" ] || return 1
      IFS= read -r -d "" target < <(${lib.getExe' pkgs.coreutils-full "realpath"} -ez -- "$1") || return 1
      IFS= read -r -d "" lexical < <(${lib.getExe' pkgs.coreutils-full "realpath"} -sz -- "$1") || return 1
      [ "$target" = "$lexical" ] || return 1

      # Keep the checked inode even if a host-backed ancestor moves. The
      # trailing /. requires a directory even if the path changes at open.
      exec {fd}<"$target/." || return 1
      pinned=/proc/self/fd/$fd
      fdinfo=/proc/self/fdinfo/$fd
      [ "$(${lib.getExe' pkgs.coreutils-full "stat"} -f -c %T -- \
        /proc /proc/self/fd "$fdinfo" /proc/self/mountinfo)" = $'proc\nproc\nproc\nproc' ] || return 1
      [ -d "$pinned" ] || return 1
      [ "$(${lib.getExe' pkgs.coreutils-full "stat"} -Lc '%u:%g' -- "$pinned")" = '0:0' ] || return 1
      # The private overlay is a different filesystem from its parent. A
      # subdirectory has the same mount ID as the root, but not this boundary.
      device=$(${lib.getExe' pkgs.coreutils-full "stat"} -Lc %d -- "$pinned") || return 1
      parent_device=$(${lib.getExe' pkgs.coreutils-full "stat"} -Lc %d -- "$pinned/..") || return 1
      [ "$device" != "$parent_device" ] || return 1
      mount_id=
      while read -r key value; do
        if [ "$key" = mnt_id: ]; then
          mount_id=$value
          break
        fi
      done < "$fdinfo"
      [[ $mount_id =~ ^[0-9]+$ ]] || return 1
      mnt=$(${lib.getExe' pkgs.coreutils-full "env"} -i ${lib.getExe' pkgs.util-linux "findmnt"} \
        -krn -o FSTYPE,FSROOT,FS-OPTIONS --id "$mount_id" --mountpoint "$target") || return 1
      case "$mnt" in
        overlay\ /\ *,upperdir=/tmp-overlay-upper-*) ;;
        *) return 1 ;;
      esac
      # Follow the FD magic link as an intermediate component, not a mutable
      # destination path. The final component (.) is the pinned directory.
      ${lib.getExe' pkgs.coreutils-full "chown"} --no-dereference -- "$uid:$gid" "$pinned/." || return 1
      ${lib.getExe' pkgs.coreutils-full "chmod"} 0700 -- "$pinned/." || return 1
      exec {fd}<&-
    )

    while [ "$1" != -- ]; do
      if ! own_overlay "$1"; then
        printf 'nwrap: not a private temporary overlay root: %s\n' "$1" >&2
        exit 1
      fi
      shift
    done
    shift

    # Activation runs with a fixed environment and no capabilities at all, so a
    # repository's configuration cannot steer it or bypass file permissions.
    # Its stdin/stdout stay apart from the payload's; a failure is reported with
    # its own exit code.
    if ! env -i PATH="$profile/bin" HOME=/root \
      NWRAP_UID="$uid" NWRAP_GID="$gid" NWRAP_USER="''${NWRAP_USER:-}" \
      NWRAP_HOME="$home" \
      ${lib.getExe' pkgs.util-linux "setpriv"} \
      --reuid 0 --regid 0 --clear-groups \
      --inh-caps=-all --ambient-caps=-all --bounding-set=-all --no-new-privs \
      "$profile"/activate </dev/null >&2; then
      exit 66
    fi

    unset NWRAP_UID NWRAP_GID NWRAP_USER
    ${builtins.concatStringsSep "\n    " (exports fixedEnv)}
    exec "$profile"/bin/setpriv --reuid "$uid" --regid "$gid" --clear-groups \
      --bounding-set=-all --no-new-privs -- "$profile"/check-nix-and-exec "$@"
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
      pkgs.nix
      pkgs.cacert
      pkgs.util-linux
      containerConfigFiles
    ]
    ++ packages
    ++ [ interactiveShell ];
    pathsToLink = [
      "/bin"
      "/etc"
    ];
    postBuild = ''
      ${activationChecks}
      if [ ! -d "$out/etc/containers" ]; then
        echo "buildSandbox: containersConfig must point to a directory" >&2
        exit 1
      fi
      install -m755 ${activate} "$out/activate"
      install -m755 ${enter} "$out/enter"
      install -m755 ${checkNixAndExec} "$out/check-nix-and-exec"
      ln -sf ${shellExe} "$out/shell"
      printf '%s\n' ${lib.escapeShellArgs reservedEnv} > "$out/reserved-env"
    '';
  };
in
self
