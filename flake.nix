# canvas-cli (Canvas LMS from the terminal), its source and how to install
# What it is and how to use it: README.md.
{
  description = "canvas-cli (Canvas LMS from the terminal) with browser sign-in";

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
      # The program itself:  nix run github:am-erican57/canvas-cli-nix -- --help
      packages = forEachSystem (pkgs: rec {
        canvas-cli = pkgs.callPackage ./package.nix { };
        default = canvas-cli;
      });

      # Working on the code:  nix develop, then cargo build / test / run.
      devShells = forEachSystem (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.canvas-cli ];
          packages = [ pkgs.clippy pkgs.rustfmt pkgs.rust-analyzer ];
          OPENSSL_NO_VENDOR = 1;
        };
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
