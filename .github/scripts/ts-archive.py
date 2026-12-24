#!/usr/bin/env python3
"""Shared safe tar, flat-zip, and streaming bounded archive helpers for release scripts."""

from __future__ import annotations

import hashlib, io, json, re, stat, sys, tarfile, zipfile
from collections.abc import Iterator
from pathlib import Path
from typing import BinaryIO

SCRIPTS_DIR = Path(__file__).resolve().parent
_CATALOG = json.loads((SCRIPTS_DIR / "ts-targets.json").read_text(encoding="utf-8"))
MAX_TARBALL_BYTES = int(_CATALOG["maxTarballBytes"])
MAX_DIST_BYTES = int(_CATALOG["maxDistributionBytes"])
EXPECTED_DIST_TARBALLS = len(_CATALOG["targets"]) + 1

MAX_MEMBER, MAX_TOTAL, CHUNK = 256 * 1024 * 1024, 512 * 1024 * 1024, 65536
MAX_ZIP_MEMBER, MAX_ZIP_TOTAL = MAX_MEMBER, MAX_TOTAL
MAX_ENTRIES = 10_000
MAX_FILENAME_BYTES = 1024 * 1024
DIST_TEXT_RE = re.compile(r"^package/dist/.*\.(?:m?js|d\.ts)$")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(CHUNK):
            h.update(chunk)
    return h.hexdigest()


def inspect_npm_tarball(src: Path, *, check_main_files: bool = False) -> dict[str, object]:
    """Single-pass validated tar inspection returning entries, metadata files, and any dangling sourceMappingURLs (L8/L22)."""
    entries: list[str] = []
    wanted_text = {"package/package.json"}
    if check_main_files:
        wanted_text.update({"package/dist/wasm/package.json", "package/native.cjs"})
    files: dict[str, str] = {}
    dangling_source_maps: list[str] = []
    with tarfile.open(src, "r:gz") as tf:
        for m, n in _iter_validated_tar(tf, src.name):
            entries.append(n)
            if not m.isreg():
                continue
            need_text = n in wanted_text or (check_main_files and DIST_TEXT_RE.match(n) is not None)
            if not need_text:
                continue
            fh = tf.extractfile(m)
            if fh is None:
                raise ValueError(f"Could not read {n!r} from {src.name}")
            with fh:
                text = read_bounded(fh, MAX_MEMBER, label=f"tar entry {n} in {src.name}").decode("utf-8")
            if n in wanted_text:
                files[n] = text
            if check_main_files and DIST_TEXT_RE.match(n) is not None and "sourceMappingURL=" in text:
                dangling_source_maps.append(n)
    return {
        "entries": entries,
        "packageJson": files.get("package/package.json"),
        "wasmPackageJson": files.get("package/dist/wasm/package.json"),
        "nativeCjs": files.get("package/native.cjs"),
        "danglingSourceMaps": dangling_source_maps,
    }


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
    max_entries: int = MAX_ENTRIES,
    max_filename_bytes: int = MAX_FILENAME_BYTES,
    allow_dirs: bool = False,
    reject_names: tuple[str, ...] = (),
) -> dict[str, zipfile.ZipInfo]:
    """Validate a flat zip archive (no subdirectories, symlinks, duplicates, or count/name/size overflows)."""
    files: dict[str, zipfile.ZipInfo] = {}
    rejected = {n.lower() for n in reject_names}
    total = 0
    entries = 0
    filename_bytes = 0
    for info in zf.infolist():
        entries += 1
        if entries > max_entries:
            raise ValueError(f"Zip entry count exceeds limit ({max_entries})")
        name = info.filename
        filename_bytes += len(name.encode("utf-8", errors="surrogateescape"))
        if filename_bytes > max_filename_bytes:
            raise ValueError(f"Zip encoded filename bytes exceed limit ({max_filename_bytes})")
        if info.is_dir():
            if allow_dirs:
                continue
            raise ValueError(f"Refusing unsafe/duplicate zip entry: {name!r}")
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


def validate_strict_ts_dist_zip(files: dict[str, zipfile.ZipInfo]) -> None:
    """Enforce closed TS distribution ZIP layout (manifest.json + exact 5 tarballs within shared limits)."""
    if "manifest.json" not in files:
        raise ValueError("TS distribution zip missing manifest.json")
    tgzs = [name for name in files if name != "manifest.json"]
    if len(tgzs) != EXPECTED_DIST_TARBALLS or any(not name.endswith(".tgz") for name in tgzs):
        raise ValueError(
            f"TS distribution zip must contain manifest.json plus exactly {EXPECTED_DIST_TARBALLS} .tgz files, "
            f"got {sorted(files)}"
        )
    if files["manifest.json"].file_size > 1024 * 1024:
        raise ValueError("TS distribution manifest.json exceeds size limit")
    total_tgz = 0
    for name in tgzs:
        sz = files[name].file_size
        if sz > MAX_TARBALL_BYTES:
            raise ValueError(f"TS distribution tarball {name!r} exceeds size limit ({MAX_TARBALL_BYTES} bytes)")
        total_tgz += sz
    if total_tgz > MAX_DIST_BYTES:
        raise ValueError(f"TS distribution total size ({total_tgz} bytes) exceeds limit ({MAX_DIST_BYTES} bytes)")


def _iter_validated_tar(tf: tarfile.TarFile, base: str) -> Iterator[tuple[tarfile.TarInfo, str]]:
    """Lazily stream and validate tar headers so oversized/unsafe entries abort before decompression."""
    seen: set[str] = set()
    total = 0
    entries = 0
    filename_bytes = 0
    while (m := tf.next()) is not None:
        entries += 1
        if entries > MAX_ENTRIES:
            raise ValueError(f"Tar entry count in {base} exceeds limit ({MAX_ENTRIES})")
        raw = m.name
        filename_bytes += len(raw.encode("utf-8", errors="surrogateescape"))
        if filename_bytes > MAX_FILENAME_BYTES:
            raise ValueError(f"Tar encoded filename bytes in {base} exceed limit ({MAX_FILENAME_BYTES})")
        if m.issym() or m.islnk() or not (m.isreg() or m.isdir()):
            raise ValueError(f"Refusing non-regular tar entry in {base}: {raw}")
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
                raise ValueError(f"Tar entry exceeds size limit in {base}: {raw}")
            total += m.size
        seen.add(norm)
        yield m, norm


def main() -> int:
    if len(sys.argv) < 3:
        raise SystemExit("Usage: ts-archive.py <sha256|inspect-tar|inspect-npm-tar|read-tar|extract-tar|extract-zip> ...")
    cmd, src = sys.argv[1], Path(sys.argv[2])
    try:
        if cmd == "sha256" and len(sys.argv) == 3:
            print(sha256_file(src))
        elif cmd == "inspect-tar" and len(sys.argv) == 3:
            with tarfile.open(src, "r:gz") as tf:
                print(json.dumps([n for _, n in _iter_validated_tar(tf, src.name)]))
        elif cmd == "inspect-npm-tar" and len(sys.argv) in (3, 4):
            check_main = len(sys.argv) == 4 and sys.argv[3] == "--check-main-files"
            if len(sys.argv) == 4 and not check_main:
                raise SystemExit(f"Unknown inspect-npm-tar option: {sys.argv[3]!r}")
            print(json.dumps(inspect_npm_tarball(src, check_main_files=check_main)))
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
        elif cmd == "extract-zip" and len(sys.argv) in (4, 5):
            strict_ts = len(sys.argv) == 5 and sys.argv[4] == "--strict-ts-dist"
            if len(sys.argv) == 5 and not strict_ts:
                raise SystemExit(f"Unknown extract-zip option: {sys.argv[4]!r}")
            dest = Path(sys.argv[3]); dest.mkdir(parents=True, exist_ok=True); root = dest.resolve()
            max_mem = MAX_TARBALL_BYTES if strict_ts else MAX_ZIP_MEMBER
            max_tot = (MAX_DIST_BYTES + 1024 * 1024) if strict_ts else MAX_ZIP_TOTAL
            total = 0
            with zipfile.ZipFile(src) as zf:
                files = validate_flat_zip(zf, max_member=max_mem, max_total=max_tot, allow_dirs=False, reject_names=(".npmrc",))
                if strict_ts:
                    validate_strict_ts_dist_zip(files)
                for name, info in files.items():
                    t = (root / name).resolve()
                    if t.parent != root:
                        raise SystemExit(f"Zip entry escapes destination: {name!r}")
                    with zf.open(info, "r") as fh, t.open("wb") as out:
                        total = copy_bounded(fh, out, max_member=max_mem, max_total=max_tot, total=total, label=f"zip {name!r}")
        else:
            raise SystemExit(f"Invalid arguments for {cmd!r}")
    except ValueError as err:
        raise SystemExit(str(err)) from err
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
