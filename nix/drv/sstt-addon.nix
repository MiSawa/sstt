{
  lib,
  stdenv,
  cmake,
  pkg-config,
  kdePackages,
  fcitx5,
  libxcb,
  wayland,
  wayland-protocols,
  wayland-scanner,
}:
stdenv.mkDerivation {
  pname = "fcitx5-sstt";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../../fcitx5-addon;
    fileset = ../../fcitx5-addon;
  };
  nativeBuildInputs = [
    cmake
    pkg-config
    kdePackages.extra-cmake-modules
    wayland-scanner
  ];
  buildInputs = [
    fcitx5
    libxcb
    wayland
    wayland-protocols
  ];
  meta.license = with lib.licenses; [
    mit
    asl20
  ];
}
