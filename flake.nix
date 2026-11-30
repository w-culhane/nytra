{
  description = "Nytra, a desktop Navidrome client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    nixpkgs-unstable.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Builds the dependencies in their own derivation, so a change to Nytra
    # rebuilds only its own crates.
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      nixpkgs-unstable,
      crane,
      ...
    }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      unstable = nixpkgs-unstable.legacyPackages.${system};
      # kstring 2.0.5 needs Rust 1.96. Use stable for the system libraries.
      mkCraneLib =
        targetPkgs:
        let
          targetUnstable = nixpkgs-unstable.legacyPackages.${targetPkgs.stdenv.hostPlatform.system};
        in
        (crane.mkLib targetPkgs).overrideScope (
          _: _: {
            inherit (targetUnstable)
              cargo
              clippy
              rustc
              rustfmt
              ;
          }
        );
      craneLib = mkCraneLib pkgs;
      nytra = pkgs.callPackage ./packaging/nix/package.nix { inherit craneLib; };
    in
    {
      packages.${system} = {
        inherit nytra;
        default = nytra;
      };

      overlays.default = final: _prev: {
        nytra = final.callPackage ./packaging/nix/package.nix {
          craneLib = mkCraneLib final;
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
      # clippy and rustfmt from that release), and what wrapGAppsHook3's
      # wrapper sets for the installed app, so `cargo run` behaves the same.
      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ nytra ];
        packages = with unstable; [
          clippy
          rustfmt
        ];
        # Without the GTK and GSettings schemas WebKit lays the page out in
        # a viewport a few pixels across, so the window looks blank. The
        # hooks collect them in GSETTINGS_SCHEMAS_PATH, but GTK reads
        # XDG_DATA_DIRS, and only the wrapper copies one into the other.
        shellHook = ''
          export XDG_DATA_DIRS="$GSETTINGS_SCHEMAS_PATH''${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}"
        '';
        GIO_EXTRA_MODULES = "${pkgs.dconf.lib}/lib/gio/modules:${pkgs.glib-networking}/lib/gio/modules";
        GDK_PIXBUF_MODULE_FILE = "${pkgs.librsvg}/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache";
        GST_PLUGIN_SYSTEM_PATH_1_0 = pkgs.lib.makeSearchPathOutput "lib" "lib/gstreamer-1.0" (
          with pkgs.gst_all_1;
          [
            gstreamer
            gst-plugins-base
            gst-plugins-good
            gst-libav
          ]
        );
        RUST_SRC_PATH = "${unstable.rustPlatform.rustLibSrc}";
      };
    };
}
