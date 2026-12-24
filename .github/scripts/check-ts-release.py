#!/usr/bin/env python3
"""Verify @bittensor/sdk releases and preflight npm publishes (single source of truth).

Trust boundary:
  registry.npmjs.org verifies full Sigstore root-of-trust, Fulcio certificate
  chaining, and Rekor transparency-log inclusion at publish time. This
  zero-dependency verifier fetches version metadata, packuments, and npm
  attestations over no-redirect HTTPS TLS, validates SLSA v1 / Fulcio leaf
  certificate claims (repository, workflow path + ref, optional git commit,
  GitHub-hosted runner, deployment environment), and cryptographically verifies
  the DSSE PAE signature against the Fulcio leaf certificate's public key via
  Node.js built-in `node:crypto`.

Exit codes (matching check-python-release.py):
  0  all required checks passed (in --preflight-manifest mode, prints JSON plan)
  1  incomplete release, deprecation, dist-tag downgrade, or integrity/provenance mismatch
  2  invalid arguments or registry/network/redirect error
"""

from __future__ import annotations

import argparse
import base64
import binascii
import hashlib
import http.client
import json
import re
import subprocess
import sys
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

PLATFORM_PACKAGES = (
    "@bittensor/sdk-linux-x64-gnu",
    "@bittensor/sdk-linux-arm64-gnu",
    "@bittensor/sdk-darwin-arm64",
    "@bittensor/sdk-darwin-x64",
)
PACKAGES = (*PLATFORM_PACKAGES, "@bittensor/sdk")
STABLE_PUBLISHER_WORKFLOWS = ("release-train.yml", "watch-mainnet-release.yml", "publish-ts-stable.yml")
RC_PUBLISHER_WORKFLOWS = ("release-train.yml",)

STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
SLSA_PROVENANCE_PREDICATE = "https://slsa.dev/provenance/v1"
GITHUB_WORKFLOW_BUILD_TYPE = "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1"
GITHUB_HOSTED_BUILDER_ID = "https://github.com/actions/runner/github-hosted"
GITHUB_OIDC_ISSUER = "https://token.actions.githubusercontent.com"

FULCIO_OID_ISSUER_V1 = "1.3.6.1.4.1.57264.1.1"
FULCIO_OID_GITHUB_REPO = "1.3.6.1.4.1.57264.1.5"
FULCIO_OID_ISSUER_V2 = "1.3.6.1.4.1.57264.1.8"
FULCIO_OID_BUILD_SIGNER_URI = "1.3.6.1.4.1.57264.1.9"
FULCIO_OID_RUNNER_ENVIRONMENT = "1.3.6.1.4.1.57264.1.11"
FULCIO_OID_SOURCE_REPO_URI = "1.3.6.1.4.1.57264.1.12"
FULCIO_OID_DEPLOYMENT_ENV = "1.3.6.1.4.1.57264.1.23"
FULCIO_OID_OIDC_SUB = "1.3.6.1.4.1.57264.1.24"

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
const alg = kt === 'ed25519' || kt === 'ed448' ? null : (curve === 'secp384r1' ? 'sha384' : 'sha256')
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


class _NoRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: ANN001
        raise RegistryError(f"refusing HTTP {code} redirect from {req.full_url} to {newurl}")


_OPENER = build_opener(_NoRedirectHandler())


def fetch_json(url: str, *, timeout: int = 30) -> dict[str, Any] | None:
    request = Request(
        url,
        headers={"Accept": "application/json", "User-Agent": "subtensor-ts-release-check/1"},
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


def _parse_der_tlv(buf: bytes, pos: int = 0) -> tuple[int, bytes, int]:
    if pos + 2 > len(buf):
        raise ValueError("truncated DER TLV")
    tag = buf[pos]
    pos += 1
    first_len = buf[pos]
    pos += 1
    if first_len & 0x80:
        n = first_len & 0x7F
        if n == 0 or n > 4 or pos + n > len(buf):
            raise ValueError("invalid DER length")
        length = int.from_bytes(buf[pos : pos + n], "big")
        pos += n
    else:
        length = first_len
    end = pos + length
    if end < pos or end > len(buf):
        raise ValueError("DER value exceeds buffer")
    return tag, buf[pos:end], end


def _decode_oid(raw: bytes) -> str:
    if not raw or (raw[-1] & 0x80):
        raise ValueError("invalid OID")
    vals = [raw[0] // 40, raw[0] % 40]
    acc = 0
    for byte in raw[1:]:
        acc = (acc << 7) | (byte & 0x7F)
        if not (byte & 0x80):
            vals.append(acc)
            acc = 0
    return ".".join(str(v) for v in vals)


def extract_fulcio_extensions(cert_der: bytes) -> dict[str, str]:
    """Extract Fulcio (1.3.6.1.4.1.57264.1.*) extensions from a DER X.509 cert."""
    tag, cert_seq, end = _parse_der_tlv(cert_der, 0)
    if tag != 0x30 or end != len(cert_der):
        raise ValueError("certificate is not a DER SEQUENCE")
    tbs_tag, tbs, _ = _parse_der_tlv(cert_seq, 0)
    if tbs_tag != 0x30:
        raise ValueError("tbsCertificate is not a DER SEQUENCE")
    extensions: dict[str, str] = {}
    pos = 0
    while pos < len(tbs):
        field_tag, field_val, pos = _parse_der_tlv(tbs, pos)
        if field_tag != 0xA3:
            continue
        ext_seq_tag, exts_seq, _ = _parse_der_tlv(field_val, 0)
        if ext_seq_tag != 0x30:
            raise ValueError("extensions field is not a DER SEQUENCE")
        epos = 0
        while epos < len(exts_seq):
            ext_tag, ext_val, epos = _parse_der_tlv(exts_seq, epos)
            if ext_tag != 0x30:
                continue
            oid_tag, oid_bytes, xpos = _parse_der_tlv(ext_val, 0)
            if oid_tag != 0x06:
                continue
            oid = _decode_oid(oid_bytes)
            if not oid.startswith("1.3.6.1.4.1.57264.1."):
                continue
            nt, nv, xpos = _parse_der_tlv(ext_val, xpos)
            if nt == 0x01:
                nt, nv, xpos = _parse_der_tlv(ext_val, xpos)
            if nt != 0x04:
                continue
            if nv and nv[0] == 0x0C:
                st, sb, se = _parse_der_tlv(nv, 0)
                if st == 0x0C and se == len(nv):
                    extensions[oid] = sb.decode("utf-8")
                    continue
            extensions[oid] = nv.decode("utf-8")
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
    verify_sig: Callable[[str, str, str, list[Any]], bool] = verify_dsse_signature,
) -> bool:
    items = attestations_doc.get("attestations")
    if not isinstance(items, list):
        return False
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
        wf = (build_def.get("externalParameters") or {}).get("workflow")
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

        env_matched = False
        if FULCIO_OID_DEPLOYMENT_ENV in fulcio:
            if fulcio[FULCIO_OID_DEPLOYMENT_ENV] != environment:
                continue
            env_matched = True
        if FULCIO_OID_OIDC_SUB in fulcio:
            if fulcio[FULCIO_OID_OIDC_SUB] != expected_sub:
                continue
            env_matched = True
        gh_env = ((build_def.get("internalParameters") or {}).get("github") or {}).get("environment")
        if gh_env is not None:
            if gh_env != environment:
                continue
            env_matched = True
        if not env_matched:
            continue
        if not verify_sig(cert_b64, envelope["payloadType"], envelope["payload"], envelope["signatures"]):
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
    get_json: Callable[[str], dict[str, Any] | None],
    verify_sig: Callable[[str, str, str, list[Any]], bool],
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
        raise IncompleteRelease(f"{package}@{version} is missing dist metadata")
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
        if metadata.get("optionalDependencies") != expected_opt:
            raise IncompleteRelease(
                f"@bittensor/sdk@{version} optionalDependencies mismatch: {metadata.get('optionalDependencies')!r}"
            )
    att_meta = dist.get("attestations")
    att_url = att_meta.get("url") if isinstance(att_meta, dict) else None
    if (
        not isinstance(att_url, str)
        or not _same_origin(att_url, base)
        or not urlsplit(att_url).path.startswith("/-/npm/v1/attestations/")
    ):
        raise IncompleteRelease(f"{package}@{version} is missing a same-origin npm attestations URL")
    att_doc = get_json(att_url)
    if att_doc is None or not _matching_slsa_provenance(
        att_doc,
        package=package,
        version=version,
        sha512_hex=sha512_hex,
        repository=repository,
        workflows=workflows,
        environment=environment,
        expected_ref=expected_ref,
        expected_commits=expected_commits,
        verify_sig=verify_sig,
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
    if parts.scheme not in ("https", "http") or not parts.netloc:
        raise ValueError(f"invalid npm registry URL: {registry!r}")
    resolved_env = environment or ("testnet" if "-" in version else "mainnet")
    resolved_wfs = workflows or (
        RC_PUBLISHER_WORKFLOWS if resolved_env == "testnet" else STABLE_PUBLISHER_WORKFLOWS
    )
    return base, resolved_env, resolved_wfs, commits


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
    get_json: Callable[[str], dict[str, Any] | None] = fetch_json,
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
            packument = get_json(f"{base}/{encoded_pkg}")
            dist_tags = packument.get("dist-tags") if isinstance(packument, dict) else None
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
    registry: str = "https://registry.npmjs.org",
    get_json: Callable[[str], dict[str, Any] | None] = fetch_json,
    verify_sig: Callable[[str, str, str, list[Any]], bool] = verify_dsse_signature,
) -> dict[str, list[str]]:
    base, resolved_env, resolved_wfs, commits = _resolve_params(
        version, allow_prerelease, environment, workflows, registry, expected_commit
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("version") != version:
        raise ValueError(f"manifest version {manifest.get('version')!r} != {version!r}")
    dist_dir = manifest_path.parent
    encoded_ver = quote(version, safe="")
    publish: list[str] = []
    skip: list[str] = []

    for entry in manifest["packages"]:
        package = entry["name"]
        if only_package is not None and package != only_package:
            continue
        encoded_pkg = quote(package, safe="@")
        # Read top-level packument dist-tags directly (works even when `latest` does not exist).
        packument = get_json(f"{base}/{encoded_pkg}")
        if packument is not None:
            dist_tags = packument.get("dist-tags")
            if isinstance(dist_tags, dict):
                current = dist_tags.get(tag)
                if (
                    isinstance(current, str)
                    and PRERELEASE_VERSION_RE.fullmatch(current) is not None
                    and compare_semver(current, version) > 0
                ):
                    raise IncompleteRelease(
                        f"refusing to move {package} dist-tag {tag!r} backward from newer version {current} to {version}"
                    )

        metadata = get_json(f"{base}/{encoded_pkg}/{encoded_ver}")
        if metadata is None:
            publish.append(package)
            continue
        tgz_bytes = (dist_dir / entry["filename"]).read_bytes()
        local_sri = "sha512-" + base64.b64encode(hashlib.sha512(tgz_bytes).digest()).decode("ascii")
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
            get_json=get_json,
            verify_sig=verify_sig,
        )
        skip.append(package)
    return {"publish": publish, "skip": skip}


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
