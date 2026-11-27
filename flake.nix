{
  description = "Nytra, a desktop Navidrome client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    nixpkgs-unstable.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { nixpkgs, nixpkgs-unstable, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      unstable = nixpkgs-unstable.legacyPackages.${system};
      nytra = pkgs.callPackage ./packaging/nix/package.nix {
        # kstring 2.0.5 needs Rust 1.96. Use stable for the system libraries.
        rustPlatform = pkgs.makeRustPlatform {
          inherit (unstable) rustc cargo;
        };
      };
    in
    {
      packages.${system} = {
        inherit nytra;
        default = nytra;
      };

      # The package's native dependencies, the same Rust as its build (with
      # clippy and rustfmt from that release), and what wrapGAppsHook3 sets
      # for the installed app, so `cargo run` finds TLS and the GStreamer
      # plugins too.
      devShells.${system}.default = pkgs.mkShell {
        inputsFrom = [ nytra ];
        packages = with unstable; [
          clippy
          rustfmt
        ];
        GIO_EXTRA_MODULES = "${pkgs.glib-networking}/lib/gio/modules";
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
