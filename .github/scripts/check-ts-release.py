#!/usr/bin/env python3
"""Verify @bittensor/sdk releases and preflight npm publishes (single source of truth).

Trust boundary:
  Fetches npm metadata/packuments/attestations over no-redirect HTTPS TLS; runs
  `gh attestation verify --bundle --format json` (fail-closed) as cryptographic
  authority (Fulcio CA chain, Rekor log, DSSE signature, SHA-512 tarball digest,
  repo, ref, runner, signer workflow); reads only Fulcio .1.23/.1.24 (omitted
  from `gh` JSON) via `cryptography.x509` with canonical DER decoding.

Exit codes: 0 ok | 1 incomplete/policy mismatch | 2 invalid args or registry/verifier error.
"""

from __future__ import annotations

import argparse, base64, binascii, hashlib, http.client, json, re, shutil, subprocess, sys, tempfile, time
from collections.abc import Callable
from functools import lru_cache
from pathlib import Path
from typing import Any, NamedTuple
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

DIST_LIB_JS = Path(__file__).resolve().with_name("ts-dist-lib.cjs")
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
STABLE_PUBLISHER_WORKFLOWS = ("release-train.yml", "watch-mainnet-release.yml", "publish-ts-stable.yml")
RC_PUBLISHER_WORKFLOWS = ("release-train.yml",)
STATEMENT_TYPE, SLSA_PREDICATE = "https://in-toto.io/Statement/v1", "https://slsa.dev/provenance/v1"
GH_OIDC_ISSUER = "https://token.actions.githubusercontent.com"
OID_DEPLOY_ENV, OID_OIDC_SUB = "1.3.6.1.4.1.57264.1.23", "1.3.6.1.4.1.57264.1.24"
MAX_RESPONSE_SIZE, MAX_TARBALL_SIZE = 10 * 1024 * 1024, 128 * 1024 * 1024
_GH_TRANSIENT_RE = re.compile(r"tuf|trusted root|timeout|timed out|connection|network|dial tcp|no such host|tls|eof|50[0-9]|429|rate limit|unknown flag|not logged in|permission denied", re.I)
_GH_REJECT_RE = re.compile(r"verification failed|failed to verify|no attestations|digest|subject|certificate|signature|issuer|signer|source-ref|source-digest|self-hosted|rekor|predicate|bundle", re.I)


class RegistryError(RuntimeError):
    """Registry, network, or cryptographic verifier error (exit 2)."""


class IncompleteRelease(RuntimeError):
    """Missing, deprecated, downgraded, or policy-violating release (exit 1)."""


class PendingConflict(IncompleteRelease):
    """Transient npm propagation lag during bounded EPUBLISHCONFLICT recovery."""


class Policy(NamedTuple):
    base: str
    repository: str
    workflows: tuple[str, ...]
    environment: str
    expected_ref: str
    expected_commits: tuple[str, ...] | None
    platform_packages: tuple[str, ...]


class _NoRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        raise RegistryError(f"refusing HTTP {code} redirect from {req.full_url} to {newurl}")


_OPENER = build_opener(_NoRedirectHandler())


def _run_dist_lib(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    try:
        res = subprocess.run(["node", str(DIST_LIB_JS), *args], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired) as err:
        raise RegistryError(f"ts-dist-lib.cjs failed to run: {err}") from err
    if check and res.returncode != 0:
        msg = (res.stderr or res.stdout or "").strip()
        if res.returncode == 2:
            raise ValueError(msg or f"ts-dist-lib.cjs failed: {args}")
        raise RegistryError(msg or f"ts-dist-lib.cjs exited {res.returncode}")
    return res


@lru_cache(maxsize=256)
def is_valid_semver(version: str, *, stable_only: bool = False) -> bool:
    res = _run_dist_lib("semver", "stable" if stable_only else "valid", version, check=False)
    if res.returncode in (0, 1):
        return res.returncode == 0
    raise RegistryError((res.stderr or res.stdout or f"semver check failed ({res.returncode})").strip())


@lru_cache(maxsize=256)
def is_prerelease_semver(version: str) -> bool:
    res = _run_dist_lib("semver", "prerelease", version, check=False)
    if res.returncode in (0, 1):
        return res.returncode == 0
    raise RegistryError((res.stderr or res.stdout or f"semver prerelease check failed ({res.returncode})").strip())


@lru_cache(maxsize=256)
def compare_semver(a: str, b: str) -> int:
    return int(_run_dist_lib("semver", "compare", a, b).stdout.strip())


def resolve_packages(package_json: Path | None = None) -> tuple[tuple[str, ...], tuple[str, ...]]:
    data = json.loads(_run_dist_lib("targets", *(["--package-json", str(package_json)] if package_json else [])).stdout)
    return tuple(data["platformPackages"]), tuple(data["packages"])


PLATFORM_PACKAGES, PACKAGES = resolve_packages()


def _fetch_bytes(url: str, *, max_bytes: int, accept: str, timeout: int = 30) -> bytes | None:
    req = Request(url, headers={"Accept": accept, "User-Agent": "subtensor-ts-release-check/1"})
    try:
        with _OPENER.open(req, timeout=timeout) as resp:
            data = resp.read(max_bytes + 1)
    except HTTPError as err:
        if err.code == 404:
            return None
        raise RegistryError(f"{url} returned HTTP {err.code}") from err
    except RegistryError:
        raise
    except (OSError, URLError, http.client.HTTPException) as err:
        raise RegistryError(f"could not fetch {url}: {err}") from err
    if len(data) > max_bytes:
        raise RegistryError(f"{url} exceeded response size limit ({max_bytes} bytes)")
    return data


def fetch_json(url: str, *, timeout: int = 30, accept: str = "application/json") -> dict[str, Any] | None:
    data = _fetch_bytes(url, max_bytes=MAX_RESPONSE_SIZE, accept=accept, timeout=timeout)
    if data is None:
        return None
    try:
        val = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError) as err:
        raise RegistryError(f"{url} did not return valid JSON") from err
    if not isinstance(val, dict):
        raise RegistryError(f"{url} did not return a JSON object")
    return val


def fetch_tarball_bytes(url: str) -> bytes | None:
    return _fetch_bytes(url, max_bytes=MAX_TARBALL_SIZE, accept="application/octet-stream")


def _fetch_packument(get_json: Callable[..., dict[str, Any] | None], url: str) -> dict[str, Any] | None:
    return fetch_json(url, accept="application/vnd.npm.install-v1+json") if get_json is fetch_json else get_json(url)


def encode_canonical_der_utf8(text: str) -> bytes:
    raw = text.encode("utf-8")
    ln = len(raw)
    if ln < 0x80:
        hdr = bytes([0x0C, ln])
    elif ln < 0x100:
        hdr = bytes([0x0C, 0x81, ln])
    elif ln < 0x10000:
        hdr = bytes([0x0C, 0x82]) + ln.to_bytes(2, "big")
    else:
        raise ValueError("DER UTF8String exceeds 65535 bytes")
    return hdr + raw


def _decode_canonical_der_utf8(raw: bytes) -> str:
    if not isinstance(raw, bytes) or len(raw) < 2 or raw[0] != 0x0C:
        raise ValueError("expected DER UTF8String tag 0x0C")
    if raw[1] < 0x80:
        off, ln = 2, raw[1]
    else:
        n = raw[1] & 0x7F
        if n not in (1, 2) or 2 + n > len(raw):
            raise ValueError("invalid DER UTF8String length")
        off, ln = 2 + n, int.from_bytes(raw[2 : 2 + n], "big")
        if ln < 0x80 or (n == 2 and ln < 0x100):
            raise ValueError("non-canonical DER UTF8String length")
    if off + ln != len(raw):
        raise ValueError("DER UTF8String length mismatch")
    return raw[off:].decode("utf-8")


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
    return out[0], out[1]


def verify_bundle_with_gh(
    tarball_path: Path, bundle: dict[str, Any], *, repository: str,
    expected_ref: str, expected_commits: tuple[str, ...] | None, timeout: int = 30,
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
        if _GH_TRANSIENT_RE.search(stderr) or not _GH_REJECT_RE.search(stderr):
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
    tarball_url: str, tarball_path: Path | None,
    get_bytes: Callable[[str], bytes | None], verify_bundle: Callable[..., list[dict[str, Any]] | None],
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
                raw = get_bytes(tarball_url)
                if raw is None:
                    raise RegistryError(f"tarball URL returned 404: {tarball_url}")
                if hashlib.sha512(raw).hexdigest() != sha512_hex:
                    return False
                with tempfile.NamedTemporaryFile(suffix=".tgz", delete=False) as tf:
                    tf.write(raw); cached_tmp = Path(tf.name)
                target = cached_tmp
            verified = verify_bundle(target, bundle, repository=policy.repository, expected_ref=policy.expected_ref, expected_commits=policy.expected_commits)
            if verified and _gh_result_matches(verified, policy, expected_purl=expected_purl, sha512_hex=sha512_hex):
                return True
        return False
    finally:
        if cached_tmp is not None:
            cached_tmp.unlink(missing_ok=True)


def _check_metadata_lightweight(
    policy: Policy, *, package: str, version: str, metadata: dict[str, Any], expected_sri: str | None, allow_pending: bool,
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
        opt = metadata.get("optionalDependencies")
        if opt is not None and not isinstance(opt, dict):
            raise RegistryError(f"@bittensor/sdk@{version} optionalDependencies is not an object")
        if opt != {plat: version for plat in policy.platform_packages}:
            raise IncompleteRelease(f"@bittensor/sdk@{version} optionalDependencies mismatch: {opt!r}")
    att_meta = dist.get("attestations")
    if att_meta is not None and not isinstance(att_meta, dict):
        raise RegistryError(f"{package}@{version} dist.attestations is not an object")
    att_url = att_meta.get("url") if isinstance(att_meta, dict) else None
    if att_url is None and allow_pending:
        raise PendingConflict(f"{package}@{version} dist.attestations not yet visible")
    if not isinstance(att_url, str) or not _same_origin(att_url, policy.base) or not urlsplit(att_url).path.startswith("/-/npm/v1/attestations/"):
        raise IncompleteRelease(f"{package}@{version} is missing a same-origin npm attestations URL")
    return sha512_hex, tarball, att_url


def _build_policy(
    version: str, *, allow_prerelease: bool, repository: str, environment: str | None,
    workflows: tuple[str, ...] | None, expected_ref: str, expected_commit: str | tuple[str, ...] | None,
    registry: str, package_json: Path | None, platform_packages_override: tuple[str, ...] | None = None,
) -> tuple[Policy, tuple[str, ...]]:
    if not is_valid_semver(version, stable_only=not allow_prerelease):
        raise ValueError(f"{version!r} is not a valid {'semver' if allow_prerelease else 'stable X.Y.Z'} version")
    commits = None
    if expected_commit is not None:
        commits = (expected_commit,) if isinstance(expected_commit, str) else tuple(expected_commit)
        if any(not COMMIT_RE.fullmatch(c) for c in commits):
            raise ValueError(f"invalid --expected-commit: {commits!r}")
    base = registry.rstrip("/")
    parts = urlsplit(base)
    if not parts.netloc or (parts.scheme != "https" and not (parts.scheme == "http" and parts.hostname in ("127.0.0.1", "localhost"))):
        raise ValueError(f"invalid or non-HTTPS npm registry URL: {registry!r}")
    env = environment or ("testnet" if is_prerelease_semver(version) else "mainnet")
    wfs = workflows or (RC_PUBLISHER_WORKFLOWS if env == "testnet" else STABLE_PUBLISHER_WORKFLOWS)
    plats, all_pkgs = (platform_packages_override, (*platform_packages_override, "@bittensor/sdk")) if platform_packages_override is not None else resolve_packages(package_json)
    return Policy(base, repository, wfs, env, expected_ref, commits, plats), all_pkgs


def any_package_exists(
    *, version: str, registry: str = "https://registry.npmjs.org",
    packages: tuple[str, ...] = PACKAGES, get_json: Callable[..., dict[str, Any] | None] = fetch_json,
) -> list[str]:
    pol, _ = _build_policy(version, allow_prerelease=False, repository="RaoFoundation/subtensor", environment="mainnet", workflows=None, expected_ref="refs/heads/main", expected_commit=None, registry=registry, package_json=None)
    enc_ver = quote(version, safe="")
    return [f"{p}@{version}" for p in packages if get_json(f"{pol.base}/{quote(p, safe='@')}/{enc_ver}") is not None]


def check_rc_eligible(
    *, version: str, registry: str = "https://registry.npmjs.org",
    package_json: Path | None = None, get_json: Callable[..., dict[str, Any] | None] = fetch_json,
) -> tuple[bool, str]:
    pol, all_pkgs = _build_policy(
        version, allow_prerelease=False, repository="RaoFoundation/subtensor", environment="mainnet",
        workflows=None, expected_ref="refs/heads/main", expected_commit=None,
        registry=registry, package_json=package_json,
    )
    for pkg in all_pkgs:
        tags = _extract_dist_tags(_fetch_packument(get_json, f"{pol.base}/{quote(pkg, safe='@')}"), pkg)
        latest = tags.get("latest") if isinstance(tags, dict) else None
        if isinstance(latest, str) and is_valid_semver(latest, stable_only=True) and compare_semver(latest, version) > 0:
            return False, f"npm {pkg} dist-tag 'latest' is already {latest}, newer than base version {version}"
    found = any_package_exists(version=version, registry=registry, packages=all_pkgs, get_json=get_json)
    if found:
        return False, f"found existing npm packages at base version {version}: {', '.join(found)}"
    return True, f"RC eligible for base version {version}"


def check_release(
    *, version: str, allow_prerelease: bool = False, repository: str = "RaoFoundation/subtensor",
    environment: str | None = None, workflows: tuple[str, ...] | None = None, expected_ref: str = "refs/heads/main",
    expected_commit: str | tuple[str, ...] | None = None, expected_tag: str | None = None,
    allow_superseded: bool = False, reject_older: bool = False,
    registry: str = "https://registry.npmjs.org", package_json: Path | None = None,
    platform_packages_override: tuple[str, ...] | None = None,
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    get_bytes: Callable[[str], bytes | None] = fetch_tarball_bytes,
    verify_bundle: Callable[..., list[dict[str, Any]] | None] = verify_bundle_with_gh,
) -> list[str]:
    policy, all_pkgs = _build_policy(
        version, allow_prerelease=allow_prerelease, repository=repository, environment=environment,
        workflows=workflows, expected_ref=expected_ref, expected_commit=expected_commit,
        registry=registry, package_json=package_json, platform_packages_override=platform_packages_override,
    )
    if (allow_superseded or reject_older) and expected_tag == "latest" and is_valid_semver(version, stable_only=True):
        if reject_older:
            for pkg in all_pkgs:
                tags = _extract_dist_tags(_fetch_packument(get_json, f"{policy.base}/{quote(pkg, safe='@')}"), pkg)
                latest = tags.get("latest") if isinstance(tags, dict) else None
                if isinstance(latest, str) and is_valid_semver(latest, stable_only=True) and compare_semver(latest, version) > 0:
                    raise RegistryError(f"npm {pkg} dist-tag 'latest' is already {latest}, newer than target {version}")
        if allow_superseded:
            tags = _extract_dist_tags(_fetch_packument(get_json, f"{policy.base}/{quote('@bittensor/sdk', safe='@')}"), "@bittensor/sdk")
            latest = tags.get("latest") if isinstance(tags, dict) else None
            if isinstance(latest, str) and is_valid_semver(latest, stable_only=True) and compare_semver(latest, version) > 0:
                newer_meta = get_json(f"{policy.base}/{quote('@bittensor/sdk', safe='@')}/{quote(latest, safe='')}")
                newer_opt = newer_meta.get("optionalDependencies") if isinstance(newer_meta, dict) else None
                if isinstance(newer_opt, dict) and newer_opt and all(isinstance(k, str) and k.startswith("@bittensor/sdk-") and v == latest for k, v in newer_opt.items()):
                    try:
                        return check_release(
                            version=latest, repository=repository, environment=policy.environment, workflows=policy.workflows,
                            expected_ref=expected_ref, expected_tag="latest", registry=registry,
                            platform_packages_override=tuple(sorted(newer_opt)),
                            get_json=get_json, get_bytes=get_bytes, verify_bundle=verify_bundle,
                        )
                    except IncompleteRelease:
                        pass

    missing, checked, enc_ver = [], [], quote(version, safe="")
    for pkg in all_pkgs:
        enc_pkg = quote(pkg, safe="@")
        meta = get_json(f"{policy.base}/{enc_pkg}/{enc_ver}")
        if meta is None:
            missing.append(pkg); continue
        sha512_hex, tarball, att_url = _check_metadata_lightweight(policy, package=pkg, version=version, metadata=meta, expected_sri=None, allow_pending=False)
        if expected_tag is not None:
            tags = _extract_dist_tags(_fetch_packument(get_json, f"{policy.base}/{enc_pkg}"), pkg)
            if not isinstance(tags, dict) or tags.get(expected_tag) != version:
                raise IncompleteRelease(f"{pkg} dist-tags[{expected_tag!r}] != {version!r}")
        checked.append((pkg, sha512_hex, tarball, att_url))
    if missing:
        raise IncompleteRelease(f"missing npm packages at {version}: {', '.join(missing)}")

    for pkg, sha512_hex, tarball, att_url in checked:
        att_doc = get_json(att_url)
        if att_doc is None:
            raise PendingConflict(f"{pkg}@{version} attestation URL returned 404")
        if not _matching_slsa_provenance(att_doc, policy, package=pkg, version=version, sha512_hex=sha512_hex, tarball_url=tarball, tarball_path=None, get_bytes=get_bytes, verify_bundle=verify_bundle):
            raise IncompleteRelease(f"{pkg}@{version} has no matching npm provenance attestation for {policy.repository} ({policy.environment})")
    return [f"{pkg}@{version}" for pkg, *_ in checked]


def _load_preflight_manifest(
    manifest_path: Path, *, version: str, all_pkgs: tuple[str, ...],
    package_json: Path | None, verified_manifest_sha256: str | None,
) -> dict[str, Any]:
    dist_dir = manifest_path.resolve().parent
    if verified_manifest_sha256 is None:
        v_args = ["verify-manifest", "--dist-dir", str(dist_dir), "--expected-version", version, *(["--package-json", str(package_json)] if package_json else [])]
        return json.loads(_run_dist_lib(*v_args).stdout)
    if not SHA256_RE.fullmatch(verified_manifest_sha256):
        raise ValueError(f"invalid --verified-manifest-sha256: {verified_manifest_sha256!r}")
    raw = manifest_path.read_bytes()
    actual = hashlib.sha256(raw).hexdigest()
    if actual != verified_manifest_sha256:
        raise ValueError(f"manifest.json SHA-256 mismatch: expected {verified_manifest_sha256}, got {actual}")
    try:
        manifest = json.loads(raw)
    except (UnicodeDecodeError, json.JSONDecodeError) as err:
        raise ValueError(f"invalid manifest.json: {err}") from err
    if not isinstance(manifest, dict) or manifest.get("schema") != 1 or manifest.get("version") != version or not isinstance(manifest.get("packages"), list):
        raise ValueError("Invalid manifest.json schema or version")
    entries = manifest["packages"]
    if tuple(e.get("name") for e in entries if isinstance(e, dict)) != all_pkgs:
        raise ValueError("manifest.json package list mismatch")
    for entry in entries:
        fn = entry.get("filename")
        sha = entry.get("sha256")
        if not isinstance(fn, str) or not fn or "/" in fn or "\\" in fn or fn in (".", ".."):
            raise ValueError(f"Invalid filename in manifest: {fn!r}")
        if not isinstance(sha, str) or not SHA256_RE.fullmatch(sha):
            raise ValueError(f"Invalid sha256 in manifest for {entry.get('name')}: {sha!r}")
        tgz_path = dist_dir / fn
        if tgz_path.parent != dist_dir or tgz_path.is_symlink() or not tgz_path.is_file():
            raise ValueError(f"Invalid or non-regular tarball path in manifest: {fn!r}")
        if isinstance(entry.get("bytes"), int) and tgz_path.stat().st_size != entry["bytes"]:
            raise ValueError(f"Size mismatch for {fn}: manifest={entry['bytes']}, actual={tgz_path.stat().st_size}")
    return manifest


def preflight_manifest(
    *, manifest_path: Path, version: str, tag: str, allow_prerelease: bool = False,
    repository: str = "RaoFoundation/subtensor", environment: str | None = None,
    workflows: tuple[str, ...] | None = None, expected_ref: str = "refs/heads/main",
    expected_commit: str | tuple[str, ...] | None = None, only_package: str | None = None,
    allow_pending: bool = False, verified_manifest_sha256: str | None = None,
    registry: str = "https://registry.npmjs.org", package_json: Path | None = None,
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    verify_bundle: Callable[..., list[dict[str, Any]] | None] = verify_bundle_with_gh,
) -> dict[str, list[str]]:
    policy, all_pkgs = _build_policy(
        version, allow_prerelease=allow_prerelease, repository=repository, environment=environment,
        workflows=workflows, expected_ref=expected_ref, expected_commit=expected_commit,
        registry=registry, package_json=package_json,
    )
    dist_dir = manifest_path.resolve().parent
    manifest = _load_preflight_manifest(
        manifest_path, version=version, all_pkgs=all_pkgs,
        package_json=package_json, verified_manifest_sha256=verified_manifest_sha256,
    )
    enc_ver, publish, skip, pending = quote(version, safe=""), [], [], []
    for entry in manifest["packages"]:
        pkg = entry["name"]
        if only_package is not None and pkg != only_package:
            continue
        tgz_path, enc_pkg = dist_dir / entry["filename"], quote(pkg, safe="@")
        tags = _extract_dist_tags(_fetch_packument(get_json, f"{policy.base}/{enc_pkg}"), pkg)
        cur_tag = tags.get(tag) if isinstance(tags, dict) else None
        if isinstance(cur_tag, str) and is_valid_semver(cur_tag) and compare_semver(cur_tag, version) > 0:
            raise IncompleteRelease(f"refusing to move {pkg} dist-tag {tag!r} backward from newer version {cur_tag} to {version}")
        meta = get_json(f"{policy.base}/{enc_pkg}/{enc_ver}")
        if meta is None:
            publish.append(pkg); continue
        tgz_bytes = tgz_path.read_bytes()
        if verified_manifest_sha256 is not None and hashlib.sha256(tgz_bytes).hexdigest() != entry["sha256"]:
            raise ValueError(f"Checksum mismatch for {entry['filename']}")
        local_sri = "sha512-" + base64.b64encode(hashlib.sha512(tgz_bytes).digest()).decode("ascii")
        try:
            sha512_hex, tarball, att_url = _check_metadata_lightweight(policy, package=pkg, version=version, metadata=meta, expected_sri=local_sri, allow_pending=allow_pending)
            att_doc = get_json(att_url)
            if att_doc is None:
                raise PendingConflict(f"{pkg}@{version} attestation URL returned 404")
            if not _matching_slsa_provenance(att_doc, policy, package=pkg, version=version, sha512_hex=sha512_hex, tarball_url=tarball, tarball_path=tgz_path, get_bytes=fetch_tarball_bytes, verify_bundle=verify_bundle):
                raise IncompleteRelease(f"{pkg}@{version} has no matching npm provenance attestation for {policy.repository} ({policy.environment})")
        except PendingConflict:
            if allow_pending:
                pending.append(pkg); continue
            raise
        if cur_tag != version:
            if allow_pending:
                pending.append(pkg); continue
            raise IncompleteRelease(f"{pkg}@{version} matches bytes/provenance, but dist-tag {tag!r} is {cur_tag!r}; repair with: npm dist-tag add {pkg}@{version} {tag}")
        skip.append(pkg)
    return {"publish": publish, "skip": skip, **({"pending": pending} if pending else {})}


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    defaults = {"--repository": "RaoFoundation/subtensor", "--expected-ref": "refs/heads/main", "--tag": "latest", "--registry": "https://registry.npmjs.org"}
    for flag in ("--version", "--repository", "--environment", "--expected-ref", "--expected-tag", "--package-json", "--preflight-manifest", "--match-published-dir", "--verified-manifest-sha256", "--package", "--tag", "--registry"):
        p.add_argument(flag, required=(flag == "--version"), default=defaults.get(flag))
    for flag in ("--allow-prerelease", "--allow-superseded", "--reject-older", "--any-exists", "--rc-eligible", "--allow-pending"):
        p.add_argument(flag, action="store_true")
    p.add_argument("--workflow", action="append", default=None)
    p.add_argument("--expected-commit", action="append", default=None)
    p.add_argument("--wait-attempts", type=int, default=1)
    p.add_argument("--wait-interval-seconds", type=float, default=10.0)
    args = p.parse_args()
    if args.wait_attempts < 1:
        print("--wait-attempts must be >= 1", file=sys.stderr); return 2
    common = dict(
        version=args.version, allow_prerelease=args.allow_prerelease, repository=args.repository,
        environment=args.environment, workflows=tuple(args.workflow) if args.workflow else None,
        expected_ref=args.expected_ref, expected_commit=tuple(args.expected_commit) if args.expected_commit else None,
        registry=args.registry, package_json=Path(args.package_json) if args.package_json else None,
    )
    try:
        if args.rc_eligible:
            eligible, reason = check_rc_eligible(version=args.version, registry=args.registry, package_json=common["package_json"])
            print(reason, file=sys.stdout if eligible else sys.stderr)
            return 0 if eligible else 1
        if args.any_exists:
            _, all_pkgs = resolve_packages(common["package_json"])
            found = any_package_exists(version=args.version, registry=args.registry, packages=all_pkgs)
            if found:
                print(f"found existing npm packages: {', '.join(found)}"); return 0
            return 1
        if args.match_published_dir:
            mpath = Path(args.match_published_dir) / "manifest.json"
            verified_sha = args.verified_manifest_sha256
            for attempt in range(1, args.wait_attempts + 1):
                plan = preflight_manifest(
                    manifest_path=mpath, tag=args.tag, allow_pending=True,
                    verified_manifest_sha256=verified_sha, **common,
                )
                pending = plan.get("pending") or []
                if not pending:
                    return 0
                if verified_sha is None:
                    verified_sha = hashlib.sha256(mpath.read_bytes()).hexdigest()
                msg = f"npm publication metadata/attestations still pending for: {', '.join(pending)}"
                if attempt < args.wait_attempts:
                    print(f"{msg} (attempt {attempt}/{args.wait_attempts}); retrying.", file=sys.stderr)
                    time.sleep(args.wait_interval_seconds)
                else:
                    print(f"could not verify npm release: {msg}", file=sys.stderr)
                    return 2
        if args.preflight_manifest:
            print(json.dumps(preflight_manifest(
                manifest_path=Path(args.preflight_manifest), tag=args.tag,
                only_package=args.package, allow_pending=args.allow_pending,
                verified_manifest_sha256=args.verified_manifest_sha256, **common,
            )))
            return 0
    except IncompleteRelease as err:
        print(f"npm release incomplete: {err}", file=sys.stderr); return 1
    except (RegistryError, ValueError, OSError) as err:
        print(f"could not verify npm release: {err}", file=sys.stderr); return 2

    for attempt in range(1, args.wait_attempts + 1):
        try:
            verified = check_release(expected_tag=args.expected_tag, allow_superseded=args.allow_superseded, reject_older=args.reject_older, **common)
            print(f"verified {len(verified)} attested npm packages at {verified[0].rsplit('@', 1)[1]}"); return 0
        except IncompleteRelease as err:
            code, msg = 1, f"npm release incomplete: {err}"
        except (RegistryError, ValueError, OSError) as err:
            code, msg = 2, f"could not verify npm release: {err}"
            if isinstance(err, ValueError):
                print(msg, file=sys.stderr); return 2
        if attempt < args.wait_attempts:
            print(f"{msg} (attempt {attempt}/{args.wait_attempts}); retrying.", file=sys.stderr)
            time.sleep(args.wait_interval_seconds)
    print(msg, file=sys.stderr); return code


if __name__ == "__main__":
    raise SystemExit(main())
