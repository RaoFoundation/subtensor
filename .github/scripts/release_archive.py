#!/usr/bin/env python3
"""Shared safe archive, streaming SHA-256, bounded HTTP, and manifest helpers for release scripts."""

from __future__ import annotations

import hashlib
import http.client
import io
import json
import itertools
import re
import stat
import sys
import tarfile
import time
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

# L6 + M18: canonical regexes shared across Python release scripts.
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
STABLE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
PRERELEASE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:(?:a|b|rc)[0-9]+)?$")
DOTTED_VERSION_RE = re.compile(r"^[0-9]+(?:\.[0-9]+)*$")
SPEC_VERSION_RE = re.compile(r"(?m)^\s*spec_version:\s*([0-9]+)\s*,\s*$")
RUST_CHANNEL_RE = re.compile(r"^[a-zA-Z0-9][a-zA-Z0-9._-]*$")

# M3 + M7: strict PEP 600 / manylinux2014 / macosx wheel platform tag allowlists with
# per-architecture glibc floors matching build-core-wheels.yml & ts-targets.json.
_MANYLINUX_TAG_RE = re.compile(r"^(?:manylinux_([1-9][0-9]*)_(0|[1-9][0-9]*)|manylinux2014)_(x86_64|aarch64)$")
_MAX_MANYLINUX_GLIBC: dict[str, tuple[int, int]] = {
    "x86_64": (2, 17),
    "aarch64": (2, 28),
}
_MACOSX_TAG_RE = re.compile(r"^macosx_(?:[1-9][0-9]*)_(?:0|[1-9][0-9]*)_(x86_64|arm64)$")

_PEP440_FALLBACK_RE = re.compile(
    r"^\s*"
    r"(?:(?P<epoch>[0-9]+)!)?"
    r"(?P<release>[0-9]+(?:\.[0-9]+)*)"
    r"(?:[-_.]?(?P<pre_l>a|alpha|b|beta|c|rc|pre|preview)[-_.]?(?P<pre_n>[0-9]+)?)?"
    r"(?:(?:-(?P<post_n1>[0-9]+))|(?:[-_.]?(?P<post_l>post|rev|r)[-_.]?(?P<post_n2>[0-9]+)?))?"
    r"(?:[-_.]?(?P<dev_l>dev)[-_.]?(?P<dev_n>[0-9]+)?)?"
    r"\s*$",
    re.IGNORECASE,
)
_PEP440_PRE_RANK = {
    "a": 0,
    "alpha": 0,
    "b": 1,
    "beta": 1,
    "c": 2,
    "rc": 2,
    "pre": 2,
    "preview": 2,
}

EXPECTED_CORE_PLATFORMS = frozenset({
    "linux-x86_64",
    "linux-aarch64",
    "macos-x86_64",
    "macos-arm64",
})


class ApiError(RuntimeError):
    """Registry or HTTP endpoint could not provide authoritative state."""


class TargetConfigError(ValueError):
    """Invalid npm target configuration in package.json or ts-targets.json (L4)."""


class ArchiveEntryLimitError(ValueError):
    """Archive exceeded entry count or filename-byte bounds."""


class ArchiveSizeLimitError(ValueError):
    """Archive exceeded per-member or aggregate decompressed size bounds."""


class _NoRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        raise ApiError(f"refusing HTTP {code} redirect from {req.full_url} to {newurl}")


_OPENER = build_opener(_NoRedirectHandler())


def _remaining_seconds(deadline: float | None, cap: float) -> float:
    """M11: enforce strict remaining wall-clock budget without extending past deadline."""
    if deadline is None:
        return cap
    rem = deadline - time.time()
    if rem <= 0:
        raise ApiError("job deadline reached")
    return min(cap, rem)


def fetch_bytes(
    url: str,
    *,
    max_bytes: int = MAX_RESPONSE_SIZE,
    accept: str = "application/octet-stream",
    timeout: float = 30.0,
    user_agent: str = "subtensor-release-watcher/1",
    opener: Any = None,
    deadline: float | None = None,
) -> bytes | None:
    # M11 + M13: bound connection setup AND every streaming read strictly by `deadline`.
    eff_timeout = _remaining_seconds(deadline, float(timeout))
    request = Request(url, headers={"Accept": accept, "User-Agent": user_agent})
    active_opener = _OPENER if opener is None else opener
    try:
        with active_opener.open(request, timeout=eff_timeout) as response:
            buf = io.BytesIO()
            total = 0
            raw_sock = getattr(getattr(getattr(response, "fp", None), "raw", None), "_sock", None)
            read_chunk = getattr(response, "read1", response.read)
            while True:
                if deadline is not None:
                    rem = deadline - time.time()
                    if rem <= 0:
                        raise ApiError("job deadline reached")
                    if raw_sock is not None and hasattr(raw_sock, "settimeout"):
                        try:
                            raw_sock.settimeout(min(float(timeout), rem))
                        except OSError:
                            pass
                chunk = read_chunk(min(CHUNK, max_bytes - total + 1))
                if deadline is not None and time.time() >= deadline:
                    raise ApiError("job deadline reached")
                if not chunk:
                    break
                total += len(chunk)
                if total > max_bytes:
                    raise ApiError(f"{url} exceeded the response size limit ({max_bytes} bytes)")
                buf.write(chunk)
            data = buf.getvalue()
    except HTTPError as error:
        if error.code == 404:
            return None
        raise ApiError(f"{url} returned HTTP {error.code}") from error
    except ApiError:
        raise
    except (OSError, URLError, http.client.HTTPException) as error:
        if deadline is not None and time.time() >= deadline:
            raise ApiError("job deadline reached") from error
        raise ApiError(f"could not fetch {url}: {error}") from error
    return data


def fetch_json(
    url: str,
    *,
    timeout: float = 30.0,
    accept: str = "application/json",
    user_agent: str = "subtensor-release-watcher/1",
    opener: Any = None,
    deadline: float | None = None,
) -> dict[str, Any] | None:
    data = fetch_bytes(
        url,
        max_bytes=MAX_RESPONSE_SIZE,
        accept=accept,
        timeout=timeout,
        user_agent=user_agent,
        opener=opener,
        deadline=deadline,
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


def normalize_stable_sdk_version(raw_version: str) -> str:
    """L15: normalize a committed `X.Y.Z.dev0` SDK version into its stable `X.Y.Z` release version."""
    if not raw_version.endswith(".dev0"):
        raise ValueError("SDK manifest must declare version X.Y.Z.dev0")
    stable = raw_version.removesuffix(".dev0")
    if STABLE_VERSION_RE.fullmatch(stable) is None:
        raise ValueError("SDK manifest must declare version X.Y.Z.dev0")
    return stable


def read_stable_python_versions(sdk_manifest: Path | str, core_manifest: Path | str) -> tuple[str, str]:
    """L15: single authoritative reader for paired stable (sdk, core) Python versions."""
    sdk = normalize_stable_sdk_version(read_pyproject_version(sdk_manifest, "SDK"))
    core = read_pyproject_version(core_manifest, "core")
    if STABLE_VERSION_RE.fullmatch(core) is None:
        raise ValueError("core manifest must declare stable version X.Y.Z")
    return sdk, core


def parse_runtime_spec_version(text: str) -> int:
    """M18: single authoritative parser for `spec_version: N,` in runtime/src/lib.rs."""
    matches = SPEC_VERSION_RE.findall(text)
    if len(matches) != 1:
        raise ValueError(f"expected exactly one spec_version line, found {len(matches)}")
    return int(matches[0])


def read_rust_toolchain_channel(path: Path) -> str:
    """M17: read and validate [toolchain].channel from rust-toolchain.toml via tomllib/tomli."""
    data = load_toml_text(path.read_text(encoding="utf-8"))
    tc = data.get("toolchain")
    ch = tc.get("channel") if isinstance(tc, dict) else None
    if not isinstance(ch, str) or not RUST_CHANNEL_RE.fullmatch(ch.strip()):
        raise ValueError(f"could not parse valid toolchain.channel from {path}")
    return ch.strip()


def match_installed_rust_toolchain(requested: str, toolchain_list_text: str) -> str | None:
    """M17: match a requested Rust channel against `rustup toolchain list` output."""
    if not requested or not RUST_CHANNEL_RE.fullmatch(requested):
        return None
    for line in toolchain_list_text.splitlines():
        cand = line.strip().split(" ", 1)[0]
        if cand == requested or cand.startswith(f"{requested}-"):
            return cand
    return None


def compare_dotted_versions(a: str, b: str) -> int:
    """L14: strict dotted numeric version comparator using packaging.version.Version when installed."""
    for v in (a, b):
        if DOTTED_VERSION_RE.fullmatch(v) is None:
            raise ValueError(f"invalid dotted version: {v!r}")
    try:
        from packaging.version import Version
    except ImportError:
        pa = tuple(int(x) for x in a.split("."))
        pb = tuple(int(x) for x in b.split("."))
        for x, y in itertools.zip_longest(pa, pb, fillvalue=0):
            if x != y:
                return -1 if x < y else 1
        return 0
    va, vb = Version(a), Version(b)
    return -1 if va < vb else (1 if va > vb else 0)


def read_sdk_core_floor(manifest_path: Path) -> tuple[str, str]:
    """L14: parse [project].version and bittensor-core lower bound via tomllib + packaging when available."""
    data = load_toml_text(manifest_path.read_text(encoding="utf-8"))
    project = data.get("project")
    if not isinstance(project, dict):
        raise ValueError(f"missing [project] table in {manifest_path}")
    ver = project.get("version")
    deps = project.get("dependencies")
    if not isinstance(ver, str) or not ver:
        raise ValueError(f"could not parse [project].version from {manifest_path}")
    if not isinstance(deps, list):
        raise ValueError(f"missing [project].dependencies in {manifest_path}")
    try:
        from packaging.requirements import Requirement
    except ImportError:
        Requirement = None  # type: ignore[assignment]
    for dep in deps:
        if not isinstance(dep, str):
            continue
        if Requirement is not None:
            req = Requirement(dep)
            if req.name.lower().replace("_", "-") != "bittensor-core":
                continue
            for spec in req.specifier:
                if spec.operator in (">=", "=="):
                    return ver, spec.version
        else:
            m = re.match(r"^\s*bittensor[-_]core\s*(?:>=|==)\s*([^,;\s]+)", dep, re.I)
            if m:
                return ver, m.group(1)
    raise ValueError(f"could not parse bittensor-core requirement from {manifest_path}")


def _parse_pep440_fallback(version: str) -> tuple[tuple[Any, ...], bool] | None:
    """M19: canonical PEP 440 sort key and is_prerelease matching packaging.version.Version."""
    m = _PEP440_FALLBACK_RE.fullmatch(version)
    if m is None:
        return None
    epoch = int(m.group("epoch") or 0)
    release_parts = [int(part) for part in m.group("release").split(".")]
    while len(release_parts) > 1 and release_parts[-1] == 0:
        release_parts.pop()
    release = tuple(release_parts)

    pre_l = m.group("pre_l")
    pre = (_PEP440_PRE_RANK[pre_l.lower()], int(m.group("pre_n") or 0)) if pre_l is not None else None
    post_n1 = m.group("post_n1")
    post_l = m.group("post_l")
    if post_n1 is not None:
        post = int(post_n1)
    elif post_l is not None:
        post = int(m.group("post_n2") or 0)
    else:
        post = None
    dev = int(m.group("dev_n") or 0) if m.group("dev_l") is not None else None

    if pre is None and post is None and dev is not None:
        pre_key: tuple[int, ...] = (-1, -1)
    elif pre is None:
        pre_key = (1, 0)
    else:
        pre_key = (0, pre[0], pre[1])
    post_key = (0, 0) if post is None else (1, post)
    dev_key = (0, dev) if dev is not None else (1, 0)
    is_prerelease = (pre is not None) or (dev is not None)
    return ((epoch, release, pre_key, post_key, dev_key), is_prerelease)


def resolve_min_pypi_core_version(
    floor: str,
    dist_dir: Path,
    *,
    base_url: str = "https://pypi.org",
    use_packaging: bool = True,
) -> str:
    """L12 + L14 + M19: resolve lowest binary-wheel-installable bittensor-core >= floor."""
    available: set[str] = set()
    for wheel in dist_dir.glob("bittensor_core-*.whl"):
        parts = wheel.name.split("-")
        if len(parts) >= 2 and core_platform(wheel.name, parts[1]) is not None:
            available.add(parts[1])
    if floor in available:
        return floor
    payload = fetch_json(f"{base_url.rstrip('/')}/pypi/bittensor-core/json", timeout=30)
    if not isinstance(payload, dict) or not isinstance(payload.get("releases"), dict):
        raise ApiError(f"could not read PyPI releases to resolve bittensor-core>={floor}")
    for version, files in payload["releases"].items():
        if not isinstance(files, list):
            continue
        # L12: require a non-yanked binary cp310-abi3 wheel because check-sdk-core-floor.sh installs
        # with `--only-binary bittensor-core` (source-only sdist releases are not binary-installable).
        if any(
            isinstance(f, dict)
            and not f.get("yanked")
            and f.get("packagetype") == "bdist_wheel"
            and isinstance(f.get("filename"), str)
            and core_platform(f["filename"], version) is not None
            for f in files
        ):
            available.add(version)
    parse_v = _parse_pep440_fallback
    if use_packaging:
        try:
            from packaging.version import InvalidVersion, Version

            def _parse_packaging(v: str) -> tuple[Any, bool] | None:
                try:
                    pv = Version(v)
                    return (pv, pv.is_prerelease)
                except InvalidVersion:
                    return None

            parse_v = _parse_packaging
        except ImportError:
            pass

    floor_parsed = parse_v(floor)
    if floor_parsed is None:
        return floor
    floor_key, allow_pre = floor_parsed
    candidates: list[tuple[Any, str]] = []
    for version in available:
        pv = parse_v(version)
        if pv is not None and pv[0] >= floor_key and (allow_pre or not pv[1]):
            candidates.append((pv[0], version))
    candidates.sort()
    return candidates[0][1] if candidates else floor


def core_platform(filename: str, version: str) -> str | None:
    """M3 + M7: strict canonical platform key for a `bittensor_core` cp310-abi3 wheel, or None."""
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
        arch = m.group(3)
        glibc = (2, 17) if m.group(1) is None else (int(m.group(1)), int(m.group(2)))
        if glibc > _MAX_MANYLINUX_GLIBC[arch]:
            return None
        arches.add(arch)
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
        raise TargetConfigError(f"Missing napi.targets in {package_json}")
    seen: set[str] = set()
    for triple in triples:
        target = by_triple.get(triple)
        if target is None:
            raise TargetConfigError(f"Unknown napi target triple {triple!r} in {package_json}")
        if triple in seen:
            raise TargetConfigError(f"Duplicate napi target triple {triple!r} in {package_json}")
        seen.add(triple)
    missing = [t["triple"] for t in expected if t["triple"] not in seen]
    if missing:
        raise TargetConfigError(f"napi.targets in {package_json} is missing expected catalog targets: {', '.join(missing)}")
    # L11: always return targets in canonical catalog order regardless of package.json order.
    return [t for t in expected if t["triple"] in seen]


def digest_file(path: Path, algorithm: str = "sha256") -> bytes:
    """L2 + L5 + L24: single streaming file digest helper shared across Python release scripts."""
    h = hashlib.blake2b(digest_size=32) if algorithm == "blake2b-256" else hashlib.new(algorithm)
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
    """Stream `src_fh` to `dst_fh` in bounded chunks; raises ArchiveSizeLimitError on overflow."""
    written = 0
    while chunk := src_fh.read(CHUNK):
        written += len(chunk)
        total += len(chunk)
        if written > max_member or total > max_total:
            raise ArchiveSizeLimitError(f"Expanded {label} exceeds size limit")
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
            # H2: only record regular files in `entries` so directory entries can never
            # masquerade as required package files in verifyTarball().
            if not m.isreg():
                continue
            entries.append(n)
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


def open_bounded_zip(src: Path, *, max_archive_bytes: int = MAX_ZIP_TOTAL) -> zipfile.ZipFile:
    """L17: reject oversized zip files before ZipFile parses the central directory."""
    if src.is_symlink() or not src.is_file():
        raise ValueError(f"Refusing non-regular zip file: {src}")
    if src.stat().st_size > max_archive_bytes:
        raise ArchiveSizeLimitError(f"Zip archive {src.name} exceeds size limit ({max_archive_bytes} bytes)")
    return zipfile.ZipFile(src)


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
    # L17: fail immediately on central-directory entry count before allocating a copy via infolist().
    if len(zf.filelist) > max_entries:
        raise ArchiveEntryLimitError(f"Zip entry count exceeds limit ({max_entries})")
    files: dict[str, zipfile.ZipInfo] = {}
    rejected = {n.lower() for n in reject_names}
    total = 0
    entries = 0
    filename_bytes = 0
    for info in zf.filelist:
        entries += 1
        if entries > max_entries:
            raise ArchiveEntryLimitError(f"Zip entry count exceeds limit ({max_entries})")
        name = info.filename
        filename_bytes += len(name.encode("utf-8", errors="surrogateescape"))
        if filename_bytes > max_filename_bytes:
            raise ArchiveEntryLimitError(f"Zip encoded filename bytes exceed limit ({max_filename_bytes})")
        if (
            stat.S_ISLNK(info.external_attr >> 16)
            or name.startswith("/")
            or "\\" in name
            or "\x00" in name
        ):
            raise ValueError(f"Refusing unsafe zip entry: {name!r}")
        if info.is_dir():
            # H1: never bypass symlink/path/nesting/name checks for `/`-suffixed directory entries.
            if not allow_dirs:
                raise ValueError(f"Refusing unsafe/duplicate zip entry: {name!r}")
            raw_segs = name.rstrip("/").split("/")
            if (
                info.file_size != 0
                or not raw_segs
                or len(raw_segs) != 1
                or raw_segs[0].lower() in ("", ".", "..", *rejected)
            ):
                raise ValueError(f"Refusing unsafe zip directory entry: {name!r}")
            continue
        if "/" in name or name.lower() in ("", ".", "..", *rejected):
            raise ValueError(f"Refusing unsafe zip entry: {name!r}")
        if name in files:
            raise ValueError(f"Refusing duplicate zip entry: {name!r}")
        if info.file_size < 0 or info.file_size > max_member or total + info.file_size > max_total:
            raise ArchiveSizeLimitError(f"Zip entry exceeds size limit: {name!r}")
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


def _iter_validated_tar(
    tf: tarfile.TarFile,
    base: str,
    *,
    expected_root: str = "package",
    max_member: int = MAX_MEMBER,
    max_total: int = MAX_TOTAL,
    max_entries: int = MAX_ENTRIES,
    max_filename_bytes: int = MAX_FILENAME_BYTES,
    reject_basenames: tuple[str, ...] = (".npmrc",),
) -> Iterator[tuple[tarfile.TarInfo, str]]:
    """H3 + L7: lazily stream and validate tar headers before decompression across npm and PyPI archives."""
    seen: set[str] = set()
    rejected = {name.lower() for name in reject_basenames}
    total = 0
    entries = 0
    filename_bytes = 0
    while (m := tf.next()) is not None:
        entries += 1
        if entries > max_entries:
            raise ArchiveEntryLimitError(f"Tar entry count in {base} exceeds limit ({max_entries})")
        raw = m.name
        filename_bytes += len(raw.encode("utf-8", errors="surrogateescape"))
        if filename_bytes > max_filename_bytes:
            raise ArchiveEntryLimitError(f"Tar encoded filename bytes in {base} exceed limit ({max_filename_bytes})")
        if m.issym() or m.islnk() or not (m.isreg() or m.isdir()):
            raise ValueError(f"Refusing non-regular tar entry in {base}: {raw}")
        if raw.startswith("/") or "\\" in raw or "\x00" in raw:
            raise ValueError(f"Refusing unsafe tar path in {base}: {raw}")
        segs = [s for s in raw.removeprefix("./").rstrip("/").split("/") if s]
        if not segs or ".." in segs or "." in segs or segs[0] != expected_root:
            raise ValueError(f"Refusing tar path outside {expected_root}/ in {base}: {raw}")
        if rejected and segs[-1].lower() in rejected:
            raise ValueError(f"Refusing {segs[-1].lower()} inside tarball {base}: {raw}")
        norm = "/".join(segs)
        if norm in seen:
            raise ValueError(f"Refusing duplicate tar entry in {base}: {norm}")
        if m.isdir():
            if m.size != 0:
                raise ValueError(f"Refusing non-zero-size directory tar entry in {base}: {raw}")
        else:
            if m.size < 0 or m.size > max_member or total + m.size > max_total:
                raise ArchiveSizeLimitError(f"Tar entry exceeds size limit in {base}: {raw}")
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
            opt = sys.argv[4] if len(sys.argv) == 5 else None
            strict_ts = opt == "--strict-ts-dist"
            allow_dirs = opt == "--allow-dirs"
            if opt is not None and not (strict_ts or allow_dirs):
                raise SystemExit(f"Unknown extract-zip option: {opt!r}")
            dest.mkdir(parents=True, exist_ok=True)
            root = dest.resolve()
            catalog = load_ts_catalog() if strict_ts else None
            max_mem = int(catalog["maxTarballBytes"]) if catalog else MAX_ZIP_MEMBER
            max_tot = (int(catalog["maxDistributionBytes"]) + 1024 * 1024) if catalog else MAX_ZIP_TOTAL
            total = 0
            with open_bounded_zip(src, max_archive_bytes=max_tot) as zf:
                files = validate_flat_zip(zf, max_member=max_mem, max_total=max_tot, allow_dirs=allow_dirs, reject_names=(".npmrc",))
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
        elif cmd == "rust-toolchain-channel" and len(sys.argv) == 3:
            print(read_rust_toolchain_channel(Path(sys.argv[2])))
        elif cmd == "match-rust-toolchain" and len(sys.argv) == 3:
            matched = match_installed_rust_toolchain(sys.argv[2], sys.stdin.read())
            if matched is None:
                return 1
            print(matched)
        elif cmd == "sdk-core-floor" and len(sys.argv) == 3:
            ver, floor = read_sdk_core_floor(Path(sys.argv[2]))
            print(f"{ver}\t{floor}")
        elif cmd == "min-pypi-core" and len(sys.argv) == 4:
            print(resolve_min_pypi_core_version(sys.argv[2], Path(sys.argv[3])))
        elif cmd == "compare-dotted" and len(sys.argv) == 4:
            return 0 if compare_dotted_versions(sys.argv[2], sys.argv[3]) <= 0 else 1
        elif cmd == "max-symbol-version" and len(sys.argv) == 8:
            label, prefix, limit, required, sym_path, addon = sys.argv[2:8]
            vers = re.findall(re.escape(prefix) + r"([0-9]+(?:\.[0-9]+)+)", Path(sym_path).read_text(encoding="utf-8", errors="ignore"))
            max_seen = ""
            for v in vers:
                if not max_seen or compare_dotted_versions(v, max_seen) > 0:
                    max_seen = v
            print(f"Max {label} symbol version in {addon}: {max_seen or 'none'} (limit: {limit})")
            if required == "true" and not max_seen:
                print(f"::error::no {prefix}* symbol versions found in objdump -T output for {addon}")
                return 1
            if max_seen and compare_dotted_versions(max_seen, limit) > 0:
                print(f"::error::{addon} requires {prefix}{max_seen}, exceeding floor {prefix}{limit}")
                return 1
        elif cmd == "parse-spec" and len(sys.argv) == 3:
            src_text = sys.stdin.read() if sys.argv[2] == "-" else Path(sys.argv[2]).read_text(encoding="utf-8")
            print(parse_runtime_spec_version(src_text))
        elif cmd == "digest-file" and len(sys.argv) == 4:
            print(digest_file(Path(sys.argv[3]), sys.argv[2]).hex())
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
