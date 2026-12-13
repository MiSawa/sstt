#!/usr/bin/env bash
# save.sh <cache dir> <installable>...: writes the store paths that paths.sh names to a new
# file-based binary cache in <cache dir> (what was restored there, perhaps the cache of an older
# key, is removed first, so that it is not kept again), for actions/cache/save. Fails, writing
# nothing, when paths.sh does (what the cache would hold was not all built).
set -euo pipefail

cache_dir=$1
shift

list=$("$(dirname "$0")/paths.sh" paths "$@")
mapfile -t paths <<<"$list"
echo "${#paths[@]} store paths:"
printf '%s\n' "${paths[@]}"
rm -rf "$cache_dir"
mkdir -p "$cache_dir"
# With what they refer to, which a binary cache must have (a few hundred MiB of the public
# cache, such as glibc). zstd, since the default xz is slow to write on a runner.
nix copy --to "file://$cache_dir?compression=zstd" "${paths[@]}"
du -sh "$cache_dir"
df -h /
