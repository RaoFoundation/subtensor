#!/usr/bin/env python3
"""Shared safe tar, flat-zip, and streaming bounded archive helpers for release scripts."""

from __future__ import annotations

import io, json, stat, sys, tarfile, zipfile
from collections.abc import Iterator
from pathlib import Path
from typing import BinaryIO

MAX_MEMBER, MAX_TOTAL, CHUNK = 256 * 1024 * 1024, 512 * 1024 * 1024, 65536
MAX_ZIP_MEMBER, MAX_ZIP_TOTAL = MAX_MEMBER, MAX_TOTAL


def copy_bounded(
    src_fh: BinaryIO,
    dst_fh: BinaryIO,
    *,
    max_member: int = MAX_MEMBER,
    max_total: int = MAX_TOTAL,
    total: int = 0,
    label: str = "archive entry",
) -> int:
    """Stream `src_fh` to `dst_fh` in bounded chunks; raises ValueError on overflow."""
    written = 0
    while chunk := src_fh.read(CHUNK):
        written += len(chunk)
        total += len(chunk)
        if written > max_member or total > max_total:
            raise ValueError(f"Expanded {label} exceeds size limit")
        dst_fh.write(chunk)
    return total


def read_bounded(src_fh: BinaryIO, limit: int, label: str = "archive entry") -> bytes:
    """Read at most `limit` bytes from `src_fh` in bounded chunks; raises ValueError on overflow."""
    buf = io.BytesIO()
    copy_bounded(src_fh, buf, max_member=limit, max_total=limit, total=0, label=label)
    return buf.getvalue()


def validate_flat_zip(
    zf: zipfile.ZipFile,
    *,
    max_member: int = MAX_ZIP_MEMBER,
    max_total: int = MAX_ZIP_TOTAL,
    allow_dirs: bool = False,
    reject_names: tuple[str, ...] = (),
) -> dict[str, zipfile.ZipInfo]:
    """Validate a flat zip archive (no subdirectories, symlinks, duplicates, or size overflows)."""
    files: dict[str, zipfile.ZipInfo] = {}
    rejected = {n.lower() for n in reject_names}
    total = 0
    for info in zf.infolist():
        if info.is_dir():
            if allow_dirs:
                continue
            raise ValueError(f"Refusing unsafe/duplicate zip entry: {info.filename!r}")
        name = info.filename
        if (
            stat.S_ISLNK(info.external_attr >> 16)
            or "/" in name
            or "\\" in name
            or "\x00" in name
            or name.lower() in ("", ".", "..", *rejected)
        ):
            raise ValueError(f"Refusing unsafe zip entry: {name!r}")
        if name in files:
            raise ValueError(f"Refusing duplicate zip entry: {name!r}")
        if info.file_size < 0 or info.file_size > max_member or total + info.file_size > max_total:
            raise ValueError(f"Zip entry exceeds size limit: {name!r}")
        total += info.file_size
        files[name] = info
    return files


def _iter_validated_tar(tf: tarfile.TarFile, base: str) -> Iterator[tuple[tarfile.TarInfo, str]]:
    """Lazily stream and validate tar headers so oversized/unsafe entries abort before decompression."""
    seen: set[str] = set()
    total = 0
    while (m := tf.next()) is not None:
        if m.issym() or m.islnk() or not (m.isreg() or m.isdir()):
            raise ValueError(f"Refusing non-regular tar entry in {base}: {m.name}")
        raw = m.name
        if raw.startswith("/") or "\\" in raw or "\x00" in raw:
            raise ValueError(f"Refusing unsafe tar path in {base}: {raw}")
        segs = [s for s in raw.removeprefix("./").rstrip("/").split("/") if s]
        if not segs or ".." in segs or "." in segs or segs[0] != "package":
            raise ValueError(f"Refusing tar path outside package/ in {base}: {raw}")
        if segs[-1].lower() == ".npmrc":
            raise ValueError(f"Refusing .npmrc inside tarball {base}: {raw}")
        norm = "/".join(segs)
        if norm in seen:
            raise ValueError(f"Refusing duplicate tar entry in {base}: {norm}")
        if m.isreg():
            if m.size < 0 or m.size > MAX_MEMBER or total + m.size > MAX_TOTAL:
                raise ValueError(f"Tar entry exceeds size limit in {base}: {m.name}")
            total += m.size
        seen.add(norm)
        yield m, norm


def main() -> int:
    if len(sys.argv) < 3:
        raise SystemExit("Usage: ts-archive.py <inspect-tar|read-tar|extract-tar|extract-zip> ...")
    cmd, src = sys.argv[1], Path(sys.argv[2])
    try:
        if cmd == "inspect-tar" and len(sys.argv) == 3:
            with tarfile.open(src, "r:gz") as tf:
                print(json.dumps([n for _, n in _iter_validated_tar(tf, src.name)]))
        elif cmd == "read-tar" and len(sys.argv) == 4:
            target = sys.argv[3]
            payload: bytes | None = None
            with tarfile.open(src, "r:gz") as tf:
                for m, n in _iter_validated_tar(tf, src.name):
                    if n == target:
                        f = tf.extractfile(m) if m.isreg() else None
                        if f is None:
                            raise SystemExit(f"Could not read {n!r} from {src.name}")
                        with f:
                            payload = read_bounded(f, MAX_MEMBER, label=f"tar entry {n} in {src.name}")
            if payload is None:
                raise SystemExit(f"Tar member {target!r} not found in {src.name}")
            sys.stdout.buffer.write(payload)
        elif cmd == "extract-tar" and len(sys.argv) == 4:
            dest = Path(sys.argv[3]); dest.mkdir(parents=True, exist_ok=True); root = dest.resolve()
            total = 0
            with tarfile.open(src, "r:gz") as tf:
                for m, n in _iter_validated_tar(tf, src.name):
                    t = (root / n).resolve()
                    if not t.is_relative_to(root):
                        raise SystemExit(f"Tar member escapes destination: {n}")
                    if m.isdir():
                        t.mkdir(parents=True, exist_ok=True)
                    else:
                        t.parent.mkdir(parents=True, exist_ok=True)
                        with tf.extractfile(m) as fh, t.open("wb") as out:
                            total = copy_bounded(fh, out, max_member=MAX_MEMBER, max_total=MAX_TOTAL, total=total, label=f"tar {src.name}:{n}")
                        t.chmod(m.mode & 0o777 or 0o644)
        elif cmd == "extract-zip" and len(sys.argv) == 4:
            dest = Path(sys.argv[3]); dest.mkdir(parents=True, exist_ok=True); root = dest.resolve()
            total = 0
            with zipfile.ZipFile(src) as zf:
                files = validate_flat_zip(zf, max_member=MAX_ZIP_MEMBER, max_total=MAX_ZIP_TOTAL, allow_dirs=False, reject_names=(".npmrc",))
                for name, info in files.items():
                    t = (root / name).resolve()
                    if t.parent != root:
                        raise SystemExit(f"Zip entry escapes destination: {name!r}")
                    with zf.open(info, "r") as fh, t.open("wb") as out:
                        total = copy_bounded(fh, out, max_member=MAX_ZIP_MEMBER, max_total=MAX_ZIP_TOTAL, total=total, label=f"zip {name!r}")
        else:
            raise SystemExit(f"Invalid arguments for {cmd!r}")
    except ValueError as err:
        raise SystemExit(str(err)) from err
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
