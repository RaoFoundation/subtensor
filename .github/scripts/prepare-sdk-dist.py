#!/usr/bin/env python3
"""Stamp the SDK's version (stable or RC) and strip monorepo-only inputs for PyPI builds."""

from __future__ import annotations

import argparse
import re
from pathlib import Path

from release_archive import (
    PRERELEASE_VERSION_RE,
    load_toml_text,
    normalize_stable_sdk_version,
    read_pyproject_version,
)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk-version", default=None, help="Explicit SDK version to stamp (e.g. RC version).")
    parser.add_argument("--core-version", default=None, help="Pin bittensor-core==VERSION in [project].dependencies.")
    args = parser.parse_args()

    root = Path("sdk/python")
    manifest = root / "pyproject.toml"
    text = manifest.read_text(encoding="utf-8")
    raw_version = read_pyproject_version(text, "SDK")
    if args.sdk_version is not None:
        if PRERELEASE_VERSION_RE.fullmatch(args.sdk_version) is None:
            raise SystemExit(f"Invalid --sdk-version: {args.sdk_version!r}")
        version = args.sdk_version
    else:
        # L15: reuse shared stable SDK version normalization.
        try:
            version = normalize_stable_sdk_version(raw_version)
        except ValueError as err:
            raise SystemExit(str(err)) from err

    if args.core_version is not None and PRERELEASE_VERSION_RE.fullmatch(args.core_version) is None:
        raise SystemExit(f"Invalid --core-version: {args.core_version!r}")

    # M9: rewrite only inside [project], strip [tool.uv.sources] + uv.lock, and validate
    # the rewritten TOML structure via tomllib/tomli before returning.
    proj_match = re.search(r"(^\[project\]\n.*?(?=\n\[|\Z))", text, flags=re.M | re.S)
    if proj_match is None:
        raise SystemExit("[project] table not found in pyproject.toml")
    proj_body, vcount = re.subn(
        rf'^version\s*=\s*"{re.escape(raw_version)}"$',
        f'version = "{version}"',
        proj_match.group(1),
        count=1,
        flags=re.M,
    )
    if vcount != 1:
        raise SystemExit("SDK manifest [project].version line not found")
    if args.core_version is not None:
        proj_body, ccount = re.subn(
            r'"bittensor-core(?:>=|==)[^"]*"',
            f'"bittensor-core=={args.core_version}"',
            proj_body,
            count=1,
        )
        if ccount != 1:
            raise SystemExit("failed to pin bittensor-core in sdk/python/pyproject.toml")
    text = text[: proj_match.start(1)] + proj_body + text[proj_match.end(1) :]

    # These are monorepo-only development inputs. They must not appear in an
    # extracted sdist, where the sibling path and development lock do not exist.
    text, count = re.subn(r"\n\[tool\.uv\.sources\]\n.*?(?=\n\[|\Z)", "\n", text, flags=re.S)
    if count != 1:
        raise SystemExit("tool.uv.sources table not found")

    parsed = load_toml_text(text)
    project_tbl = parsed.get("project")
    if not isinstance(project_tbl, dict) or project_tbl.get("version") != version:
        raise SystemExit("post-rewrite validation failed: [project].version mismatch")
    if "sources" in ((parsed.get("tool") or {}).get("uv") or {}):
        raise SystemExit("post-rewrite validation failed: [tool.uv.sources] still present")
    if args.core_version is not None:
        deps = project_tbl.get("dependencies") or []
        if f"bittensor-core=={args.core_version}" not in deps:
            raise SystemExit("post-rewrite validation failed: bittensor-core pin missing")

    manifest.write_text(text, encoding="utf-8")
    (root / "uv.lock").unlink(missing_ok=True)


if __name__ == "__main__":
    main()
