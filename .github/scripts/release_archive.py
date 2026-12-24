#!/usr/bin/env python3
"""Shared safe archive, streaming SHA-256, bounded HTTP, and manifest helpers for release scripts."""

from __future__ import annotations

import hashlib
import http.client
import io
import json
import os
import re
import stat
import sys
import tarfile
import time
import zipfile
from collections import defaultdict
from collections.abc import Callable, Iterable, Iterator
from functools import lru_cache
from pathlib import Path, PurePosixPath
from typing import Any, BinaryIO
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import (
    HTTPDefaultErrorHandler,
    HTTPErrorProcessor,
    HTTPHandler,
    HTTPRedirectHandler,
    HTTPSHandler,
    OpenerDirector,
    ProxyHandler,
    Request,
    UnknownHandler,
)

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

EXPECTED_CORE_PLATFORMS = frozenset({
    "linux-x86_64",
    "linux-aarch64",
    "macos-x86_64",
    "macos-arm64",
})


# L-4: Rust target triple suffix matching `<arch>-<vendor>-<os>(-<env>)?` (rejects dates/prereleases).
_RUST_TARGET_TRIPLE_RE = re.compile(r"^[a-z0-9_]+-(?:unknown|pc|apple|linux|none|wasi|fortanix)-[a-z0-9_]+(?:-[a-z0-9_]+)*$")
_PEP427_BUILD_TAG_RE = re.compile(r"^[0-9][0-9A-Za-z_]*$")
_PEP427_TAG_RE = re.compile(r"^[0-9A-Za-z_]+(?:\.[0-9A-Za-z_]+)*$")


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


class _RejectRedirectHandler(HTTPRedirectHandler):
    """HTTPRedirectHandler that refuses redirects by returning None (raises HTTPError)."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        return None


def _build_http_only_opener(*, ignore_proxies: bool = False, redirect_handler: HTTPRedirectHandler | None = None) -> OpenerDirector:
    """M-1: build an OpenerDirector permitting ONLY http/https (no file://, ftp://, or data:)."""
    opener = OpenerDirector()
    handlers = [
        ProxyHandler({}) if ignore_proxies else ProxyHandler(),
        UnknownHandler(),
        HTTPHandler(),
        HTTPSHandler(),
        HTTPDefaultErrorHandler(),
        HTTPErrorProcessor(),
        redirect_handler or _NoRedirectHandler(),
    ]
    for handler in handlers:
        opener.add_handler(handler)
    return opener


_OPENER = _build_http_only_opener()


def validate_https_origin_url(
    url: str,
    *,
    allow_local_http: bool = True,
    label: str = "URL",
) -> str:
    """M-1: strict HTTPS origin validator (rejects whitespace/control chars, invalid ports, paths, userinfo)."""
    if not isinstance(url, str) or not url or url != url.strip():
        raise ValueError(f"invalid or non-HTTPS {label}: {url!r}")
    if any(ord(c) <= 0x20 or ord(c) == 0x7F for c in url):
        raise ValueError(f"invalid control/whitespace character in {label}: {url!r}")
    base = url.rstrip("/")
    parts = urlsplit(base)
    try:
        _ = parts.port
    except ValueError as err:
        raise ValueError(f"invalid port in {label}: {url!r}") from err
    is_local_http = allow_local_http and parts.scheme == "http" and parts.hostname in ("127.0.0.1", "localhost", "::1")
    if (
        not parts.netloc
        or not parts.hostname
        or parts.username is not None
        or parts.password is not None
        or parts.path
        or parts.query
        or parts.fragment
        or (parts.scheme != "https" and not is_local_http)
    ):
        raise ValueError(f"invalid or non-HTTPS {label}: {url!r}")
    return base


def remaining_seconds(
    deadline: float | None,
    cap: float,
    *,
    error_cls: type[Exception] = ApiError,
) -> float:
    """M11 + L-5: enforce strict remaining wall-clock budget without extending past deadline."""
    if deadline is None:
        return float(cap)
    rem = deadline - time.time()
    if rem <= 0:
        raise error_cls("job deadline reached")
    return min(float(cap), rem)


def _remaining_seconds(deadline: float | None, cap: float) -> float:
    return remaining_seconds(deadline, cap, error_cls=ApiError)


def call_with_deadline(
    fn: Callable[..., Any],
    url: str,
    *,
    deadline: float | None = None,
    default_fn: Callable[..., Any] | None = None,
    error_cls: type[Exception] = ApiError,
    **kwargs: Any,
) -> Any:
    """L-5: shared deadline-aware wrapper for injectable HTTP fetch callbacks."""
    if deadline is not None and time.time() >= deadline:
        raise error_cls("job deadline reached")
    if default_fn is not None and fn is default_fn:
        return fn(url, deadline=deadline, **kwargs)
    return fn(url)


def fetch_bytes(
    url: str,
    *,
    max_bytes: int = MAX_RESPONSE_SIZE,
    accept: str = "application/octet-stream",
    timeout: float = 30.0,
    user_agent: str = "subtensor-release-watcher/1",
    opener: Any = None,
    deadline: float | None = None,
    error_cls: type[Exception] = ApiError,
) -> bytes | None:
    # M-1: strictly reject non-HTTP(S) schemes (e.g. file://) and control/whitespace chars.
    if not isinstance(url, str) or not url or any(ord(c) <= 0x20 or ord(c) == 0x7F for c in url):
        raise error_cls(f"refusing unsafe URL: {url!r}")
    scheme = urlsplit(url).scheme.lower()
    if scheme not in ("http", "https"):
        raise error_cls(f"refusing non-HTTP(S) URL scheme {scheme!r}: {url!r}")
    # M11 + M13: bound connection setup AND every streaming read strictly by `deadline`.
    eff_timeout = remaining_seconds(deadline, float(timeout), error_cls=error_cls)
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
                        raise error_cls("job deadline reached")
                    if raw_sock is not None and hasattr(raw_sock, "settimeout"):
                        try:
                            raw_sock.settimeout(min(float(timeout), rem))
                        except OSError:
                            pass
                chunk = read_chunk(min(CHUNK, max_bytes - total + 1))
                if deadline is not None and time.time() >= deadline:
                    raise error_cls("job deadline reached")
                if not chunk:
                    break
                total += len(chunk)
                if total > max_bytes:
                    raise error_cls(f"{url} exceeded the response size limit ({max_bytes} bytes)")
                buf.write(chunk)
            data = buf.getvalue()
    except HTTPError as error:
        if error.code == 404:
            return None
        raise error_cls(f"{url} returned HTTP {error.code}") from error
    except error_cls:
        raise
    except ApiError as error:
        raise error_cls(str(error)) from error
    except (OSError, URLError, http.client.HTTPException) as error:
        if deadline is not None and time.time() >= deadline:
            raise error_cls("job deadline reached") from error
        raise error_cls(f"could not fetch {url}: {error}") from error
    return data


def fetch_json(
    url: str,
    *,
    timeout: float = 30.0,
    accept: str = "application/json",
    user_agent: str = "subtensor-release-watcher/1",
    opener: Any = None,
    deadline: float | None = None,
    error_cls: type[Exception] = ApiError,
) -> dict[str, Any] | None:
    data = fetch_bytes(
        url,
        max_bytes=MAX_RESPONSE_SIZE,
        accept=accept,
        timeout=timeout,
        user_agent=user_agent,
        opener=opener,
        deadline=deadline,
        error_cls=error_cls,
    )
    if data is None:
        return None
    try:
        value = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise error_cls(f"{url} did not return valid JSON") from error
    if not isinstance(value, dict):
        raise error_cls(f"{url} did not return a JSON object")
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
    """M17 + L-4: match an exact requested Rust channel (or channel + host triple, never dates/prereleases)."""
    if not requested or not RUST_CHANNEL_RE.fullmatch(requested):
        return None
    prefix = f"{requested}-"
    for line in toolchain_list_text.splitlines():
        cand = line.strip().split(" ", 1)[0]
        if cand == requested:
            return cand
        if cand.startswith(prefix) and _RUST_TARGET_TRIPLE_RE.fullmatch(cand[len(prefix) :]):
            return cand
    return None


def compare_dotted_versions(a: str, b: str) -> int:
    """L14 + H-2: stdlib dotted numeric version comparator (no third-party packaging dependency)."""
    for v in (a, b):
        if DOTTED_VERSION_RE.fullmatch(v) is None:
            raise ValueError(f"invalid dotted version: {v!r}")
    pa = [int(part) for part in a.split(".")]
    pb = [int(part) for part in b.split(".")]
    width = max(len(pa), len(pb))
    pa.extend([0] * (width - len(pa)))
    pb.extend([0] * (width - len(pb)))
    return -1 if pa < pb else (1 if pa > pb else 0)


def parse_bittensor_core_dep(dep: str, *, context: str = "[project].dependencies") -> Any | None:
    """L-10: single shared PEP 508 parser checking whether `dep` names `bittensor-core`."""
    from packaging.requirements import InvalidRequirement, Requirement
    from packaging.utils import canonicalize_name

    try:
        req = Requirement(dep)
    except InvalidRequirement as err:
        raise ValueError(f"invalid PEP 508 requirement {dep!r} in {context}: {err}") from err
    return req if canonicalize_name(req.name) == "bittensor-core" else None


def read_sdk_core_floor(manifest_path: Path) -> tuple[str, str]:
    """L14 + L-10: parse [project].version and bittensor-core lower bound via tomllib + packaging."""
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
    for dep in deps:
        if not isinstance(dep, str):
            continue
        req = parse_bittensor_core_dep(dep, context=str(manifest_path))
        if req is None:
            continue
        for spec in req.specifier:
            if spec.operator in (">=", "=="):
                return ver, spec.version
    raise ValueError(f"could not parse bittensor-core requirement from {manifest_path}")


def _parse_wheel_parts(filename: str) -> tuple[str, str, str, str, str] | None:
    """L-16: single shared PEP 427 wheel filename parser returning (canonical_dist, version, py, abi, plat)."""
    if not isinstance(filename, str) or not filename.endswith(".whl") or "/" in filename or "\\" in filename:
        return None
    parts = filename[:-4].split("-")
    if len(parts) == 5:
        dist_raw, ver_raw, py_raw, abi_raw, plat_raw = parts
    elif len(parts) == 6:
        dist_raw, ver_raw, build_raw, py_raw, abi_raw, plat_raw = parts
        if not _PEP427_BUILD_TAG_RE.fullmatch(build_raw):
            return None
    else:
        return None
    if not dist_raw or not ver_raw:
        return None
    if any(_PEP427_TAG_RE.fullmatch(t) is None for t in (py_raw, abi_raw, plat_raw)):
        return None
    canonical_dist = re.sub(r"[-_.]+", "-", dist_raw).lower()
    return canonical_dist, ver_raw, py_raw, abi_raw, plat_raw


def _wheel_matches_target(
    filename: str,
    *,
    expected_version: str | None,
    supported_tags: frozenset[Any],
    requires_python: str | None,
    python_version: str,
) -> str | None:
    """M-7 + L-16: verify wheel filename (shared parser), target interpreter tags, and Requires-Python."""
    from packaging.specifiers import InvalidSpecifier, SpecifierSet
    from packaging.tags import Tag
    from packaging.version import InvalidVersion, Version

    parsed = _parse_wheel_parts(filename)
    if parsed is None:
        return None
    dist_name, ver_raw, py_raw, abi_raw, plat_raw = parsed
    if dist_name != "bittensor-core":
        return None
    try:
        wheel_ver = Version(ver_raw)
    except InvalidVersion:
        return None
    if expected_version is not None:
        try:
            if wheel_ver != Version(expected_version):
                return None
        except InvalidVersion:
            return None
    wheel_tags = frozenset(
        Tag(p, a, pl)
        for p in py_raw.split(".")
        for a in abi_raw.split(".")
        for pl in plat_raw.split(".")
    )
    if not (wheel_tags & supported_tags):
        return None
    if requires_python is not None and requires_python != "":
        if not isinstance(requires_python, str):
            return None
        try:
            spec = SpecifierSet(requires_python)
        except InvalidSpecifier:
            return None
        if not spec.contains(python_version, prereleases=True):
            return None
    return str(wheel_ver)


def resolve_min_pypi_core_version(
    floor: str,
    dist_dir: Path,
    *,
    base_url: str = "https://pypi.org",
    target_tags: Iterable[Any] | None = None,
    python_version: str | None = None,
) -> str:
    """L12 + L14 + M-7 + M-15 + L-10: resolve lowest binary-wheel-installable bittensor-core >= floor for this target."""
    from packaging.tags import sys_tags
    from packaging.version import InvalidVersion, Version

    base_url = validate_https_origin_url(base_url, label="PyPI base URL")
    supported_tags = frozenset(target_tags) if target_tags is not None else frozenset(sys_tags())
    py_ver = (
        python_version
        if python_version is not None
        else f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}"
    )

    try:
        floor_ver = Version(floor)
    except InvalidVersion as err:
        raise ValueError(f"invalid bittensor-core floor version: {floor!r}") from err

    available: dict[Version, str] = {}
    for wheel in sorted(dist_dir.glob("bittensor_core-*.whl")):
        matched = _wheel_matches_target(
            wheel.name,
            expected_version=None,
            supported_tags=supported_tags,
            requires_python=None,
            python_version=py_ver,
        )
        if matched is not None:
            available.setdefault(Version(matched), matched)
    if floor_ver in available:
        return floor

    payload = fetch_json(f"{base_url.rstrip('/')}/pypi/bittensor-core/json", timeout=30)
    if not isinstance(payload, dict) or not isinstance(payload.get("releases"), dict):
        raise ApiError(f"could not read PyPI releases to resolve bittensor-core>={floor}")
    for version, files in payload["releases"].items():
        if not isinstance(files, list):
            continue
        try:
            pv = Version(version)
        except InvalidVersion:
            continue
        # L12 + M-7: require a non-yanked binary wheel compatible with the target interpreter's
        # platform tags AND Requires-Python constraint (check-sdk-core-floor.sh uses --only-binary).
        if any(
            isinstance(f, dict)
            and not f.get("yanked")
            and f.get("packagetype") == "bdist_wheel"
            and isinstance(f.get("filename"), str)
            and _wheel_matches_target(
                f["filename"],
                expected_version=version,
                supported_tags=supported_tags,
                requires_python=f.get("requires_python"),
                python_version=py_ver,
            )
            is not None
            for f in files
        ):
            available.setdefault(pv, version)

    allow_pre = floor_ver.is_prerelease
    candidates = [
        (pv, raw)
        for pv, raw in available.items()
        if pv >= floor_ver and (allow_pre or not pv.is_prerelease)
    ]
    candidates.sort()
    return candidates[0][1] if candidates else floor


def cargo_path_inside(path: str, directory: str) -> bool:
    """H-2: shared path containment check for Cargo workspace/package directories."""
    return directory == "" or path == directory or path.startswith(directory + "/")


def _manifest_workspace_dep_renames(
    manifest_path: str, manifests: dict[str, dict[str, Any]]
) -> dict[str, str]:
    """H-4: resolve workspace.dependencies key -> real crate package name from ancestor workspace Cargo.toml."""
    renames: dict[str, str] = {}
    directory = os.path.dirname(manifest_path)
    parent = PurePosixPath(directory)
    ancestors: list[str] = []
    while True:
        cand = str(parent / "Cargo.toml") if parent != PurePosixPath(".") else "Cargo.toml"
        if cand != manifest_path and isinstance(manifests.get(cand, {}).get("workspace"), dict):
            ancestors.append(cand)
        if parent == PurePosixPath("."):
            break
        parent = parent.parent
    for ws_path in reversed(ancestors):
        ws_deps = manifests[ws_path]["workspace"].get("dependencies")
        if isinstance(ws_deps, dict):
            for key, spec in ws_deps.items():
                if isinstance(spec, dict) and isinstance(spec.get("package"), str):
                    renames[key] = spec["package"]
    return renames


def _manifest_non_dev_dep_tables(manifest: dict[str, Any], label: str) -> list[dict[str, Any]]:
    tables: list[dict[str, Any]] = []
    for section in ("dependencies", "build-dependencies"):
        tbl = manifest.get(section)
        if tbl is not None:
            if not isinstance(tbl, dict):
                raise ValueError(f"invalid [{section}] table in {label}")
            tables.append(tbl)
    target_tbl = manifest.get("target")
    if target_tbl is not None:
        if not isinstance(target_tbl, dict):
            raise ValueError(f"invalid [target] table in {label}")
        for cfg_tbl in target_tbl.values():
            if not isinstance(cfg_tbl, dict):
                continue
            for section in ("dependencies", "build-dependencies"):
                tbl = cfg_tbl.get(section)
                if tbl is not None:
                    if not isinstance(tbl, dict):
                        raise ValueError(f"invalid [target.*.{section}] table in {label}")
                    tables.append(tbl)
    return tables


def _manifest_non_dev_dep_names(
    manifest_path: str, manifests: dict[str, dict[str, Any]]
) -> set[str]:
    renames = _manifest_workspace_dep_renames(manifest_path, manifests)
    names: set[str] = set()
    for tbl in _manifest_non_dev_dep_tables(manifests[manifest_path], manifest_path):
        for dep_name, spec in tbl.items():
            if isinstance(spec, dict) and isinstance(spec.get("package"), str):
                names.add(spec["package"])
            elif isinstance(spec, dict) and spec.get("workspace") is True:
                names.add(renames.get(dep_name, dep_name))
            else:
                names.add(dep_name)
    return names


def _cargo_lock_closure_with_edges(
    lock: dict[str, Any],
    roots: Iterable[str],
    *,
    manifests: dict[str, dict[str, Any]] | None = None,
    exclude_dev_deps: bool = False,
) -> list[tuple[dict[str, Any], tuple[tuple[str, str, str | None], ...]]]:
    """H-2 + H-4 + M-6: resolve transitive Cargo.lock closure + canonical resolved dep identities."""
    packages = lock.get("package")
    if not isinstance(packages, list):
        raise ValueError("Cargo.lock: missing [[package]] array")
    by_name: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for package in packages:
        if not isinstance(package, dict) or not isinstance(package.get("name"), str) or not isinstance(package.get("version"), str):
            raise ValueError("Cargo.lock: invalid [[package]] entry")
        by_name[package["name"]].append(package)

    def lookup(spec: str) -> dict[str, Any]:
        # Cargo writes "name", "name version", or "name version (source)";
        # it omits the source when unambiguous and always for path packages.
        name, _, rest = spec.partition(" ")
        version, _, source = rest.partition(" ")
        candidates = by_name.get(name, [])
        if version:
            candidates = [p for p in candidates if p["version"] == version]
        if source:
            candidates = [p for p in candidates if p.get("source") == source.strip("()")]
        elif len(candidates) > 1:
            candidates = [p for p in candidates if "source" not in p]
        if len(candidates) != 1:
            raise ValueError(f"Cargo.lock: cannot resolve dependency {spec!r} uniquely")
        return candidates[0]

    seen: dict[tuple[str, str, str | None], tuple[dict[str, Any], tuple[tuple[str, str, str | None], ...]]] = {}
    stack = [lookup(root) for root in roots]
    while stack:
        package = stack.pop()
        ident = (package["name"], package["version"], package.get("source"))
        if ident in seen:
            continue
        deps = package.get("dependencies", ())
        if not isinstance(deps, (list, tuple)):
            raise ValueError(f"Cargo.lock: invalid dependencies list for {package['name']}")
        if exclude_dev_deps and "source" not in package and manifests is not None:
            mpath = cargo_package_manifest(package["name"], package["version"], manifests)
            allowed = _manifest_non_dev_dep_names(mpath, manifests)
            deps = [dep for dep in deps if dep.partition(" ")[0] in allowed]
        resolved_deps = [lookup(dep) for dep in deps]
        resolved_idents = tuple(
            sorted((d["name"], d["version"], d.get("source")) for d in resolved_deps)
        )
        seen[ident] = (package, resolved_idents)
        stack.extend(resolved_deps)
    return list(seen.values())


def cargo_lock_closure(
    lock: dict[str, Any],
    roots: Iterable[str],
    *,
    manifests: dict[str, dict[str, Any]] | None = None,
    exclude_dev_deps: bool = False,
) -> list[dict[str, Any]]:
    """H-2 + H-4: resolve transitive Cargo.lock package closure for `roots`, failing closed on ambiguity."""
    return [
        pkg
        for pkg, _ in _cargo_lock_closure_with_edges(
            lock, roots, manifests=manifests, exclude_dev_deps=exclude_dev_deps
        )
    ]


def cargo_lock_closure_signature(
    lock: dict[str, Any], roots: Iterable[str]
) -> list[tuple[str, str, str | None, str | None, tuple[tuple[str, str, str | None], ...]]]:
    """H-2 + M-6: canonical lockfile closure signature using resolved dependency identities."""
    closure = _cargo_lock_closure_with_edges(lock, roots)
    return sorted(
        (
            pkg["name"],
            pkg["version"],
            pkg.get("source"),
            pkg.get("checksum"),
            resolved_deps,
        )
        for pkg, resolved_deps in closure
    )


def cargo_package_manifest(name: str, version: str, manifests: dict[str, dict[str, Any]]) -> str:
    """H-2: map a path package from Cargo.lock to its unique tracked Cargo.toml manifest."""
    candidates = [
        path
        for path, manifest in manifests.items()
        if isinstance(manifest.get("package"), dict) and manifest["package"].get("name") == name
    ]
    if len(candidates) > 1:
        candidates = [
            path
            for path in candidates
            if manifests[path]["package"].get("version", "0.0.0") == version
        ]
    if len(candidates) != 1:
        raise ValueError(f"path package {name} {version}: expected one tracked manifest, found {candidates}")
    return candidates[0]


def cargo_manifest_inputs(path: str, manifests: dict[str, dict[str, Any]]) -> set[str]:
    """H-2: return workspace/package tracked input paths for a Cargo manifest."""
    directory = os.path.dirname(path)
    inputs = {directory or "."}
    # Workspace inheritance (`x.workspace = true`) reads an ancestor manifest.
    parent = PurePosixPath(directory)
    while parent != PurePosixPath("."):
        parent = parent.parent
        candidate = str(parent / "Cargo.toml") if parent != PurePosixPath(".") else "Cargo.toml"
        if "workspace" in manifests.get(candidate, {}):
            inputs.add(candidate)
    manifest = manifests[path]
    package = manifest.get("package", {})
    explicit = [package.get("workspace")]
    explicit.append(package.get("build") if isinstance(package.get("build"), str) else None)
    explicit.append(manifest.get("lib", {}).get("path"))
    for relative in filter(None, explicit):
        target = os.path.normpath(os.path.join(directory, relative))
        if not cargo_path_inside(target, directory):
            inputs.add(target)
    return inputs


def cargo_compiled_local_manifests(
    root_manifests: Iterable[str | Path],
    *,
    lock: dict[str, Any] | None = None,
    manifests: dict[str, dict[str, Any]] | None = None,
    root_dir: Path = Path("."),
) -> list[str]:
    """H-4: single authoritative discovery of compiled local Cargo.toml manifests.

    Reuses `cargo_lock_closure(..., exclude_dev_deps=True)` + `cargo_package_manifest()`
    to capture every compiled local crate including `[patch.crates-io]` vendored crates
    (e.g. `vendor/risc0-zkvm`, `vendor/risc0-circuit-rv32im`) and compiled `vendor/polkadot-sdk/`
    crates, while also traversing explicit non-dev `path = "..."` deps when `Cargo.lock`
    is absent or minimal.
    """
    resolved_root = root_dir.resolve()
    loaded: dict[str, dict[str, Any]] = {} if manifests is None else dict(manifests)

    def load_rel(rel: str) -> dict[str, Any]:
        if rel not in loaded:
            mp = resolved_root / rel
            if not mp.is_file():
                raise ValueError(f"missing Cargo manifest: {rel}")
            loaded[rel] = load_toml_text(mp.read_text(encoding="utf-8"))
        return loaded[rel]

    root_rels: list[str] = []
    root_names: list[str] = []
    for m in root_manifests:
        mp = Path(m)
        rel = mp.resolve().relative_to(resolved_root).as_posix() if mp.is_absolute() else mp.as_posix().lstrip("./")
        data = load_rel(rel)
        root_rels.append(rel)
        pkg_name = (data.get("package") or {}).get("name") if isinstance(data.get("package"), dict) else None
        if isinstance(pkg_name, str) and pkg_name:
            root_names.append(pkg_name)

    discovered: set[str] = set(root_rels)
    if lock is not None and root_names:
        closure = cargo_lock_closure(lock, root_names, manifests=loaded, exclude_dev_deps=True)
        for pkg in closure:
            if "source" not in pkg:
                discovered.add(cargo_package_manifest(pkg["name"], pkg["version"], loaded))

    # Also follow direct non-dev `path = "..."` declarations (handles tests without full Cargo.lock).
    ws_paths: dict[str, str] = {}
    if "Cargo.toml" in loaded or (resolved_root / "Cargo.toml").is_file():
        root_ws = (load_rel("Cargo.toml").get("workspace") or {})
        if isinstance(root_ws, dict) and isinstance(root_ws.get("dependencies"), dict):
            for name, spec in root_ws["dependencies"].items():
                if isinstance(spec, dict) and isinstance(spec.get("path"), str):
                    norm = os.path.normpath(spec["path"]).replace("\\", "/")
                    if not norm or norm == "." or norm.startswith("..") or norm.startswith("/"):
                        raise ValueError(f"unsafe workspace path dependency {name!r}: {spec['path']!r}")
                    ws_paths[name] = norm

    queue = list(discovered)
    visited: set[str] = set()
    while queue:
        rel = queue.pop()
        if rel in visited:
            continue
        visited.add(rel)
        data = load_rel(rel)
        crate_dir = os.path.dirname(rel)
        for tbl in _manifest_non_dev_dep_tables(data, rel):
            for dep_name, spec in tbl.items():
                if not isinstance(spec, dict):
                    continue
                target_dir: str | None = None
                if isinstance(spec.get("path"), str):
                    joined = spec["path"] if not crate_dir else f"{crate_dir}/{spec['path']}"
                    norm = os.path.normpath(joined).replace("\\", "/")
                    if not norm or norm == "." or norm.startswith("..") or norm.startswith("/"):
                        raise ValueError(f"unsafe path dependency {dep_name!r} in {rel}: {spec['path']!r}")
                    target_dir = norm
                elif spec.get("workspace") is True:
                    ws_key = spec.get("package") if isinstance(spec.get("package"), str) else dep_name
                    target_dir = ws_paths.get(ws_key)
                if target_dir is None:
                    continue
                child_rel = f"{target_dir}/Cargo.toml"
                if child_rel not in discovered:
                    load_rel(child_rel)
                    discovered.add(child_rel)
                    queue.append(child_rel)
    return sorted(discovered)


def core_platform(filename: str, version: str) -> str | None:
    """M3 + M7 + L-16: canonical platform key for a `bittensor_core` cp310-abi3 wheel using shared parser."""
    parsed = _parse_wheel_parts(filename)
    if parsed is None:
        return None
    dist_name, ver_raw, py_raw, abi_raw, plat_raw = parsed
    if dist_name != "bittensor-core" or ver_raw != version or py_raw != "cp310" or abi_raw != "abi3":
        return None
    subtags = plat_raw.split(".")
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
    try:
        raw_pkg = json.loads(package_json.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as err:
        raise TargetConfigError(f"Could not read/parse {package_json}: {err}") from err
    if not isinstance(raw_pkg, dict):
        raise TargetConfigError(f"Root of {package_json} must be a JSON object")
    napi = raw_pkg.get("napi")
    if not isinstance(napi, dict):
        raise TargetConfigError(f"Missing or non-object napi section in {package_json}")
    triples = napi.get("targets")
    if not isinstance(triples, list) or not triples:
        raise TargetConfigError(f"Missing napi.targets in {package_json}")
    seen: set[str] = set()
    for triple in triples:
        if not isinstance(triple, str):
            raise TargetConfigError(f"Non-string napi target entry {triple!r} in {package_json}")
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
    sha256_re = SHA256_RE
    commit_re = SHA_RE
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
    seen_filenames: set[str] = set()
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
        if fname in seen_filenames:
            raise ValueError(f"Duplicate filename in manifest: {fname!r}")
        seen_filenames.add(fname)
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
        if rejected:
            for seg in segs:
                if seg.lower() in rejected:
                    raise ValueError(f"Refusing {seg.lower()} inside tarball {base}: {raw}")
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
            # Validate limit upfront so invalid limits exit 2 (comparator error) rather than 1.
            compare_dotted_versions(limit, limit)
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
            print(f"Invalid arguments for release_archive.py: {sys.argv[1:]}", file=sys.stderr)
            return 2
    except (ApiError, ValueError, OSError, tarfile.TarError, zipfile.BadZipFile, json.JSONDecodeError, KeyError) as err:
        print(str(err), file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
