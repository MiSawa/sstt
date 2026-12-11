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
        url = "https://huggingface.co/sakasegawa/Qwen3-ASR-0.6B-GGUF/resolve/e6744a19008a6296a361d58868077101e85d210b/Qwen3-ASR-0.6B-Q8_0.gguf";
        sha256 = "416e10c15b4a3d9002bd337d18fc450233fdf68502b6e10d1379d2789838afd0";
      };
      config = pkgs.writeText "sstt-config.toml" ''
        [stt]
        type = "worker"
        command = "${self'.packages.speech-cpp}/bin/speech"
        model = "${model}"

        [recording]
        max_seconds = 10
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
