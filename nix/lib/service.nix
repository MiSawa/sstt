{
  lib,
  formats,
  pipewire,
}:
{
  # `stt` is name -> the entry's TOML table; the names, taken in alphabetical order, are the `[[stt]]` names and the config order.
  # An entry with no `type`, or `"worker"`, runs `speech worker` on its `model` (`defaultModel` when it has none).
  configFile =
    {
      speech,
      defaultModel,
      stt,
      settings ? { },
    }:
    assert lib.assertMsg (
      !(settings ? stt)
    ) "sstt: put the transcriptions in `stt`, which has a name for each, not in `settings.stt`";
    let
      entry =
        name: value:
        {
          inherit name;
        }
        // (
          if (value.type or "worker") == "worker" then
            {
              type = "worker";
              command = lib.getExe speech;
            }
            // value
            // {
              model = "${value.model or defaultModel}";
            }
          else
            value
        );
    in
    (formats.toml { }).generate "sstt-config.toml" (
      lib.recursiveUpdate { stt = lib.mapAttrsToList entry stt; } settings
    );

  service =
    {
      daemon,
      configFile,
      extraArgs ? [ ],
    }:
    {
      description = "sstt voice input daemon";
      execStart = lib.escapeShellArgs (
        [
          (lib.getExe daemon)
          "--config"
          configFile
          "run"
        ]
        ++ extraArgs
      );
      environment.ALSA_PLUGIN_DIR = "${lib.getLib pipewire}/lib/alsa-lib";
      restart = "on-failure";
    };
}
