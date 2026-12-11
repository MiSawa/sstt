{ ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      inherit (pkgs) lib;
    in
    {
      packages = rec {
        default = sstt-daemon;

        sstt-daemon = pkgs.rustPlatform.buildRustPackage {
          pname = "sstt-daemon";
          version = "0.1.0";
          src = lib.fileset.toSource {
            root = ../.;
            fileset = lib.fileset.unions [
              ../Cargo.toml
              ../Cargo.lock
              ../daemon
            ];
          };
          cargoLock.lockFile = ../Cargo.lock;
          nativeBuildInputs = [
            pkgs.pkg-config
            pkgs.cmake
          ];
          dontUseCmakeConfigure = true;
          buildInputs = [ pkgs.alsa-lib ];
          preBuild = "unset AWS_LC_SYS_USE_SYSTEM";
          env.SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
        };

        sstt-addon = pkgs.stdenv.mkDerivation {
          pname = "fcitx5-sstt";
          version = "0.1.0";
          src = lib.fileset.toSource {
            root = ../addon;
            fileset = ../addon;
          };
          nativeBuildInputs = [
            pkgs.cmake
            pkgs.kdePackages.extra-cmake-modules
          ];
          buildInputs = [ pkgs.fcitx5 ];
        };
      };
    };
}
