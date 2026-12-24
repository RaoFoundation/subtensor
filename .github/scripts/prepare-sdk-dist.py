#!/usr/bin/env python3
"""Stamp the SDK's version (stable or RC) and strip monorepo-only inputs for PyPI builds."""

from __future__ import annotations

import argparse
import copy
from pathlib import Path

import tomlkit

from release_archive import (
    PRERELEASE_VERSION_RE,
    load_toml_text,
    normalize_stable_sdk_version,
    parse_bittensor_core_dep,
    read_pyproject_version,
)


def _strip_empty_uv_table(doc: dict) -> dict:
    out = copy.deepcopy(doc)
    tool = out.get("tool")
    if isinstance(tool, dict):
        uv = tool.get("uv")
        if isinstance(uv, dict) and not uv:
            tool.pop("uv", None)
        if not tool:
            out.pop("tool", None)
    return out


def _is_bittensor_core_dep(dep: str) -> bool:
    try:
        return parse_bittensor_core_dep(dep, context="[project].dependencies") is not None
    except ValueError as err:
        raise SystemExit(str(err)) from err


def _mutate_manifest(doc: dict, *, version: str, core_version: str | None, label: str) -> None:
    """L-10: single shared mutation applied to both the tomlkit document and parsed verification dict."""
    project = doc.get("project")
    if not isinstance(project, dict):
        raise SystemExit(f"[project] table not found in {label}")
    project["version"] = version
    if core_version is not None:
        deps = project.get("dependencies")
        if not isinstance(deps, list):
            raise SystemExit(f"missing [project].dependencies in {label}")
        matched_idx = [i for i, dep in enumerate(deps) if isinstance(dep, str) and _is_bittensor_core_dep(dep)]
        if len(matched_idx) != 1:
            raise SystemExit(
                f"expected exactly one bittensor-core dependency in [project].dependencies, found {len(matched_idx)}"
            )
        deps[matched_idx[0]] = f"bittensor-core=={core_version}"

    # Monorepo-only development inputs must not appear in an extracted sdist, where the
    # sibling path and development lock do not exist.
    tool_tbl = doc.get("tool")
    uv_tbl = tool_tbl.get("uv") if isinstance(tool_tbl, dict) else None
    if not isinstance(uv_tbl, dict) or "sources" not in uv_tbl:
        raise SystemExit(f"tool.uv.sources table not found in {label}")
    del uv_tbl["sources"]
    if not uv_tbl:
        del tool_tbl["uv"]
    if not tool_tbl:
        del doc["tool"]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk-version", default=None, help="Explicit SDK version to stamp (e.g. RC version).")
    parser.add_argument("--core-version", default=None, help="Pin bittensor-core==VERSION in [project].dependencies.")
    args = parser.parse_args()

    root = Path("sdk/python")
    manifest = root / "pyproject.toml"
    original_text = manifest.read_text(encoding="utf-8")
    original_parsed = load_toml_text(original_text)
    raw_version = read_pyproject_version(original_text, "SDK")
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

    # L-9 + L-10: mutate pyproject.toml structurally via tomlkit + shared _mutate_manifest
    # (preserving formatting/comments without regex fragility) and verify parsed TOML round-trip.
    doc = tomlkit.parse(original_text)
    _mutate_manifest(doc, version=version, core_version=args.core_version, label="pyproject.toml")
    text = tomlkit.dumps(doc)

    expected = copy.deepcopy(original_parsed)
    _mutate_manifest(expected, version=version, core_version=args.core_version, label="parsed pyproject.toml")

    parsed = load_toml_text(text)
    if _strip_empty_uv_table(parsed) != _strip_empty_uv_table(expected):
        raise SystemExit("post-rewrite validation failed: parsed TOML structure drifted from expected update")

    manifest.write_text(text, encoding="utf-8")
    (root / "uv.lock").unlink(missing_ok=True)


if __name__ == "__main__":
    main()
