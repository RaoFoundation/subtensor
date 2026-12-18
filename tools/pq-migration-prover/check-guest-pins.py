#!/usr/bin/env python3
"""Check all shipped guest hashes, SDK/runtime pins, and RISC Zero image IDs."""
import hashlib
import re
import subprocess
import sys
from pathlib import Path

try:
    import tomllib  # Python 3.11+
except ModuleNotFoundError:  # pragma: no cover - Python 3.10 fallback
    try:
        import tomli as tomllib
    except ModuleNotFoundError:
        tomllib = None


def _parse_simple_toml(text):
    """Minimal TOML loader for guests.toml on Python 3.10 without tomllib/tomli."""
    data = {}
    current = None
    for lineno, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[[") and line.endswith("]]"):
            table = line[2:-2].strip()
            current = {}
            data.setdefault(table, []).append(current)
            continue
        if "=" not in line or current is None:
            raise ValueError(f"unsupported TOML syntax at line {lineno}: {raw_line!r}")
        key, raw_value = (part.strip() for part in line.split("=", 1))
        if raw_value == "true":
            value = True
        elif raw_value == "false":
            value = False
        elif len(raw_value) >= 2 and raw_value[0] == '"' and raw_value[-1] == '"':
            value = raw_value[1:-1]
        else:
            raise ValueError(f"unsupported TOML value at line {lineno}: {raw_value!r}")
        current[key] = value
    return data


def load_manifest(path):
    if tomllib is not None:
        with path.open("rb") as stream:
            return tomllib.load(stream)
    return _parse_simple_toml(path.read_text(encoding="utf-8"))

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parents[1]
errors = []


def require_equal(label, actual, expected):
    if actual != expected:
        errors.append(f"{label}: {actual} != {expected}")


def parse_array_constants(source):
    constants = {}
    for match in re.finditer(
        r"pub const (RISC0_[A-Z0-9_]+_IMAGE_ID): \[u8; 32\] = \[(.*?)\];",
        source,
        re.S,
    ):
        name = match.group(1)
        raw_bytes = [int(value, 16) for value in re.findall(r"0x([0-9a-fA-F]{2})", match.group(2))]
        if name in constants:
            errors.append(f"duplicate constant declaration: {name}")
        elif len(raw_bytes) != 32:
            errors.append(f"constant {name} does not contain 32 bytes (found {len(raw_bytes)})")
        else:
            constants[name] = bytes(raw_bytes).hex()
    return constants


def parse_hex_constants(source):
    constants = {}
    for match in re.finditer(
        r'pub const (RISC0_[A-Z0-9_]+_IMAGE_ID)_HEX: &str =\s*"([0-9a-f]{64})";',
        source,
    ):
        name = match.group(1)
        if name in constants:
            errors.append(f"duplicate hex constant declaration: {name}_HEX")
        else:
            constants[name] = match.group(2)
    return constants


manifest = load_manifest(TOOLS / "guests.toml")

guests = manifest.get("guest", [])
legacy_guests = manifest.get("legacy_guest", [])

if not guests:
    errors.append("guests.toml defines no [[guest]] entries")

proof_source = (ROOT / "pallets/pq-keys/src/proof.rs").read_text()
risc0_source = (ROOT / "pallets/pq-keys/src/risc0.rs").read_text()
sdk_source = (ROOT / "sdk/bittensor-core/src/pq_guest.rs").read_text()

runtime_constants = parse_array_constants(proof_source + "\n" + risc0_source)
sdk_array_constants = parse_array_constants(sdk_source)
sdk_hex_constants = parse_hex_constants(sdk_source)

expected_runtime_constants = {}
expected_sdk_constants = {}
registered_elfs = set()

for guest in guests:
    name = guest["name"]
    constant = guest["runtime_constant"]
    image_id = guest["image_id"]
    if not re.fullmatch(r"[0-9a-f]{64}", image_id):
        errors.append(f"{name}: invalid image_id {image_id!r}")
    if constant in expected_runtime_constants:
        errors.append(f"duplicate runtime_constant in guests.toml: {constant}")
    expected_runtime_constants[constant] = (name, image_id)
    expected_sdk_constants[constant] = (name, image_id)

    path = (ROOT / guest["embedded_file"]).resolve()
    registered_elfs.add(path)
    if not path.is_file():
        errors.append(f"{name}: missing embedded ELF {guest['embedded_file']}")
        continue

    elf = path.read_bytes()
    actual_sha = hashlib.sha256(elf).hexdigest()
    require_equal(f"{name} embedded ELF sha256", actual_sha, guest["sha256"])

    if constant not in runtime_constants:
        errors.append(f"missing runtime constant {constant}")
    else:
        require_equal(
            f"{name} runtime constant {constant}",
            runtime_constants[constant],
            image_id,
        )

    if constant not in sdk_hex_constants:
        errors.append(f"missing bittensor-core {constant}_HEX")
    else:
        require_equal(f"{name} SDK image ID", sdk_hex_constants[constant], image_id)

    if constant not in sdk_array_constants:
        errors.append(f"missing bittensor-core {constant}")
    else:
        require_equal(
            f"{name} SDK byte-array image ID",
            sdk_array_constants[constant],
            image_id,
        )

    try:
        command = [
            "cargo",
            "run",
            "--quiet",
            "--locked",
            "--manifest-path",
            str(TOOLS / "image-id/Cargo.toml"),
            "--",
        ]
        if not guest["program_binary"]:
            command.append("--wrap")
        command.append(str(path))
        result = subprocess.run(command, check=True, capture_output=True, text=True)
        actual_id = re.search(r"^image_id=([0-9a-f]{64})$", result.stdout, re.M).group(1)
        require_equal(f"{name} computed image ID", actual_id, image_id)
    except (OSError, subprocess.CalledProcessError, AttributeError) as error:
        errors.append(f"{name} image ID computation failed: {error}")
        if isinstance(error, subprocess.CalledProcessError):
            print(error.stderr, file=sys.stderr)
    else:
        print(f"{name}: sha256={actual_sha} image_id={actual_id}")

legacy_required = {"name", "image_id", "runtime_constant", "fixture_receipt"}
for legacy in legacy_guests:
    if set(legacy) != legacy_required:
        errors.append(
            f"legacy guest entry {legacy.get('name', '<unnamed>')} must have fields {sorted(legacy_required)}"
        )
        continue
    name = legacy["name"]
    constant = legacy["runtime_constant"]
    image_id = legacy["image_id"]
    if not re.fullmatch(r"[0-9a-f]{64}", image_id):
        errors.append(f"{name}: invalid legacy image_id {image_id!r}")
    if constant in expected_runtime_constants:
        errors.append(f"duplicate runtime_constant in guests.toml: {constant}")
    expected_runtime_constants[constant] = (name, image_id)
    if constant not in runtime_constants:
        errors.append(f"missing legacy runtime constant {constant}")
    else:
        require_equal(
            f"{name} legacy runtime constant {constant}",
            runtime_constants[constant],
            image_id,
        )
    fixture_path = ROOT / legacy["fixture_receipt"]
    if not fixture_path.is_file():
        errors.append(f"{name}: missing legacy fixture receipt {legacy['fixture_receipt']}")
    else:
        print(f"{name}: legacy image_id={image_id} fixture={legacy['fixture_receipt']}")

guests_dir = ROOT / "sdk/bittensor-core/guests"
actual_elfs = {path.resolve() for path in guests_dir.glob("*.elf")}
unregistered_elfs = sorted(actual_elfs - registered_elfs)
for elf_path in unregistered_elfs:
    errors.append(f"unregistered guest ELF in sdk/bittensor-core/guests/: {elf_path.name}")

for constant in sorted(set(runtime_constants) - set(expected_runtime_constants)):
    errors.append(f"unregistered runtime image ID constant in pallets/pq-keys: {constant}")

for constant in sorted(set(sdk_array_constants) - set(expected_sdk_constants)):
    errors.append(f"unregistered SDK image ID constant in pq_guest.rs: {constant}")

for constant in sorted(set(sdk_hex_constants) - set(expected_sdk_constants)):
    errors.append(f"unregistered SDK hex image ID constant in pq_guest.rs: {constant}_HEX")

if errors:
    print("PQ guest pin drift detected:", file=sys.stderr)
    for error in errors:
        print(f"  - {error}", file=sys.stderr)
    print("Review tools/pq-migration-prover/REPRODUCING.md before changing pins.", file=sys.stderr)
    sys.exit(1)

print(
    f"All {len(guests)} guest pin set(s) and {len(legacy_guests)} legacy pin(s) agree."
)
