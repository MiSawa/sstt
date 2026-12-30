{ inputs, self, ... }:
{
  perSystem =
    { pkgs, self', ... }:
    let
      homeManagerConfig =
        sstt:
        (inputs.home-manager.lib.homeManagerConfiguration {
          inherit pkgs;
          modules = [
            self.homeManagerModules.default
            ({ config, ... }: {
              home = {
                username = "alice";
                homeDirectory = "/home/alice";
                stateVersion = "26.05";
              };
              i18n.inputMethod = {
                enable = true;
                type = "fcitx5";
              };
              services.sstt = {
                enable = true;
                stt.haas-ja-1 = {
                  model = config.services.sstt.models.haas-ja-1;
                  options.language = "ja";
                };
              }
              // sstt;
            })
          ];
        });
      homeManagerActivation = sstt: (homeManagerConfig sstt).activationPackage;
      # A worker entry without `model` must fail the module's assertions.
      noModelAssertion =
        let
          r = builtins.tryEval (homeManagerActivation { stt.nomodel = { }; }).drvPath;
        in
        assert !r.success;
        pkgs.runCommand "home-manager-no-model-assertion" { } "touch $out";
    in
    {
      checks = {
        sstt-daemon-tests = self'.packages.sstt-daemon.overrideAttrs { doCheck = true; };

        sstt-daemon-clippy = self'.packages.sstt-daemon.overrideAttrs (old: {
          pname = "sstt-daemon-clippy";
          nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.clippy ];
          doCheck = false;
          buildPhase = ''
            runHook preBuild
            cargo clippy --offline --release --all-targets -- -D warnings
            runHook postBuild
          '';
          installPhase = "touch $out";
        });

        home-manager-activation = homeManagerActivation { };

        home-manager-activation-vulkan = homeManagerActivation { backend = "vulkan"; };

        home-manager-no-model-assertion = noModelAssertion;
      };
    };
}
