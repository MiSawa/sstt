{
  lib,
  stdenv,
  cmake,
  fetchFromGitHub,
}:
stdenv.mkDerivation {
  pname = "speech-cpp";
  version = "0.16.0";
  src = fetchFromGitHub {
    owner = "nyosegawa";
    repo = "speech.cpp";
    rev = "v0.16.0";
    fetchSubmodules = true;
    hash = "sha256-qwsn63ySW4DIUmOESRCTA7Z9p+AImkTMiIUWlPCOIHw=";
  };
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
