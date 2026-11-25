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
    };
}
