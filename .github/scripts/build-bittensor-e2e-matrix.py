#!/usr/bin/env python3
"""Validate the Rust SDK E2E manifest and split every test into balanced shards.

Shards are packed by expected duration (longest first onto the least-loaded
shard). A manifest entry may carry a measured ``seconds`` hint: the median
wall time of the test, including its localnet start. Entries without one cost
``DEFAULT_SECONDS``, the median of the ``test_*`` hints, so new tests balance
without one.

``intent_*`` tests share one localnet per shard. Its start takes longer than
all of them together, so they fill ``INTENT_SHARDS`` shards instead of being
spread over every shard. Their hints leave the start out.

Shards expected to take at least ``HEAVY_SHARD_SECONDS`` run on
``HEAVY_RUNNER``: the slowest test generates a RISC Zero proof, which is
CPU-bound and sets the suite's wall clock. Its hint stays at its time on a
4-vCPU hosted runner to keep that routing. Hints come from the PR, so at most
``MAX_HEAVY_SHARDS`` shards are routed there. Shards without a ``runner`` use
the workflow's default.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

EXPECTED_TESTS = 112
DEFAULT_SHARDS = 28
DEFAULT_SECONDS = 14
INTENT_SHARDS = 2
INTENT_LOCALNET_SECONDS = 15
MAX_SECONDS = 3600
HEAVY_SHARD_SECONDS = 300
MAX_HEAVY_SHARDS = 2
HEAVY_RUNNER = "ci-docker-heavy"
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
    intents = [index for index, name in enumerate(names) if name.startswith("intent_")]
    units = [
        ([index], costs[index])
        for index, name in enumerate(names)
        if not name.startswith("intent_")
    ]
    for bundle in (intents[offset::INTENT_SHARDS] for offset in range(INTENT_SHARDS)):
        if bundle:
            units.append((bundle, INTENT_LOCALNET_SECONDS + sum(costs[i] for i in bundle)))
    loads = [0] * shard_count
    members: list[list[int]] = [[] for _ in range(shard_count)]
    for indices, cost in sorted(units, key=lambda unit: (-unit[1], unit[0][0])):
        shard = min(range(shard_count), key=lambda s: (loads[s], len(members[s]), s))
        members[shard].extend(indices)
        loads[shard] += cost

    heavy = sorted(
        (s for s in range(shard_count) if loads[s] >= HEAVY_SHARD_SECONDS),
        key=lambda s: (-loads[s], s),
    )[:MAX_HEAVY_SHARDS]
    include = []
    for shard, indices in enumerate(members):
        entry = {"shard": shard + 1, "tests": [names[index] for index in sorted(indices)]}
        if shard in heavy:
            entry["runner"] = HEAVY_RUNNER
        include.append(entry)
    matrix = {"include": include}
    with output_path.open("a", encoding="utf-8") as output:
        output.write(f"test_count={len(names)}\n")
        output.write(f"shard_count={len(matrix['include'])}\n")
        output.write(f"test_matrix={json.dumps(matrix, separators=(',', ':'))}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
