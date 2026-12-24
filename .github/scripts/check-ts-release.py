#!/usr/bin/env python3
# /// script
# requires-python = ">=3.10"
# dependencies = ["sigstore==4.5.1"]
# ///
"""Check whether the complete, attested @bittensor/sdk release exists on npm.

Exit codes (matching check-python-release.py):
  0  all required packages exist at the requested version with verified provenance
  1  one or more packages are missing or lack matching verified provenance
  2  invalid version or registry/network/verifier error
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
REPOSITORY = "RaoFoundation/subtensor"
PUBLISHER_WORKFLOWS = (
    "release-train.yml",
    "watch-mainnet-release.yml",
    "publish-ts-stable.yml",
)
SLSA_PREDICATE_TYPE = "https://slsa.dev/provenance/v1"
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


def _verify_dsse(
    bundle_dict: dict[str, Any], repository: str, workflows: tuple[str, ...], environment: str
) -> dict[str, Any]:
    try:
        from cryptography.x509 import ObjectIdentifier
        from sigstore.errors import VerificationError
        from sigstore.models import Bundle, InvalidBundle
        from sigstore.verify import Verifier, policy
    except ModuleNotFoundError as error:
        raise RegistryError("sigstore is required (run via `uv run --script ...`)") from error

    class DeploymentEnvironment(policy._SingleX509ExtPolicyV2):
        oid = ObjectIdentifier("1.3.6.1.4.1.57264.1.23")

    repo_url = f"https://github.com/{repository}"
    cert_policy = policy.AllOf(
        [
            policy.OIDCIssuerV2("https://token.actions.githubusercontent.com"),
            policy.OIDCSourceRepositoryURI(repo_url),
            policy.OIDCRunnerEnvironment("github-hosted"),
            policy.AnyOf(
                [policy.OIDCBuildSignerURI(f"{repo_url}/.github/workflows/{w}@refs/heads/main") for w in workflows]
            ),
            DeploymentEnvironment(environment),
        ]
    )
    try:
        verifier = Verifier.production()
    except Exception as error:
        raise RegistryError(f"Sigstore verifier unavailable: {error}") from error
    try:
        payload_type, payload = verifier.verify_dsse(Bundle.from_json(json.dumps(bundle_dict)), cert_policy)
        statement = json.loads(payload) if payload_type == "application/vnd.in-toto+json" else None
    except (InvalidBundle, VerificationError, TypeError, ValueError) as error:
        raise IncompleteRelease(f"Sigstore verification failed: {error}") from error
    if not isinstance(statement, dict):
        raise IncompleteRelease("unexpected DSSE provenance payload")
    return statement


def _verify_provenance(
    metadata: dict[str, Any],
    package: str,
    version: str,
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
    get_json: Callable[[str], dict[str, Any] | None],
) -> None:
    spec = f"{package}@{version}"
    dist = metadata.get("dist") if isinstance(metadata.get("dist"), dict) else {}
    integrity = dist.get("integrity")
    try:
        if not isinstance(integrity, str) or not integrity.startswith("sha512-"):
            raise ValueError
        digest = base64.b64decode(integrity[7:], validate=True)
        if len(digest) != 64:
            raise ValueError
    except (binascii.Error, ValueError):
        raise IncompleteRelease(f"{spec} is missing valid sha512 dist.integrity") from None
    sha512_hex = digest.hex()

    att_url = (dist.get("attestations") or {}).get("url") if isinstance(dist.get("attestations"), dict) else None
    if not isinstance(att_url, str) or not att_url.startswith("https://"):
        raise IncompleteRelease(f"{spec} has no dist.attestations.url")
    att_doc = get_json(att_url)
    entries = att_doc.get("attestations") if isinstance(att_doc, dict) else None
    if not isinstance(entries, list):
        raise IncompleteRelease(f"{spec} has no attestations at {att_url}")

    purl = f"pkg:npm/{quote(package, safe='/')}@{version}"
    allowed_paths = {f".github/workflows/{w}" for w in workflows}
    last_err = "no SLSA v1 provenance attestation found"
    for entry in entries:
        if not isinstance(entry, dict) or entry.get("predicateType") != SLSA_PREDICATE_TYPE or not isinstance(entry.get("bundle"), dict):
            continue
        try:
            stmt = _verify_dsse(entry["bundle"], repository, workflows, environment)
        except IncompleteRelease as error:
            last_err = str(error)
            continue
        subjects = stmt.get("subject") if isinstance(stmt.get("subject"), list) else []
        subject_ok = any(
            isinstance(s, dict) and s.get("name") == purl and isinstance(s.get("digest"), dict) and s["digest"].get("sha512") == sha512_hex
            for s in subjects
        )
        pred = stmt.get("predicate") if isinstance(stmt.get("predicate"), dict) else {}
        bdef = pred.get("buildDefinition") if isinstance(pred.get("buildDefinition"), dict) else {}
        ext = bdef.get("externalParameters") if isinstance(bdef.get("externalParameters"), dict) else {}
        wf = ext.get("workflow") if isinstance(ext.get("workflow"), dict) else {}
        if (
            stmt.get("_type") == "https://in-toto.io/Statement/v1"
            and stmt.get("predicateType") == SLSA_PREDICATE_TYPE
            and subject_ok
            and wf.get("repository") == f"https://github.com/{repository}"
            and wf.get("path") in allowed_paths
        ):
            return
        last_err = "verified statement subject/digest/workflow did not match policy"
    raise IncompleteRelease(f"{spec} lacks matching verified provenance ({last_err})")


def check_release(
    *,
    version: str,
    allow_prerelease: bool = False,
    registry: str = "https://registry.npmjs.org",
    package: str | None = None,
    environment: str = "mainnet",
    repository: str = REPOSITORY,
    workflows: tuple[str, ...] = PUBLISHER_WORKFLOWS,
    get_json: Callable[[str], dict[str, Any] | None] = fetch_json,
) -> list[str]:
    pattern = PRERELEASE_VERSION_RE if allow_prerelease else STABLE_VERSION_RE
    if pattern.fullmatch(version) is None:
        kind = "semver" if allow_prerelease else "stable X.Y.Z"
        raise ValueError(f"{version!r} is not a valid {kind} version")

    base = registry.rstrip("/")
    missing: list[str] = []
    present: list[tuple[str, dict[str, Any]]] = []
    for pkg in (package,) if package else PACKAGES:
        encoded_pkg = quote(pkg, safe="@")
        encoded_ver = quote(version, safe="")
        url = f"{base}/{encoded_pkg}/{encoded_ver}"
        metadata = get_json(url)
        if metadata is None:
            missing.append(pkg)
            continue
        if metadata.get("name") != pkg or metadata.get("version") != version:
            raise RegistryError(
                f"{url} returned unexpected metadata "
                f"(name={metadata.get('name')!r}, version={metadata.get('version')!r})"
            )
        present.append((pkg, metadata))

    if missing:
        raise IncompleteRelease(
            f"missing npm packages at {version}: {', '.join(missing)}"
        )
    for pkg, metadata in present:
        _verify_provenance(metadata, pkg, version, repository, workflows, environment, get_json)
    return [f"{pkg}@{version}" for pkg, _ in present]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument(
        "--allow-prerelease",
        action="store_true",
        help="Accept prerelease semver versions such as X.Y.Z-rc.N.",
    )
    parser.add_argument("--registry", default="https://registry.npmjs.org")
    parser.add_argument("--package", help="Verify only a single npm package.")
    parser.add_argument("--environment", default="mainnet")
    args = parser.parse_args()
    try:
        verified = check_release(
            version=args.version,
            allow_prerelease=args.allow_prerelease,
            registry=args.registry,
            package=args.package,
            environment=args.environment,
        )
    except IncompleteRelease as error:
        print(f"npm release incomplete: {error}", file=sys.stderr)
        return 1
    except (RegistryError, ValueError) as error:
        print(f"could not verify npm release: {error}", file=sys.stderr)
        return 2
    print(f"verified {len(verified)} attested npm package(s) at {args.version}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
