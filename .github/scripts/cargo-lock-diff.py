#!/usr/bin/env python3
"""Print the crates that differ between two Cargo.lock files, as `name: old -> new` lines.

Usage: cargo-lock-diff.py <old Cargo.lock> <new Cargo.lock>
A crate in two versions on one side is listed with all of them, joined by `, `.
"""

import sys
import tomllib
from collections import defaultdict
from pathlib import Path


def versions(path):
    crates = defaultdict(set)
    for package in tomllib.loads(Path(path).read_text()).get("package", []):
        crates[package["name"]].add(package["version"])
    return crates


old, new = versions(sys.argv[1]), versions(sys.argv[2])
for name in sorted(old.keys() | new.keys()):
    before, after = old.get(name, set()), new.get(name, set())
    if before != after:
        show = lambda vs: ", ".join(sorted(vs)) or "(none)"
        print(f"{name}: {show(before)} -> {show(after)}")
