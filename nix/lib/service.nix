{
  lib,
  formats,
  pipewire,
}:
{
  configFile =
    {
      speech,
      model,
      settings ? { },
    }:
    (formats.toml { }).generate "sstt-config.toml" (
      lib.recursiveUpdate {
        stt = {
          type = "worker";
          command = lib.getExe speech;
          model = "${model}";
        };
      } settings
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
