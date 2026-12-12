{ ... }:
{
  perSystem =
    { pkgs, self', ... }:
    let
      pkgsOuter = pkgs;
      sources = pkgs.callPackage ../_sources/generated.nix { };
      jfk = sources.jfk-wav.src;
      silence = pkgs.runCommand "silence.wav" { nativeBuildInputs = [ pkgs.sox ]; } ''
        sox -n -r 16000 -c 1 -b 16 $out trim 0 3
      '';
      jfkHead = pkgs.runCommand "jfk-head.wav" { nativeBuildInputs = [ pkgs.sox ]; } ''
        sox ${jfk} $out trim 0 4
      '';
      sstt = pkgs.callPackage ../lib/service.nix { };
      configFile = sstt.configFile {
        speech = self'.packages.speech-cpp;
        defaultModel = self'.packages.model-qwen3-asr-0_6b;
        stt = {
          qwen = {
            model = self'.packages.model-qwen3-asr-0_6b;
            priority = 1;
          };
          mock = {
            type = "http";
            base_url = "http://127.0.0.1:8081/v1";
            prompt_max_bytes = 0;
          };
        };
        settings = {
          recording.max_seconds = 5;
          llm.candidates = {
            base_url = "http://127.0.0.1:8081/v1";
            model = "mock";
            connect_seconds = 1;
            first_token_seconds = 8;
            total_seconds = 12;
            extra_body.temperature = 0;
          };
          llm.rewrite.model = "mock-rewrite";
        };
      };
      unit = sstt.service {
        daemon = self'.packages.sstt-daemon;
        inherit configFile;
        extraArgs = [
          "--wav"
          "/tmp/sstt-input.wav"
        ];
      };
      # fcitx5 with the addon, Firefox, gedit, the LLM mock and the daemon, on every desktop under test.
      common =
        { pkgs, ... }:
        {
          imports = [ (pkgsOuter.path + "/nixos/tests/common/user-account.nix") ];

          virtualisation = {
            memorySize = 6144;
            cores = 4;
          };

          i18n.inputMethod = {
            enable = true;
            type = "fcitx5";
            fcitx5.addons = [ self'.packages.sstt-addon ];
            fcitx5.waylandFrontend = true;
            # The clipboard addon is off in the dotfiles; PRIMARY is read through the xcb module.
            fcitx5.settings.globalOptions."Behavior/DisabledAddons"."0" = "clipboard";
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

          environment.systemPackages = [ pkgs.gedit ];

          programs.firefox = {
            enable = true;
            policies = {
              DisableTelemetry = true;
              DontCheckDefaultBrowser = true;
              OverrideFirstRunPage = "";
              OverridePostUpdatePage = "";
            };
            preferences = {
              "datareporting.policy.dataSubmissionPolicyBypassNotification" = true;
              "browser.aboutwelcome.enabled" = false;
              "browser.startup.homepage_override.mstone" = "ignore";
            };
          };

          systemd.services.mock-llm = {
            wantedBy = [ "multi-user.target" ];
            serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 ${./mock-llm.py}";
          };

          systemd.user.services.sstt-daemon = {
            inherit (unit) description;
            environment = unit.environment // {
              RUST_LOG = "sstt_daemon=debug";
            };
            wantedBy = [ "default.target" ];
            serviceConfig = {
              ExecStart = unit.execStart;
              Restart = unit.restart;
            };
          };
        };
      testScript = file: ''
        jfk = "${jfk}"
        jfk_head = "${jfkHead}"
        silence = "${silence}"
        ${builtins.readFile file}
      '';
    in
    {
      packages.vm-text-editor = pkgs.testers.runNixOSTest {
        name = "sstt-vm-text-editor";
        enableOCR = true;
        nodes.machine =
          { pkgs, config, ... }:
          {
            imports = [ common ];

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

            systemd.user.services."org.gnome.Shell@".serviceConfig.ExecStart = [
              ""
              "${pkgsOuter.gnome-shell}/bin/gnome-shell --unsafe-mode"
            ];

            environment.etc."xdg/autostart/org.fcitx.Fcitx5.desktop".source =
              pkgs.runCommand "fcitx5-autostart.desktop" { }
                ''
                  sed 's|^Exec=.*|Exec=${config.i18n.inputMethod.package}/bin/fcitx5 --verbose=sstt=5|' \
                    ${config.i18n.inputMethod.package}/etc/xdg/autostart/org.fcitx.Fcitx5.desktop > $out
                '';

            environment.systemPackages = [
              pkgs.gnome-text-editor
              pkgs.foot
              pkgs.featherpad
              pkgs.gnomeExtensions.kimpanel
            ];
          };

        testScript = testScript ./test.py;
      };

      # labwc (wlroots) hands a native Wayland app's PRIMARY to XWayland only while an X11 window has focus.
      packages.vm-labwc = pkgs.testers.runNixOSTest {
        name = "sstt-vm-labwc";
        enableOCR = true;
        nodes.machine =
          { pkgs, config, ... }:
          {
            imports = [ common ];

            # wlroots does not start on the default -vga std, and its GLES renderer does not run in the VM.
            virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
            environment.variables.WLR_RENDERER = "pixman";

            services.getty.autologinUser = "alice";
            programs.labwc.enable = true;
            programs.bash.loginShellInit = ''
              if [ "$(tty)" = /dev/tty1 ]; then
                exec labwc
              fi
            '';
            environment.etc."xdg/labwc/autostart".text = ''
              dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY
              systemd-cat -t fcitx5 ${config.i18n.inputMethod.package}/bin/fcitx5 --verbose=sstt=5 &
            '';

            environment.systemPackages = [
              pkgs.lswt
              pkgs.glib
            ];
          };

        testScript = testScript ./labwc.py;
      };
    };
}
