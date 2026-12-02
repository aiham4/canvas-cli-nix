# canvas-cli for Nix and NixOS, with the fix that makes it work again.
# What it is and how to use it: README.md.
{
  description = "canvas-cli (Canvas LMS from the terminal) with a User-Agent fix";

  # Your config can replace this with its own nixpkgs
  # (inputs.nixpkgs.follows = "nixpkgs"), see README.md.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      # Built and tested on x86_64-linux; aarch64-linux should work too.
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forEachSystem = f:
        nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      # The program itself:  nix run github:aiham4/canvas-cli-nix -- --help
      packages = forEachSystem (pkgs: rec {
        canvas-cli = pkgs.callPackage ./package.nix { };
        default = canvas-cli;
      });

      # Adds pkgs.canvas-cli to your nixpkgs.
      overlays.default = final: prev: {
        canvas-cli = final.callPackage ./package.nix { };
      };

      # programs.canvas-cli options (address, token file, ...): module.nix
      nixosModules.default = import ./module.nix { homeManager = false; };
      homeManagerModules.default = import ./module.nix { homeManager = true; };
    };
}
