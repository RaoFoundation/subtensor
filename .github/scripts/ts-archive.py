#!/usr/bin/env python3
"""Shared safe tar and streaming bounded zip helpers for TypeScript SDK releases."""

from __future__ import annotations

import json, stat, sys, tarfile, zipfile
from pathlib import Path

MAX_MEMBER, MAX_TOTAL, CHUNK = 256 * 1024 * 1024, 512 * 1024 * 1024, 65536
MAX_ZIP_MEMBER, MAX_ZIP_TOTAL = MAX_MEMBER, MAX_TOTAL


def _validate_tar(tf: tarfile.TarFile, base: str) -> list[tuple[tarfile.TarInfo, str]]:
    seen: set[str] = set()
    out: list[tuple[tarfile.TarInfo, str]] = []
    total = 0
    for m in tf.getmembers():
        if m.issym() or m.islnk() or not (m.isreg() or m.isdir()):
            raise SystemExit(f"Refusing non-regular tar entry in {base}: {m.name}")
        raw = m.name
        if raw.startswith("/") or "\\" in raw or "\x00" in raw:
            raise SystemExit(f"Refusing unsafe tar path in {base}: {raw}")
        segs = [s for s in raw.removeprefix("./").rstrip("/").split("/") if s]
        if not segs or ".." in segs or "." in segs or segs[0] != "package":
            raise SystemExit(f"Refusing tar path outside package/ in {base}: {raw}")
        if segs[-1].lower() == ".npmrc":
            raise SystemExit(f"Refusing .npmrc inside tarball {base}: {raw}")
        norm = "/".join(segs)
        if norm in seen:
            raise SystemExit(f"Refusing duplicate tar entry in {base}: {norm}")
        if m.isreg():
            if m.size < 0 or m.size > MAX_MEMBER or total + m.size > MAX_TOTAL:
                raise SystemExit(f"Tar entry exceeds size limit in {base}: {m.name}")
            total += m.size
        seen.add(norm)
        out.append((m, norm))
    return out


def main() -> int:
    if len(sys.argv) < 3:
        raise SystemExit("Usage: ts-archive.py <inspect-tar|read-tar|extract-tar|extract-zip> ...")
    cmd, src = sys.argv[1], Path(sys.argv[2])
    if cmd == "inspect-tar" and len(sys.argv) == 3:
        with tarfile.open(src, "r:gz") as tf:
            print(json.dumps([n for _, n in _validate_tar(tf, src.name)]))
    elif cmd == "read-tar" and len(sys.argv) == 4:
        with tarfile.open(src, "r:gz") as tf:
            for m, n in _validate_tar(tf, src.name):
                if n == sys.argv[3]:
                    f = tf.extractfile(m) if m.isreg() else None
                    if f is None:
                        raise SystemExit(f"Could not read {n!r} from {src.name}")
                    written = 0
                    with f:
                        while chunk := f.read(CHUNK):
                            written += len(chunk)
                            if written > MAX_MEMBER:
                                raise SystemExit(f"Expanded tar entry exceeds size limit in {src.name}: {n}")
                            sys.stdout.buffer.write(chunk)
                    return 0
        raise SystemExit(f"Tar member {sys.argv[3]!r} not found in {src.name}")
    elif cmd == "extract-tar" and len(sys.argv) == 4:
        dest = Path(sys.argv[3]); dest.mkdir(parents=True, exist_ok=True); root = dest.resolve()
        total = 0
        with tarfile.open(src, "r:gz") as tf:
            for m, n in _validate_tar(tf, src.name):
                t = (root / n).resolve()
                if not t.is_relative_to(root):
                    raise SystemExit(f"Tar member escapes destination: {n}")
                if m.isdir():
                    t.mkdir(parents=True, exist_ok=True)
                else:
                    t.parent.mkdir(parents=True, exist_ok=True)
                    written = 0
                    with tf.extractfile(m) as fh, t.open("wb") as out:
                        while chunk := fh.read(CHUNK):
                            written += len(chunk); total += len(chunk)
                            if written > MAX_MEMBER or total > MAX_TOTAL:
                                raise SystemExit(f"Expanded tar exceeds size limit in {src.name}: {n}")
                            out.write(chunk)
                    t.chmod(m.mode & 0o777 or 0o644)
    elif cmd == "extract-zip" and len(sys.argv) == 4:
        dest = Path(sys.argv[3]); dest.mkdir(parents=True, exist_ok=True); root = dest.resolve()
        seen: set[str] = set(); total = 0
        with zipfile.ZipFile(src) as zf:
            for info in zf.infolist():
                name = info.filename
                if stat.S_ISLNK(info.external_attr >> 16) or info.is_dir() or "/" in name or "\\" in name or "\x00" in name or name.lower() in ("", ".", "..", ".npmrc") or name in seen:
                    raise SystemExit(f"Refusing unsafe/duplicate zip entry: {name!r}")
                if info.file_size > MAX_ZIP_MEMBER or total + info.file_size > MAX_ZIP_TOTAL:
                    raise SystemExit(f"Zip entry exceeds size limit: {name!r}")
                seen.add(name); t = (root / name).resolve()
                if t.parent != root:
                    raise SystemExit(f"Zip entry escapes destination: {name!r}")
                written = 0
                with zf.open(info, "r") as fh, t.open("wb") as out:
                    while chunk := fh.read(CHUNK):
                        written += len(chunk); total += len(chunk)
                        if written > MAX_ZIP_MEMBER or total > MAX_ZIP_TOTAL:
                            raise SystemExit(f"Expanded zip exceeds size limit: {name!r}")
                        out.write(chunk)
    else:
        raise SystemExit(f"Invalid arguments for {cmd!r}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
