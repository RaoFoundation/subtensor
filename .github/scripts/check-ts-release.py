#!/usr/bin/env python3
"""Check whether the complete, attested @bittensor/sdk release exists on npm.

Exit codes (matching check-python-release.py):
  0  all 5 packages exist at the requested version on npm with valid metadata
     and matching SLSA provenance attestations
  1  one or more packages are missing, deprecated, malformed, or lack matching
     provenance attestations
  2  invalid arguments or registry/network error
"""

from __future__ import annotations

import argparse
import base64
import binascii
import http.client
import json
import re
import sys
from collections.abc import Callable
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import Request, urlopen

_PRERELEASE_ID = r"(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
STABLE_VERSION_RE = re.compile(
    r"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$"
)
PRERELEASE_VERSION_RE = re.compile(
    rf"^(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
    rf"(?:-{_PRERELEASE_ID}(?:\.{_PRERELEASE_ID})*)?$"
)

PLATFORM_PACKAGES = (
    "@bittensor/sdk-linux-x64-gnu",
    "@bittensor/sdk-linux-arm64-gnu",
    "@bittensor/sdk-darwin-arm64",
    "@bittensor/sdk-darwin-x64",
)
PACKAGES = (
    *PLATFORM_PACKAGES,
    "@bittensor/sdk",
)

STABLE_PUBLISHER_WORKFLOWS = (
    "release-train.yml",
    "watch-mainnet-release.yml",
    "publish-ts-stable.yml",
)
RC_PUBLISHER_WORKFLOWS = ("release-train.yml",)

STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
SLSA_PROVENANCE_PREDICATE = "https://slsa.dev/provenance/v1"
GITHUB_WORKFLOW_BUILD_TYPE = (
    "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1"
)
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


class RegistryError(RuntimeError):
    """npm registry could not provide authoritative release state."""


class IncompleteRelease(RuntimeError):
    """One or more required, attested packages are not yet published on npm."""


def fetch_json(url: str, *, timeout: int = 30) -> dict[str, Any] | None:
    request = Request(
        url,
        headers={
            "Accept": "application/json",
            "User-Agent": "subtensor-ts-release-check/1",
        },
    )
    try:
        with urlopen(request, timeout=timeout) as response:
            data = response.read(MAX_RESPONSE_SIZE + 1)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise RegistryError(f"{url} returned HTTP {error.code}") from error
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


def _parse_der_tlv(buf: bytes, pos: int = 0) -> tuple[int, bytes, int]:
    if pos + 2 > len(buf):
        raise ValueError("truncated DER TLV")
    tag = buf[pos]
    pos += 1
    first_len = buf[pos]
    pos += 1
    if first_len & 0x80:
        num_bytes = first_len & 0x7F
        if num_bytes == 0 or pos + num_bytes > len(buf):
            raise ValueError("invalid DER length")
        length = int.from_bytes(buf[pos : pos + num_bytes], "big")
        pos += num_bytes
    else:
        length = first_len
    end = pos + length
    if end > len(buf):
        raise ValueError("DER value exceeds buffer")
    return tag, buf[pos:end], end


def _decode_oid(raw: bytes) -> str:
    if not raw:
        raise ValueError("empty OID")
    vals = [raw[0] // 40, raw[0] % 40]
    acc = 0
    for byte in raw[1:]:
        acc = (acc << 7) | (byte & 0x7F)
        if not (byte & 0x80):
            vals.append(acc)
            acc = 0
    if raw[-1] & 0x80:
        raise ValueError("truncated OID")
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
            next_tag, next_val, xpos = _parse_der_tlv(ext_val, xpos)
            if next_tag == 0x01:  # optional critical BOOLEAN
                next_tag, next_val, xpos = _parse_der_tlv(ext_val, xpos)
            if next_tag != 0x04:  # OCTET STRING extnValue
                continue
            # Fulcio v2 extensions (.8+) wrap a DER UTF8String (0x0C) inside
            # the OCTET STRING; v1 extensions (.1-.7) store raw UTF-8 bytes.
            if next_val and next_val[0] == 0x0C:
                str_tag, str_bytes, str_end = _parse_der_tlv(next_val, 0)
                if str_tag == 0x0C and str_end == len(next_val):
                    extensions[oid] = str_bytes.decode("utf-8")
                    continue
            extensions[oid] = next_val.decode("utf-8")
    return extensions


def _sri_to_sha512_hex(integrity: str) -> str | None:
    if not isinstance(integrity, str) or not integrity.startswith("sha512-"):
        return None
    b64 = integrity[len("sha512-") :]
    if not b64:
        return None
    try:
        raw = base64.b64decode(b64, validate=True)
    except (ValueError, binascii.Error):
        return None
    if len(raw) != 64:
        return None
    return raw.hex()


def _expected_purl(package: str, version: str) -> str:
    return f"pkg:npm/{package.replace('@', '%40')}@{version}"


def _same_origin(url: str, registry: str) -> bool:
    u = urlsplit(url)
    r = urlsplit(registry)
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
) -> bool:
    items = attestations_doc.get("attestations")
    if not isinstance(items, list):
        return False

    expected_purl = _expected_purl(package, version)
    expected_repo_url = f"https://github.com/{repository}"
    allowed_paths = {f".github/workflows/{wf}" for wf in workflows}
    expected_sub = f"repo:{repository}:environment:{environment}"

    for att in items:
        if not isinstance(att, dict):
            continue
        if att.get("predicateType") != SLSA_PROVENANCE_PREDICATE:
            continue
        bundle = att.get("bundle")
        if not isinstance(bundle, dict):
            continue
        envelope = bundle.get("dsseEnvelope")
        if not isinstance(envelope, dict):
            continue
        if envelope.get("payloadType") != "application/vnd.in-toto+json":
            continue
        signatures = envelope.get("signatures")
        if not isinstance(signatures, list) or not signatures:
            continue
        encoded_payload = envelope.get("payload")
        if not isinstance(encoded_payload, str):
            continue
        try:
            statement = json.loads(base64.b64decode(encoded_payload, validate=True))
        except (ValueError, binascii.Error, UnicodeDecodeError, json.JSONDecodeError):
            continue
        if not isinstance(statement, dict):
            continue
        if (
            statement.get("_type") != STATEMENT_TYPE
            or statement.get("predicateType") != SLSA_PROVENANCE_PREDICATE
        ):
            continue

        subjects = statement.get("subject")
        if not isinstance(subjects, list) or not any(
            isinstance(subj, dict)
            and subj.get("name") == expected_purl
            and isinstance(subj.get("digest"), dict)
            and subj["digest"].get("sha512") == sha512_hex
            for subj in subjects
        ):
            continue

        predicate = statement.get("predicate")
        if not isinstance(predicate, dict):
            continue
        build_def = predicate.get("buildDefinition")
        run_details = predicate.get("runDetails")
        if not isinstance(build_def, dict) or not isinstance(run_details, dict):
            continue
        if build_def.get("buildType") != GITHUB_WORKFLOW_BUILD_TYPE:
            continue
        builder = run_details.get("builder")
        if not isinstance(builder, dict) or builder.get("id") != GITHUB_HOSTED_BUILDER_ID:
            continue
        ext_params = build_def.get("externalParameters")
        if not isinstance(ext_params, dict):
            continue
        workflow = ext_params.get("workflow")
        if not isinstance(workflow, dict):
            continue
        wf_repo = workflow.get("repository")
        wf_path = workflow.get("path")
        if wf_repo != expected_repo_url or wf_path not in allowed_paths:
            continue

        # Verify Fulcio signing certificate extensions (issuer, runner, repo,
        # workflow signer URI, and GitHub deployment environment).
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
            cert_der = base64.b64decode(cert_b64, validate=True)
            fulcio = extract_fulcio_extensions(cert_der)
        except (ValueError, binascii.Error, UnicodeDecodeError):
            continue

        issuer = fulcio.get(FULCIO_OID_ISSUER_V2) or fulcio.get(FULCIO_OID_ISSUER_V1)
        if issuer != GITHUB_OIDC_ISSUER:
            continue
        if fulcio.get(FULCIO_OID_RUNNER_ENVIRONMENT) != "github-hosted":
            continue
        if fulcio.get(FULCIO_OID_SOURCE_REPO_URI) != expected_repo_url:
            continue
        if (
            FULCIO_OID_GITHUB_REPO in fulcio
            and fulcio[FULCIO_OID_GITHUB_REPO] != repository
        ):
            continue
        signer_uri = fulcio.get(FULCIO_OID_BUILD_SIGNER_URI, "")
        if not signer_uri.startswith(f"{expected_repo_url}/{wf_path}@"):
            continue

        # Bind the expected GitHub Actions environment via Fulcio extensions
        # (.23 Deployment Environment and/or .24 OIDC Token Subject) or
        # internalParameters.github.environment; fail closed on any mismatch.
        env_checks: list[bool] = []
        if FULCIO_OID_DEPLOYMENT_ENV in fulcio:
            if fulcio[FULCIO_OID_DEPLOYMENT_ENV] != environment:
                continue
            env_checks.append(True)
        if FULCIO_OID_OIDC_SUB in fulcio:
            if fulcio[FULCIO_OID_OIDC_SUB] != expected_sub:
                continue
            env_checks.append(True)
        int_params = build_def.get("internalParameters")
        if isinstance(int_params, dict) and isinstance(int_params.get("github"), dict):
            gh_env = int_params["github"].get("environment")
            if gh_env is not None:
                if gh_env != environment:
                    continue
                env_checks.append(True)
        if not env_checks:
            continue

        return True

    return False


def check_release(
    *,
    version: str,
    allow_prerelease: bool = False,
    repository: str = "RaoFoundation/subtensor",
    environment: str | None = None,
    workflows: tuple[str, ...] | None = None,
    registry: str = "https://registry.npmjs.org",
    get_json: Callable[[str], dict[str, Any] | None] = fetch_json,
) -> list[str]:
    pattern = PRERELEASE_VERSION_RE if allow_prerelease else STABLE_VERSION_RE
    if pattern.fullmatch(version) is None:
        kind = "semver" if allow_prerelease else "stable X.Y.Z"
        raise ValueError(f"{version!r} is not a valid {kind} version")

    is_prerelease = "-" in version
    resolved_env = environment or ("testnet" if is_prerelease else "mainnet")
    resolved_workflows = workflows or (
        RC_PUBLISHER_WORKFLOWS if resolved_env == "testnet" else STABLE_PUBLISHER_WORKFLOWS
    )

    base = registry.rstrip("/")
    registry_parts = urlsplit(base)
    if registry_parts.scheme not in ("https", "http") or not registry_parts.netloc:
        raise ValueError(f"invalid npm registry URL: {registry!r}")

    expected_opt_deps = {plat: version for plat in PLATFORM_PACKAGES}
    missing: list[str] = []
    verified: list[str] = []
    for package in PACKAGES:
        encoded_pkg = quote(package, safe="@")
        encoded_ver = quote(version, safe="")
        url = f"{base}/{encoded_pkg}/{encoded_ver}"
        metadata = get_json(url)
        if metadata is None:
            missing.append(package)
            continue
        if metadata.get("name") != package or metadata.get("version") != version:
            raise RegistryError(
                f"{url} returned unexpected metadata "
                f"(name={metadata.get('name')!r}, version={metadata.get('version')!r})"
            )
        if metadata.get("deprecated"):
            raise IncompleteRelease(
                f"{package}@{version} is marked deprecated on npm"
            )

        dist = metadata.get("dist")
        if not isinstance(dist, dict):
            raise IncompleteRelease(f"{package}@{version} is missing dist metadata")
        integrity = dist.get("integrity")
        sha512_hex = _sri_to_sha512_hex(integrity)
        if sha512_hex is None:
            raise IncompleteRelease(
                f"{package}@{version} has missing or invalid dist.integrity"
            )
        tarball_url = dist.get("tarball")
        if not isinstance(tarball_url, str) or not _same_origin(tarball_url, base):
            raise IncompleteRelease(
                f"{package}@{version} has missing or off-origin dist.tarball"
            )

        if package == "@bittensor/sdk":
            if metadata.get("optionalDependencies") != expected_opt_deps:
                raise IncompleteRelease(
                    f"@bittensor/sdk@{version} optionalDependencies mismatch: "
                    f"got {metadata.get('optionalDependencies')!r}"
                )

        attestations_meta = dist.get("attestations")
        att_url = (
            attestations_meta.get("url")
            if isinstance(attestations_meta, dict)
            else None
        )
        if (
            not isinstance(att_url, str)
            or not _same_origin(att_url, base)
            or not urlsplit(att_url).path.startswith("/-/npm/v1/attestations/")
        ):
            raise IncompleteRelease(
                f"{package}@{version} is missing a same-origin npm attestations URL"
            )
        attestations_doc = get_json(att_url)
        if attestations_doc is None or not _matching_slsa_provenance(
            attestations_doc,
            package=package,
            version=version,
            sha512_hex=sha512_hex,
            repository=repository,
            workflows=resolved_workflows,
            environment=resolved_env,
        ):
            raise IncompleteRelease(
                f"{package}@{version} has no matching npm provenance attestation "
                f"for {repository} ({resolved_env})"
            )
        verified.append(f"{package}@{version}")

    if missing:
        raise IncompleteRelease(
            f"missing npm packages at {version}: {', '.join(missing)}"
        )
    return verified


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument(
        "--allow-prerelease",
        action="store_true",
        help="Accept prerelease semver versions such as X.Y.Z-rc.N.",
    )
    parser.add_argument(
        "--repository",
        default="RaoFoundation/subtensor",
        help="GitHub owner/repo expected in SLSA provenance attestations.",
    )
    parser.add_argument(
        "--environment",
        default=None,
        help="GitHub Actions environment expected in provenance (default: mainnet for stable, testnet for prerelease).",
    )
    parser.add_argument(
        "--workflow",
        action="append",
        default=None,
        help="Allowed publishing workflow filename. Repeat to allow more than one.",
    )
    parser.add_argument("--registry", default="https://registry.npmjs.org")
    args = parser.parse_args()
    try:
        verified = check_release(
            version=args.version,
            allow_prerelease=args.allow_prerelease,
            repository=args.repository,
            environment=args.environment,
            workflows=tuple(args.workflow) if args.workflow else None,
            registry=args.registry,
        )
    except IncompleteRelease as error:
        print(f"npm release incomplete: {error}", file=sys.stderr)
        return 1
    except (RegistryError, ValueError) as error:
        print(f"could not verify npm release: {error}", file=sys.stderr)
        return 2
    print(f"verified {len(verified)} attested npm packages at {args.version}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
