# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Eric Leblond
{
  description = "tig-like terminal git history reviewer with Claude built in";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
    in
    {
      packages = forAllSystems (pkgs: rec {
        relu = pkgs.rustPlatform.buildRustPackage {
          pname = cargoToml.package.name;
          version = cargoToml.package.version;
          src = self;
          cargoLock.lockFile = ./Cargo.lock;

          nativeBuildInputs = [
            pkgs.pkg-config
            pkgs.makeWrapper
          ];
          buildInputs = [
            pkgs.zlib
          ];
          # The git2 crate needs libgit2 2.0 and nixpkgs has 1.9: let it build
          # its bundled copy, which the setup hook of nixpkgs forbids.
          preBuild = ''
            export LIBGIT2_NO_VENDOR=0
          '';
          # Tests create throw-away repositories and call git.
          nativeCheckInputs = [ pkgs.git ];

          # git is needed at run time to list revisions. The `claude` CLI is
          # deliberately taken from the user's PATH (it is unfree and carries
          # the user's own login).
          postInstall = ''
            wrapProgram $out/bin/relu \
              --suffix PATH : ${pkgs.lib.makeBinPath [ pkgs.git ]}
          '';

          meta = {
            description = "tig-like terminal git history reviewer with Claude built in";
            license = pkgs.lib.licenses.gpl3Plus;
            mainProgram = "relu";
          };
        };
        default = relu;
      });

      overlays.default = final: prev: {
        relu = self.packages.${final.stdenv.hostPlatform.system}.relu;
      };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.relu ];
          packages = [
            pkgs.cargo
            pkgs.rustc
            pkgs.clippy
            pkgs.rustfmt
            pkgs.rust-analyzer
            pkgs.git
          ];
        };
      });
    };
}
