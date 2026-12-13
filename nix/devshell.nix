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
          vmTest = name: package: desktop: {
            category = "testing";
            inherit name;
            help = "run the ${desktop} VM test with this user's KVM, which the nix build sandbox cannot use (output in $PRJ_DATA_DIR/state/${name}-out)";
            command = ''
              set -euo pipefail
              driver=$(nix build --no-link --print-out-paths "$PRJ_ROOT#packages.${pkgs.stdenv.hostPlatform.system}.${package}.driver")
              out="$PRJ_DATA_DIR/state/${name}-out"
              rm -rf "$out"
              mkdir -p "$out"
              # vde_switch exits when its stdin reaches EOF, and the driver then hangs at "start all VLans".
              # Under pueue or an agent, stdin is /dev/null, so hand it a pipe that stays open.
              if [ -t 0 ]; then
                "$driver/bin/nixos-test-driver" --output_directory "$out" "$@"
              else
                "$driver/bin/nixos-test-driver" --output_directory "$out" "$@" < <(sleep infinity)
              fi
            '';
          };
        in
        {
          env = [
            {
              name = "SSTT_CONFIG_DIR";
              eval = "$PRJ_DATA_DIR/config";
            }
            {
              name = "RUST_LOG";
              value = "sstt_daemon=debug";
            }
            {
              name = "SSTT_STATE_DIR";
              eval = "$PRJ_DATA_DIR/state";
            }
            {
              name = "SSTT_CACHE_DIR";
              eval = "$PRJ_DATA_DIR/cache";
            }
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
              value = lib.concatStringsSep ":" [
                (lib.makeSearchPath "lib/pkgconfig" [
                  (lib.getDev pkgs.alsa-lib)
                  (lib.getDev pkgs.libxcb)
                  (lib.getDev pkgs.wayland)
                  (lib.getDev pkgs.wayland-scanner)
                  (lib.getDev pkgs.libxau)
                  (lib.getDev pkgs.libxdmcp)
                  (lib.getDev pkgs.libffi)
                ])
                (lib.makeSearchPath "share/pkgconfig" [
                  pkgs.wayland-protocols
                  pkgs.xorgproto
                ])
              ];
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
              help = "configure and build fcitx5-addon/ into $PRJ_ROOT/build";
              command = ''
                cmake -S "$PRJ_ROOT/fcitx5-addon" -B "$PRJ_ROOT/build" && cmake --build "$PRJ_ROOT/build"
              '';
            }
            {
              category = "addon";
              name = "addon-run";
              help = "replace the running fcitx5 with one that also loads the sstt addon, on your fcitx5 profile";
              # The wrapper prefixes FCITX_ADDON_DIRS and suffixes XDG_DATA_DIRS with its own paths, so the addon stage dir goes in through the environment.
              command = ''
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
                if [ ! -e "$SSTT_CONFIG_DIR/config.toml" ]; then
                  echo "daemon-run: no $SSTT_CONFIG_DIR/config.toml, using the defaults (http at 127.0.0.1:8080, see whisper-serve)" >&2
                fi
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- run "$@"
              '';
            }
            {
              category = "daemon";
              name = "daemon-worker";
              help = "fetch speech.cpp models from a comma-separated list of NAME=MODEL or MODEL (name = model), e.g. haas=haas-ja-v1.0,cohere=cohere-transcribe-2.0, write $SSTT_CONFIG_DIR/worker.toml with a worker named NAME for each, in that order, and run the daemon on them (extra arguments go to `run`, e.g. --wav FILE; `language` is sent when the model takes it, LANGUAGE=ja)";
              command = ''
                export SPEECH_MODEL_DIR="$SSTT_CACHE_DIR/speech.cpp/models"
                IFS=, read -ra names <<< "$1"; shift
                mkdir -p "$SSTT_CONFIG_DIR"
                : > "$SSTT_CONFIG_DIR/worker.toml.tmp"
                for entry in "''${names[@]}"; do
                  name=''${entry%%=*}
                  model=$(speech pull "''${entry#*=}")
                  printf '[[stt]]\nname = "%s"\ntype = "worker"\nmodel = "%s"\n[stt.options]\nlanguage = "%s"\n\n' \
                    "$name" "$model" "''${LANGUAGE:-auto}" >> "$SSTT_CONFIG_DIR/worker.toml.tmp"
                done
                mv "$SSTT_CONFIG_DIR/worker.toml.tmp" "$SSTT_CONFIG_DIR/worker.toml"
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- --config "$SSTT_CONFIG_DIR/worker.toml" run "$@"
              '';
            }
            {
              category = "daemon";
              name = "daemon-transcribe";
              help = "transcribe a WAV file with the configured engine (`daemon-transcribe [--config FILE] FILE.wav`)";
              command = ''
                args=()
                while [ "$#" -gt 1 ]; do args+=("$1"); shift; done
                cargo run --manifest-path "$PRJ_ROOT/Cargo.toml" -p sstt-daemon -- "''${args[@]}" transcribe "$@"
              '';
            }
            {
              category = "run";
              name = "sstt-run";
              help = "build the addon, run the daemon on speech.cpp models NAME=MODEL,... (default: haas=haas-ja-v1.0,cohere=cohere-transcribe-2.0; as in daemon-worker) and fcitx5 with the addon; on exit stop the daemon and restore your fcitx5";
              command = ''
                set -euo pipefail
                addon-build
                setsid daemon-worker "''${1:-haas=haas-ja-v1.0,cohere=cohere-transcribe-2.0}" &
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
              package = self'.packages.update-lockfiles;
              help = "update flake.lock, Cargo.lock and the pins in nix/_sources (uses GITHUB_TOKEN when set)";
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
            (vmTest "vm-test" "vm-text-editor" "GNOME")
            (vmTest "vm-labwc" "vm-labwc" "labwc")
            {
              category = "models";
              name = "whisper-model";
              help = "download the ggml model into $SSTT_CACHE_DIR/whisper (default: small; e.g. `whisper-model base`)";
              command = ''
                name="''${1:-small}"
                mkdir -p "$SSTT_CACHE_DIR/whisper"
                [ -f "$SSTT_CACHE_DIR/whisper/ggml-$name.bin" ] || curl -fSL --progress-bar -o "$SSTT_CACHE_DIR/whisper/ggml-$name.bin" \
                  "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$name.bin"
              '';
            }
            {
              category = "models";
              name = "speech-model";
              help = "fetch a speech.cpp model into $SSTT_CACHE_DIR/speech.cpp/models and print its path (e.g. `speech-model qwen3-asr-0.6b`)";
              command = ''
                export SPEECH_MODEL_DIR="$SSTT_CACHE_DIR/speech.cpp/models"
                exec speech pull "$@"
              '';
            }
            {
              category = "models";
              name = "whisper-serve";
              help = "serve $SSTT_CACHE_DIR/whisper/ggml-<model>.bin on 127.0.0.1:8080/v1/audio/transcriptions (default model: small)";
              command = ''
                exec whisper-server -m "$SSTT_CACHE_DIR/whisper/ggml-''${1:-small}.bin" --host 127.0.0.1 --port 8080 \
                  --inference-path /v1/audio/transcriptions -l ja
              '';
            }
          ];
          devshell.packages = [
            # The Vulkan build runs on the CPU where no Vulkan driver is found.
            self'.packages.speech-cpp-vulkan
          ]
          ++ builtins.attrValues {
            inherit (pkgs)
              rust-combined
              gcc
              cmake
              gnumake
              pkg-config
              clang-tools
              wayland-scanner
              alsa-lib
              whisper-cpp
              curl
              ;
          };
        };
    };
}
