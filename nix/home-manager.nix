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
        inherit (cfg) settings;
        inherit (cfg.packages) speech;
        inherit (cfg) model;
      };
      unit = service.service {
        daemon = cfg.packages.daemon;
        inherit configFile;
      };
    in
    {
      options.services.sstt = {
        enable = lib.mkEnableOption "sstt voice input for fcitx5";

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
            };
            description = "speech.cpp, whose `speech worker` transcribes.";
          };
        };

        model = lib.mkOption {
          type = lib.types.either lib.types.package lib.types.path;
          default = models.haas-ja;
          defaultText = lib.literalExpression "Haas-ja-v1.0 (Q8_0), fetched by hash";
          example = lib.literalExpression "pkgs.fetchurl { name = \"model.gguf\"; url = \"...\"; hash = \"...\"; }";
          description = "A speech.cpp model file ending in .gguf.";
        };

        settings = lib.mkOption {
          type = (pkgs.formats.toml { }).type;
          default = { };
          example = {
            stt.options.language = "ja";
            recording.max_seconds = 60;
          };
          description = "Merged over the daemon's config.toml, which has `[stt]` set to the worker, the model and speech.";
        };
      };

      config = lib.mkIf cfg.enable {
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
