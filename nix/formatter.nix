{ inputs, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];
  perSystem =
    { pkgs, ... }:
    {
      treefmt = {
        projectRootFile = "flake.nix";
        programs = {
          nixfmt.enable = true;
          rustfmt = {
            enable = true;
            package = pkgs.rust-combined;
          };
          clang-format.enable = true;
          dprint = {
            enable = true;
            includes = [ "*.toml" ];
            settings = {
              toml."cargo.applyConventions" = false;
              plugins = pkgs.dprint-plugins.getPluginList (plugins: [ plugins.dprint-plugin-toml ]);
            };
          };
        };
        settings.excludes = [
          "docs/*"
          "nix/_sources/*"
        ];
      };
    };
}
