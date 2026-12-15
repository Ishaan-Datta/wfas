{
  description = "Linux desktop audio streaming server";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      rev = self.shortRev or self.dirtyShortRev or "dirty";
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: lib.genAttrs supportedSystems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      overlays.default = final: _: {
        wfas-server = final.callPackage ./package.nix { inherit rev; };
      };

      packages = forAllSystems (pkgs: {
        wfas-server = pkgs.callPackage ./package.nix { inherit rev; };
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.wfas-server;
      });

      nixosModules.default =
        { lib, pkgs, ... }:
        {
          imports = [ ./modules/wfas-server.nix ];
          services.wfas-server.package =
            lib.mkDefault
              self.packages.${pkgs.stdenv.hostPlatform.system}.wfas-server;
        };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            just
            pulseaudio
          ];
          shellHook = ''
            just
          '';
        };
      });
    };
}
