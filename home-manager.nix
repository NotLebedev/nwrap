{ defaultPackage, buildSandbox }:
{
  lib,
  config,
  pkgs,
  ...
}:
let
  cfg = config.programs.nwrap;

  base = buildSandbox cfg.package {
    inherit pkgs;
    inherit (cfg) packages interactiveShell containersConfig;
  };

  json = pkgs.formats.json { };
  configData = {
    base = "${base}";
    containers = cfg.containers;
    trusted_directories = cfg.trustedDirectories;
    inherit (cfg) mounts;
  }
  // lib.optionalAttrs (cfg.env != { }) {
    inherit (cfg) env;
  };
in
{
  options.programs.nwrap = {
    enable = lib.mkEnableOption "nwrap";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPackage;
      description = "The nwrap package to install.";
    };

    packages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
      description = "Extra packages installed in the sandbox base profile.";
    };

    interactiveShell = lib.mkOption {
      type = lib.types.package;
      default = pkgs.bashInteractive;
      description = "Interactive shell used when nwrap is run without a command.";
    };

    trustedDirectories = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "/home/alice/src/*" ];
      description = ''
        Absolute glob patterns for working directories nwrap may automatically
        bind read-write. Matches the resolved path; * stays within a path
        component and ** can span components. An empty list allows none.
        Use --allow-untrusted-workspace to override for one run.
      '';
    };

    mounts = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Mount specs in HOST:CONTAINER[:ro|rw|ro+w] form; CONTAINER[:ro|rw|ro+w] mounts the same host path. ro+w uses a temporary writable overlay.";
    };
    containers = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Enable rootless container runtime support inside the sandbox by default. CLI --containers/--no-containers overrides.";
    };

    containersConfig = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = lib.literalExpression "./containers";
      description = ''
        Directory to use as the sandbox's /etc/containers instead of the bundled
        policy and short-name aliases. Use a Nix path or a store directory. Do not
        include credentials: these files go in the Nix store.
      '';
    };

    env = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Environment variables set inside the sandbox.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
    xdg.configFile."nwrap/config.json".source = json.generate "nwrap-config.json" configData;
  };
}
