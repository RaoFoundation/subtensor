#!/usr/bin/env python3
# /// script
# requires-python = ">=3.10"
# dependencies = ["sigstore==4.5.1"]
# ///
"""Check whether the complete, attested @bittensor/sdk release exists on npm.

Exit codes (matching check-python-release.py):
  0  all required packages exist at the requested version with verified provenance
     from a single consistent (and, when given, expected) source commit
  1  one or more packages are missing or lack matching verified provenance
  2  invalid arguments or registry/network/verifier error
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
from urllib.request import HTTPRedirectHandler, Request, build_opener

STABLE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
PRERELEASE_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$")
COMMIT_SHA_RE = re.compile(r"^[0-9a-fA-F]{40}$")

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
DIRECT_COMMIT_WORKFLOWS = frozenset(
    {
        ".github/workflows/release-train.yml",
        ".github/workflows/publish-ts-stable.yml",
    }
)
SLSA_PREDICATE_TYPE = "https://slsa.dev/provenance/v1"
MAX_RESPONSE_SIZE = 10 * 1024 * 1024


class RegistryError(RuntimeError):
    """npm registry could not provide authoritative release state."""


class IncompleteRelease(RuntimeError):
    """One or more required, attested packages are not yet published on npm."""


class _SameOriginRedirectHandler(HTTPRedirectHandler):
    """Refuse redirects that downgrade scheme or leave the initial host/port."""

    def __init__(self, expected_scheme: str, expected_netloc: str) -> None:
        self._expected_scheme = expected_scheme.lower()
        self._expected_netloc = expected_netloc.lower()

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        target = urlsplit(newurl)
        if target.scheme.lower() != self._expected_scheme or target.netloc.lower() != self._expected_netloc:
            raise URLError(
                f"refusing cross-origin redirect from {req.full_url} to {newurl}"
            )
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch_json(url: str, *, timeout: int = 30) -> dict[str, Any] | None:
    parsed = urlsplit(url)
    opener = build_opener(_SameOriginRedirectHandler(parsed.scheme, parsed.netloc))
    request = Request(
        url,
        headers={
            "Accept": "application/json",
            "User-Agent": "subtensor-ts-release-check/1",
        },
    )
    try:
        with opener.open(request, timeout=timeout) as response:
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


def _create_verifier() -> Any:
    try:
        from sigstore.verify import Verifier
    except ModuleNotFoundError as error:
        raise RegistryError("sigstore is required (run via `uv run --locked --script ...`)") from error
    try:
        return Verifier.production()
    except Exception as error:
        raise RegistryError(f"Sigstore verifier unavailable: {error}") from error


def _verify_dsse(
    bundle_dict: dict[str, Any],
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
    verifier: Any = None,
) -> dict[str, Any]:
    try:
        from cryptography.hazmat.asn1 import decode_der
        from cryptography.x509 import ExtensionNotFound, ObjectIdentifier
        from sigstore.errors import VerificationError
        from sigstore.models import Bundle, InvalidBundle
        from sigstore.verify import policy
    except ModuleNotFoundError as error:
        raise RegistryError("sigstore is required (run via `uv run --locked --script ...`)") from error

    class DeploymentEnvironment(policy.VerificationPolicy):
        _oid = ObjectIdentifier("1.3.6.1.4.1.57264.1.23")

        def __init__(self, expected: str) -> None:
            self._expected = expected

        def verify(self, cert: Any) -> None:
            try:
                ext = cert.extensions.get_extension_for_oid(self._oid).value
            except ExtensionNotFound as error:
                raise VerificationError(
                    f"Certificate does not contain DeploymentEnvironment ({self._oid.dotted_string})"
                ) from error
            ext_value = decode_der(str, ext.value)
            if ext_value != self._expected:
                raise VerificationError(
                    f"Certificate DeploymentEnvironment mismatch (got {ext_value!r}, expected {self._expected!r})"
                )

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
    if verifier is None:
        verifier = _create_verifier()
    try:
        payload_type, payload = verifier.verify_dsse(Bundle.from_json(json.dumps(bundle_dict)), cert_policy)
        statement = json.loads(payload) if payload_type == "application/vnd.in-toto+json" else None
    except (InvalidBundle, VerificationError, TypeError, ValueError) as error:
        raise IncompleteRelease(f"Sigstore verification failed: {error}") from error
    if not isinstance(statement, dict):
        raise IncompleteRelease("unexpected DSSE provenance payload")
    return statement


def _extract_resolved_git_commit(bdef: dict[str, Any], repository: str) -> str | None:
    deps = bdef.get("resolvedDependencies")
    if not isinstance(deps, list):
        return None
    prefixes = (
        f"git+https://github.com/{repository}",
        f"https://github.com/{repository}",
    )
    for dep in deps:
        if not isinstance(dep, dict):
            continue
        uri = dep.get("uri")
        digest = dep.get("digest")
        if not isinstance(uri, str) or not isinstance(digest, dict):
            continue
        if not any(uri == p or uri.startswith(f"{p}@") or uri.startswith(f"{p}.git") for p in prefixes):
            continue
        git_commit = digest.get("gitCommit")
        if isinstance(git_commit, str) and COMMIT_SHA_RE.fullmatch(git_commit):
            return git_commit.lower()
    return None


def _validate_attestations_url(att_url: str, registry: str) -> None:
    reg = urlsplit(registry)
    att = urlsplit(att_url)
    expected_scheme = reg.scheme.lower()
    if expected_scheme == "https" and att.scheme.lower() != "https":
        raise IncompleteRelease(f"attestations URL must use https: {att_url}")
    if att.scheme.lower() not in ("https", expected_scheme) or att.netloc.lower() != reg.netloc.lower():
        raise IncompleteRelease(
            f"attestations URL origin {att.scheme}://{att.netloc} does not match registry {reg.scheme}://{reg.netloc}"
        )


def _verify_provenance(
    metadata: dict[str, Any],
    package: str,
    version: str,
    repository: str,
    workflows: tuple[str, ...],
    environment: str,
    get_json: Callable[[str], dict[str, Any] | None],
    *,
    registry: str = "https://registry.npmjs.org",
    expected_commit: str | None = None,
    verifier: Any = None,
) -> str:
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

    raw_git_head = metadata.get("gitHead")
    git_head: str | None = None
    if raw_git_head is not None:
        if not isinstance(raw_git_head, str) or COMMIT_SHA_RE.fullmatch(raw_git_head) is None:
            raise IncompleteRelease(f"{spec} has invalid gitHead {raw_git_head!r}")
        git_head = raw_git_head.lower()

    att_url = (dist.get("attestations") or {}).get("url") if isinstance(dist.get("attestations"), dict) else None
    if not isinstance(att_url, str) or not att_url:
        raise IncompleteRelease(f"{spec} has no dist.attestations.url")
    _validate_attestations_url(att_url, registry)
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
            stmt = _verify_dsse(entry["bundle"], repository, workflows, environment, verifier)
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
        wf_path = wf.get("path")
        if not (
            stmt.get("_type") == "https://in-toto.io/Statement/v1"
            and stmt.get("predicateType") == SLSA_PREDICATE_TYPE
            and subject_ok
            and wf.get("repository") == f"https://github.com/{repository}"
            and wf_path in allowed_paths
        ):
            last_err = "verified statement subject/digest/workflow did not match policy"
            continue

        signed_commit = _extract_resolved_git_commit(bdef, repository)
        if signed_commit is None:
            last_err = "verified provenance is missing resolvedDependencies gitCommit"
            continue

        if wf_path in DIRECT_COMMIT_WORKFLOWS:
            if git_head is not None and git_head != signed_commit:
                last_err = f"metadata gitHead {git_head} does not match attested gitCommit {signed_commit}"
                continue
            effective_commit = signed_commit
        else:
            # watch-mainnet-release.yml runs from main while building a tagged release_sha;
            # gitHead inside the signed tarball identifies that release commit.
            if git_head is None:
                last_err = f"{wf_path} provenance requires package gitHead to identify the tagged release commit"
                continue
            effective_commit = git_head

        if expected_commit is not None and effective_commit != expected_commit:
            last_err = f"source commit {effective_commit} does not match expected commit {expected_commit}"
            continue

        return effective_commit

    raise IncompleteRelease(f"{spec} lacks matching verified provenance ({last_err})")


def check_release(
    *,
    version: str,
    allow_prerelease: bool = False,
    registry: str = "https://registry.npmjs.org",
    package: str | None = None,
    environment: str = "mainnet",
    expected_commit: str | None = None,
    repository: str = REPOSITORY,
    workflows: tuple[str, ...] = PUBLISHER_WORKFLOWS,
    get_json: Callable[[str], dict[str, Any] | None] = fetch_json,
    verifier: Any = None,
) -> list[str]:
    pattern = PRERELEASE_VERSION_RE if allow_prerelease else STABLE_VERSION_RE
    if pattern.fullmatch(version) is None:
        kind = "semver" if allow_prerelease else "stable X.Y.Z"
        raise ValueError(f"{version!r} is not a valid {kind} version")

    norm_commit: str | None = None
    if expected_commit is not None:
        if COMMIT_SHA_RE.fullmatch(expected_commit) is None:
            raise ValueError(f"{expected_commit!r} is not a valid 40-hex git commit SHA")
        norm_commit = expected_commit.lower()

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

    shared_verifier = verifier
    commits: dict[str, str] = {}
    for pkg, metadata in present:
        if shared_verifier is None and _verify_dsse is _DEFAULT_VERIFY_DSSE:
            shared_verifier = _create_verifier()
        commits[pkg] = _verify_provenance(
            metadata,
            pkg,
            version,
            repository,
            workflows,
            environment,
            get_json,
            registry=registry,
            expected_commit=norm_commit,
            verifier=shared_verifier,
        )

    unique_commits = set(commits.values())
    if len(unique_commits) != 1:
        summary = ", ".join(f"{pkg}={sha[:12]}" for pkg, sha in commits.items())
        raise IncompleteRelease(
            f"mixed source commits across npm packages at {version}: {summary}"
        )

    return [f"{pkg}@{version}" for pkg, _ in present]


_DEFAULT_VERIFY_DSSE = _verify_dsse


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
    parser.add_argument(
        "--expected-commit",
        help="Require all verified packages to originate from this 40-hex git commit SHA.",
    )
    args = parser.parse_args()
    try:
        verified = check_release(
            version=args.version,
            allow_prerelease=args.allow_prerelease,
            registry=args.registry,
            package=args.package,
            environment=args.environment,
            expected_commit=args.expected_commit,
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
