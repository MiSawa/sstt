{ inputs, ... }:
{
  perSystem =
    { system, ... }:
    {
      _module.args.pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [
          inputs.fenix.overlays.default
          (final: prev: {
            rust-combined = prev.fenix.combine [
              (prev.fenix.stable.withComponents [
                "cargo"
                "clippy"
                "rust-analyzer"
                "rust-src"
                "rustc"
              ])
              # The nightly rustfmt, for the options of rustfmt.toml that are unstable.
              prev.fenix.complete.rustfmt
            ];
          })
        ];
      };
    };
}
