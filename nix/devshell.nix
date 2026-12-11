{ inputs, ... }:
{
  imports = [ inputs.devshell.flakeModule ];
  perSystem =
    { pkgs, self', ... }:
    {
      devshells.default =
        let
          inherit (pkgs) lib;
          fcitx5 = pkgs.qt6Packages.fcitx5-with-addons.override { addons = [ pkgs.fcitx5-skk ]; };
          # Per command rather than in `env`, so that nix and the editor keep the real XDG directories. XDG_RUNTIME_DIR stays: D-Bus and Wayland live there.
          xdg = ''
            orig_config="''${XDG_CONFIG_HOME:-$HOME/.config}"
            orig_data="''${XDG_DATA_HOME:-$HOME/.local/share}"
            export XDG_CONFIG_HOME="$PRJ_DATA_DIR/config"
            export XDG_CACHE_HOME="$PRJ_DATA_DIR/cache"
            export XDG_DATA_HOME="$PRJ_DATA_DIR/data"
            export XDG_STATE_HOME="$PRJ_DATA_DIR/state"
            mkdir -p "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME"
            seed() {
              if [ -d "$1" ] && [ ! -e "$2" ]; then
                cp -rL "$1" "$2" && chmod -R u+w "$2"
              fi
            }
          '';
        in
        {
          env = [
            {
              # devshell has no stdenv setup hooks, so find_package needs the prefixes spelled out.
              name = "CMAKE_PREFIX_PATH";
              value = lib.makeSearchPath "" [
                (lib.getDev pkgs.fcitx5)
                pkgs.kdePackages.extra-cmake-modules
              ];
            }
            {
              name = "PKG_CONFIG_PATH";
              value = lib.makeSearchPath "lib/pkgconfig" [ (lib.getDev pkgs.alsa-lib) ];
            }
            {
              # The system ALSA config routes "default" to PipeWire, and nixpkgs' libasound does not ship that plugin.
              name = "ALSA_PLUGIN_DIR";
              value = "${lib.getLib pkgs.pipewire}/lib/alsa-lib";
            }
            {
              # cpal links libasound dynamically and the devshell sets no RUNPATH.
              name = "RUSTFLAGS";
              value = "-C link-arg=-Wl,-rpath,${lib.getLib pkgs.alsa-lib}/lib";
            }
          ];
          commands = [
            {
              category = "addon";
              name = "addon-build";
              help = "configure and build addon/ into $PRJ_ROOT/build";
              command = ''
                cmake -S "$PRJ_ROOT/addon" -B "$PRJ_ROOT/build" && cmake --build "$PRJ_ROOT/build"
              '';
            }
            {
              category = "addon";
              name = "addon-run";
              help = "replace the running fcitx5 with one that also loads the sstt addon, on a copy of your fcitx5 profile under $PRJ_DATA_DIR";
              # The wrapper prefixes FCITX_ADDON_DIRS and suffixes XDG_DATA_DIRS with its own paths, so the addon stage dir goes in through the environment.
              command = ''
                ${xdg}
                seed "$orig_config/fcitx5" "$XDG_CONFIG_HOME/fcitx5"
                seed "$orig_data/fcitx5" "$XDG_DATA_HOME/fcitx5"
                export FCITX_ADDON_DIRS="$PRJ_ROOT/build/stage/lib/fcitx5"
                export XDG_DATA_DIRS="$PRJ_ROOT/build/stage/share:''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
                exec ${lib.getExe' fcitx5 "fcitx5"} -r --verbose=sstt=5 "$@"
              '';
            }
            {
              category = "addon";
              name = "fcitx5-restore";
              help = "replace the running fcitx5 with the fcitx5 on PATH, in the background and without its log";
              command = ''
                exec fcitx5 -r -d >/dev/null 2>&1 </dev/null
              '';
            }
            {
              category = "daemon";
              name = "daemon-run";
              help = "run the daemon on the session bus (extra arguments go to `sstt-daemon run`, e.g. --wav FILE)";
              command = ''
                ${xdg}
                if [ ! -e "$XDG_CONFIG_HOME/sstt/config.toml" ]; then
                  echo "daemon-run: no $XDG_CONFIG_HOME/sstt/config.toml, using the defaults (http at 127.0.0.1:8080, see whisper-serve)" >&2
                fi
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- run "$@"
              '';
            }
            {
              category = "daemon";
              name = "daemon-worker";
              help = "fetch speech.cpp model NAME, write $XDG_CONFIG_HOME/sstt/worker.toml for it and run the daemon on that worker (extra arguments go to `run`, e.g. --wav FILE; `language` is sent when the model takes it, LANGUAGE=ja)";
              command = ''
                ${xdg}
                name="$1"; shift
                model=$(speech pull "$name")
                mkdir -p "$XDG_CONFIG_HOME/sstt"
                printf '[stt]\ntype = "worker"\nmodel = "%s"\n[stt.options]\nlanguage = "%s"\n' \
                  "$model" "''${LANGUAGE:-auto}" > "$XDG_CONFIG_HOME/sstt/worker.toml"
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- --config "$XDG_CONFIG_HOME/sstt/worker.toml" run "$@"
              '';
            }
            {
              category = "daemon";
              name = "daemon-transcribe";
              help = "transcribe a WAV file with the configured engine (`daemon-transcribe [--config FILE] FILE.wav`)";
              command = ''
                ${xdg}
                args=()
                while [ "$#" -gt 1 ]; do args+=("$1"); shift; done
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- "''${args[@]}" transcribe "$@"
              '';
            }
            {
              category = "run";
              name = "sstt-run";
              help = "build the addon, run the daemon on speech.cpp model NAME (default: haas-ja-v1.0; LANGUAGE as in daemon-worker) and fcitx5 with the addon; on exit stop the daemon and restore your fcitx5";
              command = ''
                set -euo pipefail
                addon-build
                setsid daemon-worker "''${1:-haas-ja-v1.0}" &
                daemon=$!
                cleanup() {
                  trap - EXIT INT TERM
                  kill -- "-$daemon" 2>/dev/null || true
                  fcitx5-restore
                }
                trap cleanup EXIT
                trap 'exit 130' INT TERM
                addon-run
              '';
            }
            {
              category = "maintenance";
              name = "nvfetcher";
              help = "update the pins in nix/_sources to the latest speech.cpp release and model commits (uses GITHUB_TOKEN when set)";
              command = ''
                args=(-c "$PRJ_ROOT/nix/nvfetcher.toml" -o "$PRJ_ROOT/nix/_sources/")
                if [ -n "''${GITHUB_TOKEN:-}" ]; then
                  keyfile=$(mktemp)
                  trap 'command rm -f "$keyfile"' EXIT
                  printf '[keys]\ngithub = "%s"\n' "$GITHUB_TOKEN" > "$keyfile"
                  args+=(--keyfile "$keyfile")
                fi
                export NIX_PATH="nixpkgs=${pkgs.path}"
                ${lib.getExe pkgs.nvfetcher} "''${args[@]}" "$@"
              '';
            }
            {
              category = "testing";
              name = "vm-test";
              help = "run the GNOME VM test with this user's KVM, which the nix build sandbox cannot use (output in $PRJ_DATA_DIR/state/vm-out)";
              command = ''
                set -euo pipefail
                driver=$(nix build --no-link --print-out-paths "$PRJ_ROOT#packages.${pkgs.stdenv.hostPlatform.system}.vm-text-editor.driver")
                rm -rf "$PRJ_DATA_DIR/state/vm-out"
                mkdir -p "$PRJ_DATA_DIR/state/vm-out"
                "$driver/bin/nixos-test-driver" --output_directory "$PRJ_DATA_DIR/state/vm-out" "$@"
              '';
            }
            {
              category = "models";
              name = "whisper-model";
              help = "download the ggml model into $XDG_CACHE_HOME/whisper (default: small; e.g. `whisper-model base`)";
              command = ''
                ${xdg}
                name="''${1:-small}"
                mkdir -p "$XDG_CACHE_HOME/whisper"
                [ -f "$XDG_CACHE_HOME/whisper/ggml-$name.bin" ] || curl -fSL --progress-bar -o "$XDG_CACHE_HOME/whisper/ggml-$name.bin" \
                  "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$name.bin"
              '';
            }
            {
              category = "models";
              name = "speech-model";
              help = "fetch a speech.cpp model into $XDG_CACHE_HOME/speech.cpp/models and print its path (e.g. `speech-model qwen3-asr-0.6b`)";
              command = ''
                ${xdg}
                exec speech pull "$@"
              '';
            }
            {
              category = "models";
              name = "whisper-serve";
              help = "serve $XDG_CACHE_HOME/whisper/ggml-<model>.bin on 127.0.0.1:8080/v1/audio/transcriptions (default model: small)";
              command = ''
                ${xdg}
                exec whisper-server -m "$XDG_CACHE_HOME/whisper/ggml-''${1:-small}.bin" --host 127.0.0.1 --port 8080 \
                  --inference-path /v1/audio/transcriptions -l ja
              '';
            }
          ];
          devshell.packages = [
            self'.packages.speech-cpp
          ]
          ++ builtins.attrValues {
            inherit (pkgs)
              rust-combined
              gcc
              cmake
              gnumake
              pkg-config
              clang-tools
              alsa-lib
              whisper-cpp
              curl
              ;
          };
        };
    };
}
