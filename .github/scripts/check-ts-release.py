#!/usr/bin/env python3
"""Check whether the complete, attested @bittensor/sdk release exists on npm.

Exit codes (matching check-python-release.py):
  0  all required packages exist at the requested version with matching provenance
  1  one or more packages are missing or lack matching trusted-publisher attestation
  2  invalid version or registry/network error
"""

from __future__ import annotations

import argparse
import base64
import binascii
import http.client
import json
import re
import subprocess
import sys
from collections.abc import Callable
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import Request, urlopen

STABLE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
PRERELEASE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$")

PACKAGES = (
    "@bittensor/sdk-linux-x64-gnu",
    "@bittensor/sdk-linux-arm64-gnu",
    "@bittensor/sdk-darwin-arm64",
    "@bittensor/sdk-darwin-x64",
    "@bittensor/sdk",
)

PUBLISHER_WORKFLOWS = (
    "release-train.yml",
    "watch-mainnet-release.yml",
    "publish-ts-stable.yml",
)
STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
SLSA_PREDICATE = "https://slsa.dev/provenance/v1"
GH_BUILD_TYPE = "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1"
FULCIO_ENV_OID = "1.3.6.1.4.1.57264.1.23"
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


def _sha512_hex_from_integrity(integrity: Any) -> str | None:
    if not isinstance(integrity, str) or not integrity.startswith("sha512-"):
        return None
    try:
        raw = base64.b64decode(integrity[len("sha512-") :], validate=True)
    except (ValueError, binascii.Error):
        return None
    if len(raw) != 64:
        return None
    return raw.hex()


def _extract_cert_environment(bundle: dict[str, Any]) -> str | None:
    vm = bundle.get("verificationMaterial")
    if not isinstance(vm, dict):
        return None
    cert_b64 = None
    cert = vm.get("certificate")
    if isinstance(cert, dict) and isinstance(cert.get("rawBytes"), str):
        cert_b64 = cert["rawBytes"]
    else:
        chain = vm.get("x509CertificateChain")
        certs = chain.get("certificates") if isinstance(chain, dict) else None
        if isinstance(certs, list) and certs and isinstance(certs[0], dict):
            raw = certs[0].get("rawBytes")
            if isinstance(raw, str):
                cert_b64 = raw
    if not cert_b64:
        return None
    try:
        der = base64.b64decode(cert_b64, validate=True)
        out = subprocess.check_output(
            ["openssl", "asn1parse", "-inform", "DER"],
            input=der,
            stderr=subprocess.DEVNULL,
        ).decode("utf-8", errors="strict")
    except (ValueError, binascii.Error, subprocess.SubprocessError, UnicodeDecodeError):
        return None
    lines = out.splitlines()
    for idx, line in enumerate(lines):
        if f":{FULCIO_ENV_OID}" not in line or idx + 1 >= len(lines):
            continue
        next_line = lines[idx + 1]
        if "[HEX DUMP]:" not in next_line:
            continue
        hex_val = next_line.split("[HEX DUMP]:", 1)[1].strip()
        try:
            inner = subprocess.check_output(
                ["openssl", "asn1parse", "-inform", "DER"],
                input=bytes.fromhex(hex_val),
                stderr=subprocess.DEVNULL,
            ).decode("utf-8", errors="strict")
        except (ValueError, subprocess.SubprocessError, UnicodeDecodeError):
            return None
        match = re.search(r"UTF8STRING\s+:(.*)", inner)
        if match:
            return match.group(1)
    return None


def _matching_provenance_attestation(
    attestations_doc: dict[str, Any],
    *,
    package: str,
    version: str,
    sha512_hex: str,
    repository: str,
    workflows: tuple[str, ...],
    ref: str,
    environment: str,
) -> bool:
    attestations = attestations_doc.get("attestations")
    if not isinstance(attestations, list):
        return False
    expected_purl = f"pkg:npm/{package.replace('@', '%40')}@{version}"
    expected_repo = f"https://github.com/{repository}"
    allowed_paths = {f".github/workflows/{w}" for w in workflows}
    for entry in attestations:
        if not isinstance(entry, dict) or entry.get("predicateType") != SLSA_PREDICATE:
            continue
        bundle = entry.get("bundle")
        if not isinstance(bundle, dict):
            continue
        if _extract_cert_environment(bundle) != environment:
            continue
        try:
            encoded = bundle["dsseEnvelope"]["payload"]
            statement = json.loads(base64.b64decode(encoded, validate=True))
        except (
            KeyError,
            TypeError,
            ValueError,
            UnicodeDecodeError,
            json.JSONDecodeError,
        ):
            continue
        if not isinstance(statement, dict):
            continue
        if (
            statement.get("_type") != STATEMENT_TYPE
            or statement.get("predicateType") != SLSA_PREDICATE
        ):
            continue
        predicate = statement.get("predicate")
        build_def = predicate.get("buildDefinition") if isinstance(predicate, dict) else None
        ext_params = build_def.get("externalParameters") if isinstance(build_def, dict) else None
        workflow = ext_params.get("workflow") if isinstance(ext_params, dict) else None
        if not isinstance(build_def, dict) or build_def.get("buildType") != GH_BUILD_TYPE:
            continue
        if not isinstance(workflow, dict) or any(
            (
                workflow.get("repository") != expected_repo,
                workflow.get("path") not in allowed_paths,
                workflow.get("ref") != ref,
            )
        ):
            continue
        subjects = statement.get("subject")
        if not isinstance(subjects, list):
            continue
        for subject in subjects:
            if (
                isinstance(subject, dict)
                and subject.get("name") == expected_purl
                and isinstance(subject.get("digest"), dict)
                and subject["digest"].get("sha512") == sha512_hex
            ):
                return True
    return False


def check_release(
    *,
    version: str,
    repository: str = "RaoFoundation/subtensor",
    workflows: tuple[str, ...] = PUBLISHER_WORKFLOWS,
    ref: str = "refs/heads/main",
    environment: str = "mainnet",
    packages: tuple[str, ...] = PACKAGES,
    allow_prerelease: bool = False,
    registry: str = "https://registry.npmjs.org",
    get_json: Callable[[str], dict[str, Any] | None] = fetch_json,
) -> list[str]:
    pattern = PRERELEASE_VERSION_RE if allow_prerelease else STABLE_VERSION_RE
    if pattern.fullmatch(version) is None:
        kind = "semver" if allow_prerelease else "stable X.Y.Z"
        raise ValueError(f"{version!r} is not a valid {kind} version")

    base = registry.rstrip("/")
    missing: list[str] = []
    verified: list[str] = []
    for package in packages:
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
        dist = metadata.get("dist")
        sha512_hex = _sha512_hex_from_integrity(
            dist.get("integrity") if isinstance(dist, dict) else None
        )
        if sha512_hex is None:
            raise IncompleteRelease(f"{package}@{version} is missing valid dist.integrity")
        attestations_url = f"{base}/-/npm/v1/attestations/{encoded_pkg}@{encoded_ver}"
        attestations = get_json(attestations_url)
        if attestations is None or not _matching_provenance_attestation(
            attestations,
            package=package,
            version=version,
            sha512_hex=sha512_hex,
            repository=repository,
            workflows=workflows,
            ref=ref,
            environment=environment,
        ):
            raise IncompleteRelease(
                f"{package}@{version} has no matching trusted-publisher attestation"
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
    parser.add_argument("--repository", default="RaoFoundation/subtensor")
    parser.add_argument("--workflow", action="append", dest="workflows")
    parser.add_argument("--ref", default="refs/heads/main")
    parser.add_argument("--environment", default="mainnet")
    parser.add_argument("--package", action="append", dest="packages")
    parser.add_argument(
        "--allow-prerelease",
        action="store_true",
        help="Accept prerelease semver versions such as X.Y.Z-rc.N.",
    )
    parser.add_argument("--registry", default="https://registry.npmjs.org")
    args = parser.parse_args()
    workflows = tuple(args.workflows) if args.workflows else PUBLISHER_WORKFLOWS
    packages = tuple(args.packages) if args.packages else PACKAGES
    try:
        verified = check_release(
            version=args.version,
            repository=args.repository,
            workflows=workflows,
            ref=args.ref,
            environment=args.environment,
            packages=packages,
            allow_prerelease=args.allow_prerelease,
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
