{
  description = "nwrap: a bubblewrap sandbox launcher and Nix helper";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    crane.url = "github:ipetkov/crane";

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      nixpkgs,
      crane,
      rust-overlay,
      ...
    }:
    let
      # Only x86_64-linux is built and tested here; exposing other systems
      # would be an untested promise, so the flake does not make it.
      system = "x86_64-linux";

      pkgs = import nixpkgs {
        inherit system;
        overlays = [ (import rust-overlay) ];
      };

      buildSandbox = import ./lib/build-sandbox.nix;
      cargoToml = fromTOML (builtins.readFile ./Cargo.toml);

      # The toolchain is pinned by `rust-toolchain.toml`; `rust-overlay` is
      # only the adapter that turns that file into derivations crane can
      # consume (cargo, rustc, clippy, rustfmt, rust-analyzer, rust-src).
      rustBin = rust-overlay.lib.mkRustBin { } pkgs;
      toolchain = rustBin.fromRustupToolchainFile ./rust-toolchain.toml;

      craneLib = (crane.mkLib pkgs).overrideToolchain (_: toolchain);

      commonArgs = {
        pname = "nwrap";
        version = cargoToml.workspace.package.version;
        src = craneLib.cleanCargoSource ./.;
        cargoExtraArgs = "--locked --workspace";
        strictDeps = true;
        env = {
          NWRAP_SETPRIV = pkgs.lib.getExe' pkgs.util-linux "setpriv";
          NWRAP_FINDMNT = pkgs.lib.getExe' pkgs.util-linux "findmnt";
          NWRAP_CA_BUNDLE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
        };
      };

      cargoArtifacts = craneLib.buildDepsOnly commonArgs;

      package = craneLib.buildPackage (
        commonArgs
        // {
          inherit cargoArtifacts;
          postInstall = ''
            mkdir -p "$out/libexec"
            mv "$out/bin/nwrap-enter" "$out/libexec/"
          '';
          meta.mainProgram = "nwrap";
        }
      );
    in
    {
      packages.${system}.default = package;

      checks.${system} = {
        format = craneLib.cargoFmt { inherit (commonArgs) src; };

        lints = craneLib.cargoClippy (
          commonArgs
          // {
            inherit cargoArtifacts;
            cargoClippyExtraArgs = "--all-targets --all-features -- -D warnings";
          }
        );

        shellcheck =
          let
            scripts = (buildSandbox package { inherit pkgs; }).shellScripts;
            shellcheck = pkgs.lib.getExe pkgs.shellcheck-minimal;
          in
          pkgs.runCommand "nwrap-shellcheck" { } ''
            ${shellcheck} ${pkgs.lib.escapeShellArgs (builtins.attrValues scripts)}
            touch "$out"
          '';

        tests = craneLib.cargoTest (
          commonArgs
          // {
            inherit cargoArtifacts;
          }
        );
      };

      devShells.${system}.default = craneLib.devShell {
        inherit (commonArgs) env;
        packages = with pkgs; [
          bubblewrap
          just
        ];
      };
      lib.buildSandbox = buildSandbox package;

      homeManagerModules.default = import ./home-manager.nix {
        defaultPackage = package;
        inherit buildSandbox;
      };
    };
}
