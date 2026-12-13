{
  perSystem =
    { pkgs, ... }:
    {
      # Updates flake.lock, nix/_sources (the speech.cpp release and the models) and Cargo.lock,
      # which deps-snapshot.yml records and deps-pr.yml proposes in one pull request. CI runs it with
      # `nix run`, not in the dev shell, which builds speech.cpp.
      packages.update-lockfiles = pkgs.writeShellApplication {
        name = "update-lockfiles";
        runtimeInputs = [
          pkgs.git
          pkgs.nvfetcher
          pkgs.cargo
        ];
        text = ''
          root=$(git rev-parse --show-toplevel 2>/dev/null) || root=''${PRJ_ROOT:?run this in a checkout of sstt}
          cd "$root"

          # The GitHub API limits the requests without a token. The token goes in a key file,
          # which only this process can read, and in the environment of nix, never on a command
          # line.
          keyfile_args=()
          if [ -n "''${GITHUB_TOKEN:-}" ]; then
            keyfile=$(mktemp)
            trap 'rm -f "$keyfile"' EXIT
            printf '[keys]\ngithub = "%s"\n' "$GITHUB_TOKEN" >"$keyfile"
            keyfile_args=(--keyfile "$keyfile")
            export NIX_CONFIG="''${NIX_CONFIG:+$NIX_CONFIG$'\n'}access-tokens = github.com=$GITHUB_TOKEN"
          fi

          NIX_PATH=nixpkgs=${pkgs.path} nvfetcher -c nix/nvfetcher.toml -o nix/_sources "''${keyfile_args[@]}"
          nix flake update
          # Semver-compatible versions in Cargo.lock only: a major version needs a change of a
          # Cargo.toml, which this does not make.
          cargo update
        '';
      };
    };
}
