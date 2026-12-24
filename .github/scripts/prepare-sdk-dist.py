#!/usr/bin/env python3
"""Stamp the SDK's committed development version for a stable PyPI build."""

from __future__ import annotations

import re
import sys
from pathlib import Path

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from release_archive import STABLE_VERSION_RE, read_pyproject_version  # noqa: E402


def main() -> None:
    root = Path("sdk/python")
    manifest = root / "pyproject.toml"
    text = manifest.read_text(encoding="utf-8")
    # L3: validate exact [project].version via tomllib and rewrite only inside the [project] table.
    raw_version = read_pyproject_version(text, "SDK")
    if not raw_version.endswith(".dev0") or STABLE_VERSION_RE.fullmatch(raw_version.removesuffix(".dev0")) is None:
        raise SystemExit("SDK manifest must declare version X.Y.Z.dev0")
    version = raw_version.removesuffix(".dev0")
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
    text = text[: proj_match.start(1)] + proj_body + text[proj_match.end(1) :]

    # These are monorepo-only development inputs. They must not appear in an
    # extracted sdist, where the sibling path and development lock do not exist.
    text, count = re.subn(r"\n\[tool\.uv\.sources\]\n.*?(?=\n\[|\Z)", "\n", text, flags=re.S)
    if count != 1:
        raise SystemExit("tool.uv.sources table not found")
    manifest.write_text(text, encoding="utf-8")
    (root / "uv.lock").unlink(missing_ok=True)


if __name__ == "__main__":
    main()
