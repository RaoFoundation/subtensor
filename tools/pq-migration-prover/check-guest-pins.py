#!/usr/bin/env python3
"""Check all shipped guest hashes, SDK/runtime pins, and RISC Zero image IDs."""
import hashlib
import re
import subprocess
import sys
import tomllib
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parents[1]
errors = []


def require_equal(label, actual, expected):
    if actual != expected:
        errors.append(f"{label}: {actual} != {expected}")


def array_pin(source, constant):
    match = re.search(
        rf"pub const {re.escape(constant)}: \[u8; 32\] = \[(.*?)\];",
        source,
        re.S,
    )
    if not match:
        raise ValueError(f"missing runtime constant {constant}")
    return bytes(int(value, 16) for value in re.findall(r"0x([0-9a-fA-F]{2})", match[1])).hex()


EXPECTED_GUESTS = {"pq-guest-r0", "pq-ledger-guest-r0", "pq-evm-guest-r0"}

with (TOOLS / "guests.toml").open("rb") as stream:
    guests = tomllib.load(stream).get("guest", [])
seen_names = [guest.get("name") for guest in guests]
if len(seen_names) != len(set(seen_names)) or set(seen_names) != EXPECTED_GUESTS:
    errors.append(
        f"unexpected guest roster in guests.toml: {seen_names!r} != {sorted(EXPECTED_GUESTS)!r}"
    )
proof_source = (ROOT / "pallets/pq-keys/src/proof.rs").read_text() + (
    ROOT / "pallets/pq-keys/src/risc0.rs"
).read_text()
sdk_source = (ROOT / "sdk/bittensor-core/src/pq_guest.rs").read_text()

for guest in guests:
    name = guest["name"]
    path = ROOT / guest["embedded_file"]
    elf = path.read_bytes()
    actual_sha = hashlib.sha256(elf).hexdigest()
    require_equal(f"{name} embedded ELF sha256", actual_sha, guest["sha256"])
    require_equal(
        f"{name} runtime constant {guest['runtime_constant']}",
        array_pin(proof_source, guest["runtime_constant"]),
        guest["image_id"],
    )
    sdk_match = re.search(
        rf'pub const {re.escape(guest["runtime_constant"])}_HEX: &str =\s*"([0-9a-f]{{64}})"',
        sdk_source,
    )
    if not sdk_match:
        errors.append(f"missing bittensor-core {guest['runtime_constant']}_HEX")
    else:
        require_equal(f"{name} SDK image ID", sdk_match[1], guest["image_id"])
    try:
        require_equal(
            f"{name} SDK byte-array image ID",
            array_pin(sdk_source, guest["runtime_constant"]),
            guest["image_id"],
        )
    except ValueError as error:
        errors.append(str(error))
    try:
        command = ["cargo", "run", "--quiet", "--locked", "--manifest-path",
                   str(TOOLS / "image-id/Cargo.toml"), "--"]
        if not guest["program_binary"]:
            command.append("--wrap")
        command.append(str(path))
        result = subprocess.run(command, check=True, capture_output=True, text=True)
        actual_id = re.search(r"^image_id=([0-9a-f]{64})$", result.stdout, re.M).group(1)
        require_equal(f"{name} computed image ID", actual_id, guest["image_id"])
    except (OSError, subprocess.CalledProcessError, AttributeError) as error:
        errors.append(f"{name} image ID computation failed: {error}")
        if isinstance(error, subprocess.CalledProcessError):
            print(error.stderr, file=sys.stderr)
    else:
        print(f"{name}: sha256={actual_sha} image_id={actual_id}")

if errors:
    print("PQ guest pin drift detected:", file=sys.stderr)
    for error in errors:
        print(f"  - {error}", file=sys.stderr)
    print("Review tools/pq-migration-prover/REPRODUCING.md before changing pins.", file=sys.stderr)
    sys.exit(1)
print(f"All {len(guests)} guest pin set(s) agree.")
