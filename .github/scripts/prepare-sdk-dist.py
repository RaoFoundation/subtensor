#!/usr/bin/env python3
"""Stamp the SDK's version (stable or RC) and strip monorepo-only inputs for PyPI builds."""

from __future__ import annotations

import argparse
import copy
import re
from pathlib import Path

from release_archive import (
    PRERELEASE_VERSION_RE,
    load_toml_text,
    normalize_stable_sdk_version,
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
    return bool(re.match(r"^\s*bittensor[-_]core(?:\s*(?:>=|==|~=|<|>|!=|\[)|$)", dep, flags=re.I))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk-version", default=None, help="Explicit SDK version to stamp (e.g. RC version).")
    parser.add_argument("--core-version", default=None, help="Pin bittensor-core==VERSION in [project].dependencies.")
    args = parser.parse_args()

    root = Path("sdk/python")
    manifest = root / "pyproject.toml"
    original_text = manifest.read_text(encoding="utf-8")
    original_parsed = load_toml_text(original_text)
    text = original_text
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

    # L13 + M9: rewrite only inside [project], strip [tool.uv.sources] + uv.lock, and validate
    # full round-trip parsed TOML equality against the expected transformed document.
    proj_match = re.search(r"(^\[project\]\r?\n.*?(?=\r?\n\[|\Z))", text, flags=re.M | re.S)
    if proj_match is None:
        raise SystemExit("[project] table not found in pyproject.toml")
    proj_body, vcount = re.subn(
        rf'^version\s*=\s*"{re.escape(raw_version)}"\r?$',
        f'version = "{version}"',
        proj_match.group(1),
        count=1,
        flags=re.M,
    )
    if vcount != 1:
        raise SystemExit("SDK manifest [project].version line not found")
    if args.core_version is not None:
        proj_body, ccount = re.subn(
            r"""(["'])bittensor[-_]core(?:>=|==)[^"']*\1""",
            f'"bittensor-core=={args.core_version}"',
            proj_body,
            count=1,
        )
        if ccount != 1:
            raise SystemExit("failed to pin bittensor-core in sdk/python/pyproject.toml")
    text = text[: proj_match.start(1)] + proj_body + text[proj_match.end(1) :]

    # These are monorepo-only development inputs. They must not appear in an
    # extracted sdist, where the sibling path and development lock do not exist.
    text, count = re.subn(r"\r?\n\[tool\.uv\.sources\]\r?\n.*?(?=\r?\n\[|\Z)", "\n", text, flags=re.S)
    if count != 1:
        raise SystemExit("tool.uv.sources table not found")

    expected = copy.deepcopy(original_parsed)
    expected_project = expected.get("project")
    if not isinstance(expected_project, dict):
        raise SystemExit("missing [project] table in parsed pyproject.toml")
    expected_project["version"] = version
    if args.core_version is not None:
        deps = expected_project.get("dependencies")
        if not isinstance(deps, list):
            raise SystemExit("missing [project].dependencies in parsed pyproject.toml")
        matched_idx = [i for i, dep in enumerate(deps) if isinstance(dep, str) and _is_bittensor_core_dep(dep)]
        if len(matched_idx) != 1:
            raise SystemExit(
                f"expected exactly one bittensor-core dependency in [project].dependencies, found {len(matched_idx)}"
            )
        deps[matched_idx[0]] = f"bittensor-core=={args.core_version}"
    uv_tbl = (expected.get("tool") or {}).get("uv")
    if not isinstance(uv_tbl, dict) or "sources" not in uv_tbl:
        raise SystemExit("tool.uv.sources table not found in parsed pyproject.toml")
    uv_tbl.pop("sources", None)

    parsed = load_toml_text(text)
    if _strip_empty_uv_table(parsed) != _strip_empty_uv_table(expected):
        raise SystemExit("post-rewrite validation failed: parsed TOML structure drifted from expected update")

    manifest.write_text(text, encoding="utf-8")
    (root / "uv.lock").unlink(missing_ok=True)


if __name__ == "__main__":
    main()
