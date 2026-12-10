{
  description = "Nytra, a desktop Navidrome client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    # Builds the dependencies in their own derivation, so a change to Nytra
    # rebuilds only its own crates.
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      ...
    }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      craneLib = crane.mkLib pkgs;
      nytra = pkgs.callPackage ./packaging/nix/package.nix { inherit craneLib; };
    in
    {
      packages.${system} = {
        inherit nytra;
        default = nytra;
      };

      overlays.default = final: _prev: {
        nytra = final.callPackage ./packaging/nix/package.nix {
          craneLib = crane.mkLib final;
        };
      };

      homeManagerModules = {
        nytra = import ./packaging/nix/hm-module.nix self;
        default = self.homeManagerModules.nytra;
      };

      checks.${system} = {
        inherit nytra;

        # The package skips the tests, so they run here.
        nytra-tests = craneLib.cargoTest (
          nytra.commonArgs // nytra.testArgs // { inherit (nytra) cargoArtifacts; }
        );

        nytra-clippy = craneLib.cargoClippy (
          nytra.commonArgs
          // {
            inherit (nytra) cargoArtifacts;
            cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          }
        );

        nytra-fmt = craneLib.cargoFmt {
          inherit (nytra.commonArgs) pname version src;
        };
      };

      # The package's native dependencies, the same Rust as its build (with
      # clippy and rustfmt from that release), and runtime libraries (winit,
      # OpenGL/Wayland/X11, GStreamer plugins) so `cargo run` behaves the same.
      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ nytra ];
        packages = with pkgs; [
          clippy
          rustfmt
          mold
        ];
        # GNU ld spends ~10 s linking the 850 MB debug binary; mold a few.
        # Only the devShell links with it; the package keeps the default.
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath nytra.runtimeLibs;
        GST_PLUGIN_SYSTEM_PATH_1_0 = nytra.gstPluginPath;
        RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
      };
    };
}
