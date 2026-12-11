{ ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      inherit (pkgs) lib;
      models = pkgs.callPackage ./drv/models.nix { };
    in
    {
      packages = rec {
        default = sstt-daemon;
        sstt-daemon = pkgs.callPackage ./drv/sstt-daemon.nix { };
        speech-cpp = pkgs.callPackage ./drv/speech-cpp.nix { };
        sstt-addon = pkgs.callPackage ./drv/sstt-addon.nix { };
      }
      // lib.mapAttrs' (name: lib.nameValuePair "model-${name}") (
        lib.filterAttrs (_: lib.isDerivation) models
      );
    };
}
