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
              name = "addon-build";
              help = "configure and build addon/ into $PRJ_ROOT/build";
              command = ''
                cmake -S "$PRJ_ROOT/addon" -B "$PRJ_ROOT/build" && cmake --build "$PRJ_ROOT/build"
              '';
            }
            {
              name = "addon-run";
              help = "replace the running fcitx5 with one that also loads the sstt addon";
              # The wrapper prefixes FCITX_ADDON_DIRS and suffixes XDG_DATA_DIRS with its own paths, so the addon stage dir goes in through the environment.
              command = ''
                export FCITX_ADDON_DIRS="$PRJ_ROOT/build/stage/lib/fcitx5"
                export XDG_DATA_DIRS="$PRJ_ROOT/build/stage/share:''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
                exec ${lib.getExe' fcitx5 "fcitx5"} -r --verbose=sstt=5 "$@"
              '';
            }
            {
              name = "daemon-run";
              help = "run the daemon on the session bus (extra arguments go to `sstt-daemon run`, e.g. --wav FILE)";
              command = ''
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- run "$@"
              '';
            }
            {
              name = "daemon-worker";
              help = "fetch speech.cpp model NAME, write $PRJ_ROOT/.data/worker.toml for it and run the daemon on that worker (extra arguments go to `run`, e.g. --wav FILE; `language` is sent when the model takes it, LANGUAGE=ja)";
              command = ''
                name="$1"; shift
                model=$(SPEECH_MODEL_DIR="$PRJ_ROOT/.data/speech-models" speech pull "$name")
                mkdir -p "$PRJ_ROOT/.data"
                printf '[stt]\ntype = "worker"\nmodel = "%s"\n[stt.options]\nlanguage = "%s"\n' \
                  "$model" "''${LANGUAGE:-auto}" > "$PRJ_ROOT/.data/worker.toml"
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- --config "$PRJ_ROOT/.data/worker.toml" run "$@"
              '';
            }
            {
              name = "daemon-transcribe";
              help = "transcribe a WAV file with the configured engine (`daemon-transcribe [--config FILE] FILE.wav`)";
              command = ''
                args=()
                while [ "$#" -gt 1 ]; do args+=("$1"); shift; done
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- "''${args[@]}" transcribe "$@"
              '';
            }
            {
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
              name = "vm-test";
              help = "run the GNOME VM test with this user's KVM, which the nix build sandbox cannot use (output in $PRJ_ROOT/.data/vm-out)";
              command = ''
                set -euo pipefail
                driver=$(nix build --no-link --print-out-paths "$PRJ_ROOT#packages.${pkgs.stdenv.hostPlatform.system}.vm-text-editor.driver")
                rm -rf "$PRJ_ROOT/.data/vm-out"
                mkdir -p "$PRJ_ROOT/.data/vm-out"
                "$driver/bin/nixos-test-driver" --output_directory "$PRJ_ROOT/.data/vm-out" "$@"
              '';
            }
            {
              name = "whisper-model";
              help = "download the ggml model into $PRJ_ROOT/.data (default: small; e.g. `whisper-model base`)";
              command = ''
                name="''${1:-small}"
                mkdir -p "$PRJ_ROOT/.data"
                [ -f "$PRJ_ROOT/.data/ggml-$name.bin" ] || curl -fSL --progress-bar -o "$PRJ_ROOT/.data/ggml-$name.bin" \
                  "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$name.bin"
              '';
            }
            {
              name = "speech-model";
              help = "fetch a speech.cpp model into $PRJ_ROOT/.data/speech-models and print its path (e.g. `speech-model qwen3-asr-0.6b`)";
              command = ''
                SPEECH_MODEL_DIR="$PRJ_ROOT/.data/speech-models" exec speech pull "$@"
              '';
            }
            {
              name = "whisper-serve";
              help = "serve $PRJ_ROOT/.data/ggml-<model>.bin on 127.0.0.1:8080/v1/audio/transcriptions (default model: small)";
              command = ''
                exec whisper-server -m "$PRJ_ROOT/.data/ggml-''${1:-small}.bin" --host 127.0.0.1 --port 8080 \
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
