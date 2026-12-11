{ ... }:
{
  perSystem =
    { pkgs, self', ... }:
    let
      pkgsOuter = pkgs;
      jfk = pkgs.fetchurl {
        url = "https://raw.githubusercontent.com/ggml-org/whisper.cpp/v1.7.4/samples/jfk.wav";
        hash = "sha256-Wd+5pKyzb+Kir/wUusvuKSD/Q1yxPMMUoIwT9munhg4=";
      };
      silence = pkgs.runCommand "silence.wav" { nativeBuildInputs = [ pkgs.sox ]; } ''
        sox -n -r 16000 -c 1 -b 16 $out trim 0 3
      '';
      model = pkgs.fetchurl {
        url = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin";
        hash = "sha256-vgfgSOHlma1GNByNKhNWRQl6U4IhZ4t6zdGxkZxuGyE=";
      };
      config = pkgs.writeText "sstt-config.toml" ''
        [stt]
        base_url = "http://127.0.0.1:8080/v1"
        language = "en"

        [recording]
        max_seconds = 10

        [llm.candidates]
        base_url = "http://127.0.0.1:8081/v1"
        model = "mock"
        connect_seconds = 1
        first_token_seconds = 8
        total_seconds = 12

        [llm.candidates.extra_body]
        temperature = 0
      '';
    in
    {
      checks.vm-text-editor = pkgs.testers.runNixOSTest {
        name = "sstt-vm-text-editor";
        enableOCR = true;
        nodes.machine =
          { pkgs, ... }:
          {
            imports = [ (pkgsOuter.path + "/nixos/tests/common/user-account.nix") ];

            virtualisation = {
              memorySize = 4096;
              cores = 4;
            };

            services.displayManager.gdm.enable = true;
            services.displayManager.autoLogin = {
              enable = true;
              user = "alice";
            };
            services.desktopManager.gnome.enable = true;
            programs.dconf.profiles.user.databases = [
              {
                settings = {
                  "org/gnome/desktop/session".idle-delay = pkgs.lib.gvariant.mkUint32 0;
                  "org/gnome/desktop/screensaver".lock-enabled = false;
                  "org/gnome/shell".enabled-extensions = [ "kimpanel@kde.org" ];
                };
              }
            ];

            i18n.inputMethod = {
              enable = true;
              type = "fcitx5";
              fcitx5.addons = [ self'.packages.sstt-addon ];
              fcitx5.waylandFrontend = true;
              fcitx5.settings.inputMethod = {
                GroupOrder."0" = "Default";
                "Groups/0" = {
                  Name = "Default";
                  "Default Layout" = "us";
                  DefaultIM = "keyboard-us";
                };
                "Groups/0/Items/0".Name = "keyboard-us";
              };
            };

            systemd.user.services."org.gnome.Shell@".serviceConfig.ExecStart = [
              ""
              "${pkgsOuter.gnome-shell}/bin/gnome-shell --unsafe-mode"
            ];

            environment.systemPackages = [
              pkgs.gnome-text-editor
              pkgs.gnomeExtensions.kimpanel
            ];

            systemd.services.whisper-server = {
              wantedBy = [ "multi-user.target" ];
              serviceConfig.ExecStart = ''
                ${pkgs.whisper-cpp}/bin/whisper-server -m ${model} --host 127.0.0.1 --port 8080 \
                  --inference-path /v1/audio/transcriptions -l en
              '';
            };

            systemd.services.mock-llm = {
              wantedBy = [ "multi-user.target" ];
              serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 ${./mock-llm.py}";
            };

            systemd.user.services.sstt-daemon = {
              wantedBy = [ "default.target" ];
              serviceConfig.ExecStart = "${self'.packages.sstt-daemon}/bin/sstt-daemon --config ${config} run --wav /tmp/sstt-input.wav";
            };
          };

        testScript = ''
          jfk = "${jfk}"
          silence = "${silence}"
          ${builtins.readFile ./test.py}
        '';
      };
    };
}
