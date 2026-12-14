#!/usr/bin/env python3
"""Validate the Rust SDK E2E manifest and split every test into balanced shards.

Shards are packed by expected duration (longest first onto the least-loaded
shard). A manifest entry may carry a measured ``seconds`` hint; entries
without one cost ``DEFAULT_SECONDS``, the typical single-test duration, so
only outliers need a hint and new tests balance without one.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

EXPECTED_TESTS = 112
DEFAULT_SHARDS = 32
DEFAULT_SECONDS = 35
MAX_SECONDS = 3600
TEST_NAME = re.compile(r"^(?:intent|test)_[A-Za-z0-9_]+$")


def main() -> int:
    if len(sys.argv) not in (3, 4):
        print(f"usage: {sys.argv[0]} MANIFEST OUTPUT_FILE [SHARDS]", file=sys.stderr)
        return 2

    manifest_path = Path(sys.argv[1])
    output_path = Path(sys.argv[2])
    shard_count = int(sys.argv[3]) if len(sys.argv) == 4 else DEFAULT_SHARDS
    if shard_count < 1 or shard_count > EXPECTED_TESTS:
        raise SystemExit(f"invalid shard count: {shard_count}")

    payload = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(payload, list) or len(payload) != EXPECTED_TESTS:
        raise SystemExit(
            f"expected {EXPECTED_TESTS} Rust E2E manifest entries, got "
            f"{len(payload) if isinstance(payload, list) else 'non-list'}"
        )

    names: list[str] = []
    costs: list[int] = []
    for index, entry in enumerate(payload):
        if not isinstance(entry, dict) or not isinstance(entry.get("test"), str):
            raise SystemExit(f"manifest entry {index} has no string test name")
        if not set(entry) <= {"test", "seconds"}:
            raise SystemExit(f"manifest entry {index} has unknown keys")
        name = entry["test"]
        if TEST_NAME.fullmatch(name) is None:
            raise SystemExit(f"unsafe Rust E2E test name: {name!r}")
        seconds = entry.get("seconds", DEFAULT_SECONDS)
        if type(seconds) is not int or not 1 <= seconds <= MAX_SECONDS:
            raise SystemExit(f"{name}: seconds must be an integer from 1 through {MAX_SECONDS}")
        names.append(name)
        costs.append(seconds)

    if len(set(names)) != len(names):
        raise SystemExit("Rust E2E manifest contains duplicate test names")

    # Longest-processing-time-first packing. Ties break on manifest order and
    # shard index, so the matrix is deterministic for a given manifest. The
    # first `shard_count` placements each land on an empty shard.
    loads = [0] * shard_count
    members: list[list[int]] = [[] for _ in range(shard_count)]
    for index in sorted(range(len(names)), key=lambda i: (-costs[i], i)):
        shard = min(range(shard_count), key=lambda s: (loads[s], len(members[s]), s))
        members[shard].append(index)
        loads[shard] += costs[index]

    matrix = {
        "include": [
            {"shard": shard + 1, "tests": [names[index] for index in sorted(indices)]}
            for shard, indices in enumerate(members)
        ]
    }
    with output_path.open("a", encoding="utf-8") as output:
        output.write(f"test_count={len(names)}\n")
        output.write(f"shard_count={len(matrix['include'])}\n")
        output.write(f"test_matrix={json.dumps(matrix, separators=(',', ':'))}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
