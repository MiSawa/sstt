{ inputs, ... }:
{
  imports = [ inputs.devshell.flakeModule ];
  perSystem =
    { pkgs, ... }:
    {
      devshells.default =
        let
          inherit (pkgs) lib;
          fcitx5 = pkgs.qt6Packages.fcitx5-with-addons.override { addons = [ pkgs.fcitx5-skk ]; };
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
          commands = [
            {
              name = "probe-build";
              help = "configure and build addon/ into $PRJ_ROOT/build";
              command = ''
                cmake -S "$PRJ_ROOT/addon" -B "$PRJ_ROOT/build" && cmake --build "$PRJ_ROOT/build"
              '';
            }
            {
              name = "probe-run";
              help = "replace the running fcitx5 with one that also loads sstt-probe";
              # The wrapper prefixes FCITX_ADDON_DIRS and suffixes XDG_DATA_DIRS with its own paths, so the probe stage dir goes in through the environment.
              command = ''
                export FCITX_ADDON_DIRS="$PRJ_ROOT/build/stage/lib/fcitx5"
                export XDG_DATA_DIRS="$PRJ_ROOT/build/stage/share:''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
                exec ${lib.getExe' fcitx5 "fcitx5"} -r --verbose=sstt-probe=5 "$@"
              '';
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
