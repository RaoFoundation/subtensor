#!/usr/bin/env python3
"""Shared safe archive, streaming SHA-256, bounded HTTP, and manifest helpers for release scripts."""

from __future__ import annotations

import hashlib
import http.client
import io
import json
import re
import stat
import sys
import tarfile
import zipfile
from collections.abc import Iterator
from functools import lru_cache
from pathlib import Path
from typing import Any, BinaryIO
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, Request, build_opener

SCRIPTS_DIR = Path(__file__).resolve().parent

MAX_RESPONSE_SIZE = 10 * 1024 * 1024
MAX_MANIFEST_BYTES = 1024 * 1024
MAX_MEMBER, MAX_TOTAL, CHUNK = 256 * 1024 * 1024, 512 * 1024 * 1024, 65536
MAX_ZIP_MEMBER, MAX_ZIP_TOTAL = MAX_MEMBER, MAX_TOTAL
MAX_ENTRIES = 10_000
MAX_FILENAME_BYTES = 1024 * 1024
DIST_TEXT_RE = re.compile(r"^package/dist/.*\.(?:m?js|d\.ts)$")

# L6: canonical regexes shared across Python release scripts.
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
STABLE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
PRERELEASE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:(?:a|b|rc)[0-9]+)?$")

# M3: strict PEP 600 / manylinux2014 / macosx wheel platform tag allowlists (no substring checks).
_MANYLINUX_TAG_RE = re.compile(r"^(?:manylinux_(?:[1-9][0-9]*)_(?:0|[1-9][0-9]*)|manylinux2014)_(x86_64|aarch64)$")
_MACOSX_TAG_RE = re.compile(r"^macosx_(?:[1-9][0-9]*)_(?:0|[1-9][0-9]*)_(x86_64|arm64)$")

EXPECTED_CORE_PLATFORMS = frozenset({
    "linux-x86_64",
    "linux-aarch64",
    "macos-x86_64",
    "macos-arm64",
})


class ApiError(RuntimeError):
    """Registry or HTTP endpoint could not provide authoritative state."""


class _NoRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        raise ApiError(f"refusing HTTP {code} redirect from {req.full_url} to {newurl}")


_OPENER = build_opener(_NoRedirectHandler())


def fetch_bytes(
    url: str,
    *,
    max_bytes: int = MAX_RESPONSE_SIZE,
    accept: str = "application/octet-stream",
    timeout: int = 30,
    user_agent: str = "subtensor-release-watcher/1",
    opener: Any = None,
) -> bytes | None:
    request = Request(url, headers={"Accept": accept, "User-Agent": user_agent})
    active_opener = _OPENER if opener is None else opener
    try:
        with active_opener.open(request, timeout=timeout) as response:
            data = response.read(max_bytes + 1)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise ApiError(f"{url} returned HTTP {error.code}") from error
    except ApiError:
        raise
    except (OSError, URLError, http.client.HTTPException) as error:
        raise ApiError(f"could not fetch {url}: {error}") from error
    if len(data) > max_bytes:
        raise ApiError(f"{url} exceeded the response size limit ({max_bytes} bytes)")
    return data


def fetch_json(
    url: str,
    *,
    timeout: int = 30,
    accept: str = "application/json",
    user_agent: str = "subtensor-release-watcher/1",
    opener: Any = None,
) -> dict[str, Any] | None:
    data = fetch_bytes(
        url,
        max_bytes=MAX_RESPONSE_SIZE,
        accept=accept,
        timeout=timeout,
        user_agent=user_agent,
        opener=opener,
    )
    if data is None:
        return None
    try:
        value = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ApiError(f"{url} did not return valid JSON") from error
    if not isinstance(value, dict):
        raise ApiError(f"{url} did not return a JSON object")
    return value


def load_toml_text(text: str) -> dict[str, Any]:
    """L3: parse TOML strictly via stdlib tomllib (or tomli fallback on older Pythons)."""
    try:
        import tomllib
    except ModuleNotFoundError:  # pragma: no cover
        import tomli as tomllib  # type: ignore[no-redef]
    parsed = tomllib.loads(text)
    if not isinstance(parsed, dict):
        raise ValueError("TOML root must be a table")
    return parsed


def read_pyproject_version(source: Path | str, label: str = "package") -> str:
    """L3: read exact `project.version` from a pyproject.toml path or TOML text."""
    text = source.read_text(encoding="utf-8") if isinstance(source, Path) else source
    data = load_toml_text(text)
    project = data.get("project")
    version = project.get("version") if isinstance(project, dict) else None
    if not isinstance(version, str) or not version:
        raise ValueError(f"could not read [project].version for {label}")
    return version


def core_platform(filename: str, version: str) -> str | None:
    """M3: strict canonical platform key for a `bittensor_core` cp310-abi3 wheel, or None."""
    prefix = f"bittensor_core-{version}-"
    if not filename.startswith(prefix) or not filename.endswith(".whl"):
        return None
    wheel_tags = filename[len(prefix) : -4].split("-")
    if len(wheel_tags) != 3 or wheel_tags[0] != "cp310" or wheel_tags[1] != "abi3":
        return None
    plat = wheel_tags[2]
    if not plat:
        return None
    subtags = plat.split(".")
    if len(subtags) == 1:
        mac = _MACOSX_TAG_RE.fullmatch(subtags[0])
        if mac is not None:
            return f"macos-{mac.group(1)}"
    arches: set[str] = set()
    for tag in subtags:
        m = _MANYLINUX_TAG_RE.fullmatch(tag)
        if m is None:
            return None
        arches.add(m.group(1))
    if len(arches) != 1:
        return None
    return f"linux-{next(iter(arches))}"


def python_expected_exact_files(sdk: str, core: str) -> dict[str, str]:
    """L16: single authoritative inventory of required non-platform Python release files."""
    return {
        f"bittensor-{sdk}-py3-none-any.whl": "bdist_wheel",
        f"bittensor-{sdk}.tar.gz": "sdist",
        f"bittensor_core-{core}.tar.gz": "sdist",
    }


def classify_python_core_wheels(
    filenames: list[str] | set[str], core: str
) -> tuple[dict[str, str], list[str], list[str], list[str]]:
    """L16: classify bittensor-core wheels against the exact 4-platform inventory.

    Returns (platform_to_filename, duplicates, unexpected, missing_platforms).
    """
    platform_files: dict[str, str] = {}
    duplicates: list[str] = []
    unexpected: list[str] = []
    for name in sorted(filenames):
        plat = core_platform(name, core)
        if plat is None or plat not in EXPECTED_CORE_PLATFORMS:
            unexpected.append(name)
            continue
        if plat in platform_files:
            duplicates.append(f"{plat}: {platform_files[plat]} and {name}")
            continue
        platform_files[plat] = name
    missing = sorted(EXPECTED_CORE_PLATFORMS - set(platform_files))
    return platform_files, duplicates, unexpected, missing


@lru_cache(maxsize=1)
def load_ts_catalog() -> dict[str, Any]:
    """L2: lazily load ts-targets.json so package-neutral scripts never require it at import."""
    return json.loads((SCRIPTS_DIR / "ts-targets.json").read_text(encoding="utf-8"))


def resolve_ts_targets(package_json: Path | None = None) -> list[dict[str, Any]]:
    expected = load_ts_catalog()["targets"]
    if package_json is None:
        return list(expected)
    by_triple = {t["triple"]: t for t in expected}
    triples = json.loads(package_json.read_text(encoding="utf-8")).get("napi", {}).get("targets")
    if not isinstance(triples, list) or not triples:
        raise ValueError(f"Missing napi.targets in {package_json}")
    seen: set[str] = set()
    for triple in triples:
        target = by_triple.get(triple)
        if target is None:
            raise ValueError(f"Unknown napi target triple {triple!r} in {package_json}")
        if triple in seen:
            raise ValueError(f"Duplicate napi target triple {triple!r} in {package_json}")
        seen.add(triple)
    missing = [t["triple"] for t in expected if t["triple"] not in seen]
    if missing:
        raise ValueError(f"napi.targets in {package_json} is missing expected catalog targets: {', '.join(missing)}")
    # L11: always return targets in canonical catalog order regardless of package.json order.
    return [t for t in expected if t["triple"] in seen]


def digest_file(path: Path, algorithm: str = "sha256") -> bytes:
    """L2 + L24: single streaming file digest helper shared across Python release scripts."""
    h = hashlib.new(algorithm)
    with path.open("rb") as fh:
        while chunk := fh.read(CHUNK):
            h.update(chunk)
    return h.digest()


def sha256_file(path: Path) -> str:
    """Single streaming SHA-256 helper shared across Python release scripts (L2/L24)."""
    return digest_file(path, "sha256").hex()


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


def stream_cap_to_file(src_fh: BinaryIO, dst_path: Path, max_bytes: int, label: str = "download") -> int:
    """L16: stream bytes directly to `dst_path` enforcing `max_bytes`, deleting partial output on overflow."""
    if max_bytes <= 0:
        raise ValueError(f"max_bytes must be positive, got {max_bytes}")
    try:
        with dst_path.open("wb") as out:
            return copy_bounded(src_fh, out, max_member=max_bytes, max_total=max_bytes, total=0, label=label)
    except Exception:
        dst_path.unlink(missing_ok=True)
        raise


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


def verify_ts_manifest(
    dist_dir: Path,
    *,
    expected_version: str | None = None,
    expected_manifest_sha256: str | None = None,
    expected_source_commit: str | None = None,
    package_json: Path | None = None,
    only_package: str | None = None,
    max_tarball_bytes: int | None = None,
    max_distribution_bytes: int | None = None,
) -> tuple[Path, dict[str, Any]]:
    """M2: single authoritative manifest.json + tarball digest validator shared by Python and Node."""
    catalog = load_ts_catalog()
    patterns = catalog["patterns"]
    sha256_re = re.compile(patterns["sha256"])
    commit_re = re.compile(patterns["commit"])
    max_tgz = int(catalog["maxTarballBytes"]) if max_tarball_bytes is None else max_tarball_bytes
    max_dist = int(catalog["maxDistributionBytes"]) if max_distribution_bytes is None else max_distribution_bytes

    resolved_dist = dist_dir.resolve()
    npmrc = resolved_dist / ".npmrc"
    if npmrc.exists() or npmrc.is_symlink():
        raise ValueError(f"Refusing to use {resolved_dist}: unexpected .npmrc found")
    manifest_path = resolved_dist / "manifest.json"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise ValueError(f"Missing or non-regular manifest.json in {resolved_dist}")
    # L9: bound manifest.json size before reading into memory.
    if manifest_path.stat().st_size > MAX_MANIFEST_BYTES:
        raise ValueError(f"manifest.json exceeds size limit ({MAX_MANIFEST_BYTES} bytes)")
    with manifest_path.open("rb") as mfh:
        manifest_raw = read_bounded(mfh, MAX_MANIFEST_BYTES, label="manifest.json")
    if expected_manifest_sha256 is not None:
        if not sha256_re.fullmatch(expected_manifest_sha256):
            raise ValueError(f"Invalid expectedManifestSha256: {expected_manifest_sha256}")
        actual_sha = hashlib.sha256(manifest_raw).hexdigest()
        if actual_sha != expected_manifest_sha256:
            raise ValueError(f"manifest.json SHA-256 mismatch: expected {expected_manifest_sha256}, got {actual_sha}")

    manifest = json.loads(manifest_raw.decode("utf-8"))
    if (
        not isinstance(manifest, dict)
        or type(manifest.get("schema")) is not int
        or manifest["schema"] != 1
        or not isinstance(manifest.get("packages"), list)
    ):
        raise ValueError("Invalid manifest.json")
    ver = manifest.get("version")
    if not isinstance(ver, str) or not ver:
        raise ValueError("Invalid manifest.json version")
    if expected_version is not None and ver != expected_version:
        raise ValueError(f"manifest.json version {ver} != expected {expected_version}")
    src_commit = manifest.get("sourceCommit")
    if src_commit is not None and (not isinstance(src_commit, str) or not commit_re.fullmatch(src_commit)):
        raise ValueError(f"Invalid manifest.json sourceCommit: {src_commit!r}")
    if expected_source_commit is not None:
        if not commit_re.fullmatch(expected_source_commit):
            raise ValueError(f"Invalid expectedSourceCommit: {expected_source_commit!r}")
        if src_commit != expected_source_commit:
            raise ValueError(f"manifest.json sourceCommit {src_commit or 'missing'} != expected {expected_source_commit}")

    targets = resolve_ts_targets(package_json)
    specs = [*targets, {"name": "@bittensor/sdk", "platformArchABI": None}]
    if only_package is not None and not any(s["name"] == only_package for s in specs):
        raise ValueError(f"Unknown --only-package: {only_package}")
    pkgs = manifest["packages"]
    if (
        len(pkgs) != len(specs)
        or any(not isinstance(p, dict) for p in pkgs)
        or [p.get("name") for p in pkgs] != [s["name"] for s in specs]
    ):
        raise ValueError("manifest.json package order mismatch")

    total_bytes = 0
    for entry, spec in zip(pkgs, specs):
        if (
            entry.get("version") != ver
            or "platformArchABI" not in entry
            or entry["platformArchABI"] != spec["platformArchABI"]
        ):
            raise ValueError(f"manifest entry {entry.get('name')} version/ABI mismatch")
        fname = entry.get("filename")
        if not isinstance(fname, str) or not fname or "/" in fname or "\\" in fname or fname in (".", ".."):
            raise ValueError(f"Invalid filename in manifest: {fname!r}")
        bsize = entry.get("bytes")
        if type(bsize) is not int or bsize < 0 or bsize > max_tgz:
            raise ValueError(f"Invalid bytes in manifest for {entry.get('name')}: {bsize!r}")
        total_bytes += bsize
        if total_bytes > max_dist:
            raise ValueError(f"Total TS distribution size ({total_bytes} bytes) exceeds limit ({max_dist} bytes)")
        esum = entry.get("sha256")
        if not isinstance(esum, str) or not sha256_re.fullmatch(esum):
            raise ValueError(f"Invalid sha256 in manifest for {entry.get('name')}: {esum!r}")
        tgz_path = resolved_dist / fname
        if tgz_path.parent != resolved_dist or tgz_path.is_symlink() or not tgz_path.is_file():
            raise ValueError(f"Refusing non-regular tarball file (e.g. symlink): {fname}")
        actual_size = tgz_path.stat().st_size
        if actual_size != bsize:
            raise ValueError(f"Size mismatch for {fname}: manifest={bsize}, actual={actual_size}")
        if only_package is not None and entry["name"] != only_package:
            continue
        actual_tgz_sha = sha256_file(tgz_path)
        if actual_tgz_sha != esum:
            raise ValueError(f"Checksum mismatch for {fname}: {actual_tgz_sha} != {esum}")
    return resolved_dist, manifest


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
    """Enforce closed TS distribution ZIP layout (manifest.json + exact target tarballs within shared limits)."""
    catalog = load_ts_catalog()
    expected_tarballs = len(catalog["targets"]) + 1
    max_tarball = int(catalog["maxTarballBytes"])
    max_dist = int(catalog["maxDistributionBytes"])
    if "manifest.json" not in files:
        raise ValueError("TS distribution zip missing manifest.json")
    tgzs = [name for name in files if name != "manifest.json"]
    if len(tgzs) != expected_tarballs or any(not name.endswith(".tgz") for name in tgzs):
        raise ValueError(
            f"TS distribution zip must contain manifest.json plus exactly {expected_tarballs} .tgz files, "
            f"got {sorted(files)}"
        )
    if files["manifest.json"].file_size > MAX_MANIFEST_BYTES:
        raise ValueError(f"TS distribution manifest.json exceeds size limit ({MAX_MANIFEST_BYTES} bytes)")
    total_tgz = 0
    for name in tgzs:
        sz = files[name].file_size
        if sz > max_tarball:
            raise ValueError(f"TS distribution tarball {name!r} exceeds size limit ({max_tarball} bytes)")
        total_tgz += sz
    if total_tgz > max_dist:
        raise ValueError(f"TS distribution total size ({total_tgz} bytes) exceeds limit ({max_dist} bytes)")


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
        raise SystemExit(
            "Usage: release_archive.py <inspect-npm-tar|read-tar|extract-tar|extract-zip|stream-cap|verify-manifest> ..."
        )
    cmd = sys.argv[1]
    try:
        if cmd == "inspect-npm-tar" and len(sys.argv) in (3, 4):
            src = Path(sys.argv[2])
            check_main = len(sys.argv) == 4 and sys.argv[3] == "--check-main-files"
            if len(sys.argv) == 4 and not check_main:
                raise SystemExit(f"Unknown inspect-npm-tar option: {sys.argv[3]!r}")
            print(json.dumps(inspect_npm_tarball(src, check_main_files=check_main)))
        elif cmd == "read-tar" and len(sys.argv) == 4:
            src, target = Path(sys.argv[2]), sys.argv[3]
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
            src, dest = Path(sys.argv[2]), Path(sys.argv[3])
            dest.mkdir(parents=True, exist_ok=True)
            root = dest.resolve()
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
                            total = copy_bounded(
                                fh, out, max_member=MAX_MEMBER, max_total=MAX_TOTAL, total=total, label=f"tar {src.name}:{n}"
                            )
                        t.chmod(m.mode & 0o777 or 0o644)
        elif cmd == "extract-zip" and len(sys.argv) in (4, 5):
            src, dest = Path(sys.argv[2]), Path(sys.argv[3])
            strict_ts = len(sys.argv) == 5 and sys.argv[4] == "--strict-ts-dist"
            if len(sys.argv) == 5 and not strict_ts:
                raise SystemExit(f"Unknown extract-zip option: {sys.argv[4]!r}")
            dest.mkdir(parents=True, exist_ok=True)
            root = dest.resolve()
            catalog = load_ts_catalog() if strict_ts else None
            max_mem = int(catalog["maxTarballBytes"]) if catalog else MAX_ZIP_MEMBER
            max_tot = (int(catalog["maxDistributionBytes"]) + 1024 * 1024) if catalog else MAX_ZIP_TOTAL
            total = 0
            with zipfile.ZipFile(src) as zf:
                files = validate_flat_zip(zf, max_member=max_mem, max_total=max_tot, allow_dirs=False, reject_names=(".npmrc",))
                if strict_ts:
                    validate_strict_ts_dist_zip(files)
                for name, info in files.items():
                    t = (root / name).resolve()
                    if not t.is_relative_to(root):
                        raise SystemExit(f"Zip entry escapes destination: {name}")
                    entry_max = MAX_MANIFEST_BYTES if (strict_ts and name == "manifest.json") else max_mem
                    with zf.open(info, "r") as fh, t.open("wb") as out:
                        total = copy_bounded(
                            fh, out, max_member=entry_max, max_total=max_tot, total=total, label=f"zip {src.name}:{name}"
                        )
        elif cmd == "stream-cap" and len(sys.argv) == 4:
            stream_cap_to_file(sys.stdin.buffer, Path(sys.argv[2]), int(sys.argv[3]), label="artifact zip download")
        elif cmd == "verify-manifest" and len(sys.argv) == 3 and sys.argv[2] == "-":
            opts = json.loads(sys.stdin.read())
            _, manifest = verify_ts_manifest(
                Path(opts["distDir"]),
                expected_version=opts.get("expectedVersion"),
                expected_manifest_sha256=opts.get("expectedManifestSha256"),
                expected_source_commit=opts.get("expectedSourceCommit"),
                package_json=Path(opts["packageJson"]) if opts.get("packageJson") else None,
                only_package=opts.get("onlyPackage"),
                max_tarball_bytes=opts.get("maxTarballBytes"),
                max_distribution_bytes=opts.get("maxDistributionBytes"),
            )
            print(json.dumps(manifest))
        else:
            raise SystemExit(f"Invalid arguments for release_archive.py: {sys.argv[1:]}")
    except (ValueError, OSError, tarfile.TarError, zipfile.BadZipFile, json.JSONDecodeError, KeyError) as err:
        raise SystemExit(str(err)) from err
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
