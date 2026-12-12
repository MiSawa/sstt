{ inputs, self, ... }:
{
  perSystem =
    { pkgs, self', ... }:
    let
      homeManagerActivation =
        sstt:
        (inputs.home-manager.lib.homeManagerConfiguration {
          inherit pkgs;
          modules = [
            self.homeManagerModules.default
            {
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
                stt.haas-ja.options.language = "ja";
              }
              // sstt;
            }
          ];
        }).activationPackage;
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
      };
    };
}
