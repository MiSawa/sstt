#!/usr/bin/env python3
"""Merge the dependency versions of a deps snapshot into the working tree, entry by entry.

A snapshot is a commit made by `update-lockfiles` on top of a commit of master, its base.
For each nvfetcher package, each flake input and Cargo.lock as a whole, the snapshot's version is taken
if master's version is the one in the base or in an earlier snapshot, which a
previous merge brought in; otherwise it was changed by hand, and is kept.
A version in an earlier snapshot is never newer than the one in this snapshot.

Usage: merge-deps-snapshot.py <snapshot>
       merge-deps-snapshot.py --dependency-files

Afterwards, run nvfetcher with `--filter '^$'` to regenerate generated.nix from
the merged generated.json, `nix flake lock` to reconcile flake.lock with flake.nix, and
`cargo update --workspace` to make Cargo.lock match the Cargo.toml files of master.

Cargo.toml is not raised, so a major version of a crate is never taken.
"""

import json
import subprocess
import sys
import tomllib
from pathlib import Path

NVFETCHER_CONFIG = "nix/nvfetcher.toml"
NVFETCHER_SOURCES = "nix/_sources/generated.json"
FLAKE_LOCKS = ["flake.lock"]
CARGO_LOCK = "Cargo.lock"
# Changes on master to these affect the result of the merge and the regeneration after it
DEPENDENCY_FILES = [
    NVFETCHER_CONFIG,
    "nix/_sources",
    *FLAKE_LOCKS,
    "flake.nix",
    CARGO_LOCK,
    "Cargo.toml",
    "daemon/Cargo.toml",
]


def show(rev, path):
    result = subprocess.run(["git", "show", f"{rev}:{path}"], capture_output=True)
    return result.stdout if result.returncode == 0 else None


def write_json(path, value, indent):
    Path(path).write_text(json.dumps(value, indent=indent, sort_keys=True) + "\n")


def merge_nvfetcher(base, earlier, snapshot):
    config = tomllib.loads(Path(NVFETCHER_CONFIG).read_text())
    base_config = tomllib.loads(show(base, NVFETCHER_CONFIG).decode())
    sources = json.loads(Path(NVFETCHER_SOURCES).read_text())
    known_sources = [json.loads(raw) for rev in [base, *earlier] if (raw := show(rev, NVFETCHER_SOURCES))]
    snapshot_sources = json.loads(show(snapshot, NVFETCHER_SOURCES))

    merged = {}
    for key in config:
        untouched = config[key] == base_config.get(key) and any(
            sources.get(key) == known.get(key) for known in known_sources
        )
        if untouched and key in snapshot_sources:
            merged[key] = snapshot_sources[key]
        elif key in sources:
            merged[key] = sources[key]
        # Otherwise nvfetcher fetches the package anew
    write_json(NVFETCHER_SOURCES, merged, indent=4)


def canonical(lock, node_id):
    """The node with its inputs resolved recursively, independent of node ids."""
    node = lock["nodes"][node_id]
    inputs = {
        name: target if isinstance(target, list) else canonical(lock, target)
        for name, target in node.get("inputs", {}).items()
    }
    return {**node, "inputs": inputs}


def merge_flake_lock(path, base, earlier, snapshot):
    lock = json.loads(Path(path).read_text())
    snapshot_raw = show(snapshot, path)
    if snapshot_raw is None:
        return
    snapshot_lock = json.loads(snapshot_raw)
    known_locks = [json.loads(raw) for rev in [base, *earlier] if (raw := show(rev, path))]
    nodes = {}
    copied = {}

    def add(node, hint):
        node_id, n = hint, 1
        while node_id in nodes:
            n += 1
            node_id = f"{hint}_{n}"
        nodes[node_id] = node
        return node_id

    def copy(source, node_id):
        key = (id(source), node_id)
        if key not in copied:
            node = dict(source["nodes"][node_id])
            if "inputs" in node:
                node["inputs"] = {
                    name: target if isinstance(target, list) else copy(source, target)
                    for name, target in node["inputs"].items()
                }
            copied[key] = add(node, node_id)
        return copied[key]

    def child(source, node_id, name):
        """The node of the input, unless it is absent or follows another."""
        if node_id is None:
            return None
        target = source["nodes"][node_id].get("inputs", {}).get(name)
        return target if isinstance(target, str) else None

    # known_ids holds the node at the same place in each of known_locks
    def merge(known_ids, snapshot_id, node_id):
        node = lock["nodes"][node_id]
        if snapshot_id is None:
            return copy(lock, node_id)
        known = [canonical(source, i) for source, i in zip(known_locks, known_ids) if i is not None]
        if canonical(lock, node_id) in known:
            return copy(snapshot_lock, snapshot_id)
        # The root and local flakes have no version of their own; merge their inputs
        if node.get("locked", {"type": "path"})["type"] != "path":
            return copy(lock, node_id)
        inputs = {
            name: target
            if isinstance(target, list)
            else merge(
                [child(source, i, name) for source, i in zip(known_locks, known_ids)],
                child(snapshot_lock, snapshot_id, name),
                target,
            )
            for name, target in node.get("inputs", {}).items()
        }
        return add({**node, "inputs": inputs}, node_id)

    root = merge([source["root"] for source in known_locks], snapshot_lock["root"], lock["root"])
    write_json(path, {**lock, "nodes": nodes, "root": root}, indent=2)


def merge_cargo_lock(base, earlier, snapshot):
    """Cargo.lock is one entry: the snapshot's if master's is one from the base or an earlier snapshot."""
    snapshot_raw = show(snapshot, CARGO_LOCK)
    if snapshot_raw is None:
        return
    current = Path(CARGO_LOCK).read_bytes()
    if any(current == show(rev, CARGO_LOCK) for rev in [base, *earlier]):
        Path(CARGO_LOCK).write_bytes(snapshot_raw)


def main():
    if sys.argv[1] == "--dependency-files":
        print("\n".join(DEPENDENCY_FILES))
        return
    snapshot = sys.argv[1]
    base = f"{snapshot}^"
    tags = subprocess.run(
        ["git", "tag", "--list", "deps-snapshot/*"], capture_output=True, text=True, check=True
    ).stdout.split()
    earlier = [tag for tag in tags if tag < snapshot]
    merge_nvfetcher(base, earlier, snapshot)
    for path in FLAKE_LOCKS:
        merge_flake_lock(path, base, earlier, snapshot)
    merge_cargo_lock(base, earlier, snapshot)


if __name__ == "__main__":
    main()
