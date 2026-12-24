#!/usr/bin/env python3
"""Verify @bittensor/sdk releases and preflight npm publishes (single source of truth).

Trust boundary:
  Fetches npm version metadata, abbreviated packuments, and npm attestation
  bundles over no-redirect HTTPS TLS; validates X.509 Fulcio v2 extensions and
  DSSE PAE signatures in-process with `cryptography`; and against non-loopback
  registries runs `gh attestation verify --bundle` (fail-closed) to verify the
  full Fulcio CA chain, Rekor transparency log, and SHA-512 tarball digest.

Exit codes: 0 ok | 1 incomplete/policy mismatch | 2 invalid args or registry/verifier error.
"""

from __future__ import annotations

import argparse
import base64
import binascii
import hashlib
import http.client
import json
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any, NamedTuple
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, ed448, ed25519, padding, rsa

_PRE_ID = r"(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
_NUM_ID_RE = re.compile(r"^(?:0|[1-9][0-9]*)$")
STABLE_VERSION_RE = re.compile(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
PRERELEASE_VERSION_RE = re.compile(rf"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-({_PRE_ID}(?:\.{_PRE_ID})*))?$")
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")

_TARGETS = json.loads(Path(__file__).resolve().with_name("ts-targets.json").read_text(encoding="utf-8"))["targets"]
_TRIPLE_TO_PACKAGE = {t["triple"]: t["name"] for t in _TARGETS}
PLATFORM_PACKAGES = tuple(t["name"] for t in _TARGETS)
PACKAGES = (*PLATFORM_PACKAGES, "@bittensor/sdk")
STABLE_PUBLISHER_WORKFLOWS = ("release-train.yml", "watch-mainnet-release.yml", "publish-ts-stable.yml")
RC_PUBLISHER_WORKFLOWS = ("release-train.yml",)

STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
SLSA_PREDICATE = "https://slsa.dev/provenance/v1"
GH_BUILD_TYPE = "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1"
GH_BUILDER_ID = "https://github.com/actions/runner/github-hosted"
GH_OIDC_ISSUER = "https://token.actions.githubusercontent.com"

# Official Sigstore Fulcio X.509 OIDs (sigstore/fulcio docs/oid-info.md).
OID_ISSUER_V1, OID_GH_REPO = "1.3.6.1.4.1.57264.1.1", "1.3.6.1.4.1.57264.1.5"
OID_ISSUER_V2, OID_SIGNER_URI = "1.3.6.1.4.1.57264.1.8", "1.3.6.1.4.1.57264.1.9"
OID_SIGNER_DIGEST, OID_RUNNER_ENV = "1.3.6.1.4.1.57264.1.10", "1.3.6.1.4.1.57264.1.11"
OID_SRC_URI, OID_SRC_DIGEST, OID_SRC_REF = "1.3.6.1.4.1.57264.1.12", "1.3.6.1.4.1.57264.1.13", "1.3.6.1.4.1.57264.1.14"
OID_DEPLOY_ENV, OID_OIDC_SUB = "1.3.6.1.4.1.57264.1.23", "1.3.6.1.4.1.57264.1.24"

MAX_RESPONSE_SIZE = 10 * 1024 * 1024
MAX_TARBALL_SIZE = 128 * 1024 * 1024
_GH_TRANSIENT_RE = re.compile(r"tuf|timeout|timed out|connection|network|dial tcp|no such host|tls|eof|50[0-9]|429|rate limit|trusted root", re.I)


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


def resolve_packages(package_json: Path | None = None) -> tuple[tuple[str, ...], tuple[str, ...]]:
    if package_json is None:
        return PLATFORM_PACKAGES, PACKAGES
    triples = (json.loads(package_json.read_text(encoding="utf-8")).get("napi") or {}).get("targets")
    if not isinstance(triples, list) or not triples:
        raise ValueError(f"missing napi.targets in {package_json}")
    for t in triples:
        if t not in _TRIPLE_TO_PACKAGE:
            raise ValueError(f"unknown napi target triple {t!r} in {package_json}")
    plats = tuple(_TRIPLE_TO_PACKAGE[t] for t in triples)
    return plats, (*plats, "@bittensor/sdk")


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


def compare_semver(a: str, b: str) -> int:
    ma, mb = PRERELEASE_VERSION_RE.fullmatch(a), PRERELEASE_VERSION_RE.fullmatch(b)
    if not ma or not mb:
        raise ValueError(f"cannot compare non-SemVer versions: {a!r} vs {b!r}")
    for i in (1, 2, 3):
        if (d := int(ma.group(i)) - int(mb.group(i))):
            return 1 if d > 0 else -1
    pa, pb = ma.group(4), mb.group(4)
    if not pa and not pb:
        return 0
    if not pa or not pb:
        return 1 if not pa else -1
    ia_list, ib_list = pa.split("."), pb.split(".")
    for ia, ib in zip(ia_list, ib_list):
        if ia == ib:
            continue
        na, nb = bool(_NUM_ID_RE.fullmatch(ia)), bool(_NUM_ID_RE.fullmatch(ib))
        if na and nb:
            return -1 if int(ia) < int(ib) else 1
        if na != nb:
            return -1 if na else 1
        return -1 if ia < ib else 1
    return 0 if len(ia_list) == len(ib_list) else (-1 if len(ia_list) < len(ib_list) else 1)


def _decode_der_utf8(raw: bytes) -> str:
    if len(raw) < 2 or raw[0] != 0x0C:
        raise ValueError("expected DER UTF8String tag 0x0C")
    if raw[1] < 0x80:
        off, ln = 2, raw[1]
    else:
        n = raw[1] & 0x7F
        if n == 0 or n > 2 or 2 + n > len(raw):
            raise ValueError("invalid DER UTF8String length")
        off, ln = 2 + n, int.from_bytes(raw[2 : 2 + n], "big")
    if off + ln != len(raw):
        raise ValueError("DER UTF8String length mismatch")
    return raw[off:].decode("utf-8")


def extract_fulcio_extensions(cert: x509.Certificate) -> dict[str, str]:
    out: dict[str, str] = {}
    for ext in cert.extensions:
        oid = ext.oid.dotted_string
        raw = getattr(ext.value, "value", None)
        if oid.startswith("1.3.6.1.4.1.57264.1.") and isinstance(raw, bytes):
            arc = int(oid.rsplit(".", 1)[-1])
            out[oid] = _decode_der_utf8(raw) if (arc >= 8 or raw[:1] == b"\x0c") else raw.decode("utf-8")
    return out


def verify_dsse_signature(cert: x509.Certificate, payload_type: str, payload_b64: str, signatures: list[Any]) -> bool:
    pt = payload_type.encode("utf-8")
    try:
        payload = base64.b64decode(payload_b64, validate=True)
    except (ValueError, binascii.Error):
        return False
    pae = f"DSSEv1 {len(pt)} ".encode() + pt + f" {len(payload)} ".encode() + payload
    pub = cert.public_key()
    for entry in signatures:
        if not isinstance(entry, dict) or not isinstance(entry.get("sig"), str):
            continue
        try:
            sig = base64.b64decode(entry["sig"], validate=True)
            if isinstance(pub, ec.EllipticCurvePublicKey):
                alg = {256: hashes.SHA256(), 384: hashes.SHA384(), 521: hashes.SHA512()}.get(pub.curve.key_size)
                if not alg:
                    return False
                pub.verify(sig, pae, ec.ECDSA(alg))
            elif isinstance(pub, (ed25519.Ed25519PublicKey, ed448.Ed448PublicKey)):
                pub.verify(sig, pae)
            elif isinstance(pub, rsa.RSAPublicKey):
                pub.verify(sig, pae, padding.PKCS1v15(), hashes.SHA256())
            else:
                return False
            return True
        except (InvalidSignature, ValueError, binascii.Error):
            continue
    return False


def verify_bundle_with_gh(
    tarball_path: Path, bundle: dict[str, Any], *, repository: str, workflow_path: str,
    expected_ref: str, expected_commits: tuple[str, ...] | None, timeout: int = 30,
) -> bool:
    """Fail-closed Sigstore Fulcio-chain + Rekor verification via `gh attestation verify`."""
    if not shutil.which("gh"):
        raise RegistryError("gh CLI is required for Sigstore Fulcio/Rekor bundle verification")
    with tempfile.NamedTemporaryFile("w", suffix=".json", encoding="utf-8", delete=False) as tf:
        json.dump(bundle, tf)
        bundle_path = Path(tf.name)
    try:
        cmd = [
            "gh", "attestation", "verify", str(tarball_path), "--bundle", str(bundle_path),
            "--digest-alg", "sha512", "--repo", repository, "--deny-self-hosted-runners",
            "--signer-workflow", f"{repository}/{workflow_path}", "--source-ref", expected_ref,
        ]
        if expected_commits and len(expected_commits) == 1:
            cmd.extend(["--source-digest", expected_commits[0]])
        try:
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        except (subprocess.TimeoutExpired, OSError) as err:
            raise RegistryError(f"gh attestation verify failed to run: {err}") from err
        if res.returncode == 0:
            return True
        stderr = (res.stderr or res.stdout or "").strip()
        if _GH_TRANSIENT_RE.search(stderr):
            raise RegistryError(f"gh attestation verify could not complete: {stderr}")
        return False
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


def _is_loopback(registry: str) -> bool:
    return urlsplit(registry).hostname in ("127.0.0.1", "localhost")


def _extract_dist_tags(packument: dict[str, Any] | None, package: str) -> dict[str, Any] | None:
    if packument is None:
        return None
    dist_tags = packument.get("dist-tags")
    if dist_tags is not None and not isinstance(dist_tags, dict):
        raise RegistryError(f"malformed dist-tags in packument for {package}")
    return dist_tags


def _matching_slsa_provenance(
    att_doc: dict[str, Any], policy: Policy, *, package: str, version: str, sha512_hex: str,
    tarball_url: str, tarball_path: Path | None, verify_gh_bundle: bool,
    get_bytes: Callable[[str], bytes | None], verify_bundle: Callable[..., bool],
) -> bool:
    items = att_doc.get("attestations")
    if not isinstance(items, list):
        raise RegistryError(f"malformed npm attestations response for {package}@{version}")
    expected_purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    expected_repo_url = f"https://github.com/{policy.repository}"
    allowed_paths = {f".github/workflows/{wf}" for wf in policy.workflows}
    expected_sub = f"repo:{policy.repository}:environment:{policy.environment}"
    expected_dep_uri = f"git+https://github.com/{policy.repository}@{policy.expected_ref}"

    for att in items:
        if not isinstance(att, dict) or att.get("predicateType") != SLSA_PREDICATE:
            continue
        bundle = att.get("bundle")
        env = bundle.get("dsseEnvelope") if isinstance(bundle, dict) else None
        if not (isinstance(env, dict) and env.get("payloadType") == "application/vnd.in-toto+json"
                and isinstance(env.get("signatures"), list) and env["signatures"] and isinstance(env.get("payload"), str)):
            continue
        try:
            stmt = json.loads(base64.b64decode(env["payload"], validate=True))
        except (ValueError, binascii.Error, UnicodeDecodeError, json.JSONDecodeError):
            continue
        if not (isinstance(stmt, dict) and stmt.get("_type") == STATEMENT_TYPE and stmt.get("predicateType") == SLSA_PREDICATE):
            continue
        subjects = stmt.get("subject")
        if not isinstance(subjects, list) or not any(
            isinstance(s, dict) and s.get("name") == expected_purl
            and isinstance(s.get("digest"), dict) and s["digest"].get("sha512") == sha512_hex
            for s in subjects
        ):
            continue
        pred = stmt.get("predicate")
        bdef = pred.get("buildDefinition") if isinstance(pred, dict) else None
        rdet = pred.get("runDetails") if isinstance(pred, dict) else None
        if not (isinstance(bdef, dict) and isinstance(rdet, dict) and bdef.get("buildType") == GH_BUILD_TYPE):
            continue
        builder = rdet.get("builder")
        ext_p = bdef.get("externalParameters")
        wf = ext_p.get("workflow") if isinstance(ext_p, dict) else None
        if not (isinstance(builder, dict) and builder.get("id") == GH_BUILDER_ID
                and isinstance(wf, dict) and wf.get("repository") == expected_repo_url
                and wf.get("path") in allowed_paths and wf.get("ref") == policy.expected_ref):
            continue
        if policy.expected_commits is not None:
            deps = bdef.get("resolvedDependencies")
            if not isinstance(deps, list) or not any(
                isinstance(d, dict) and d.get("uri") == expected_dep_uri
                and isinstance(d.get("digest"), dict) and d["digest"].get("gitCommit") in policy.expected_commits
                for d in deps
            ):
                continue

        vm = bundle.get("verificationMaterial")
        cert_b64 = None
        if isinstance(vm, dict):
            if isinstance(vm.get("certificate"), dict):
                cert_b64 = vm["certificate"].get("rawBytes")
            elif isinstance(vm.get("x509CertificateChain"), dict):
                certs = vm["x509CertificateChain"].get("certificates")
                if isinstance(certs, list) and certs and isinstance(certs[0], dict):
                    cert_b64 = certs[0].get("rawBytes")
        if not isinstance(cert_b64, str):
            continue
        try:
            cert = x509.load_der_x509_certificate(base64.b64decode(cert_b64, validate=True))
            f = extract_fulcio_extensions(cert)
        except (ValueError, binascii.Error, UnicodeDecodeError):
            continue
        if ((f.get(OID_ISSUER_V2) or f.get(OID_ISSUER_V1)) != GH_OIDC_ISSUER
                or f.get(OID_RUNNER_ENV) != "github-hosted"
                or f.get(OID_SRC_URI) != expected_repo_url
                or (OID_GH_REPO in f and f[OID_GH_REPO] != policy.repository)
                or f.get(OID_SIGNER_URI) != f"{expected_repo_url}/{wf['path']}@{policy.expected_ref}"
                or f.get(OID_SRC_REF) != policy.expected_ref):
            continue
        if policy.expected_commits is not None:
            digests = [f[o] for o in (OID_SIGNER_DIGEST, OID_SRC_DIGEST) if o in f]
            if not digests or any(d not in policy.expected_commits for d in digests):
                continue
        has_env, has_sub = OID_DEPLOY_ENV in f, OID_OIDC_SUB in f
        if not (has_env or has_sub):
            continue
        if has_env and f[OID_DEPLOY_ENV] != policy.environment:
            continue
        if has_sub and not (f[OID_OIDC_SUB] == expected_sub or (has_env and f[OID_OIDC_SUB].endswith(f":environment:{policy.environment}"))):
            continue
        if not verify_dsse_signature(cert, env["payloadType"], env["payload"], env["signatures"]):
            continue

        if verify_gh_bundle:
            tmp_tgz: Path | None = None
            target = tarball_path
            try:
                if target is None:
                    raw = get_bytes(tarball_url)
                    if raw is None:
                        raise RegistryError(f"tarball URL returned 404: {tarball_url}")
                    if hashlib.sha512(raw).hexdigest() != sha512_hex:
                        return False
                    with tempfile.NamedTemporaryFile(suffix=".tgz", delete=False) as tf:
                        tf.write(raw)
                        tmp_tgz = Path(tf.name)
                    target = tmp_tgz
                if not verify_bundle(
                    target, bundle, repository=policy.repository, workflow_path=wf["path"],
                    expected_ref=policy.expected_ref, expected_commits=policy.expected_commits,
                ):
                    continue
            finally:
                if tmp_tgz is not None:
                    tmp_tgz.unlink(missing_ok=True)
        return True
    return False


def _verify_package(
    policy: Policy, *, package: str, version: str, metadata: dict[str, Any],
    expected_sri: str | None, tarball_path: Path | None, verify_gh_bundle: bool,
    allow_pending: bool, get_json: Callable[..., dict[str, Any] | None],
    get_bytes: Callable[[str], bytes | None], verify_bundle: Callable[..., bool],
) -> None:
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
    att_doc = get_json(att_url)
    if att_doc is None:
        raise PendingConflict(f"{package}@{version} attestation URL returned 404")
    if not _matching_slsa_provenance(
        att_doc, policy, package=package, version=version, sha512_hex=sha512_hex,
        tarball_url=tarball, tarball_path=tarball_path, verify_gh_bundle=verify_gh_bundle,
        get_bytes=get_bytes, verify_bundle=verify_bundle,
    ):
        raise IncompleteRelease(f"{package}@{version} has no matching npm provenance attestation for {policy.repository} ({policy.environment})")


def _build_policy(
    version: str, *, allow_prerelease: bool, repository: str, environment: str | None,
    workflows: tuple[str, ...] | None, expected_ref: str,
    expected_commit: str | tuple[str, ...] | None, registry: str, package_json: Path | None,
) -> tuple[Policy, tuple[str, ...]]:
    pat = PRERELEASE_VERSION_RE if allow_prerelease else STABLE_VERSION_RE
    if not pat.fullmatch(version):
        raise ValueError(f"{version!r} is not a valid {'semver' if allow_prerelease else 'stable X.Y.Z'} version")
    commits = None
    if expected_commit is not None:
        commits = (expected_commit,) if isinstance(expected_commit, str) else tuple(expected_commit)
        for c in commits:
            if not COMMIT_RE.fullmatch(c):
                raise ValueError(f"invalid --expected-commit: {c!r}")
    base = registry.rstrip("/")
    parts = urlsplit(base)
    if not parts.netloc or (parts.scheme != "https" and not (parts.scheme == "http" and parts.hostname in ("127.0.0.1", "localhost"))):
        raise ValueError(f"invalid or non-HTTPS npm registry URL: {registry!r}")
    env = environment or ("testnet" if "-" in version else "mainnet")
    wfs = workflows or (RC_PUBLISHER_WORKFLOWS if env == "testnet" else STABLE_PUBLISHER_WORKFLOWS)
    plats, all_pkgs = resolve_packages(package_json)
    return Policy(base, repository, wfs, env, expected_ref, commits, plats), all_pkgs


def any_package_exists(
    *, version: str, registry: str = "https://registry.npmjs.org",
    packages: tuple[str, ...] = PACKAGES, get_json: Callable[..., dict[str, Any] | None] = fetch_json,
) -> list[str]:
    pol, _ = _build_policy(version, allow_prerelease=False, repository="RaoFoundation/subtensor", environment="mainnet", workflows=None, expected_ref="refs/heads/main", expected_commit=None, registry=registry, package_json=None)
    enc_ver = quote(version, safe="")
    return [f"{p}@{version}" for p in packages if get_json(f"{pol.base}/{quote(p, safe='@')}/{enc_ver}") is not None]


def check_release(
    *, version: str, allow_prerelease: bool = False, repository: str = "RaoFoundation/subtensor",
    environment: str | None = None, workflows: tuple[str, ...] | None = None, expected_ref: str = "refs/heads/main",
    expected_commit: str | tuple[str, ...] | None = None, expected_tag: str | None = None,
    allow_superseded: bool = False, registry: str = "https://registry.npmjs.org", package_json: Path | None = None,
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    get_bytes: Callable[[str], bytes | None] = fetch_tarball_bytes,
    verify_bundle: Callable[..., bool] | None = None,
) -> list[str]:
    policy, all_pkgs = _build_policy(
        version, allow_prerelease=allow_prerelease, repository=repository, environment=environment,
        workflows=workflows, expected_ref=expected_ref, expected_commit=expected_commit,
        registry=registry, package_json=package_json,
    )
    use_gh = verify_bundle is not None or (get_json is fetch_json and not _is_loopback(policy.base))
    bundle_fn = verify_bundle or verify_bundle_with_gh

    if allow_superseded and expected_tag == "latest" and STABLE_VERSION_RE.fullmatch(version):
        tags = _extract_dist_tags(_fetch_packument(get_json, f"{policy.base}/{quote('@bittensor/sdk', safe='@')}"), "@bittensor/sdk")
        latest = tags.get("latest") if isinstance(tags, dict) else None
        if isinstance(latest, str) and STABLE_VERSION_RE.fullmatch(latest) and compare_semver(latest, version) > 0:
            try:
                return check_release(
                    version=latest, repository=repository, environment=policy.environment, workflows=policy.workflows,
                    expected_ref=expected_ref, expected_tag="latest", registry=registry, package_json=package_json,
                    get_json=get_json, get_bytes=get_bytes, verify_bundle=verify_bundle,
                )
            except IncompleteRelease:
                pass

    missing, verified, enc_ver = [], [], quote(version, safe="")
    for pkg in all_pkgs:
        enc_pkg = quote(pkg, safe="@")
        meta = get_json(f"{policy.base}/{enc_pkg}/{enc_ver}")
        if meta is None:
            missing.append(pkg)
            continue
        _verify_package(
            policy, package=pkg, version=version, metadata=meta, expected_sri=None, tarball_path=None,
            verify_gh_bundle=use_gh, allow_pending=False, get_json=get_json, get_bytes=get_bytes, verify_bundle=bundle_fn,
        )
        if expected_tag is not None:
            tags = _extract_dist_tags(_fetch_packument(get_json, f"{policy.base}/{enc_pkg}"), pkg)
            if not isinstance(tags, dict) or tags.get(expected_tag) != version:
                raise IncompleteRelease(f"{pkg} dist-tags[{expected_tag!r}] != {version!r}")
        verified.append(f"{pkg}@{version}")
    if missing:
        raise IncompleteRelease(f"missing npm packages at {version}: {', '.join(missing)}")
    return verified


def preflight_manifest(
    *, manifest_path: Path, version: str, tag: str, allow_prerelease: bool = False,
    repository: str = "RaoFoundation/subtensor", environment: str | None = None,
    workflows: tuple[str, ...] | None = None, expected_ref: str = "refs/heads/main",
    expected_commit: str | tuple[str, ...] | None = None, only_package: str | None = None,
    allow_pending: bool = False, registry: str = "https://registry.npmjs.org", package_json: Path | None = None,
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    verify_bundle: Callable[..., bool] | None = None,
) -> dict[str, list[str]]:
    policy, all_pkgs = _build_policy(
        version, allow_prerelease=allow_prerelease, repository=repository, environment=environment,
        workflows=workflows, expected_ref=expected_ref, expected_commit=expected_commit,
        registry=registry, package_json=package_json,
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    raw_pkgs = manifest.get("packages")
    if manifest.get("version") != version or not isinstance(raw_pkgs, list) or not raw_pkgs:
        raise ValueError(f"invalid or empty manifest for version {version!r}")
    if [e.get("name") if isinstance(e, dict) else None for e in raw_pkgs] != list(all_pkgs):
        raise ValueError(f"manifest packages do not match expected order {list(all_pkgs)}")

    dist_dir, enc_ver = manifest_path.resolve().parent, quote(version, safe="")
    publish, skip, pending = [], [], []
    use_gh = verify_bundle is not None or not _is_loopback(policy.base)
    bundle_fn = verify_bundle or verify_bundle_with_gh

    for entry in raw_pkgs:
        pkg, filename = entry["name"], entry.get("filename")
        if not isinstance(filename, str) or not filename or "/" in filename or "\\" in filename or ".." in filename:
            raise ValueError(f"unsafe filename in manifest: {filename!r}")
        tgz_path = (dist_dir / filename).resolve()
        if tgz_path.parent != dist_dir:
            raise ValueError(f"manifest filename escapes dist directory: {filename!r}")
        if only_package is not None and pkg != only_package:
            continue

        enc_pkg = quote(pkg, safe="@")
        tags = _extract_dist_tags(_fetch_packument(get_json, f"{policy.base}/{enc_pkg}"), pkg)
        cur_tag = tags.get(tag) if isinstance(tags, dict) else None
        if isinstance(cur_tag, str) and PRERELEASE_VERSION_RE.fullmatch(cur_tag) and compare_semver(cur_tag, version) > 0:
            raise IncompleteRelease(f"refusing to move {pkg} dist-tag {tag!r} backward from newer version {cur_tag} to {version}")

        meta = get_json(f"{policy.base}/{enc_pkg}/{enc_ver}")
        if meta is None:
            publish.append(pkg)
            continue
        local_sri = "sha512-" + base64.b64encode(hashlib.sha512(tgz_path.read_bytes()).digest()).decode("ascii")
        try:
            _verify_package(
                policy, package=pkg, version=version, metadata=meta, expected_sri=local_sri, tarball_path=tgz_path,
                verify_gh_bundle=use_gh, allow_pending=allow_pending, get_json=get_json,
                get_bytes=fetch_tarball_bytes, verify_bundle=bundle_fn,
            )
        except PendingConflict:
            if allow_pending:
                pending.append(pkg)
                continue
            raise
        if cur_tag != version:
            if allow_pending:
                pending.append(pkg)
                continue
            raise IncompleteRelease(
                f"{pkg}@{version} matches bytes/provenance, but dist-tag {tag!r} is {cur_tag!r}; "
                f"repair with: npm dist-tag add {pkg}@{version} {tag}"
            )
        skip.append(pkg)
    return {"publish": publish, "skip": skip, **({"pending": pending} if pending else {})}


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    for flag in ("--version", "--repository", "--environment", "--expected-ref", "--expected-tag", "--package-json", "--preflight-manifest", "--match-published-dir", "--package", "--tag", "--registry"):
        kw: dict[str, Any] = {"default": None}
        if flag == "--version":
            kw = {"required": True}
        elif flag == "--repository":
            kw = {"default": "RaoFoundation/subtensor"}
        elif flag == "--expected-ref":
            kw = {"default": "refs/heads/main"}
        elif flag == "--tag":
            kw = {"default": "latest"}
        elif flag == "--registry":
            kw = {"default": "https://registry.npmjs.org"}
        p.add_argument(flag, **kw)
    for flag in ("--allow-prerelease", "--allow-superseded", "--any-exists", "--allow-pending"):
        p.add_argument(flag, action="store_true")
    p.add_argument("--workflow", action="append", default=None)
    p.add_argument("--expected-commit", action="append", default=None)
    p.add_argument("--wait-attempts", type=int, default=1)
    p.add_argument("--wait-interval-seconds", type=float, default=10.0)
    args = p.parse_args()
    if args.wait_attempts < 1:
        print("--wait-attempts must be >= 1", file=sys.stderr)
        return 2
    common = dict(
        version=args.version, allow_prerelease=args.allow_prerelease, repository=args.repository,
        environment=args.environment, workflows=tuple(args.workflow) if args.workflow else None,
        expected_ref=args.expected_ref, expected_commit=tuple(args.expected_commit) if args.expected_commit else None,
        registry=args.registry, package_json=Path(args.package_json) if args.package_json else None,
    )
    try:
        if args.any_exists:
            _, all_pkgs = resolve_packages(common["package_json"])
            found = any_package_exists(version=args.version, registry=args.registry, packages=all_pkgs)
            if found:
                print(f"found existing npm packages: {', '.join(found)}")
                return 0
            return 1
        if args.match_published_dir:
            preflight_manifest(manifest_path=Path(args.match_published_dir) / "manifest.json", tag=args.tag, allow_pending=True, **common)
            return 0
        if args.preflight_manifest:
            plan = preflight_manifest(manifest_path=Path(args.preflight_manifest), tag=args.tag, only_package=args.package, allow_pending=args.allow_pending, **common)
            print(json.dumps(plan))
            return 0
    except IncompleteRelease as err:
        print(f"npm release incomplete: {err}", file=sys.stderr)
        return 1
    except (RegistryError, ValueError, OSError) as err:
        print(f"could not verify npm release: {err}", file=sys.stderr)
        return 2

    for attempt in range(1, args.wait_attempts + 1):
        try:
            verified = check_release(expected_tag=args.expected_tag, allow_superseded=args.allow_superseded, **common)
            print(f"verified {len(verified)} attested npm packages at {verified[0].rsplit('@', 1)[1]}")
            return 0
        except IncompleteRelease as err:
            code, msg = 1, f"npm release incomplete: {err}"
        except (RegistryError, ValueError, OSError) as err:
            code, msg = 2, f"could not verify npm release: {err}"
            if isinstance(err, ValueError):
                print(msg, file=sys.stderr)
                return 2
        if attempt < args.wait_attempts:
            print(f"{msg} (attempt {attempt}/{args.wait_attempts}); retrying.", file=sys.stderr)
            time.sleep(args.wait_interval_seconds)
    print(msg, file=sys.stderr)
    return code


if __name__ == "__main__":
    raise SystemExit(main())
