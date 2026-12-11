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

        speech-cpp = pkgs.stdenv.mkDerivation {
          pname = "speech-cpp";
          version = "0.16.0";
          src = pkgs.fetchFromGitHub {
            owner = "nyosegawa";
            repo = "speech.cpp";
            rev = "v0.16.0";
            fetchSubmodules = true;
            hash = "sha256-qwsn63ySW4DIUmOESRCTA7Z9p+AImkTMiIUWlPCOIHw=";
          };
          nativeBuildInputs = [ pkgs.cmake ];
          cmakeFlags = [
            (lib.cmakeBool "GGML_NATIVE" false)
            (lib.cmakeBool "GGML_AVX2" pkgs.stdenv.hostPlatform.isx86_64)
            (lib.cmakeBool "GGML_FMA" pkgs.stdenv.hostPlatform.isx86_64)
            (lib.cmakeBool "GGML_F16C" pkgs.stdenv.hostPlatform.isx86_64)
            (lib.cmakeBool "GGML_BMI2" pkgs.stdenv.hostPlatform.isx86_64)
          ];
          installPhase = ''
            runHook preInstall
            install -Dm755 speech $out/bin/speech
            runHook postInstall
          '';
          meta.mainProgram = "speech";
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
