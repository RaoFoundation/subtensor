#!/usr/bin/env python3
"""Check whether the complete @bittensor/sdk release exists on npm.

Exit codes (matching check-python-release.py):
  0  all 5 packages exist at the requested version on npm
  1  one or more packages are missing at the requested version
  2  invalid version or registry/network error
"""

from __future__ import annotations

import argparse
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

MAX_RESPONSE_SIZE = 10 * 1024 * 1024


class RegistryError(RuntimeError):
    """npm registry could not provide authoritative release state."""


class IncompleteRelease(RuntimeError):
    """One or more required packages are not yet published on npm."""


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


def check_release(
    *,
    version: str,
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
    parser.add_argument("--registry", default="https://registry.npmjs.org")
    args = parser.parse_args()
    try:
        verified = check_release(
            version=args.version,
            allow_prerelease=args.allow_prerelease,
            registry=args.registry,
        )
    except IncompleteRelease as error:
        print(f"npm release incomplete: {error}", file=sys.stderr)
        return 1
    except (RegistryError, ValueError) as error:
        print(f"could not verify npm release: {error}", file=sys.stderr)
        return 2
    print(f"verified {len(verified)} npm packages at {args.version}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
