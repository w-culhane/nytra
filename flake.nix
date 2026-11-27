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
      nixpkgs,
      nixpkgs-unstable,
      crane,
      ...
    }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      unstable = nixpkgs-unstable.legacyPackages.${system};
      nytra = pkgs.callPackage ./packaging/nix/package.nix {
        # kstring 2.0.5 needs Rust 1.96. Use stable for the system libraries.
        craneLib = (crane.mkLib pkgs).overrideScope (
          _: _: {
            inherit (unstable)
              cargo
              clippy
              rustc
              rustfmt
              ;
          }
        );
      };
    in
    {
      packages.${system} = {
        inherit nytra;
        default = nytra;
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
