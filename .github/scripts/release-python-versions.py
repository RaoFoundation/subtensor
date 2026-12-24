#!/usr/bin/env python3
"""Read the stable Python versions expected from an immutable release commit."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from release_archive import read_stable_python_versions


def release_versions(sdk_manifest: str, core_manifest: str) -> tuple[str, str]:
    # L15: reuse shared stable Python version reader/normalizer.
    return read_stable_python_versions(sdk_manifest, core_manifest)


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
