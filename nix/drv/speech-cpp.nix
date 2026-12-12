{
  lib,
  stdenv,
  cmake,
  ninja,
  pkg-config,
  autoAddDriverRunpath,
  shaderc,
  spirv-headers,
  vulkan-headers,
  vulkan-loader,
  cudaPackages ? { },
  source,
  backend ? "cpu",
}:
let
  backends = [
    "cpu"
    "vulkan"
    "cuda"
  ];
  cuda = backend == "cuda";
  vulkan = backend == "vulkan";
  effectiveStdenv = if cuda then cudaPackages.backendStdenv else stdenv;
in
assert lib.assertOneOf "backend" backend backends;
effectiveStdenv.mkDerivation {
  pname = "speech-cpp";
  version = lib.removePrefix "v" source.version;
  inherit (source) src;
  nativeBuildInputs = [
    cmake
  ]
  ++ lib.optionals cuda [
    cudaPackages.cuda_nvcc
    autoAddDriverRunpath
  ]
  ++ lib.optionals vulkan [
    ninja
    pkg-config
    shaderc
  ];
  buildInputs =
    lib.optionals cuda (
      with cudaPackages;
      [
        cccl
        cuda_cudart
        libcublas
      ]
    )
    ++ lib.optionals vulkan [
      spirv-headers
      vulkan-headers
      vulkan-loader
    ];
  cmakeFlags = [
    (lib.cmakeBool "GGML_NATIVE" false)
    (lib.cmakeBool "GGML_AVX2" stdenv.hostPlatform.isx86_64)
    (lib.cmakeBool "GGML_FMA" stdenv.hostPlatform.isx86_64)
    (lib.cmakeBool "GGML_F16C" stdenv.hostPlatform.isx86_64)
    (lib.cmakeBool "GGML_BMI2" stdenv.hostPlatform.isx86_64)
  ]
  ++ lib.optionals vulkan [ (lib.cmakeBool "GGML_VULKAN" true) ]
  ++ lib.optionals cuda [
    (lib.cmakeBool "GGML_CUDA" true)
    (lib.cmakeFeature "CMAKE_CUDA_ARCHITECTURES" cudaPackages.flags.cmakeCudaArchitecturesString)
  ];
  installPhase = ''
    runHook preInstall
    install -Dm755 speech $out/bin/speech
    runHook postInstall
  '';
  meta.mainProgram = "speech";
}
