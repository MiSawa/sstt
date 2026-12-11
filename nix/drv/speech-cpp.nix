{
  lib,
  stdenv,
  cmake,
  source,
}:
stdenv.mkDerivation {
  pname = "speech-cpp";
  version = lib.removePrefix "v" source.version;
  inherit (source) src;
  nativeBuildInputs = [ cmake ];
  cmakeFlags = [
    (lib.cmakeBool "GGML_NATIVE" false)
    (lib.cmakeBool "GGML_AVX2" stdenv.hostPlatform.isx86_64)
    (lib.cmakeBool "GGML_FMA" stdenv.hostPlatform.isx86_64)
    (lib.cmakeBool "GGML_F16C" stdenv.hostPlatform.isx86_64)
    (lib.cmakeBool "GGML_BMI2" stdenv.hostPlatform.isx86_64)
  ];
  installPhase = ''
    runHook preInstall
    install -Dm755 speech $out/bin/speech
    runHook postInstall
  '';
  meta.mainProgram = "speech";
}
