#!/usr/bin/env bash
# The body of the pull request of deps-pr.yml: what changed in the working tree against HEAD,
# in flake.lock, in nix/_sources/generated.json, in the derivations the packages are built from
# and in Cargo.lock, and the files.
# Usage: deps-body.sh <snapshot> <cooldown>   (in the root of the checkout, with the changes staged)
set -euo pipefail

snapshot=$1
cooldown=$2
here=$(dirname "$0")
old=$(mktemp -d)
trap 'rm -rf "$old"' EXIT
for file in flake.lock nix/_sources/generated.json Cargo.lock; do
  git show "HEAD:$file" >"$old/$(basename "$file")"
done

echo "Dependency versions recorded in \`$snapshot\`, at least $cooldown ago, merged into master."
echo "Entries changed on master since the snapshot was taken keep master's version."
echo

echo '## Flake inputs'
echo
echo '```'
# The root inputs and the revision each is locked to
flake_revs='. as $lock | .nodes.root.inputs | to_entries[]
  | select(.value | type == "string")
  | [.key, ($lock.nodes[.value].locked.rev // $lock.nodes[.value].locked.narHash)] | @tsv'
join -t $'\t' -a 1 -a 2 -e '(none)' -o 0,1.2,2.2 \
  <(jq -r "$flake_revs" "$old/flake.lock" | sort) <(jq -r "$flake_revs" flake.lock | sort) |
  awk -F'\t' '$2 != $3 { print $1 ": " $2 " -> " $3 }'
echo '```'
echo

echo '## nvfetcher'
echo
echo 'The models follow `refs/heads/main`, so a new rev can come with the same file: compare the sha256.'
echo
echo '```'
sources='to_entries[] | [.key, .value.version, .value.src.sha256] | @tsv'
join -t $'\t' -a 1 -a 2 -e '(none)' -o 0,1.2,2.2,1.3,2.3 \
  <(jq -r "$sources" "$old/generated.json" | sort) <(jq -r "$sources" nix/_sources/generated.json | sort) |
  awk -F'\t' '$2 != $3 || $4 != $5 {
    print $1 ": " $2 " -> " $3
    print "  sha256 " ($4 == $5 ? "unchanged " $5 : $4 " -> " $5)
  }'
echo '```'
echo

echo '## Build closure'
echo
echo 'The versions of the derivations that sstt-daemon, sstt-addon, speech-cpp and speech-cpp-vulkan are built from, with sources, patches and crates left out.'
echo
echo '```'
# The drvPaths of the packages the home-manager module installs; the models are in nvfetcher above
drv_paths='p: map (n: p.${n}.drvPath) [ "sstt-daemon" "sstt-addon" "speech-cpp" "speech-cpp-vulkan" ]'
old_drvs=$(nix eval --json "git+file://$PWD?rev=$(git rev-parse HEAD)#packages.x86_64-linux" --apply "$drv_paths" | jq -r 'join(" ")')
new_drvs=$(nix eval --json .#packages.x86_64-linux --apply "$drv_paths" | jq -r 'join(" ")')
python3 -I "$here/versions-diff.py" nix "$old_drvs" "$new_drvs"
echo '```'
echo

echo '## Crates'
echo
echo 'Semver-compatible updates only: a major version needs a change of a Cargo.toml.'
echo
echo '```'
python3 -I "$here/versions-diff.py" cargo "$old/Cargo.lock" Cargo.lock
echo '```'
echo

echo '## Files'
echo
echo '```'
git diff --cached --stat
echo '```'
echo
echo "vm-text-editor / vm-labwc are not run in CI; run them locally before merging a speech.cpp change."
