{ self, ... }:
{
  perSystem =
    { self', ... }:
    {
      # The sources that change with every commit: the derivations built from them are what
      # .github/actions/nix-cache leaves out of the Actions cache, and what it keeps is the rest
      # (speech.cpp and the models, which nvfetcher pins and no public cache has, the vendored
      # crates, the toolchain). The daemon's and the addon's are the filesets of their
      # derivations; the flake's own is what the treefmt check reads.
      legacyPackages.ci.sources = [
        self'.packages.sstt-daemon.src
        self'.packages.sstt-addon.src
        self.outPath
      ];
    };
}
