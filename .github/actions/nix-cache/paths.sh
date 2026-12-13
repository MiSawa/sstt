#!/usr/bin/env bash
# The store paths that a job keeps in the Actions cache. The derivations built from the sources
# of the commit (legacyPackages.ci.sources: the checks and the packages) change with every commit
# and are left out; what they are built from is kept, unless the public binary cache has it:
# speech.cpp and the models (pinned by nvfetcher, which no public cache has), the vendored crates
# and the toolchain, which change with Cargo.lock, Cargo.toml, flake.lock, nix/_sources and the
# Nix files alone.
#
#   paths.sh key <installable>...    a hash of the outputs of every derivation that the
#                                    installables are built from and that is not built from the
#                                    sources (before the build, as the key of the cache)
#   paths.sh paths <installable>...  the paths to keep, one a line (after the build, to save):
#                                    the inputs of the derivations built from the sources, with
#                                    what they refer to, but not those that the public cache has
set -euo pipefail
# For comm, which needs its inputs sorted as it compares them.
export LC_ALL=C

command=$1
shift

system=${NIX_SYSTEM:-x86_64-linux}
mapfile -t sources < <(nix eval --json ".#legacyPackages.$system.ci.sources" | jq -r '.[]')
mapfile -t drvs < <(nix path-info --derivation "$@")
# Every derivation that a source is an input of, directly or through another derivation.
fromSources=$(nix-store --query --referrers-closure "${sources[@]}" | grep '\.drv$' | sort -u)
closure=$(nix-store --query --requisites "${drvs[@]}" | grep '\.drv$' | sort -u)

case $command in
key)
  comm -23 <(printf '%s\n' "$closure") <(printf '%s\n' "$fromSources") |
    xargs --no-run-if-empty nix-store --query --outputs | sort -u | sha256sum | cut -c1-32
  ;;
paths)
  # The derivations of the closure that are built from the sources, and the other derivations
  # that they take as inputs.
  mapfile -t built < <(comm -12 <(printf '%s\n' "$closure") <(printf '%s\n' "$fromSources"))
  mapfile -t inputDrvs < <(
    nix-store --query --references "${built[@]}" | grep '\.drv$' | sort -u |
      comm -23 - <(printf '%s\n' "$fromSources")
  )
  # The outputs that are in the store (of an input with several outputs, those that were used).
  # An input none of whose outputs is there was not built (a failure before the checks): the
  # cache is then not written, as a cache of this key, once saved, is never written again.
  valid=()
  missing=()
  for drv in "${inputDrvs[@]}"; do
    mapfile -t outputs < <(nix-store --query --outputs "$drv")
    mapfile -t invalid < <(nix-store --check-validity --print-invalid "${outputs[@]}")
    if ((${#invalid[@]} == ${#outputs[@]})); then
      missing+=("$drv")
    fi
    mapfile -t -O "${#valid[@]}" valid < <(
      printf '%s\n' "${outputs[@]}" | sort | comm -23 - <(printf '%s\n' "${invalid[@]}" | sort)
    )
  done
  if ((${#missing[@]} > 0)); then
    echo "Not built, so the cache is not written:" >&2
    printf '  %s\n' "${missing[@]}" >&2
    exit 1
  fi
  # With what they refer to.
  needed=$(nix-store --query --requisites "${valid[@]}" | sort -u)
  # Asked for the narinfo of each, which `nix path-info --store` does too but gives up on the
  # whole list at a path that it lacks.
  public=$(
    # shellcheck disable=SC2016 # expanded by sh
    xargs -P 16 -I '{}' sh -c 'h=$(basename "$1" | cut -c1-32)
      if curl -sfI --retry 3 "https://cache.nixos.org/$h.narinfo" >/dev/null; then echo "$1"; fi' _ '{}' \
      <<<"$needed" | sort -u
  )
  comm -23 <(printf '%s\n' "$needed") <(printf '%s\n' "$public")
  ;;
*)
  echo "unknown command: $command" >&2
  exit 2
  ;;
esac
