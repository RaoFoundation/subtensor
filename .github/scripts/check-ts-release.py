#!/usr/bin/env python3
"""Verify @bittensor/sdk releases, preflight npm publishes, and own SemVer/target/tag policy.

Trust boundary:
  Reuses release_archive.py's bounded no-redirect HTTPS fetcher (M13 deadline-bounded);
  runs `gh attestation verify --bundle --format json` (fail-closed) as cryptographic
  authority (Fulcio CA chain, Rekor log, DSSE signature, SHA-512 tarball digest,
  repo, immutable repo ID, ref, runner, signer workflow); reads only Fulcio
  .1.23/.1.24 (omitted from `gh` JSON) via `cryptography.x509` with canonical
  DER decoding.

Exit codes: 0 ok | 1 incomplete/policy mismatch | 2 invalid args/config or registry/verifier error.
"""

from __future__ import annotations

import argparse, base64, binascii, hashlib, json, math, os, re, shutil, subprocess, sys, tempfile, time
from collections.abc import Callable
from pathlib import Path
from typing import Any, NamedTuple
from urllib.parse import quote, urlsplit

SCRIPTS_DIR = Path(__file__).resolve().parent

import release_archive as _ARCHIVE
from release_archive import (
    SHA256_RE,
    SHA_RE as COMMIT_RE,
    ApiError as _ApiError,
    TargetConfigError,
    _OPENER,
    digest_file,
    load_ts_catalog,
    resolve_ts_targets as resolve_targets,
    sha256_file,
    validate_https_origin_url,
    verify_ts_manifest,
)

DIST_LIB_JS = SCRIPTS_DIR / "ts-dist-lib.cjs"
TARGETS_JSON = SCRIPTS_DIR / "ts-targets.json"
_TARGET_CATALOG = load_ts_catalog()
_PATTERNS = _TARGET_CATALOG["patterns"]
REPO_ID_RE = re.compile(_PATTERNS["repoId"])
ALLOWED_DIST_TAGS = frozenset({"latest", "next"})
MAX_SEMVER_LEN = 256
# L9: match node-semver's Number.MAX_SAFE_INTEGER ceiling for major/minor/patch and numeric prerelease identifiers.
MAX_SAFE_INT = (1 << 53) - 1
MAX_DER_UTF8_BYTES = 65535
_SEMVER_CORE = (
    r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-((?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
    r"(?:\.(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*))?"
)
SEMVER_RE = re.compile(rf"^{_SEMVER_CORE}$")
SEMVER_WITH_BUILD_RE = re.compile(rf"^{_SEMVER_CORE}(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$")

STABLE_PUBLISHER_WORKFLOWS = ("release-train.yml", "watch-mainnet-release.yml", "publish-ts-stable.yml")
RC_PUBLISHER_WORKFLOWS = ("release-train.yml",)
STATEMENT_TYPE, SLSA_PREDICATE = "https://in-toto.io/Statement/v1", "https://slsa.dev/provenance/v1"
GH_OIDC_ISSUER = "https://token.actions.githubusercontent.com"
OID_DEPLOY_ENV, OID_OIDC_SUB = "1.3.6.1.4.1.57264.1.23", "1.3.6.1.4.1.57264.1.24"
MAX_TARBALL_SIZE = int(_TARGET_CATALOG["maxTarballBytes"])
MAX_DISTRIBUTION_SIZE = int(_TARGET_CATALOG["maxDistributionBytes"])
MAX_CACHE_ENTRIES = 64

# M10 + M-9: anchor infrastructure/transport errors tightly (never matching bare `timeout`
# inside a branch/ref name like `refs/heads/fix-timeout`), and give explicit policy rejection
# lines precedence over transient keywords unless an independent infrastructure line appears.
_GH_TRANSIENT_RE = re.compile(
    r"\btuf\s+(?:trusted\s+root|root|metadata|repository|client)\b|trusted root|"
    r"\b(?:context\s+deadline\s+exceeded|i/o\s+timeout|request\s+timed\s+out|client\.timeout|"
    r"tls\s+handshake\s+timeout|connection\s+timed\s+out|dial\s+tcp[^\n]*timeout)\b|"
    r"connection\s+(?:refused|reset|timed out|closed)|"
    r"network\s+(?:is\s+unreachable|error|timeout)|dial tcp|no such host|"
    r"\btls\s+(?:handshake|error|timeout)\b|unexpected\s+eof\b|"
    r"error\s+creating\s+sigstore\s+verifier|no\s+valid\s+sigstore\s+verifiers|"
    r"\bHTTP\s+50[0-9]\b|\bstatus(?:\s+code)?\s+50[0-9]\b|\b50[0-9]\s+(?:Bad Gateway|Service Unavailable|Gateway Timeout|Internal Server Error)\b|"
    r"\bHTTP\s+429\b|\b429\s+Too Many Requests\b|rate limit|unknown flag|not logged in|permission denied",
    re.I,
)
# M7 + H2: strip informational `gh attestation verify` banner lines and match ONLY explicit rejection phrases
# (including real `gh attestation verify --format json` Sigstore rejection output, never bare nouns).
_GH_BANNER_LINE_RE = re.compile(r"^(?:Loaded\s+(?:digest|\d+\s+attestation)|Fetching\s+|Verifying\s+)", re.I)
_GH_REJECT_RE = re.compile(
    r'verifying\s+with\s+issuer\s+"[^"]+"|'
    r"failed\s+to\s+choose\s+verifier\s+based\s+on\s+provided\s+bundle\s+issuer|"
    r"failed\s+to\s+get\s+bundle\s+issuer|"
    r"bundle\s+content\s+could\s+not\s+be\s+parsed|"
    r"failed\s+to\s+(?:load|parse|decode)\s+(?:the\s+)?(?:attestation|bundle|sigstore\s+bundle)|"
    r"could\s+not\s+parse\s+(?:the\s+)?(?:attestation|bundle)|"
    r"malformed\s+(?:attestation|bundle)|"
    r"leaf\s+certificate\s+issuer\s+is\s+not\s+recognized|"
    r"expected\s+\S+\s+to\s+be\b|"
    r"(?:digest|subject|certificate|signature|issuer|signer|source[- ]ref|source[- ]digest|repository|predicate|bundle)\s+"
    r"(?:mismatch|does not match|verification failed|is invalid|invalid)|"
    r"policy\s+evaluation\s+failed|verification\s+failed|"
    r"failed\s+to\s+verify(?:\s+the)?\s+(?:attestation|signature|certificate|bundle|digest|provenance)|"
    r"no\s+attestations?\s+(?:found|matched|were\s+verified)|no\s+matching\s+(?:attestation|predicate|subject)|"
    r"invalid\s+(?:attestation|bundle|sigstore\s+bundle|signature|certificate|predicate)|"
    r"untrusted\s+(?:signer|issuer|certificate|root)|"
    r"self-hosted\s+runner(?:s)?\s+(?:are\s+)?(?:not\s+allowed|denied|rejected)",
    re.I,
)


class RegistryError(RuntimeError):
    """Registry, network, or cryptographic verifier error (exit 2)."""


class IncompleteRelease(RuntimeError):
    """Missing, deprecated, downgraded, or policy-violating release (exit 1)."""


class PendingConflict(IncompleteRelease):
    """Transient npm propagation lag (e.g. absent/404 attestations or dist-tag catch-up -> exit 2)."""


class Policy(NamedTuple):
    base: str
    repository: str
    repository_id: str | None
    workflows: tuple[str, ...]
    environment: str
    expected_ref: str
    expected_commits: tuple[str, ...] | None
    platform_packages: tuple[str, ...]


def parse_strict_semver(
    version: str, *, allow_build: bool = False
) -> tuple[int, int, int, tuple[int | str, ...]] | None:
    if not isinstance(version, str) or len(version) > MAX_SEMVER_LEN:
        return None
    m = (SEMVER_WITH_BUILD_RE if allow_build else SEMVER_RE).fullmatch(version)
    if not m:
        return None
    # L9: match node-semver's Number.MAX_SAFE_INTEGER ceiling on major/minor/patch
    # while preserving exact numeric comparison for prerelease identifiers (SemVer 2.0.0 §11.4.1).
    nums = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
    if any(n > MAX_SAFE_INT for n in nums):
        return None
    pre_list: list[int | str] = []
    if m.group(4):
        for p in m.group(4).split("."):
            # L12: ASCII-only digit check matching SemVer 2.0.0 §11.4.1 & node-semver.
            pre_list.append(int(p) if (p.isascii() and p.isdigit()) else p)
    return nums[0], nums[1], nums[2], tuple(pre_list)


def is_valid_semver(version: str, *, stable_only: bool = False, allow_build: bool = False) -> bool:
    p = parse_strict_semver(version, allow_build=allow_build)
    return p is not None and (not stable_only or not p[3])


def is_prerelease_semver(version: str, *, allow_build: bool = False) -> bool:
    p = parse_strict_semver(version, allow_build=allow_build)
    return p is not None and bool(p[3])


def compare_semver(a: str, b: str, *, allow_build: bool = False) -> int:
    pa = parse_strict_semver(a, allow_build=allow_build)
    pb = parse_strict_semver(b, allow_build=allow_build)
    if pa is None or pb is None:
        raise ValueError(f"Cannot compare non-SemVer versions: {a!r} vs {b!r}")
    if pa[:3] != pb[:3]:
        return -1 if pa[:3] < pb[:3] else 1
    ap, bp = pa[3], pb[3]
    if not ap and not bp:
        return 0
    if not ap:
        return 1
    if not bp:
        return -1
    for i in range(max(len(ap), len(bp))):
        if i >= len(ap):
            return -1
        if i >= len(bp):
            return 1
        ai, bi = ap[i], bp[i]
        if ai == bi:
            continue
        an, bn = isinstance(ai, int), isinstance(bi, int)
        if an and bn:
            # L14: match node-semver's `comparePre`/`compareIdentifiers` exactly: when two distinct
            # numeric prerelease IDs coerce to equal IEEE-754 float64 values (> Number.MAX_SAFE_INTEGER),
            # node-semver returns `compareIdentifiers(a, b) === 0` immediately without continuing.
            fa, fb = float(ai), float(bi)
            return -1 if fa < fb else (1 if fa > fb else 0)
        if an != bn:
            return -1 if an else 1
        return -1 if str(ai) < str(bi) else 1
    return 0


def is_semver_gte(actual: str, minimum: str, *, allow_build: bool = False) -> bool:
    return (
        is_valid_semver(actual, allow_build=allow_build)
        and is_valid_semver(minimum, allow_build=allow_build)
        and compare_semver(actual, minimum, allow_build=allow_build) >= 0
    )


def validate_registry_url(registry: str) -> str:
    """M-1: reuse shared strict HTTPS-origin validator from release_archive.py."""
    return validate_https_origin_url(registry, allow_local_http=True, label="npm registry URL")


def validate_dist_tag(tag: str | None, version: str) -> str:
    # L3: restrict release dist-tags to the exact supported channels (`latest` for stable, `next` for prerelease).
    is_pre = is_prerelease_semver(version)
    eff = tag if is_pre else (tag if tag is not None else "latest")
    if eff not in ALLOWED_DIST_TAGS or (is_pre and eff != "next") or (not is_pre and eff != "latest"):
        raise ValueError(f"Invalid or disallowed --tag {eff!r} for {version} (expected {'next' if is_pre else 'latest'})")
    return eff


def inspect_package_json(pkg_path: Path, *, allow_private: bool = False) -> dict[str, Any]:
    pkg = json.loads(pkg_path.read_text(encoding="utf-8"))
    if not isinstance(pkg, dict):
        raise ValueError(f"{pkg_path} must contain a JSON object")
    is_private = pkg.get("private") is True
    if is_private and not allow_private:
        raise ValueError(f'{pkg_path} has "private": true')
    ver = pkg.get("version") if isinstance(pkg.get("version"), str) else ""
    if not is_private and not is_valid_semver(ver, stable_only=True):
        raise ValueError(f"TS SDK version in {pkg_path} is missing or not stable X.Y.Z: {ver!r}")
    return {"private": is_private, "version": ver}


def default_environment(version: str) -> str:
    return "testnet" if is_prerelease_semver(version) else "mainnet"


def resolve_packages(package_json: Path | None = None) -> tuple[tuple[str, ...], tuple[str, ...]]:
    plats = tuple(t["name"] for t in resolve_targets(package_json))
    return plats, (*plats, "@bittensor/sdk")


def validate_optional_dependencies(opt: Any, platform_packages: tuple[str, ...], version: str, label: str) -> None:
    if opt is not None and not isinstance(opt, dict):
        raise RegistryError(f"{label} optionalDependencies is not an object")
    if opt != {plat: version for plat in platform_packages}:
        raise IncompleteRelease(f"{label} optionalDependencies mismatch: {opt!r}")


PLATFORM_PACKAGES, PACKAGES = resolve_packages()


def _remaining_timeout(deadline: float | None, cap: float = 30.0) -> float:
    return _ARCHIVE.remaining_seconds(deadline, cap, error_cls=RegistryError)


def _run_dist_lib(*args: str, deadline: float | None = None) -> subprocess.CompletedProcess[str]:
    timeout = _remaining_timeout(deadline, 60)
    # L1: propagate the active Python interpreter so ts-dist-lib.cjs uses the same binary.
    env = {**os.environ, "PYTHON_BIN": sys.executable}
    try:
        res = subprocess.run(["node", str(DIST_LIB_JS), *args], capture_output=True, text=True, timeout=timeout, env=env)
    except (OSError, subprocess.TimeoutExpired) as err:
        raise RegistryError(f"ts-dist-lib.cjs failed to run: {err}") from err
    if res.returncode != 0:
        msg = (res.stderr or res.stdout or "").strip()
        if res.returncode == 2:
            raise ValueError(msg or f"ts-dist-lib.cjs failed: {args}")
        raise RegistryError(msg or f"ts-dist-lib.cjs exited {res.returncode}")
    return res


def fetch_json(url: str, *, timeout: float = 30.0, accept: str = "application/json", deadline: float | None = None) -> dict[str, Any] | None:
    return _ARCHIVE.fetch_json(
        url, timeout=timeout, accept=accept, user_agent="subtensor-ts-release-check/1",
        opener=_OPENER, deadline=deadline, error_cls=RegistryError,
    )


def fetch_tarball_bytes(url: str, *, timeout: float = 60.0, deadline: float | None = None) -> bytes | None:
    return _ARCHIVE.fetch_bytes(
        url, max_bytes=MAX_TARBALL_SIZE, accept="application/octet-stream",
        timeout=timeout, user_agent="subtensor-ts-release-check/1",
        opener=_OPENER, deadline=deadline, error_cls=RegistryError,
    )


def _call_get_json(get_json: Callable[..., dict[str, Any] | None], url: str, *, accept: str | None = None, deadline: float | None = None) -> dict[str, Any] | None:
    return _ARCHIVE.call_with_deadline(
        get_json, url, deadline=deadline, default_fn=fetch_json, error_cls=RegistryError,
        accept=accept or "application/json",
    )


def _call_get_bytes(get_bytes: Callable[..., bytes | None], url: str, *, deadline: float | None = None) -> bytes | None:
    return _ARCHIVE.call_with_deadline(
        get_bytes, url, deadline=deadline, default_fn=fetch_tarball_bytes, error_cls=RegistryError,
    )


def _fetch_packument(get_json: Callable[..., dict[str, Any] | None], url: str, *, deadline: float | None = None) -> dict[str, Any] | None:
    return _call_get_json(get_json, url, accept="application/vnd.npm.install-v1+json", deadline=deadline)


def _local_tarball_sri(tgz_path: Path) -> str:
    return "sha512-" + base64.b64encode(digest_file(tgz_path, "sha512")).decode("ascii")


def _decode_canonical_der_utf8(raw: bytes) -> str:
    """L-15: decode and canonically verify a DER UTF8String using pyasn1."""
    if not isinstance(raw, bytes) or not raw:
        raise ValueError("expected DER UTF8String bytes")
    try:
        from pyasn1.codec.der import decoder as der_decoder, encoder as der_encoder
        from pyasn1.error import PyAsn1Error
        from pyasn1.type import char as asn1_char
    except ImportError as err:
        raise RegistryError("python3-pyasn1 is required to decode Fulcio DER UTF8String extensions") from err
    try:
        val, rest = der_decoder.decode(raw, asn1Spec=asn1_char.UTF8String())
    except PyAsn1Error as err:
        raise ValueError(f"invalid DER UTF8String: {err}") from err
    if rest or der_encoder.encode(val) != raw:
        raise ValueError("non-canonical DER UTF8String encoding")
    encoded_utf8 = bytes(val)
    if len(encoded_utf8) > MAX_DER_UTF8_BYTES:
        raise ValueError(f"DER UTF8String exceeds max length ({MAX_DER_UTF8_BYTES} bytes)")
    return encoded_utf8.decode("utf-8")


def _bundle_cert_b64(bundle: Any) -> str | None:
    vm = bundle.get("verificationMaterial") if isinstance(bundle, dict) else None
    if not isinstance(vm, dict):
        return None
    if isinstance(vm.get("certificate"), dict) and isinstance(vm["certificate"].get("rawBytes"), str):
        return vm["certificate"]["rawBytes"]
    certs = vm.get("x509CertificateChain", {}).get("certificates") if isinstance(vm.get("x509CertificateChain"), dict) else None
    if isinstance(certs, list) and certs and isinstance(certs[0], dict) and isinstance(certs[0].get("rawBytes"), str):
        return certs[0]["rawBytes"]
    return None


def extract_fulcio_env_extensions(cert_b64: str) -> tuple[str | None, str | None]:
    """Read only Fulcio .1.23 (environment) and .1.24 (OIDC sub) via cryptography.x509."""
    try:
        from cryptography import x509
        from cryptography.x509.oid import ObjectIdentifier
    except ImportError as err:
        raise RegistryError("python3-cryptography is required to verify Fulcio environment extensions") from err
    cert = x509.load_der_x509_certificate(base64.b64decode(cert_b64, validate=True))
    out: list[str | None] = []
    for oid_str in (OID_DEPLOY_ENV, OID_OIDC_SUB):
        try:
            ext = cert.extensions.get_extension_for_oid(ObjectIdentifier(oid_str))
            out.append(_decode_canonical_der_utf8(getattr(ext.value, "value", b"")))
        except x509.ExtensionNotFound:
            out.append(None)
        except x509.DuplicateExtension as err:
            # H4: treat duplicate Fulcio OIDs as a policy rejection (caught by _matching_slsa_provenance).
            raise ValueError(f"duplicate Fulcio X.509 extension {oid_str}") from err
    return out[0], out[1]


def verify_bundle_with_gh(
    tarball_path: Path, bundle: dict[str, Any], *, repository: str,
    expected_ref: str, expected_commits: tuple[str, ...] | None, timeout: float = 30.0,
) -> list[dict[str, Any]] | None:
    """Fail-closed Sigstore Fulcio-chain + Rekor + DSSE authority via `gh attestation verify --format json`."""
    if not shutil.which("gh"):
        raise RegistryError("gh CLI is required for Sigstore Fulcio/Rekor bundle verification")
    with tempfile.NamedTemporaryFile("w", suffix=".json", encoding="utf-8", delete=False) as tf:
        json.dump(bundle, tf)
        bundle_path = Path(tf.name)
    try:
        cmd = [
            "gh", "attestation", "verify", str(tarball_path), "--bundle", str(bundle_path),
            "--format", "json", "--digest-alg", "sha512", "--repo", repository,
            "--deny-self-hosted-runners", "--source-ref", expected_ref,
            *(["--source-digest", expected_commits[0]] if expected_commits and len(expected_commits) == 1 else []),
        ]
        try:
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        except (subprocess.TimeoutExpired, OSError) as err:
            raise RegistryError(f"gh attestation verify failed to run: {err}") from err
        if res.returncode == 0:
            try:
                parsed = json.loads(res.stdout)
            except json.JSONDecodeError as err:
                raise RegistryError(f"gh attestation verify returned invalid JSON: {err}") from err
            if not isinstance(parsed, list) or not parsed:
                raise RegistryError("gh attestation verify returned empty verification result")
            return parsed
        stderr = (res.stderr or res.stdout or "").strip()
        non_banner_lines = [line for line in stderr.splitlines() if not _GH_BANNER_LINE_RE.match(line.strip())]
        # M10 + M-9: give explicit policy rejection lines precedence over transient keywords
        # (e.g. branch names containing `timeout` or `503`), raising RegistryError ONLY when no
        # explicit rejection matched or a separate non-rejection infrastructure line occurred.
        has_reject = any(_GH_REJECT_RE.search(line) for line in non_banner_lines)
        has_infra_only = any(
            _GH_TRANSIENT_RE.search(line) and not _GH_REJECT_RE.search(line)
            for line in non_banner_lines
        )
        if not has_reject or has_infra_only:
            raise RegistryError(f"gh attestation verify could not complete: {stderr}")
        return None
    finally:
        bundle_path.unlink(missing_ok=True)


def _sri_to_sha512_hex(integrity: Any) -> str | None:
    if not isinstance(integrity, str) or not integrity.startswith("sha512-"):
        return None
    try:
        raw = base64.b64decode(integrity[7:], validate=True)
    except (ValueError, binascii.Error):
        return None
    return raw.hex() if len(raw) == 64 else None


def _same_origin(url: str, registry: str) -> bool:
    u, r = urlsplit(url), urlsplit(registry)
    return bool(u.scheme and u.netloc and u.scheme == r.scheme and u.netloc == r.netloc)


def _extract_dist_tags(packument: dict[str, Any] | None, package: str) -> dict[str, Any] | None:
    if packument is None:
        return None
    dt = packument.get("dist-tags")
    if dt is not None and not isinstance(dt, dict):
        raise RegistryError(f"malformed dist-tags in packument for {package}")
    return dt


def _packument_lists_version(packument: dict[str, Any] | None, version: str, package: str) -> bool:
    if packument is None:
        return False
    versions_map = packument.get("versions")
    if versions_map is not None and not isinstance(versions_map, dict):
        raise RegistryError(f"malformed versions map in packument for {package}")
    tags = _extract_dist_tags(packument, package)
    return (isinstance(versions_map, dict) and version in versions_map) or (
        isinstance(tags, dict) and version in tags.values()
    )


def _gh_result_matches(results: list[dict[str, Any]], policy: Policy, *, expected_purl: str, sha512_hex: str) -> bool:
    repo_url = f"https://github.com/{policy.repository}"
    allowed = {f"{repo_url}/.github/workflows/{wf}@{policy.expected_ref}" for wf in policy.workflows}
    for item in results:
        vr = item.get("verificationResult") if isinstance(item, dict) else None
        cert = (vr.get("signature") or {}).get("certificate") if isinstance(vr, dict) and isinstance(vr.get("signature"), dict) else None
        stmt = vr.get("statement") if isinstance(vr, dict) else None
        if not (isinstance(cert, dict) and isinstance(stmt, dict)):
            continue
        if (
            cert.get("issuer") != GH_OIDC_ISSUER or cert.get("runnerEnvironment") != "github-hosted"
            or cert.get("sourceRepositoryURI") != repo_url or cert.get("sourceRepositoryRef") != policy.expected_ref
            or cert.get("githubWorkflowRepository") != policy.repository or cert.get("buildSignerURI") not in allowed
        ):
            continue
        if policy.repository_id is not None and cert.get("sourceRepositoryIdentifier") != policy.repository_id:
            continue
        if policy.expected_commits is not None and not all(
            isinstance(cert.get(k), str) and cert.get(k) in policy.expected_commits for k in ("buildSignerDigest", "sourceRepositoryDigest")
        ):
            continue
        subjects = stmt.get("subject")
        if stmt.get("_type") == STATEMENT_TYPE and stmt.get("predicateType") == SLSA_PREDICATE and isinstance(subjects, list) and any(
            isinstance(s, dict) and s.get("name") == expected_purl and isinstance(s.get("digest"), dict) and s["digest"].get("sha512") == sha512_hex
            for s in subjects
        ):
            return True
    return False


def _matching_slsa_provenance(
    att_doc: dict[str, Any], policy: Policy, *, package: str, version: str, sha512_hex: str,
    tarball_url: str, tarball_path: Path | None, deadline: float | None,
    get_bytes: Callable[..., bytes | None], verify_bundle: Callable[..., list[dict[str, Any]] | None],
) -> bool:
    items = att_doc.get("attestations")
    if not isinstance(items, list):
        raise RegistryError(f"malformed npm attestations response for {package}@{version}")
    expected_purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    expected_sub = f"repo:{policy.repository}:environment:{policy.environment}"
    cached_tmp: Path | None = None
    try:
        for att in items:
            if not isinstance(att, dict) or att.get("predicateType") != SLSA_PREDICATE:
                continue
            bundle = att.get("bundle")
            cert_b64 = _bundle_cert_b64(bundle)
            if not isinstance(bundle, dict) or cert_b64 is None:
                continue
            try:
                deploy_env, oidc_sub = extract_fulcio_env_extensions(cert_b64)
            except (ValueError, binascii.Error, UnicodeDecodeError):
                continue
            if (deploy_env is None and oidc_sub is None) or (deploy_env is not None and deploy_env != policy.environment):
                continue
            if oidc_sub is not None and not (oidc_sub == expected_sub or (deploy_env is not None and oidc_sub.endswith(f":environment:{policy.environment}"))):
                continue

            target = tarball_path or cached_tmp
            if target is None:
                raw = _call_get_bytes(get_bytes, tarball_url, deadline=deadline)
                if raw is None:
                    raise RegistryError(f"tarball URL returned 404: {tarball_url}")
                if hashlib.sha512(raw).hexdigest() != sha512_hex:
                    return False
                with tempfile.NamedTemporaryFile(suffix=".tgz", delete=False) as tf:
                    tf.write(raw); cached_tmp = Path(tf.name)
                target = cached_tmp
            vb_kw: dict[str, Any] = dict(repository=policy.repository, expected_ref=policy.expected_ref, expected_commits=policy.expected_commits)
            if verify_bundle is verify_bundle_with_gh:
                vb_kw["timeout"] = _remaining_timeout(deadline, 30)
            elif deadline is not None and time.time() >= deadline:
                raise RegistryError("job deadline reached")
            verified = verify_bundle(target, bundle, **vb_kw)
            if verified and _gh_result_matches(verified, policy, expected_purl=expected_purl, sha512_hex=sha512_hex):
                return True
        return False
    finally:
        if cached_tmp is not None:
            cached_tmp.unlink(missing_ok=True)


_VERIFIER_FP_CACHE: dict[str, Any] | None = None


def _verifier_fingerprint(*, deadline: float | None = None) -> dict[str, Any]:
    """L17 + M-10: bind attestation verification cache stamps to verifier digests and gh CLI version (deadline-bounded)."""
    global _VERIFIER_FP_CACHE
    if _VERIFIER_FP_CACHE is not None:
        return _VERIFIER_FP_CACHE
    scripts = {
        name: sha256_file(SCRIPTS_DIR / name)
        for name in ("check-ts-release.py", "release_archive.py", "ts-targets.json")
        if (SCRIPTS_DIR / name).is_file()
    }
    gh_ver = "unavailable"
    cacheable = True
    if shutil.which("gh"):
        timeout = _remaining_timeout(deadline, 10)
        try:
            res = subprocess.run(["gh", "--version"], capture_output=True, text=True, timeout=timeout)
            if res.returncode == 0 and res.stdout.strip():
                gh_ver = res.stdout.strip().splitlines()[0]
            else:
                gh_ver = "error"
                cacheable = False
        except (OSError, subprocess.TimeoutExpired):
            if deadline is not None and time.time() >= deadline:
                raise RegistryError("job deadline reached")
            gh_ver = "error"
            cacheable = False
    fp = {"scripts": scripts, "gh": gh_ver}
    if cacheable:
        _VERIFIER_FP_CACHE = fp
    return fp


def _attestation_cache_key(
    policy: Policy, *, package: str, version: str, sha512_hex: str, tarball_url: str, att_url: str,
    deadline: float | None = None,
) -> str:
    payload = json.dumps(
        {
            "schema": 2,
            "verifier": _verifier_fingerprint(deadline=deadline),
            "package": package,
            "version": version,
            "sha512_hex": sha512_hex,
            "tarball_url": tarball_url,
            "att_url": att_url,
            "repository": policy.repository,
            "repository_id": policy.repository_id,
            "environment": policy.environment,
            "workflows": sorted(policy.workflows),
            "expected_ref": policy.expected_ref,
            "expected_commits": sorted(policy.expected_commits) if policy.expected_commits is not None else None,
        },
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def _attestation_cache_hit(cache_dir: Path | None, key: str, ttl_seconds: float) -> bool:
    if cache_dir is None or ttl_seconds <= 0:
        return False
    stamp = cache_dir / f"{key}.json"
    if not stamp.is_file():
        return False
    try:
        data = json.loads(stamp.read_text(encoding="utf-8"))
        verified_at = float(data["verified_at"])
        return data.get("key") == key and (time.time() - verified_at) < ttl_seconds and verified_at <= time.time() + 60
    except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError):
        return False


def _attestation_cache_store(cache_dir: Path | None, key: str) -> None:
    if cache_dir is None:
        return
    try:
        cache_dir.mkdir(parents=True, exist_ok=True)
        tmp = cache_dir / f".{key}.{os.getpid()}.tmp"
        tmp.write_text(json.dumps({"key": key, "verified_at": time.time()}) + "\n", encoding="utf-8")
        tmp.replace(cache_dir / f"{key}.json")
        # M4: only prune SHA-256 attestation stamp files, never unrelated cache artifacts.
        stamps = sorted(
            (p for p in cache_dir.glob("*.json") if SHA256_RE.fullmatch(p.stem)),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        for stale in stamps[MAX_CACHE_ENTRIES:]:
            stale.unlink(missing_ok=True)
    except OSError:
        pass


def _fetch_and_verify_attestations(
    policy: Policy, *, package: str, version: str, sha512_hex: str, tarball_url: str, att_url: str,
    tarball_path: Path | None, deadline: float | None,
    get_json: Callable[..., dict[str, Any] | None], get_bytes: Callable[..., bytes | None],
    verify_bundle: Callable[..., list[dict[str, Any]] | None],
    cache_dir: Path | None = None, cache_ttl: float = 86400.0,
) -> bool:
    """Shared attestation fetch & verification helper for check_release and preflight_manifest (M2, L19).

    Returns True when a new cache stamp was written (False on cache hit or no cache).
    """
    cache_key: str | None = None
    # M-10: only compute cache key (and probe `gh --version`) when attestation caching is enabled.
    if cache_dir is not None and cache_ttl > 0:
        cache_key = _attestation_cache_key(
            policy, package=package, version=version, sha512_hex=sha512_hex,
            tarball_url=tarball_url, att_url=att_url, deadline=deadline,
        )
        if _attestation_cache_hit(cache_dir, cache_key, cache_ttl):
            return False
    att_doc = _call_get_json(get_json, att_url, deadline=deadline)
    if att_doc is None:
        raise PendingConflict(f"{package}@{version} attestation URL returned 404")
    if not _matching_slsa_provenance(
        att_doc, policy, package=package, version=version, sha512_hex=sha512_hex,
        tarball_url=tarball_url, tarball_path=tarball_path, deadline=deadline,
        get_bytes=get_bytes, verify_bundle=verify_bundle,
    ):
        raise IncompleteRelease(f"{package}@{version} has no matching npm provenance attestation for {policy.repository} ({policy.environment})")
    if cache_key is not None:
        _attestation_cache_store(cache_dir, cache_key)
        return True
    return False


def _check_metadata_lightweight(
    policy: Policy, *, package: str, version: str, metadata: dict[str, Any], expected_sri: str | None,
) -> tuple[str, str, str]:
    if metadata.get("name") != package or metadata.get("version") != version:
        raise RegistryError(f"unexpected npm metadata for {package}@{version}")
    if metadata.get("deprecated"):
        raise IncompleteRelease(f"{package}@{version} is marked deprecated on npm")
    dist = metadata.get("dist")
    if not isinstance(dist, dict):
        raise RegistryError(f"{package}@{version} has malformed dist metadata")
    integrity = dist.get("integrity")
    sha512_hex = _sri_to_sha512_hex(integrity)
    if sha512_hex is None:
        raise IncompleteRelease(f"{package}@{version} has missing or invalid dist.integrity")
    if expected_sri is not None and integrity != expected_sri:
        raise IncompleteRelease(f"{package}@{version} dist.integrity mismatch: published={integrity!r}, local={expected_sri!r}")
    tarball = dist.get("tarball")
    if not isinstance(tarball, str) or not _same_origin(tarball, policy.base):
        raise IncompleteRelease(f"{package}@{version} has missing or off-origin dist.tarball")
    if package == "@bittensor/sdk":
        validate_optional_dependencies(metadata.get("optionalDependencies"), policy.platform_packages, version, f"@bittensor/sdk@{version}")
    att_meta = dist.get("attestations")
    if att_meta is not None and not isinstance(att_meta, dict):
        raise RegistryError(f"{package}@{version} dist.attestations is not an object")
    att_url = att_meta.get("url") if isinstance(att_meta, dict) else None
    # M2: absent dist.attestations.url is always PendingConflict (retryable exit 2),
    # distinct from a present-but-invalid/off-origin URL (policy mismatch exit 1).
    if att_url is None:
        raise PendingConflict(f"{package}@{version} dist.attestations not yet visible")
    if not isinstance(att_url, str) or not _same_origin(att_url, policy.base) or not urlsplit(att_url).path.startswith("/-/npm/v1/attestations/"):
        raise IncompleteRelease(f"{package}@{version} is missing a same-origin npm attestations URL")
    return sha512_hex, tarball, att_url


def _build_policy(
    version: str, *, allow_prerelease: bool, repository: str, repository_id: str | None,
    environment: str | None, workflows: tuple[str, ...] | None, expected_ref: str,
    expected_commit: str | tuple[str, ...] | None, registry: str, package_json: Path | None,
    platform_packages_override: tuple[str, ...] | None = None,
) -> tuple[Policy, tuple[str, ...]]:
    if not is_valid_semver(version, stable_only=not allow_prerelease):
        raise ValueError(f"{version!r} is not a valid {'semver' if allow_prerelease else 'stable X.Y.Z'} version")
    if repository_id is not None and not REPO_ID_RE.fullmatch(repository_id):
        raise ValueError(f"invalid --repository-id: {repository_id!r}")
    commits = None
    if expected_commit is not None:
        commits = (expected_commit,) if isinstance(expected_commit, str) else tuple(expected_commit)
        if any(not COMMIT_RE.fullmatch(c) for c in commits):
            raise ValueError(f"invalid --expected-commit: {commits!r}")
    base = validate_registry_url(registry)
    env = environment or default_environment(version)
    wfs = workflows or (RC_PUBLISHER_WORKFLOWS if env == "testnet" else STABLE_PUBLISHER_WORKFLOWS)
    plats, all_pkgs = (platform_packages_override, (*platform_packages_override, "@bittensor/sdk")) if platform_packages_override is not None else resolve_packages(package_json)
    return Policy(base, repository, repository_id, wfs, env, expected_ref, commits, plats), all_pkgs


def _newer_dist_tag(tags: dict[str, Any] | None, tag: str, version: str) -> str | None:
    """L9: single check for whether dist-tags[tag] holds any strictly newer SemVer version (including prereleases)."""
    cur = tags.get(tag) if isinstance(tags, dict) else None
    if isinstance(cur, str) and is_valid_semver(cur, allow_build=True) and compare_semver(cur, version, allow_build=True) > 0:
        return cur
    return None


def _load_verified_manifest(
    manifest_path: Path, *, version: str, package_json: Path | None,
    only_package: str | None, verified_manifest_sha256: str | None, deadline: float | None,
) -> tuple[Path, dict[str, Any]]:
    # M-10: enforce exact `manifest.json` filename so callers passing another filename fail loudly.
    if manifest_path.name != "manifest.json":
        raise ValueError(f"Expected manifest.json path, got {manifest_path.name!r}")
    dist_dir = manifest_path.resolve().parent
    if verified_manifest_sha256 is not None:
        return verify_ts_manifest(
            dist_dir, expected_version=version, expected_manifest_sha256=verified_manifest_sha256,
            package_json=package_json, only_package=only_package,
        )
    v_args = [
        "verify-manifest", "--dist-dir", str(dist_dir), "--expected-version", version,
        *(["--package-json", str(package_json)] if package_json else []),
        *(["--only-package", only_package] if only_package else []),
    ]
    return dist_dir, json.loads(_run_dist_lib(*v_args, deadline=deadline).stdout)


def check_rc_eligible(
    *, version: str, rc_version: str | None = None, registry: str = "https://registry.npmjs.org",
    package_json: Path | None = None, get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    deadline: float | None = None,
) -> tuple[bool, str]:
    """Check whether base `version` (and optional candidate `rc_version`) is eligible for a new RC on `next` (M4/L6/L9)."""
    pol, all_pkgs = _build_policy(
        version, allow_prerelease=False, repository="RaoFoundation/subtensor", repository_id=None, environment="mainnet",
        workflows=None, expected_ref="refs/heads/main", expected_commit=None,
        registry=registry, package_json=package_json,
    )
    if rc_version is not None:
        if not is_prerelease_semver(rc_version) or not rc_version.startswith(f"{version}-"):
            raise ValueError(f"invalid --rc-version {rc_version!r} for base version {version!r}")
    enc_ver = quote(version, safe="")
    packuments: dict[str, dict[str, Any] | None] = {}
    for pkg in all_pkgs:
        enc_pkg = quote(pkg, safe="@")
        pack = _fetch_packument(get_json, f"{pol.base}/{enc_pkg}", deadline=deadline)
        packuments[pkg] = pack
        tags = _extract_dist_tags(pack, pkg)
        newer = _newer_dist_tag(tags, "latest", version)
        if newer is not None:
            return False, f"npm {pkg} dist-tag 'latest' is already {newer}, newer than base version {version}"
        if rc_version is not None:
            newer_next = _newer_dist_tag(tags, "next", rc_version)
            if newer_next is not None:
                return False, f"npm {pkg} dist-tag 'next' is already {newer_next}, newer than candidate RC {rc_version}"
    found: list[str] = []
    for pkg in all_pkgs:
        enc_pkg = quote(pkg, safe="@")
        meta = _call_get_json(get_json, f"{pol.base}/{enc_pkg}/{enc_ver}", deadline=deadline)
        if meta is not None:
            found.append(f"{pkg}@{version}")
        elif _packument_lists_version(packuments[pkg], version, pkg):
            raise RegistryError(
                f"contradictory npm metadata for {pkg}@{version}: packument lists {version} "
                f"but version endpoint returned 404"
            )
    if found:
        return False, f"found existing npm packages at base version {version}: {', '.join(found)}"
    return True, f"RC eligible for base version {version}"


def check_release(
    *, version: str, allow_prerelease: bool = False, repository: str = "RaoFoundation/subtensor",
    repository_id: str | None = None, environment: str | None = None,
    workflows: tuple[str, ...] | None = None, expected_ref: str = "refs/heads/main",
    expected_commit: str | tuple[str, ...] | None = None, expected_tag: str | None = None,
    allow_superseded: bool = False, reject_older: bool = False,
    expected_manifest: Path | None = None, verified_manifest_sha256: str | None = None,
    attestation_cache_dir: Path | None = None, attestation_cache_ttl: float = 86400.0,
    registry: str = "https://registry.npmjs.org", package_json: Path | None = None,
    platform_packages_override: tuple[str, ...] | None = None, deadline: float | None = None,
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    get_bytes: Callable[..., bytes | None] = fetch_tarball_bytes,
    verify_bundle: Callable[..., list[dict[str, Any]] | None] = verify_bundle_with_gh,
    _packument_cache: dict[str, dict[str, Any] | None] | None = None,
    _json_cache: dict[str, dict[str, Any] | None] | None = None,
) -> list[str]:
    policy, all_pkgs = _build_policy(
        version, allow_prerelease=allow_prerelease, repository=repository, repository_id=repository_id,
        environment=environment, workflows=workflows, expected_ref=expected_ref, expected_commit=expected_commit,
        registry=registry, package_json=package_json, platform_packages_override=platform_packages_override,
    )
    pack_cache = {} if _packument_cache is None else _packument_cache
    json_cache = {} if _json_cache is None else _json_cache

    def cached_packument(url: str) -> dict[str, Any] | None:
        if url not in pack_cache:
            pack_cache[url] = _fetch_packument(get_json, url, deadline=deadline)
        return pack_cache[url]

    def cached_json(url: str) -> dict[str, Any] | None:
        if url not in json_cache:
            json_cache[url] = _call_get_json(get_json, url, deadline=deadline)
        return json_cache[url]

    expected_sris: dict[str, str] | None = None
    if expected_manifest is not None:
        dist_dir, manifest = _load_verified_manifest(
            expected_manifest, version=version, package_json=package_json,
            only_package=None, verified_manifest_sha256=verified_manifest_sha256, deadline=deadline,
        )
        expected_sris = {e["name"]: _local_tarball_sri(dist_dir / e["filename"]) for e in manifest["packages"]}

    if (allow_superseded or reject_older) and expected_tag == "latest" and is_valid_semver(version, stable_only=True):
        newer_pkgs: list[tuple[str, str]] = []
        for pkg in all_pkgs:
            tags = _extract_dist_tags(cached_packument(f"{policy.base}/{quote(pkg, safe='@')}"), pkg)
            latest = _newer_dist_tag(tags, "latest", version)
            if latest is not None:
                if reject_older:
                    raise RegistryError(f"npm {pkg} dist-tag 'latest' is already {latest}, newer than target {version}")
                newer_pkgs.append((pkg, latest))
        if allow_superseded and newer_pkgs:
            main_latest = next((v for p, v in newer_pkgs if p == "@bittensor/sdk"), None)
            if main_latest is not None and is_valid_semver(main_latest, stable_only=True):
                newer_meta = cached_json(f"{policy.base}/{quote('@bittensor/sdk', safe='@')}/{quote(main_latest, safe='')}")
                newer_opt = newer_meta.get("optionalDependencies") if isinstance(newer_meta, dict) else None
                if (
                    isinstance(newer_opt, dict)
                    and newer_opt
                    and set(policy.platform_packages).issubset(newer_opt.keys())
                    and all(isinstance(k, str) and k.startswith("@bittensor/sdk-") and v == main_latest for k, v in newer_opt.items())
                ):
                    try:
                        return check_release(
                            version=main_latest, repository=repository, repository_id=repository_id,
                            environment=policy.environment, workflows=policy.workflows,
                            expected_ref=expected_ref, expected_tag="latest", registry=registry,
                            attestation_cache_dir=attestation_cache_dir, attestation_cache_ttl=attestation_cache_ttl,
                            platform_packages_override=tuple(sorted(newer_opt)), deadline=deadline,
                            get_json=get_json, get_bytes=get_bytes, verify_bundle=verify_bundle,
                            _packument_cache=pack_cache, _json_cache=json_cache,
                        )
                    except IncompleteRelease:
                        pass
            adv_pkg, adv_ver = newer_pkgs[0]
            raise RegistryError(
                f"npm {adv_pkg} dist-tag 'latest' has already advanced to {adv_ver} (> {version}), "
                f"but {adv_ver} is incomplete on npm; finish publishing {adv_ver} instead of recovering {version}"
            )

    missing, checked, enc_ver = [], [], quote(version, safe="")
    for pkg in all_pkgs:
        enc_pkg = quote(pkg, safe="@")
        meta = cached_json(f"{policy.base}/{enc_pkg}/{enc_ver}")
        if meta is None:
            if expected_tag is not None and _packument_lists_version(cached_packument(f"{policy.base}/{enc_pkg}"), version, pkg):
                raise RegistryError(f"contradictory npm metadata for {pkg}@{version}: packument lists {version} but version endpoint returned 404")
            missing.append(pkg); continue
        sha512_hex, tarball, att_url = _check_metadata_lightweight(
            policy, package=pkg, version=version, metadata=meta,
            expected_sri=expected_sris.get(pkg) if expected_sris else None,
        )
        if expected_tag is not None:
            tags = _extract_dist_tags(cached_packument(f"{policy.base}/{enc_pkg}"), pkg)
            if not isinstance(tags, dict) or tags.get(expected_tag) != version:
                raise IncompleteRelease(f"{pkg} dist-tags[{expected_tag!r}] != {version!r}")
        checked.append((pkg, sha512_hex, tarball, att_url))
    if missing:
        raise IncompleteRelease(f"missing npm packages at {version}: {', '.join(missing)}")

    # Never use cache when verifying against an explicit approved manifest (upload/recovery path).
    eff_cache = None if expected_manifest is not None else attestation_cache_dir
    for pkg, sha512_hex, tarball, att_url in checked:
        _fetch_and_verify_attestations(
            policy, package=pkg, version=version, sha512_hex=sha512_hex, tarball_url=tarball,
            att_url=att_url, tarball_path=None, deadline=deadline,
            get_json=cached_json, get_bytes=get_bytes, verify_bundle=verify_bundle,
            cache_dir=eff_cache, cache_ttl=attestation_cache_ttl,
        )
    return [f"{pkg}@{version}" for pkg, *_ in checked]


def preflight_manifest(
    *, manifest_path: Path, version: str, tag: str, allow_prerelease: bool = False,
    repository: str = "RaoFoundation/subtensor", repository_id: str | None = None,
    environment: str | None = None, workflows: tuple[str, ...] | None = None,
    expected_ref: str = "refs/heads/main", expected_commit: str | tuple[str, ...] | None = None,
    only_package: str | None = None, allow_pending: bool = False,
    verified_manifest_sha256: str | None = None, registry: str = "https://registry.npmjs.org",
    package_json: Path | None = None, deadline: float | None = None,
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    verify_bundle: Callable[..., list[dict[str, Any]] | None] = verify_bundle_with_gh,
) -> dict[str, list[str]]:
    policy, _ = _build_policy(
        version, allow_prerelease=allow_prerelease, repository=repository, repository_id=repository_id,
        environment=environment, workflows=workflows, expected_ref=expected_ref, expected_commit=expected_commit,
        registry=registry, package_json=package_json,
    )
    validate_dist_tag(tag, version)
    dist_dir, manifest = _load_verified_manifest(
        manifest_path, version=version, package_json=package_json,
        only_package=only_package, verified_manifest_sha256=verified_manifest_sha256, deadline=deadline,
    )
    if only_package is not None and not any(e["name"] == only_package for e in manifest["packages"]):
        raise ValueError(f"Unknown --package {only_package!r} not in manifest")
    enc_ver, publish, skip, pending = quote(version, safe=""), [], [], []
    for entry in manifest["packages"]:
        pkg = entry["name"]
        if only_package is not None and pkg != only_package:
            continue
        tgz_path, enc_pkg = dist_dir / entry["filename"], quote(pkg, safe="@")
        packument = _fetch_packument(get_json, f"{policy.base}/{enc_pkg}", deadline=deadline)
        tags = _extract_dist_tags(packument, pkg)
        cur_tag = tags.get(tag) if isinstance(tags, dict) else None
        newer_tag = _newer_dist_tag(tags, tag, version)
        if newer_tag is not None:
            raise IncompleteRelease(f"refusing to move {pkg} dist-tag {tag!r} backward from newer version {newer_tag} to {version}")
        meta = _call_get_json(get_json, f"{policy.base}/{enc_pkg}/{enc_ver}", deadline=deadline)
        if meta is None:
            if _packument_lists_version(packument, version, pkg):
                if allow_pending:
                    pending.append(pkg); continue
                raise RegistryError(f"contradictory npm metadata for {pkg}@{version}: packument lists {version} but version endpoint returned 404")
            publish.append(pkg); continue
        local_sri = _local_tarball_sri(tgz_path)
        try:
            sha512_hex, tarball, att_url = _check_metadata_lightweight(
                policy, package=pkg, version=version, metadata=meta, expected_sri=local_sri,
            )
            _fetch_and_verify_attestations(
                policy, package=pkg, version=version, sha512_hex=sha512_hex, tarball_url=tarball,
                att_url=att_url, tarball_path=tgz_path, deadline=deadline,
                get_json=get_json, get_bytes=fetch_tarball_bytes, verify_bundle=verify_bundle,
            )
        except PendingConflict:
            if allow_pending:
                pending.append(pkg); continue
            raise
        if cur_tag != version:
            if allow_pending:
                pending.append(pkg); continue
            raise IncompleteRelease(
                f"{pkg}@{version} matches bytes/provenance, but dist-tag {tag!r} is {cur_tag!r}; "
                f"repair with: npm dist-tag add {pkg}@{version} {tag} "
                f"(requires separate maintainer auth, or Allow npm dist-tag with npm 11.x >= 11.21.0 or >= 12.2.0)"
            )
        skip.append(pkg)
    return {"publish": publish, "skip": skip, **({"pending": pending} if pending else {})}


def _preflight_with_wait(
    *, manifest_path: Path, tag: str, only_package: str | None,
    verified_manifest_sha256: str | None, wait_attempts: int, wait_interval_seconds: float,
    deadline: float | None, allow_pending_single: bool = False, expect_published: bool = False,
    common: dict[str, Any],
) -> tuple[int, dict[str, list[str]] | None]:
    """Single bounded retry loop shared by --match-published-dir, --preflight-manifest, and conflict backoff."""
    verified_sha = verified_manifest_sha256
    for attempt in range(1, wait_attempts + 1):
        if deadline is not None and time.time() >= deadline:
            print("could not verify npm release: job deadline reached while waiting for propagation", file=sys.stderr)
            return 2, None
        is_final = attempt == wait_attempts
        allow_pending = allow_pending_single if wait_attempts == 1 else (not is_final)
        try:
            plan = preflight_manifest(
                manifest_path=manifest_path, tag=tag, only_package=only_package,
                allow_pending=allow_pending, verified_manifest_sha256=verified_sha,
                deadline=deadline, **common,
            )
        except PendingConflict as err:
            print(f"could not verify npm release: {err}", file=sys.stderr)
            return 2, None
        pending = list(plan.get("pending") or [])
        if expect_published and plan.get("publish"):
            if not is_final:
                pending.extend(plan["publish"])
            else:
                print(f"could not verify npm release: conflicting publish not yet visible for {', '.join(plan['publish'])}", file=sys.stderr)
                return 2, None
        if not pending or (wait_attempts == 1 and allow_pending_single):
            return 0, plan
        if verified_sha is None:
            verified_sha = sha256_file(manifest_path)
        msg = f"npm publication metadata/attestations still pending for: {', '.join(pending)}"
        print(f"{msg} (attempt {attempt}/{wait_attempts}); retrying.", file=sys.stderr)
        if deadline is not None and time.time() + wait_interval_seconds >= deadline:
            print(f"could not verify npm release: {msg} (deadline reached)", file=sys.stderr)
            return 2, None
        time.sleep(wait_interval_seconds)
    return 2, None


def _run_helper_cli(argv: list[str]) -> int | None:
    if not argv:
        return None
    if argv[0] == "--semver":
        if len(argv) < 3:
            print("Usage: check-ts-release.py --semver <stable|valid|prerelease|compare|gte> <a> [b]", file=sys.stderr)
            return 2
        op, a = argv[1], argv[2]
        if op == "stable" and len(argv) == 3:
            return 0 if is_valid_semver(a, stable_only=True) else 1
        if op == "valid" and len(argv) == 3:
            return 0 if is_valid_semver(a) else 1
        if op == "prerelease" and len(argv) == 3:
            return 0 if is_prerelease_semver(a) else 1
        if op == "compare" and len(argv) == 4:
            try:
                print(compare_semver(a, argv[3]))
                return 0
            except ValueError as err:
                print(str(err), file=sys.stderr); return 2
        if op == "gte" and len(argv) == 4:
            return 0 if is_semver_gte(a, argv[3]) else 1
        print(f"Unknown or invalid --semver op: {argv[1:]}", file=sys.stderr)
        return 2
    if argv[0] == "--semver-batch":
        if len(argv) != 1:
            print(f"Unexpected arguments for --semver-batch: {argv[1:]}", file=sys.stderr)
            return 2
        try:
            items = json.loads(sys.stdin.read())
            if not isinstance(items, list):
                raise ValueError("--semver-batch expects a JSON array")
            results: list[Any] = []
            for item in items:
                if not isinstance(item, list) or len(item) < 2 or not isinstance(item[0], str):
                    raise ValueError(f"Invalid --semver-batch item: {item!r}")
                op = item[0]
                if op == "valid" and len(item) == 2:
                    results.append(isinstance(item[1], str) and is_valid_semver(item[1]))
                elif op == "stable" and len(item) == 2:
                    results.append(isinstance(item[1], str) and is_valid_semver(item[1], stable_only=True))
                elif op == "prerelease" and len(item) == 2:
                    results.append(isinstance(item[1], str) and is_prerelease_semver(item[1]))
                elif op == "gte" and len(item) == 3:
                    results.append(isinstance(item[1], str) and isinstance(item[2], str) and is_semver_gte(item[1], item[2]))
                elif op == "compare" and len(item) == 3 and isinstance(item[1], str) and isinstance(item[2], str):
                    results.append(compare_semver(item[1], item[2]))
                else:
                    raise ValueError(f"Unknown or invalid --semver-batch op: {item!r}")
            print(json.dumps(results))
            return 0
        except (ValueError, TypeError, json.JSONDecodeError) as err:
            print(str(err), file=sys.stderr); return 2
    if argv[0] == "--inspect-package":
        allow_private = False
        pos: list[str] = []
        for arg in argv[1:]:
            if arg == "--allow-private":
                allow_private = True
            elif arg.startswith("-"):
                print(f"Unknown --inspect-package option: {arg}", file=sys.stderr)
                return 2
            else:
                pos.append(arg)
        if len(pos) != 1:
            print("Usage: check-ts-release.py --inspect-package <package.json> [--allow-private]", file=sys.stderr)
            return 2
        try:
            print(json.dumps(inspect_package_json(Path(pos[0]), allow_private=allow_private)))
            return 0
        except (ValueError, OSError, json.JSONDecodeError) as err:
            print(str(err), file=sys.stderr); return 2
    if argv[0] == "--validate-publish-args":
        if len(argv) != 1:
            print(f"Unexpected arguments for --validate-publish-args: {argv[1:]}", file=sys.stderr)
            return 2
        try:
            payload = json.loads(sys.stdin.read())
            ver = payload["version"]
            if not is_valid_semver(ver):
                raise ValueError(f"--expected-version must be valid SemVer 2.0.0 (got {ver})")
            tag = validate_dist_tag(payload.get("tag"), ver)
            reg = validate_registry_url(payload["registry"])
            env = payload.get("environment") or default_environment(ver)
            repo_id = payload.get("repositoryId")
            if repo_id is not None and not REPO_ID_RE.fullmatch(repo_id):
                raise ValueError(f"Invalid --repository-id: {repo_id}")
            m_sha = payload.get("expectedManifestSha256")
            if m_sha is not None and not SHA256_RE.fullmatch(m_sha):
                raise ValueError("Invalid --expected-manifest-sha256")
            s_commit = payload.get("expectedSourceCommit")
            if s_commit is not None and not COMMIT_RE.fullmatch(s_commit):
                raise ValueError("Invalid --expected-source-commit")
            for c in payload.get("expectedCommits") or ():
                if not isinstance(c, str) or not COMMIT_RE.fullmatch(c):
                    raise ValueError(f"Invalid --expected-commit: {c}")
            npm_ver = payload.get("npmVersion")
            if npm_ver is not None:
                if not isinstance(npm_ver, str) or not is_valid_semver(npm_ver):
                    raise ValueError(f"Could not parse npm version as SemVer 2.0.0: {npm_ver}")
                if not payload.get("allowOldNpm") and not is_semver_gte(npm_ver, "11.5.1"):
                    raise ValueError(f"npm >= 11.5.1 is required for npm Trusted Publishing (OIDC); found {npm_ver}")
            print(json.dumps({"tag": tag, "registry": reg, "environment": env, "isPrerelease": is_prerelease_semver(ver)}))
            return 0
        except (ValueError, KeyError, TypeError, json.JSONDecodeError) as err:
            print(str(err), file=sys.stderr); return 2
    if argv[0] == "--resolve-targets":
        p = argparse.ArgumentParser(add_help=False)
        p.add_argument("--package-json", default=None)
        ns = p.parse_args(argv[1:])
        try:
            targets = resolve_targets(Path(ns.package_json) if ns.package_json else None)
        except (ValueError, OSError, json.JSONDecodeError) as err:
            print(str(err), file=sys.stderr); return 2
        plats = [t["name"] for t in targets]
        print(json.dumps({"targets": targets, "platformPackages": plats, "packages": [*plats, "@bittensor/sdk"]}))
        return 0
    if argv[0] == "--validate-optional-deps":
        if len(argv) != 1:
            print(f"Unexpected arguments for --validate-optional-deps: {argv[1:]}", file=sys.stderr)
            return 2
        try:
            payload = json.loads(sys.stdin.read())
            plats = tuple(payload["platformPackages"])
            validate_optional_dependencies(
                payload.get("optionalDependencies"), plats, payload["version"], payload.get("label", "package.json")
            )
        except (IncompleteRelease, RegistryError, ValueError, KeyError, TypeError, json.JSONDecodeError) as err:
            print(str(err), file=sys.stderr); return 2
        return 0
    return None


def main() -> int:
    helper_rc = _run_helper_cli(sys.argv[1:])
    if helper_rc is not None:
        return helper_rc

    p = argparse.ArgumentParser(description=__doc__)
    defaults = {"--repository": "RaoFoundation/subtensor", "--expected-ref": "refs/heads/main", "--tag": "latest", "--registry": "https://registry.npmjs.org"}
    for flag in ("--version", "--rc-version", "--repository", "--repository-id", "--environment", "--expected-ref", "--expected-tag", "--expected-manifest", "--package-json", "--preflight-manifest", "--match-published-dir", "--verified-manifest-sha256", "--package", "--tag", "--registry", "--attestation-cache-dir"):
        p.add_argument(flag, required=(flag == "--version"), default=defaults.get(flag))
    for flag in ("--allow-prerelease", "--allow-superseded", "--reject-older", "--rc-eligible", "--allow-pending", "--expect-published"):
        p.add_argument(flag, action="store_true")
    p.add_argument("--workflow", action="append", default=None)
    p.add_argument("--expected-commit", action="append", default=None)
    p.add_argument("--wait-attempts", type=int, default=1)
    p.add_argument("--wait-interval-seconds", type=float, default=10.0)
    p.add_argument("--attestation-cache-ttl-seconds", type=float, default=86400.0)
    p.add_argument("--deadline", type=float, default=None, help="Unix epoch deadline after which retry loops and subprocesses abort cleanly (exit 2).")
    args = p.parse_args()
    if args.wait_attempts < 1:
        print("--wait-attempts must be >= 1", file=sys.stderr); return 2
    if not math.isfinite(args.wait_interval_seconds) or args.wait_interval_seconds < 0:
        print("--wait-interval-seconds must be a finite number >= 0", file=sys.stderr); return 2
    if not math.isfinite(args.attestation_cache_ttl_seconds) or args.attestation_cache_ttl_seconds < 0:
        print("--attestation-cache-ttl-seconds must be a finite number >= 0", file=sys.stderr); return 2
    if args.deadline is not None and (not math.isfinite(args.deadline) or args.deadline <= 0):
        print("--deadline must be a finite positive timestamp", file=sys.stderr); return 2
    common = dict(
        version=args.version, allow_prerelease=args.allow_prerelease, repository=args.repository,
        repository_id=args.repository_id or None, environment=args.environment,
        workflows=tuple(args.workflow) if args.workflow else None, expected_ref=args.expected_ref,
        expected_commit=tuple(args.expected_commit) if args.expected_commit else None,
        registry=args.registry, package_json=Path(args.package_json) if args.package_json else None,
    )
    try:
        if args.rc_eligible:
            eligible, reason = check_rc_eligible(
                version=args.version, rc_version=args.rc_version, registry=args.registry,
                package_json=common["package_json"], deadline=args.deadline,
            )
            print(reason, file=sys.stdout if eligible else sys.stderr)
            return 0 if eligible else 1
        if args.match_published_dir:
            rc, _ = _preflight_with_wait(
                manifest_path=Path(args.match_published_dir) / "manifest.json", tag=args.tag,
                only_package=None, verified_manifest_sha256=args.verified_manifest_sha256,
                wait_attempts=args.wait_attempts, wait_interval_seconds=args.wait_interval_seconds,
                deadline=args.deadline, common=common,
            )
            return rc
        if args.preflight_manifest:
            rc, plan = _preflight_with_wait(
                manifest_path=Path(args.preflight_manifest), tag=args.tag,
                only_package=args.package, verified_manifest_sha256=args.verified_manifest_sha256,
                wait_attempts=args.wait_attempts, wait_interval_seconds=args.wait_interval_seconds,
                deadline=args.deadline, allow_pending_single=args.allow_pending,
                expect_published=args.expect_published, common=common,
            )
            if rc == 0 and plan is not None:
                print(json.dumps(plan))
            return rc
    except TargetConfigError as err:
        print(f"invalid npm target configuration: {err}", file=sys.stderr); return 2
    except PendingConflict as err:
        print(f"could not verify npm release: {err}", file=sys.stderr); return 2
    except IncompleteRelease as err:
        print(f"npm release incomplete: {err}", file=sys.stderr); return 1
    except (RegistryError, ValueError, OSError) as err:
        print(f"could not verify npm release: {err}", file=sys.stderr); return 2

    code, msg = 2, "could not verify npm release: no attempts executed"
    for attempt in range(1, args.wait_attempts + 1):
        if args.deadline is not None and time.time() >= args.deadline:
            print("could not verify npm release: job deadline reached before post-publish verification completed", file=sys.stderr)
            return 2
        try:
            verified = check_release(
                expected_tag=args.expected_tag, allow_superseded=args.allow_superseded,
                reject_older=args.reject_older,
                expected_manifest=Path(args.expected_manifest) if args.expected_manifest else None,
                verified_manifest_sha256=args.verified_manifest_sha256,
                attestation_cache_dir=Path(args.attestation_cache_dir) if args.attestation_cache_dir else None,
                attestation_cache_ttl=args.attestation_cache_ttl_seconds,
                deadline=args.deadline, **common,
            )
            print(f"verified {len(verified)} attested npm packages at {verified[0].rsplit('@', 1)[1]}"); return 0
        except TargetConfigError as err:
            print(f"invalid npm target configuration: {err}", file=sys.stderr); return 2
        except PendingConflict as err:
            code, msg = 2, f"could not verify npm release: {err}"
        except IncompleteRelease as err:
            code, msg = 1, f"npm release incomplete: {err}"
        except (RegistryError, ValueError, OSError) as err:
            code, msg = 2, f"could not verify npm release: {err}"
            if isinstance(err, ValueError):
                print(msg, file=sys.stderr); return 2
        if attempt < args.wait_attempts:
            if args.deadline is not None and time.time() + args.wait_interval_seconds >= args.deadline:
                print(f"{msg} (deadline reached)", file=sys.stderr); return 2
            print(f"{msg} (attempt {attempt}/{args.wait_attempts}); retrying.", file=sys.stderr)
            time.sleep(args.wait_interval_seconds)
    print(msg, file=sys.stderr); return code


if __name__ == "__main__":
    raise SystemExit(main())
