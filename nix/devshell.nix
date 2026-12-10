{ inputs, ... }:
{
  imports = [ inputs.devshell.flakeModule ];
  perSystem =
    { pkgs, ... }:
    {
      devshells.default =
        let
          inherit (pkgs) lib;
        in
        {
          env = [
            {
              # devshell has no stdenv setup hooks, so find_package needs the prefixes spelled out.
              name = "CMAKE_PREFIX_PATH";
              value = lib.makeSearchPath "" [
                (lib.getDev pkgs.fcitx5)
                pkgs.kdePackages.extra-cmake-modules
              ];
            }
          ];
          devshell.packages = builtins.attrValues {
            inherit (pkgs)
              rust-combined
              gcc
              cmake
              gnumake
              pkg-config
              clang-tools
              ;
          };
        };
    };
}
