{ ... }:
{
  flake.homeManagerModules.default =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.services.sstt;
      service = pkgs.callPackage ./lib/service.nix { };
      sources = pkgs.callPackage ./_sources/generated.nix { };
      models = import ./drv/models.nix { inherit sources; };
      configFile = service.configFile {
        inherit (cfg) settings stt;
        inherit (cfg.packages) speech;
      };
      unit = service.service {
        daemon = cfg.packages.daemon;
        inherit configFile;
      };
    in
    {
      options.services.sstt = {
        enable = lib.mkEnableOption "sstt voice input for fcitx5";

        backend = lib.mkOption {
          type = lib.types.enum [
            "cpu"
            "vulkan"
            "cuda"
          ];
          default = "cpu";
          example = "vulkan";
          description = "The device `packages.speech` runs the model on. `cpu` needs no driver. `vulkan` runs on NVIDIA, Radeon and Intel GPUs through the system's Vulkan driver, and is the GPU backend speech.cpp checks and releases. `cuda` runs on NVIDIA GPUs only, is not checked by speech.cpp, and needs `nixpkgs.config.allowUnfree`; it builds ggml's CUDA code, which, built for ROCm at speech.cpp 0.16.0, failed an assertion (`mmq.cu:126`) with Qwen3-ASR and Cohere Transcribe. There is no ROCm backend for that reason: use `vulkan` on Radeon GPUs. A GPU backend needs the GPU driver installed on the system, on NixOS `hardware.graphics.enable` and the NVIDIA or AMD driver. The worker uses speech.cpp's default device.";
        };

        packages = {
          addon = lib.mkOption {
            type = lib.types.package;
            default = pkgs.callPackage ./drv/sstt-addon.nix { };
            description = "The fcitx5 addon.";
          };
          daemon = lib.mkOption {
            type = lib.types.package;
            default = pkgs.callPackage ./drv/sstt-daemon.nix { };
            description = "The daemon.";
          };
          speech = lib.mkOption {
            type = lib.types.package;
            default = pkgs.callPackage ./drv/speech-cpp.nix {
              source = sources.speech-cpp;
              inherit (cfg) backend;
            };
            description = "speech.cpp, whose `speech worker` transcribes, built for `backend`.";
          };
        };

        models = lib.mkOption {
          type = lib.types.attrsOf lib.types.package;
          readOnly = true;
          default = models;
          defaultText = lib.literalExpression "the models pinned in nix/drv/models.nix";
          description = "The GGUF models pinned by hash, to name in a worker entry's `model`: `${lib.concatStringsSep "`, `" (lib.attrNames models)}`.";
        };

        stt = lib.mkOption {
          type = lib.types.attrsOf (pkgs.formats.toml { }).type;
          default = { };
          example = lib.literalExpression ''
            {
              haas-ja-1 = {
                model = config.services.sstt.models.haas-ja-1;
                priority = 1;
                options.language = "ja";
              };
              qwen = {
                model = pkgs.fetchurl { name = "model.gguf"; url = "..."; hash = "..."; };
              };
              server = {
                type = "http";
                base_url = "http://127.0.0.1:8080/v1";
              };
            }
          '';
          description = "The transcriptions, each a `[[stt]]` table of the daemon's config.toml named by its attribute name; the daemon runs the first one at the end of a recording and the others when the user first asks for the next candidate. An entry without `type`, or with `type = \"worker\"`, runs speech.cpp's `speech worker` and needs a `model` ending in .gguf and has no default; `config.services.sstt.models.<name>` are the pinned ones. Entries of equal `priority` (larger first, default 0) are ordered by what the user commits, and by name until then.";
        };

        settings = lib.mkOption {
          type = (pkgs.formats.toml { }).type;
          default = { };
          example = {
            recording.max_seconds = 60;
          };
          description = "Merged over the daemon's config.toml, which has `[[stt]]` set from `stt`. It must not have its own `stt`.";
        };
      };

      config = lib.mkIf cfg.enable {
        assertions =
          let
            noModel = lib.attrNames (
              lib.filterAttrs (_: v: (v.type or "worker") == "worker" && !(v ? model)) cfg.stt
            );
          in
          [
            {
              assertion = cfg.stt != { };
              message = "services.sstt.stt is empty: add a transcription, e.g. stt.haas-ja-1.model = config.services.sstt.models.haas-ja-1;";
            }
            {
              assertion = noModel == [ ];
              message = "services.sstt.stt: worker entries without `model`: ${lib.concatStringsSep ", " noModel}; set it, e.g. config.services.sstt.models.haas-ja-1";
            }
          ];

        i18n.inputMethod.fcitx5.addons = [ cfg.packages.addon ];

        systemd.user.services.sstt-daemon = {
          Unit = {
            Description = unit.description;
            After = [ "graphical-session.target" ];
            PartOf = [ "graphical-session.target" ];
          };
          Service = {
            ExecStart = unit.execStart;
            Environment = lib.mapAttrsToList (name: value: "${name}=${value}") unit.environment;
            Restart = unit.restart;
          };
          Install.WantedBy = [ "graphical-session.target" ];
        };
      };
    };
}
