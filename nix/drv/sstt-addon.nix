{
  lib,
  stdenv,
  cmake,
  kdePackages,
  fcitx5,
  libxcb,
}:
stdenv.mkDerivation {
  pname = "fcitx5-sstt";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../../addon;
    fileset = ../../addon;
  };
  nativeBuildInputs = [
    cmake
    kdePackages.extra-cmake-modules
  ];
  buildInputs = [
    fcitx5
    libxcb
  ];
}
