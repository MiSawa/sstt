#!/usr/bin/env python3
"""Print the packages that differ between two versions of a dependency set, as `name: old -> new` lines.

Usage: versions-diff.py <cargo|nix> <old> <new>
  cargo: <old> and <new> are Cargo.lock files.
  nix: <old> and <new> each hold one or more .drv store paths, separated by whitespace. The union
       of their closures is compared, leaving out fixed-output derivations (sources, patches) and
       those without a pname or a version.
A package in two versions on one side is listed with all of them, joined by `, `.
"""

import json
import subprocess
import sys
import tomllib
from collections import defaultdict
from pathlib import Path


def cargo_versions(path):
    crates = defaultdict(set)
    for package in tomllib.loads(Path(path).read_text()).get("package", []):
        crates[package["name"]].add(package["version"])
    return crates


def nix_versions(drvs):
    shown = subprocess.run(
        ["nix", "derivation", "show", "-r", *drvs.split()], check=True, capture_output=True, text=True
    )
    packages = defaultdict(set)
    for derivation in json.loads(shown.stdout)["derivations"].values():
        if any(o.get("hash") or o.get("method") for o in derivation["outputs"].values()):
            continue
        for attrs in (derivation.get("env", {}), derivation.get("structuredAttrs") or {}):
            if attrs.get("pname") and attrs.get("version"):
                packages[attrs["pname"]].add(attrs["version"])
                break
    return packages


readers = {"cargo": cargo_versions, "nix": nix_versions}

reader = readers[sys.argv[1]]
old, new = reader(sys.argv[2]), reader(sys.argv[3])
for name in sorted(old.keys() | new.keys()):
    before, after = old.get(name, set()), new.get(name, set())
    if before != after:
        show = lambda vs: ", ".join(sorted(vs)) or "(none)"
        print(f"{name}: {show(before)} -> {show(after)}")
