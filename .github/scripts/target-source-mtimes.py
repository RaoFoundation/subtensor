#!/usr/bin/env python3
"""Let Cargo trust a cached target/ for the sources that did not change.

Cargo decides by modification time whether a workspace or vendored crate must be
checked again. A fresh checkout gives every file a new time, so Cargo checks all
of them again even when nothing changed.

  record   After a build: when Cargo rebuilt anything, store the git blob id and
           the time of every tracked file in target/. Prints "recorded=true" or
           "recorded=false".
  restore  After a checkout and a cache restore: give the files of unchanged
           packages their recorded times back.

A package is unchanged when it has exactly the recorded files with the recorded
blob ids. One edited, new or deleted file makes all files of its package count
as changed, so also a new file that no known file mentions is noticed. Files
outside the crates' own directories (docs, fixtures) are compared one by one.
What changed gets the current time and not the checkout's: the cached build can
be younger than the checkout.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path, PurePosixPath

RECORD = Path("target/source-mtimes.tsv")
REGULAR = ("100644", "100755")


def git(*args: str) -> list[str]:
    out = subprocess.check_output(["git", *args], text=True)
    return [entry for entry in out.split("\0") if entry]


def tracked() -> dict[str, tuple[str, str]]:
    """path -> (mode, blob id) of every tracked file."""
    files = {}
    for entry in git("ls-files", "-s", "-z"):
        meta, path = entry.split("\t", 1)
        mode, blob, _stage = meta.split()
        files[path] = (mode, blob)
    return files


def rebuilt() -> bool:
    if not RECORD.is_file():
        return True
    recorded_at = RECORD.stat().st_mtime_ns
    return any(
        f.stat().st_mtime_ns > recorded_at
        # A build for an explicit target has a directory of its own.
        for pattern in ("*/.fingerprint/*/*", "*/*/.fingerprint/*/*")
        for f in Path("target").glob(pattern)
    )


def record() -> None:
    # A file that the build changed is not the file that git knows.
    dirty = set(git("diff", "--name-only", "-z"))
    lines = []
    for path, (mode, blob) in tracked().items():
        if path in dirty:
            continue
        lines.append(f"{mode}\t{blob}\t{os.lstat(path).st_mtime_ns}\t{path}\n")
    RECORD.write_text("".join(lines), encoding="utf-8")


def restore() -> None:
    old: dict[str, tuple[str, str]] = {}
    times: dict[str, int] = {}
    if RECORD.is_file():
        with RECORD.open(encoding="utf-8", newline="\n") as lines:
            for line in lines:
                mode, blob, mtime, path = line.rstrip("\n").split("\t", 3)
                old[path] = (mode, blob)
                times[path] = int(mtime)
    new = tracked()
    packages = {
        PurePosixPath(p).parent
        for p in old.keys() | new.keys()
        if PurePosixPath(p).name == "Cargo.toml"
    }

    def package(path: str) -> PurePosixPath | None:
        return next((d for d in PurePosixPath(path).parents if d in packages), None)

    edited = {p for p in old.keys() | new.keys() if old.get(p) != new.get(p)}
    # The root package holds everything that has no crate of its own.
    changed = {package(p) for p in edited} - {PurePosixPath(".")}
    kept = 0
    for path, (mode, _blob) in new.items():
        if mode not in REGULAR:
            continue
        if path in times and path not in edited and package(path) not in changed:
            os.utime(path, ns=(times[path], times[path]))
            kept += 1
        else:
            os.utime(path)
    print(f"{kept} of {len(new)} files kept their time; changed crates: {len(changed)}")
    for name in sorted(str(d) for d in changed)[:20]:
        print(f"  {name}")


def main() -> int:
    if sys.argv[1:] == ["restore"]:
        restore()
    elif sys.argv[1:] == ["record"]:
        needed = rebuilt()
        if needed:
            record()
        print(f"recorded={str(needed).lower()}")
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
