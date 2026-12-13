{
  lib,
  rustPlatform,
  pkg-config,
  cmake,
  alsa-lib,
  cacert,
}:
rustPlatform.buildRustPackage {
  pname = "sstt-daemon";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../..;
    fileset = lib.fileset.unions [
      ../../Cargo.toml
      ../../Cargo.lock
      ../../daemon
    ];
  };
  cargoLock.lockFile = ../../Cargo.lock;
  nativeBuildInputs = [
    pkg-config
    cmake
  ];
  dontUseCmakeConfigure = true;
  buildInputs = [ alsa-lib ];
  preBuild = "unset AWS_LC_SYS_USE_SYSTEM";
  env.SSL_CERT_FILE = "${cacert}/etc/ssl/certs/ca-bundle.crt";
  meta = {
    mainProgram = "sstt-daemon";
    license = with lib.licenses; [
      mit
      asl20
    ];
  };
}
