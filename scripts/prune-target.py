#!/usr/bin/env python3
"""Keep one copy of each build artifact in this checkout's cargo target dirs.

Cargo never deletes an artifact once its hash changes (a feature set, a
profile flag, a dependency bump), so deps/, build/, .fingerprint/ and
incremental/ collect stale copies of every crate. For each crate this keeps
the newest hash, plus any other hash built within --keep-hours of it (so a
clippy build and a test build from the same day both stay warm), and removes
the rest. Removing an artifact only costs a rebuild: cargo notices it is gone.
Same idea as cargo-sweep, without installing a tool.

The target dir stays per checkout. Sharing one between worktrees on different
branches mixes their workspace crates.

Usage: scripts/prune-target.py [--yes] [--keep-hours N] [TARGET_DIR ...]
Without --yes it only reports what it would remove. Exit code 2 on bad usage.
"""

import argparse
import os
import re
import shutil
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_DIRS = ["target", "apps/desktop/frontend/target", "apps/desktop/src-tauri/target"]
CACHE_DIRS = {"deps", "build", ".fingerprint", "incremental"}
# `name-<16 hex>[.ext]` in deps/ (and build/, .fingerprint/ on older layouts),
# `name-<13 base36>` in incremental/.
FLAT = re.compile(r"^(.+)-([0-9a-f]{16}|[0-9a-z]{13})(?:$|[.-])")
# `name/<16 hex>/` in build/ and .fingerprint/ on newer layouts.
NESTED = re.compile(r"^[0-9a-f]{16}$")


def artifacts(target):
    """Yield (group, hash, mtime, path) for every hashed artifact in `target`.

    A group is a crate name within one cache dir, so debug and release, or
    deps and incremental, never prune each other.
    """
    for profile in target.iterdir():
        for sub in _cache_dirs(profile):
            for entry in os.scandir(sub):
                m = FLAT.match(entry.name)
                if m:
                    yield (sub, m[1]), m[2], _mtime(entry), entry.path
                elif entry.is_dir(follow_symlinks=False):
                    for child in os.scandir(entry.path):
                        if NESTED.match(child.name):
                            yield (sub, entry.name), child.name, _mtime(child), child.path


def _cache_dirs(profile):
    # `debug/deps` directly, or `wasm32-unknown-unknown/debug/deps` one level down.
    if not profile.is_dir() or profile.is_symlink():
        return
    for child in profile.iterdir():
        if child.name in CACHE_DIRS and child.is_dir():
            yield child
        elif child.is_dir() and not child.is_symlink():
            for grandchild in child.iterdir():
                if grandchild.name in CACHE_DIRS and grandchild.is_dir():
                    yield grandchild


def _mtime(entry):
    return entry.stat(follow_symlinks=False).st_mtime


def stale(entries, window):
    """Paths whose hash is older than its group's newest hash by more than `window` seconds."""
    hash_time = defaultdict(float)
    newest = defaultdict(float)
    for group, h, mtime, _ in entries:
        hash_time[group, h] = max(hash_time[group, h], mtime)
        newest[group] = max(newest[group], mtime)
    return [path for group, h, _, path in entries if hash_time[group, h] < newest[group] - window]


def size(path):
    if os.path.isdir(path) and not os.path.islink(path):
        return sum(
            os.lstat(os.path.join(d, f)).st_size for d, _, files in os.walk(path) for f in files
        )
    return os.lstat(path).st_size


def remove(path):
    if os.path.isdir(path) and not os.path.islink(path):
        shutil.rmtree(path)
    else:
        os.remove(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--yes", action="store_true", help="remove (default: dry run)")
    parser.add_argument("--keep-hours", type=int, default=24, metavar="N")
    parser.add_argument("dirs", nargs="*", type=Path, metavar="TARGET_DIR")
    args = parser.parse_args()
    if args.keep_hours < 0:
        parser.error("--keep-hours must be >= 0")
    dirs = args.dirs or [ROOT / d for d in DEFAULT_DIRS if (ROOT / d).is_dir()]

    total = 0
    for target in dirs:
        if not target.is_dir():
            print(f"skip: {target} (not a directory)", file=sys.stderr)
            continue
        paths = stale(list(artifacts(target)), args.keep_hours * 3600)
        freed = sum(size(p) for p in paths)
        total += freed
        if args.yes:
            for p in paths:
                remove(p)
            print(f"{target}: removed {len(paths)} stale entries, {freed >> 20} MiB")
        else:
            print(f"{target}: {len(paths)} stale entries, {freed >> 20} MiB (dry run, pass --yes)")
    print(f"total: {total >> 20} MiB")


if __name__ == "__main__":
    main()
