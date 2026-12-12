{ ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      inherit (pkgs) lib;
      sources = pkgs.callPackage ./_sources/generated.nix { };
      models = import ./drv/models.nix { inherit sources; };
    in
    {
      packages = rec {
        default = sstt-daemon;
        sstt-daemon = pkgs.callPackage ./drv/sstt-daemon.nix { };
        speech-cpp = pkgs.callPackage ./drv/speech-cpp.nix {
          source = sources.speech-cpp;
        };
        speech-cpp-vulkan = speech-cpp.override { backend = "vulkan"; };
        speech-cpp-rocm = speech-cpp.override { backend = "rocm"; };
        sstt-addon = pkgs.callPackage ./drv/sstt-addon.nix { };
      }
      // lib.mapAttrs' (name: lib.nameValuePair "model-${name}") (
        lib.filterAttrs (_: lib.isDerivation) models
      );
    };
}
