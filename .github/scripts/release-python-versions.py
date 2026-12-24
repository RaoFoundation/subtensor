#!/usr/bin/env python3
"""Read the stable Python versions expected from an immutable release commit."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from release_archive import STABLE_VERSION_RE, read_pyproject_version  # noqa: E402


def release_versions(sdk_manifest: str, core_manifest: str) -> tuple[str, str]:
    sdk_raw = read_pyproject_version(sdk_manifest, "SDK")
    if not sdk_raw.endswith(".dev0") or STABLE_VERSION_RE.fullmatch(sdk_raw.removesuffix(".dev0")) is None:
        raise ValueError("SDK manifest must declare version X.Y.Z.dev0")
    core_raw = read_pyproject_version(core_manifest, "core")
    if STABLE_VERSION_RE.fullmatch(core_raw) is None:
        raise ValueError("core manifest must declare stable version X.Y.Z")
    return sdk_raw.removesuffix(".dev0"), core_raw


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("sdk_manifest", type=Path)
    parser.add_argument("core_manifest", type=Path)
    arguments = parser.parse_args()
    try:
        sdk, core = release_versions(
            arguments.sdk_manifest.read_text(), arguments.core_manifest.read_text()
        )
    except (OSError, ValueError) as error:
        print(f"could not determine release versions: {error}", file=sys.stderr)
        return 1
    print(json.dumps({"sdk": sdk, "core": core}, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
