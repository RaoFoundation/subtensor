#!/usr/bin/env python3
"""Verify @bittensor/sdk releases and preflight npm publishes (single source of truth).

Trust boundary:
  registry.npmjs.org verifies full Sigstore root-of-trust, Fulcio certificate
  chaining, and Rekor transparency-log inclusion at publish time. This verifier
  fetches version metadata, abbreviated packuments, and npm attestations over
  no-redirect HTTPS TLS, parses X.509 Fulcio v2 extensions with OpenSSL
  (`openssl asn1parse`), validates SLSA v1 + Fulcio leaf certificate claims
  (repository, workflow path + ref, optional git commit, GitHub-hosted runner,
  deployment environment), cryptographically verifies the DSSE PAE signature
  against the Fulcio leaf certificate's public key via built-in `node:crypto`,
  and — when verifying a local tarball against a non-loopback registry with `gh`
  available — additionally runs `gh attestation verify --bundle` to verify the
  full Fulcio CA chain and Rekor transparency log against Sigstore's TUF root.

Exit codes (matching check-python-release.py):
  0  all required checks passed (in --preflight-manifest mode, prints JSON plan)
  1  incomplete release, deprecation, dist-tag mismatch/downgrade, or integrity/provenance mismatch
  2  invalid arguments or registry/network/redirect/schema error
"""

from __future__ import annotations

import argparse
import base64
import binascii
import functools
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
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

_PRERELEASE_ID = r"(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
_NUMERIC_ID_RE = re.compile(r"^(?:0|[1-9][0-9]*)$")
STABLE_VERSION_RE = re.compile(r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
PRERELEASE_VERSION_RE = re.compile(
    rf"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    rf"(?:-({_PRERELEASE_ID}(?:\.{_PRERELEASE_ID})*))?$"
)
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")

_TRIPLE_TO_PACKAGE = {
    "x86_64-unknown-linux-gnu": "@bittensor/sdk-linux-x64-gnu",
    "aarch64-unknown-linux-gnu": "@bittensor/sdk-linux-arm64-gnu",
    "aarch64-apple-darwin": "@bittensor/sdk-darwin-arm64",
    "x86_64-apple-darwin": "@bittensor/sdk-darwin-x64",
}


def _load_platform_packages() -> tuple[str, ...]:
    pkg_json = Path(__file__).resolve().parents[2] / "sdk" / "bittensor-ts" / "package.json"
    if pkg_json.is_file():
        data = json.loads(pkg_json.read_text(encoding="utf-8"))
        targets = (data.get("napi") or {}).get("targets")
        if isinstance(targets, list) and targets:
            return tuple(_TRIPLE_TO_PACKAGE[t] for t in targets)
    return tuple(_TRIPLE_TO_PACKAGE.values())


PLATFORM_PACKAGES = _load_platform_packages()
PACKAGES = (*PLATFORM_PACKAGES, "@bittensor/sdk")
STABLE_PUBLISHER_WORKFLOWS = ("release-train.yml", "watch-mainnet-release.yml", "publish-ts-stable.yml")
RC_PUBLISHER_WORKFLOWS = ("release-train.yml",)

STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
SLSA_PROVENANCE_PREDICATE = "https://slsa.dev/provenance/v1"
GITHUB_WORKFLOW_BUILD_TYPE = "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1"
GITHUB_HOSTED_BUILDER_ID = "https://github.com/actions/runner/github-hosted"
GITHUB_OIDC_ISSUER = "https://token.actions.githubusercontent.com"

# Official Sigstore Fulcio X.509 OIDs (sigstore/fulcio docs/oid-info.md):
#   .1.1  Issuer (V1, raw UTF-8)          .1.5  GitHub Repository (V1, raw UTF-8)
#   .1.8  Issuer (V2, DER UTF8String)     .1.9  Build Signer URI
#   .1.10 Build Signer Digest (commit)    .1.11 Runner Environment
#   .1.12 Source Repository URI           .1.13 Source Repository Digest (commit)
#   .1.14 Source Repository Ref           .1.23 Deployment Environment
#   .1.24 OIDC Token Subject (raw `sub` claim)
FULCIO_OID_ISSUER_V1 = "1.3.6.1.4.1.57264.1.1"
FULCIO_OID_GITHUB_REPO = "1.3.6.1.4.1.57264.1.5"
FULCIO_OID_ISSUER_V2 = "1.3.6.1.4.1.57264.1.8"
FULCIO_OID_BUILD_SIGNER_URI = "1.3.6.1.4.1.57264.1.9"
FULCIO_OID_BUILD_SIGNER_DIGEST = "1.3.6.1.4.1.57264.1.10"
FULCIO_OID_RUNNER_ENVIRONMENT = "1.3.6.1.4.1.57264.1.11"
FULCIO_OID_SOURCE_REPO_URI = "1.3.6.1.4.1.57264.1.12"
FULCIO_OID_SOURCE_REPO_DIGEST = "1.3.6.1.4.1.57264.1.13"
FULCIO_OID_SOURCE_REPO_REF = "1.3.6.1.4.1.57264.1.14"
FULCIO_OID_DEPLOYMENT_ENV = "1.3.6.1.4.1.57264.1.23"
FULCIO_OID_OIDC_SUB = "1.3.6.1.4.1.57264.1.24"

_ASN1_LINE_RE = re.compile(r"^\s*(\d+):d=(\d+)\s+hl=(\d+)\s+l=\s*(\d+)\s+(cons|prim):\s*(.+?)\s*$")
MAX_RESPONSE_SIZE = 10 * 1024 * 1024

_DSSE_VERIFY_JS = r"""
const crypto = require('node:crypto')
const d = JSON.parse(require('node:fs').readFileSync(0, 'utf8'))
const cert = new crypto.X509Certificate(Buffer.from(d.cert, 'base64'))
const pt = Buffer.from(d.payloadType, 'utf8')
const payload = Buffer.from(d.payload, 'base64')
const pae = Buffer.concat([Buffer.from(`DSSEv1 ${pt.length} `), pt, Buffer.from(` ${payload.length} `), payload])
const kt = cert.publicKey.asymmetricKeyType
const curve = cert.publicKey.asymmetricKeyDetails?.namedCurve
let alg
if (kt === 'ed25519' || kt === 'ed448') alg = null
else if (kt === 'ec' && curve === 'prime256v1') alg = 'sha256'
else if (kt === 'ec' && curve === 'secp384r1') alg = 'sha384'
else if (kt === 'ec' && curve === 'secp521r1') alg = 'sha512'
else if (kt === 'rsa') alg = 'sha256'
else process.exit(1)
const ok = Array.isArray(d.sigs) && d.sigs.some((s) => {
  try { return typeof s === 'string' && crypto.verify(alg, pae, cert.publicKey, Buffer.from(s, 'base64')) }
  catch { return false }
})
process.exit(ok ? 0 : 1)
"""


class RegistryError(RuntimeError):
    """npm registry could not provide authoritative release state."""


class IncompleteRelease(RuntimeError):
    """Release is missing, deprecated, downgraded, or lacks matching integrity/provenance."""


class PendingAttestation(IncompleteRelease):
    """Published package metadata matches, but its attestation URL returned 404 (propagation lag)."""


class _NoRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        raise RegistryError(f"refusing HTTP {code} redirect from {req.full_url} to {newurl}")


_OPENER = build_opener(_NoRedirectHandler())


def fetch_json(url: str, *, timeout: int = 30, accept: str = "application/json") -> dict[str, Any] | None:
    request = Request(
        url,
        headers={"Accept": accept, "User-Agent": "subtensor-ts-release-check/1"},
    )
    try:
        with _OPENER.open(request, timeout=timeout) as response:
            data = response.read(MAX_RESPONSE_SIZE + 1)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise RegistryError(f"{url} returned HTTP {error.code}") from error
    except RegistryError:
        raise
    except (OSError, URLError, http.client.HTTPException) as error:
        raise RegistryError(f"could not fetch {url}: {error}") from error
    if len(data) > MAX_RESPONSE_SIZE:
        raise RegistryError(f"{url} exceeded the response size limit")
    try:
        value = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise RegistryError(f"{url} did not return valid JSON") from error
    if not isinstance(value, dict):
        raise RegistryError(f"{url} did not return a JSON object")
    return value


def _fetch_packument(get_json: Callable[..., dict[str, Any] | None], url: str) -> dict[str, Any] | None:
    if get_json is fetch_json:
        return fetch_json(url, accept="application/vnd.npm.install-v1+json")
    return get_json(url)


def compare_semver(a: str, b: str) -> int:
    ma = PRERELEASE_VERSION_RE.fullmatch(a)
    mb = PRERELEASE_VERSION_RE.fullmatch(b)
    if ma is None or mb is None:
        raise ValueError(f"cannot compare non-SemVer versions: {a!r} vs {b!r}")
    for i in (1, 2, 3):
        diff = int(ma.group(i)) - int(mb.group(i))
        if diff:
            return 1 if diff > 0 else -1
    pre_a, pre_b = ma.group(4), mb.group(4)
    if not pre_a and not pre_b:
        return 0
    if not pre_a:
        return 1
    if not pre_b:
        return -1
    ids_a, ids_b = pre_a.split("."), pre_b.split(".")
    for ia, ib in zip(ids_a, ids_b):
        if ia == ib:
            continue
        na, nb = _NUMERIC_ID_RE.fullmatch(ia) is not None, _NUMERIC_ID_RE.fullmatch(ib) is not None
        if na and nb:
            return -1 if int(ia) < int(ib) else 1
        if na != nb:
            return -1 if na else 1
        return -1 if ia < ib else 1
    return 0 if len(ids_a) == len(ids_b) else (-1 if len(ids_a) < len(ids_b) else 1)


def _run_asn1parse(der: bytes) -> str:
    res = subprocess.run(["openssl", "asn1parse", "-inform", "DER"], input=der, capture_output=True)
    stdout = res.stdout.decode("utf-8", errors="replace")
    if res.returncode != 0 or "Error in encoding" in stdout or not stdout.strip():
        raise ValueError("invalid DER encoding")
    return stdout


def _decode_fulcio_value(oid: str, raw: bytes) -> str:
    arc = int(oid.rsplit(".", 1)[-1])
    if arc >= 8 or raw[:1] == b"\x0c":
        lines = _run_asn1parse(raw).splitlines()
        m = _ASN1_LINE_RE.match(lines[0]) if len(lines) == 1 else None
        if not m or m.group(5) != "prim" or not m.group(6).startswith("UTF8STRING"):
            raise ValueError(f"Fulcio extension {oid} is not a DER UTF8String")
        off, hl, ln = int(m.group(1)), int(m.group(3)), int(m.group(4))
        if off != 0 or hl + ln != len(raw):
            raise ValueError(f"Fulcio extension {oid} UTF8String length mismatch")
        return raw[hl : hl + ln].decode("utf-8")
    return raw.decode("utf-8")


@functools.lru_cache(maxsize=64)
def extract_fulcio_extensions(cert_der: bytes) -> dict[str, str]:
    """Extract Fulcio (1.3.6.1.4.1.57264.1.*) extensions using OpenSSL's ASN.1 parser."""
    lines = _run_asn1parse(cert_der).splitlines()
    first = _ASN1_LINE_RE.match(lines[0]) if lines else None
    if not first or int(first.group(1)) != 0 or int(first.group(3)) + int(first.group(4)) != len(cert_der):
        raise ValueError("certificate is not a complete DER SEQUENCE")

    extensions: dict[str, str] = {}
    in_exts = False
    cur_oid: str | None = None
    for line in lines:
        m = _ASN1_LINE_RE.match(line)
        if not m:
            continue
        off, depth, hl, ln, kind, desc = (
            int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4)), m.group(5), m.group(6),
        )
        if depth <= 2:
            in_exts = depth == 2 and kind == "cons" and desc.startswith("cont [ 3 ]")
            cur_oid = None
            continue
        if not in_exts:
            continue
        if depth == 4:
            cur_oid = None
        elif depth == 5 and kind == "prim" and desc.startswith("OBJECT"):
            oid = desc.split(":", 1)[1].strip() if ":" in desc else ""
            cur_oid = oid if oid.startswith("1.3.6.1.4.1.57264.1.") else None
        elif depth == 5 and kind == "prim" and cur_oid and desc.startswith("OCTET STRING"):
            raw = cert_der[off + hl : off + hl + ln]
            extensions[cur_oid] = _decode_fulcio_value(cur_oid, raw)
            cur_oid = None
    return extensions


def verify_dsse_signature(
    cert_b64: str, payload_type: str, payload_b64: str, signatures: list[Any]
) -> bool:
    sigs = [s.get("sig") for s in signatures if isinstance(s, dict) and isinstance(s.get("sig"), str)]
    if not sigs:
        return False
    res = subprocess.run(
        ["node", "-e", _DSSE_VERIFY_JS],
        input=json.dumps({"cert": cert_b64, "payloadType": payload_type, "payload": payload_b64, "sigs": sigs}),
        text=True,
        capture_output=True,
    )
    return res.returncode == 0


def verify_bundle_with_gh(
    tarball_path: Path,
    bundle: dict[str, Any],
    *,
    repository: str,
    workflow_path: str,
    expected_ref: str,
    expected_commits: tuple[str, ...] | None,
) -> bool:
    if not shutil.which("gh"):
        return True
    with tempfile.NamedTemporaryFile("w", suffix=".json", encoding="utf-8", delete=False) as tf:
        json.dump(bundle, tf)
        bundle_path = Path(tf.name)
    try:
        cmd = [
            "gh", "attestation", "verify", str(tarball_path),
            "--bundle", str(bundle_path),
            "--digest-alg", "sha512",
            "--repo", repository,
            "--deny-self-hosted-runners",
            "--signer-workflow", f"{repository}/{workflow_path}",
            "--source-ref", expected_ref,
        ]
        if expected_commits and len(expected_commits) == 1:
            cmd.extend(["--source-digest", expected_commits[0]])
        res = subprocess.run(cmd, capture_output=True, text=True)
        return res.returncode == 0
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


def _is_loopback_registry(registry: str) -> bool:
    parts = urlsplit(registry)
    return parts.hostname in ("127.0.0.1", "localhost")


def _matching_slsa_provenance(
    attestations_doc: dict[str, Any],
    *,
    package: str,
    version: str,
    sha512_hex: str,
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
    expected_ref: str,
    expected_commits: tuple[str, ...] | None,
    tarball_path: Path | None = None,
    verify_gh_bundle: bool = False,
    verify_sig: Callable[[str, str, str, list[Any]], bool] = verify_dsse_signature,
    verify_bundle: Callable[..., bool] = verify_bundle_with_gh,
) -> bool:
    items = attestations_doc.get("attestations")
    if not isinstance(items, list):
        raise RegistryError(f"malformed npm attestations response for {package}@{version}: attestations must be a list")
    expected_purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    expected_repo_url = f"https://github.com/{repository}"
    allowed_paths = {f".github/workflows/{wf}" for wf in workflows}
    expected_sub = f"repo:{repository}:environment:{environment}"
    expected_dep_uri = f"git+https://github.com/{repository}@{expected_ref}"

    for att in items:
        if not isinstance(att, dict) or att.get("predicateType") != SLSA_PROVENANCE_PREDICATE:
            continue
        bundle = att.get("bundle")
        envelope = bundle.get("dsseEnvelope") if isinstance(bundle, dict) else None
        if (
            not isinstance(envelope, dict)
            or envelope.get("payloadType") != "application/vnd.in-toto+json"
            or not isinstance(envelope.get("signatures"), list)
            or not envelope["signatures"]
            or not isinstance(envelope.get("payload"), str)
        ):
            continue
        try:
            statement = json.loads(base64.b64decode(envelope["payload"], validate=True))
        except (ValueError, binascii.Error, UnicodeDecodeError, json.JSONDecodeError):
            continue
        if (
            not isinstance(statement, dict)
            or statement.get("_type") != STATEMENT_TYPE
            or statement.get("predicateType") != SLSA_PROVENANCE_PREDICATE
        ):
            continue
        subjects = statement.get("subject")
        if not isinstance(subjects, list) or not any(
            isinstance(s, dict)
            and s.get("name") == expected_purl
            and isinstance(s.get("digest"), dict)
            and s["digest"].get("sha512") == sha512_hex
            for s in subjects
        ):
            continue
        pred = statement.get("predicate")
        build_def = pred.get("buildDefinition") if isinstance(pred, dict) else None
        run_details = pred.get("runDetails") if isinstance(pred, dict) else None
        if not isinstance(build_def, dict) or not isinstance(run_details, dict):
            continue
        if build_def.get("buildType") != GITHUB_WORKFLOW_BUILD_TYPE:
            continue
        builder = run_details.get("builder")
        if not isinstance(builder, dict) or builder.get("id") != GITHUB_HOSTED_BUILDER_ID:
            continue
        ext_params = build_def.get("externalParameters")
        wf = ext_params.get("workflow") if isinstance(ext_params, dict) else None
        if (
            not isinstance(wf, dict)
            or wf.get("repository") != expected_repo_url
            or wf.get("path") not in allowed_paths
            or wf.get("ref") != expected_ref
        ):
            continue
        if expected_commits is not None:
            deps = build_def.get("resolvedDependencies")
            if not isinstance(deps, list) or not any(
                isinstance(d, dict)
                and d.get("uri") == expected_dep_uri
                and isinstance(d.get("digest"), dict)
                and d["digest"].get("gitCommit") in expected_commits
                for d in deps
            ):
                continue

        vm = bundle.get("verificationMaterial")
        if not isinstance(vm, dict):
            continue
        cert_b64 = None
        if isinstance(vm.get("certificate"), dict):
            cert_b64 = vm["certificate"].get("rawBytes")
        elif isinstance(vm.get("x509CertificateChain"), dict):
            certs = vm["x509CertificateChain"].get("certificates")
            if isinstance(certs, list) and certs and isinstance(certs[0], dict):
                cert_b64 = certs[0].get("rawBytes")
        if not isinstance(cert_b64, str):
            continue
        try:
            fulcio = extract_fulcio_extensions(base64.b64decode(cert_b64, validate=True))
        except (ValueError, binascii.Error, UnicodeDecodeError):
            continue
        if (fulcio.get(FULCIO_OID_ISSUER_V2) or fulcio.get(FULCIO_OID_ISSUER_V1)) != GITHUB_OIDC_ISSUER:
            continue
        if fulcio.get(FULCIO_OID_RUNNER_ENVIRONMENT) != "github-hosted":
            continue
        if fulcio.get(FULCIO_OID_SOURCE_REPO_URI) != expected_repo_url:
            continue
        if FULCIO_OID_GITHUB_REPO in fulcio and fulcio[FULCIO_OID_GITHUB_REPO] != repository:
            continue
        if fulcio.get(FULCIO_OID_BUILD_SIGNER_URI) != f"{expected_repo_url}/{wf['path']}@{expected_ref}":
            continue
        if fulcio.get(FULCIO_OID_SOURCE_REPO_REF) != expected_ref:
            continue
        if expected_commits is not None:
            cert_digests = [
                fulcio[oid]
                for oid in (FULCIO_OID_BUILD_SIGNER_DIGEST, FULCIO_OID_SOURCE_REPO_DIGEST)
                if oid in fulcio
            ]
            if not cert_digests or any(d not in expected_commits for d in cert_digests):
                continue

        # Environment MUST be attested in the Fulcio leaf certificate (.23 Deployment
        # Environment and/or .24 OIDC Token Subject); never trust mutable predicate fields.
        has_env_ext = FULCIO_OID_DEPLOYMENT_ENV in fulcio
        has_sub_ext = FULCIO_OID_OIDC_SUB in fulcio
        if not (has_env_ext or has_sub_ext):
            continue
        if has_env_ext and fulcio[FULCIO_OID_DEPLOYMENT_ENV] != environment:
            continue
        if has_sub_ext:
            sub = fulcio[FULCIO_OID_OIDC_SUB]
            sub_ok = sub == expected_sub or (has_env_ext and sub.endswith(f":environment:{environment}"))
            if not sub_ok:
                continue

        if not verify_sig(cert_b64, envelope["payloadType"], envelope["payload"], envelope["signatures"]):
            continue
        if verify_gh_bundle and tarball_path is not None:
            if not verify_bundle(
                tarball_path,
                bundle,
                repository=repository,
                workflow_path=wf["path"],
                expected_ref=expected_ref,
                expected_commits=expected_commits,
            ):
                continue
        return True
    return False


def _verify_published_package(
    *,
    package: str,
    version: str,
    metadata: dict[str, Any],
    base: str,
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
    expected_ref: str,
    expected_commits: tuple[str, ...] | None,
    expected_sri: str | None,
    tarball_path: Path | None = None,
    verify_gh_bundle: bool = False,
    get_json: Callable[..., dict[str, Any] | None],
    verify_sig: Callable[[str, str, str, list[Any]], bool],
    verify_bundle: Callable[..., bool] = verify_bundle_with_gh,
) -> None:
    if metadata.get("name") != package or metadata.get("version") != version:
        raise RegistryError(
            f"unexpected npm metadata for {package}@{version}: "
            f"{metadata.get('name')!r}@{metadata.get('version')!r}"
        )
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
        raise IncompleteRelease(
            f"{package}@{version} dist.integrity mismatch: published={integrity!r}, local={expected_sri!r}"
        )
    tarball = dist.get("tarball")
    if not isinstance(tarball, str) or not _same_origin(tarball, base):
        raise IncompleteRelease(f"{package}@{version} has missing or off-origin dist.tarball")
    if package == "@bittensor/sdk":
        expected_opt = {plat: version for plat in PLATFORM_PACKAGES}
        opt = metadata.get("optionalDependencies")
        if opt is not None and not isinstance(opt, dict):
            raise RegistryError(f"@bittensor/sdk@{version} optionalDependencies is not an object")
        if opt != expected_opt:
            raise IncompleteRelease(f"@bittensor/sdk@{version} optionalDependencies mismatch: {opt!r}")
    att_meta = dist.get("attestations")
    if att_meta is not None and not isinstance(att_meta, dict):
        raise RegistryError(f"{package}@{version} dist.attestations is not an object")
    att_url = att_meta.get("url") if isinstance(att_meta, dict) else None
    if (
        not isinstance(att_url, str)
        or not _same_origin(att_url, base)
        or not urlsplit(att_url).path.startswith("/-/npm/v1/attestations/")
    ):
        raise IncompleteRelease(f"{package}@{version} is missing a same-origin npm attestations URL")
    att_doc = get_json(att_url)
    if att_doc is None:
        raise PendingAttestation(f"{package}@{version} attestation URL returned 404 (not yet propagated)")
    if not _matching_slsa_provenance(
        att_doc,
        package=package,
        version=version,
        sha512_hex=sha512_hex,
        repository=repository,
        workflows=workflows,
        environment=environment,
        expected_ref=expected_ref,
        expected_commits=expected_commits,
        tarball_path=tarball_path,
        verify_gh_bundle=verify_gh_bundle,
        verify_sig=verify_sig,
        verify_bundle=verify_bundle,
    ):
        raise IncompleteRelease(
            f"{package}@{version} has no matching npm provenance attestation for {repository} ({environment})"
        )


def _resolve_params(
    version: str,
    allow_prerelease: bool,
    environment: str | None,
    workflows: tuple[str, ...] | None,
    registry: str,
    expected_commit: str | tuple[str, ...] | None,
) -> tuple[str, str, tuple[str, ...], tuple[str, ...] | None]:
    pattern = PRERELEASE_VERSION_RE if allow_prerelease else STABLE_VERSION_RE
    if pattern.fullmatch(version) is None:
        raise ValueError(f"{version!r} is not a valid {'semver' if allow_prerelease else 'stable X.Y.Z'} version")
    commits: tuple[str, ...] | None = None
    if expected_commit is not None:
        commits = (expected_commit,) if isinstance(expected_commit, str) else tuple(expected_commit)
        for commit in commits:
            if COMMIT_RE.fullmatch(commit) is None:
                raise ValueError(f"invalid --expected-commit: {commit!r}")
    base = registry.rstrip("/")
    parts = urlsplit(base)
    if not parts.netloc or (parts.scheme != "https" and not (parts.scheme == "http" and parts.hostname in ("127.0.0.1", "localhost"))):
        raise ValueError(f"invalid or non-HTTPS npm registry URL: {registry!r}")
    resolved_env = environment or ("testnet" if "-" in version else "mainnet")
    resolved_wfs = workflows or (
        RC_PUBLISHER_WORKFLOWS if resolved_env == "testnet" else STABLE_PUBLISHER_WORKFLOWS
    )
    return base, resolved_env, resolved_wfs, commits


def _extract_dist_tags(packument: dict[str, Any] | None, package: str) -> dict[str, Any] | None:
    if packument is None:
        return None
    dist_tags = packument.get("dist-tags")
    if dist_tags is not None and not isinstance(dist_tags, dict):
        raise RegistryError(f"malformed dist-tags in packument for {package}")
    return dist_tags


def check_release(
    *,
    version: str,
    allow_prerelease: bool = False,
    repository: str = "RaoFoundation/subtensor",
    environment: str | None = None,
    workflows: tuple[str, ...] | None = None,
    expected_ref: str = "refs/heads/main",
    expected_commit: str | tuple[str, ...] | None = None,
    expected_tag: str | None = None,
    registry: str = "https://registry.npmjs.org",
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    verify_sig: Callable[[str, str, str, list[Any]], bool] = verify_dsse_signature,
) -> list[str]:
    base, resolved_env, resolved_wfs, commits = _resolve_params(
        version, allow_prerelease, environment, workflows, registry, expected_commit
    )
    missing: list[str] = []
    verified: list[str] = []
    encoded_ver = quote(version, safe="")
    for package in PACKAGES:
        encoded_pkg = quote(package, safe="@")
        metadata = get_json(f"{base}/{encoded_pkg}/{encoded_ver}")
        if metadata is None:
            missing.append(package)
            continue
        _verify_published_package(
            package=package,
            version=version,
            metadata=metadata,
            base=base,
            repository=repository,
            workflows=resolved_wfs,
            environment=resolved_env,
            expected_ref=expected_ref,
            expected_commits=commits,
            expected_sri=None,
            get_json=get_json,
            verify_sig=verify_sig,
        )
        if expected_tag is not None:
            dist_tags = _extract_dist_tags(_fetch_packument(get_json, f"{base}/{encoded_pkg}"), package)
            if not isinstance(dist_tags, dict) or dist_tags.get(expected_tag) != version:
                raise IncompleteRelease(
                    f"{package} dist-tags[{expected_tag!r}] is "
                    f"{dist_tags.get(expected_tag) if isinstance(dist_tags, dict) else None!r}, expected {version!r}"
                )
        verified.append(f"{package}@{version}")
    if missing:
        raise IncompleteRelease(f"missing npm packages at {version}: {', '.join(missing)}")
    return verified


def preflight_manifest(
    *,
    manifest_path: Path,
    version: str,
    tag: str,
    allow_prerelease: bool = False,
    repository: str = "RaoFoundation/subtensor",
    environment: str | None = None,
    workflows: tuple[str, ...] | None = None,
    expected_ref: str = "refs/heads/main",
    expected_commit: str | tuple[str, ...] | None = None,
    only_package: str | None = None,
    allow_pending_attestation: bool = False,
    registry: str = "https://registry.npmjs.org",
    get_json: Callable[..., dict[str, Any] | None] = fetch_json,
    verify_sig: Callable[[str, str, str, list[Any]], bool] = verify_dsse_signature,
    verify_bundle: Callable[..., bool] = verify_bundle_with_gh,
) -> dict[str, list[str]]:
    base, resolved_env, resolved_wfs, commits = _resolve_params(
        version, allow_prerelease, environment, workflows, registry, expected_commit
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("version") != version or not isinstance(manifest.get("packages"), list):
        raise ValueError(f"invalid manifest version {manifest.get('version')!r} != {version!r}")
    dist_dir = manifest_path.resolve().parent
    encoded_ver = quote(version, safe="")
    publish: list[str] = []
    skip: list[str] = []
    pending: list[str] = []
    verify_gh = not _is_loopback_registry(base)

    for entry in manifest["packages"]:
        if not isinstance(entry, dict):
            raise ValueError("malformed manifest package entry")
        package = entry.get("name")
        filename = entry.get("filename")
        if package not in PACKAGES:
            raise ValueError(f"unexpected package in manifest: {package!r}")
        if (
            not isinstance(filename, str)
            or not filename
            or "/" in filename
            or "\\" in filename
            or ".." in filename
        ):
            raise ValueError(f"unsafe filename in manifest: {filename!r}")
        tarball_path = (dist_dir / filename).resolve()
        if tarball_path.parent != dist_dir:
            raise ValueError(f"manifest filename escapes dist directory: {filename!r}")
        if only_package is not None and package != only_package:
            continue

        encoded_pkg = quote(package, safe="@")
        dist_tags = _extract_dist_tags(_fetch_packument(get_json, f"{base}/{encoded_pkg}"), package)
        current_tag = dist_tags.get(tag) if isinstance(dist_tags, dict) else None
        if (
            isinstance(current_tag, str)
            and PRERELEASE_VERSION_RE.fullmatch(current_tag) is not None
            and compare_semver(current_tag, version) > 0
        ):
            raise IncompleteRelease(
                f"refusing to move {package} dist-tag {tag!r} backward from newer version {current_tag} to {version}"
            )

        metadata = get_json(f"{base}/{encoded_pkg}/{encoded_ver}")
        if metadata is None:
            publish.append(package)
            continue
        tgz_bytes = tarball_path.read_bytes()
        local_sri = "sha512-" + base64.b64encode(hashlib.sha512(tgz_bytes).digest()).decode("ascii")
        try:
            _verify_published_package(
                package=package,
                version=version,
                metadata=metadata,
                base=base,
                repository=repository,
                workflows=resolved_wfs,
                environment=resolved_env,
                expected_ref=expected_ref,
                expected_commits=commits,
                expected_sri=local_sri,
                tarball_path=tarball_path,
                verify_gh_bundle=verify_gh,
                get_json=get_json,
                verify_sig=verify_sig,
                verify_bundle=verify_bundle,
            )
        except PendingAttestation:
            if allow_pending_attestation:
                pending.append(package)
                continue
            raise
        if current_tag != version:
            raise IncompleteRelease(
                f"{package}@{version} is already published with matching bytes/provenance, "
                f"but dist-tag {tag!r} points to {current_tag!r} instead of {version!r}; "
                f"repair with: npm dist-tag add {package}@{version} {tag}"
            )
        skip.append(package)
    result: dict[str, list[str]] = {"publish": publish, "skip": skip}
    if pending:
        result["pending"] = pending
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--allow-prerelease", action="store_true")
    parser.add_argument("--repository", default="RaoFoundation/subtensor")
    parser.add_argument("--environment", default=None)
    parser.add_argument("--workflow", action="append", default=None)
    parser.add_argument("--expected-ref", default="refs/heads/main")
    parser.add_argument("--expected-commit", action="append", default=None)
    parser.add_argument("--expected-tag", default=None)
    parser.add_argument("--preflight-manifest", default=None)
    parser.add_argument("--package", default=None)
    parser.add_argument("--allow-pending-attestation", action="store_true")
    parser.add_argument("--tag", default="latest")
    parser.add_argument("--wait-attempts", type=int, default=1)
    parser.add_argument("--wait-interval-seconds", type=float, default=10.0)
    parser.add_argument("--registry", default="https://registry.npmjs.org")
    args = parser.parse_args()
    if args.wait_attempts < 1:
        print("--wait-attempts must be >= 1", file=sys.stderr)
        return 2
    commits = tuple(args.expected_commit) if args.expected_commit else None
    workflows = tuple(args.workflow) if args.workflow else None
    if args.preflight_manifest:
        try:
            plan = preflight_manifest(
                manifest_path=Path(args.preflight_manifest),
                version=args.version,
                tag=args.tag,
                allow_prerelease=args.allow_prerelease,
                repository=args.repository,
                environment=args.environment,
                workflows=workflows,
                expected_ref=args.expected_ref,
                expected_commit=commits,
                only_package=args.package,
                allow_pending_attestation=args.allow_pending_attestation,
                registry=args.registry,
            )
        except IncompleteRelease as error:
            print(f"npm release incomplete: {error}", file=sys.stderr)
            return 1
        except (RegistryError, ValueError, OSError) as error:
            print(f"could not verify npm release: {error}", file=sys.stderr)
            return 2
        print(json.dumps(plan))
        return 0

    for attempt in range(1, args.wait_attempts + 1):
        try:
            verified = check_release(
                version=args.version,
                allow_prerelease=args.allow_prerelease,
                repository=args.repository,
                environment=args.environment,
                workflows=workflows,
                expected_ref=args.expected_ref,
                expected_commit=commits,
                expected_tag=args.expected_tag,
                registry=args.registry,
            )
            print(f"verified {len(verified)} attested npm packages at {args.version}")
            return 0
        except IncompleteRelease as error:
            last_code, last_msg = 1, f"npm release incomplete: {error}"
        except (RegistryError, ValueError, OSError) as error:
            last_code, last_msg = 2, f"could not verify npm release: {error}"
            if isinstance(error, ValueError):
                print(last_msg, file=sys.stderr)
                return 2
        if attempt < args.wait_attempts:
            print(f"{last_msg} (attempt {attempt}/{args.wait_attempts}); retrying.", file=sys.stderr)
            time.sleep(args.wait_interval_seconds)
    print(last_msg, file=sys.stderr)
    return last_code


if __name__ == "__main__":
    raise SystemExit(main())
