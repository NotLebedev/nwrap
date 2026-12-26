{ defaultPackage, buildSandbox }:
{ lib, config, pkgs, ... }:
let
  cfg = config.programs.nwrap;

  base = buildSandbox {
    inherit pkgs;
    inherit (cfg) packages interactiveShell;
  };

  json = pkgs.formats.json { };
  configData = {
    base = "${base}";
    containers = cfg.containers;
    inherit (cfg) mounts;
  } // lib.optionalAttrs (cfg.env != { }) {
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

    mounts = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Bind mount specs in HOST:CONTAINER[:ro|rw] form; CONTAINER[:ro|rw] mounts the same host path.";
    };
    containers = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Enable rootless container runtime support inside the sandbox by default. CLI --containers/--no-containers overrides.";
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
