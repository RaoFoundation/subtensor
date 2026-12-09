#!/usr/bin/env bash
# Reproduce and verify canonical RISC Zero guests in a digest-pinned container.
set -euo pipefail

TOOLS=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$TOOLS/../.." && pwd)
UTILITY_TARGET=$(mktemp -d "${TMPDIR:-/tmp}/pq-image-id-target.XXXXXX")
trap 'rm -rf "$UTILITY_TARGET"' EXIT
MODE=${1:-}
TARGET=${2:---all}
usage() {
  echo "usage: $0 {build|verify|check} [guest-name|--all]" >&2
  exit 2
}
[[ $MODE == build || $MODE == verify || $MODE == check ]] || usage
[[ $# -le 2 ]] || usage

value() { # key FILE; registry and toolchain files contain no untrusted TOML syntax
  python3 - "$1" "$2" <<'PY'
import re, sys
key, path = sys.argv[1:]
text = open(path, encoding="utf-8").read()
match = re.search(r'^' + re.escape(key) + r'\s*=\s*"([^"]+)"\s*$', text, re.M)
if not match:
    raise SystemExit(f"missing TOML string: {key} in {path}")
print(match.group(1))
PY
}
rows() {
  python3 - "$TOOLS/guests.toml" <<'PY'
import sys
try:
    import tomllib
except ImportError:
    raise SystemExit("guest registry requires Python 3.11+ (tomllib)")
with open(sys.argv[1], "rb") as f:
    rows = tomllib.load(f).get("guest", [])
required = {"name", "crate_dir", "elf_filename", "embedded_file", "program_binary", "sha256", "image_id", "runtime_constant"}
if not rows or any(set(row) != required for row in rows):
    raise SystemExit("each guest registry row must have exactly the documented fields")
for row in rows:
    if any("/" in row[k] or not row[k] for k in ("name", "elf_filename", "runtime_constant")):
        raise SystemExit("guest name, ELF filename, and runtime constant must be single path components")
    if row["crate_dir"].startswith(("/", "..")) or row["embedded_file"].startswith(("/", "..")):
        raise SystemExit("guest paths must stay inside the repository")
    print("\t".join(str(row[k]).lower() if isinstance(row[k], bool) else str(row[k]) for k in ("name", "crate_dir", "elf_filename", "embedded_file", "program_binary", "sha256", "image_id", "runtime_constant")))
PY
}

BUILDER_REPOSITORY=$(value builder_repository "$TOOLS/guest-build.toml")
BUILDER_TAG=$(value builder_tag "$TOOLS/guest-build.toml")
BUILDER_DIGEST=$(value builder_digest "$TOOLS/guest-build.toml")
EXPECTED_RUST=$(value rust "$TOOLS/guest-build.toml")
EXPECTED_RISC0=$(value risc0_zkvm "$TOOLS/guest-build.toml")
IMAGE="$BUILDER_REPOSITORY@$BUILDER_DIGEST"
export IMAGE BUILDER_TAG EXPECTED_RUST EXPECTED_RISC0 TOOLS
docker() {
  # bb's long-running service predates its docker-group membership. Preserve
  # that service (and other workers) by applying the supplementary group here.
  if docker_access=true command docker info >/dev/null 2>&1; then
    command docker "$@"
  elif [[ $(id -u) -eq 0 ]]; then
    command docker "$@"
  elif command -v sg >/dev/null && getent group docker >/dev/null; then
    # Re-exec this script under the group for the recursive builder invocation.
    sg docker -c "$(printf '%q ' command docker "$@")"
  else
    echo "docker is unavailable; install docker.io and grant the user daemon access" >&2
    return 1
  fi
}

has_builder_image() {
  docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$IMAGE" 2>/dev/null \
    | grep -Eq "^(docker\.io/)?${BUILDER_REPOSITORY}@${BUILDER_DIGEST}$"
}

if [[ $MODE != check ]]; then
  docker info >/dev/null
  if ! has_builder_image; then
    docker pull --platform linux/amd64 "$IMAGE" >/dev/null
  fi
  has_builder_image || {
    echo "builder digest drift: $IMAGE not present in local RepoDigests" >&2
    exit 1
  }
  actual_rust=$(docker run --rm --platform linux/amd64 --entrypoint rustc "$IMAGE" +risc0 --version)
  [[ $actual_rust == "rustc $EXPECTED_RUST" ]] || { echo "Rust toolchain drift: $actual_rust" >&2; exit 1; }
  local_cargo_risczero=$(cargo risczero --version 2>/dev/null || true)
  if [[ -n $local_cargo_risczero ]]; then
    [[ $local_cargo_risczero == "cargo-risczero $(value cargo_risczero "$TOOLS/guest-build.toml")" ]] || {
      echo "cargo-risczero version differs from guest-build.toml: $local_cargo_risczero" >&2
      exit 1
    }
  fi
fi

python3 - "$TOOLS" <<'PY'
import pathlib, sys, tomllib
root = pathlib.Path(sys.argv[1])
pins = tomllib.loads((root / "guest-build.toml").read_text())
guests = tomllib.loads((root / "guests.toml").read_text())["guest"]
for guest in guests:
    manifest_path = root / guest["crate_dir"] / "Cargo.toml"
    manifest = tomllib.loads(manifest_path.read_text())
    lockfile = manifest.get("package", {}).get("metadata", {}).get("pq-reproducible", {}).get("lockfile", "Cargo.lock")
    lock = tomllib.loads((manifest_path.parent / lockfile).read_text())
    patch_manifest = manifest if "patch" in manifest else tomllib.loads((root / "guest/Cargo.toml").read_text())
    patches = patch_manifest["patch"]["crates-io"]
    locked_sources = {package["name"]: package.get("source", "") for package in lock["package"]}
    for name in ("k256", "sha2", "curve25519_dalek", "crypto_bigint"):
        key = name.replace("_", "-")
        expected_rev = pins[name + "_rev"]
        if expected_rev not in locked_sources.get(key, ""):
            raise SystemExit(f"{guest['name']}: {key}: lockfile does not contain its exact immutable revision")
        if patches.get(key, {}).get("rev") != expected_rev:
            raise SystemExit(f"{guest['name']}: {key}: Cargo.toml does not contain its exact immutable revision")
PY

build_one() {
  local name=$1 crate=$2 filename=$3 embedded=$4 wrapped=$5 expected_sha=$6 expected_id=$7 constant=$8
  [[ $TARGET == --all || $TARGET == "$name" ]] || return 0
  local output="$ROOT/$embedded" staging work actual actual_id build_manifest=$crate
  if [[ $MODE != check && ( $expected_sha == PENDING || $expected_id == PENDING ) && $MODE != build ]]; then
    echo "$name: pending pins require build mode" >&2
    exit 1
  fi
  if [[ $MODE == build && ( $expected_sha == PENDING || $expected_id == PENDING ) ]]; then
    [[ $expected_sha == PENDING && $expected_id == PENDING ]] || {
      echo "$name: initialize sha256 and image ID together; refusing a partially pinned build" >&2
      exit 1
    }
  fi
  if [[ $MODE != check ]]; then
    staging=$(mktemp -d "${TMPDIR:-/tmp}/pq-guest-build.XXXXXX")
    work="$staging/work"
    mkdir -p "$work/src/tools/pq-migration-prover/$crate" "$work/src/tools/pq-migration-prover/statement" "$work/src/tools/pq-migration-prover/seed-statement" "$work/src/tools/pq-migration-prover/mnemonic-statement" "$work/cargo-home" "$work/target" "$work/output"
    chmod 0777 "$work/cargo-home" "$work/target"
    cp -a "$TOOLS/$crate/." "$work/src/tools/pq-migration-prover/$crate/"
    cp -a "$ROOT/vendor" "$work/src/vendor"
    cp -a "$TOOLS/statement/." "$work/src/tools/pq-migration-prover/statement/"
    cp -a "$TOOLS/seed-statement/." "$work/src/tools/pq-migration-prover/seed-statement/"
    cp -a "$TOOLS/mnemonic-statement/." "$work/src/tools/pq-migration-prover/mnemonic-statement/"
    rm -rf "$work/src/tools/pq-migration-prover/$crate/target" "$work/src/tools/pq-migration-prover/statement/target" "$work/src/tools/pq-migration-prover/seed-statement/target" "$work/src/tools/pq-migration-prover/mnemonic-statement/target"
    if [[ $crate == guest/* ]]; then
      cp -a "$TOOLS/guest/evm" "$work/src/tools/pq-migration-prover/guest/evm"
      cp -a "$TOOLS/guest/ledger" "$work/src/tools/pq-migration-prover/guest/ledger"
      cp "$TOOLS/guest/Cargo.toml" "$work/src/tools/pq-migration-prover/guest/Cargo.toml"
      cp "$TOOLS/guest/main.rs" "$work/src/tools/pq-migration-prover/guest/main.rs"
      build_manifest=guest
      cp "$TOOLS/guest/Cargo.lock" "$work/src/tools/pq-migration-prover/guest/Cargo.lock"
    elif [[ $crate == guest ]]; then
      cp "$TOOLS/guest/Cargo.lock" "$work/src/tools/pq-migration-prover/guest/Cargo.lock"
    else
      cp "$TOOLS/$crate/Cargo.lock" "$work/src/tools/pq-migration-prover/$crate/Cargo.lock"
    fi
    cat >"$work/build.sh" <<EOF
#!/bin/bash
set -euo pipefail
export CARGO_HOME=/cargo-home
export CARGO_TARGET_DIR=/target
export RISC0_FEATURE_bigint2=1
export RISCV_STRIP=/root/.risc0/toolchains/v2024.1.5-cpp-x86_64-unknown-linux-gnu/riscv32im-linux-x86_64/bin/riscv32-unknown-elf-strip
export CARGO_ENCODED_RUSTFLAGS=\$'-C\x1fpasses=lower-atomic\x1f-C\x1flink-arg=-Ttext=0x00200800\x1f-C\x1flink-arg=--fatal-warnings\x1f-C\x1fpanic=abort\x1f--cfg\x1fgetrandom_backend="custom"'
cargo +risc0 fetch --locked --target riscv32im-risc0-zkvm-elf --manifest-path /src/tools/pq-migration-prover/$build_manifest/Cargo.toml
cargo +risc0 build --locked --release --target riscv32im-risc0-zkvm-elf --manifest-path /src/tools/pq-migration-prover/$build_manifest/Cargo.toml --package $name
cp /target/riscv32im-risc0-zkvm-elf/release/$filename /output/guest.elf
# Cargo workspace membership changes symbol metadata even with identical loaded
# code. Strip local symbol/string tables to make the shipped ELF reproducible.
\$RISCV_STRIP --strip-all /output/guest.elf
rm -rf /cargo-home/{*,.[!.]*,..?*} /target/{*,.[!.]*,..?*}
EOF
    docker run --rm --platform linux/amd64 \
      --mount "type=bind,src=$work/src,dst=/src,readonly" \
      --mount "type=bind,src=$work/cargo-home,dst=/cargo-home" \
      --mount "type=bind,src=$work/target,dst=/target" \
      --mount "type=bind,src=$work/output,dst=/output" \
      --mount "type=bind,src=$work/build.sh,dst=/build.sh,readonly" \
      --workdir /src --entrypoint /bin/bash "$IMAGE" /build.sh
    output="$work/output/guest.elf"
    output_dir=${PQ_GUEST_OUTPUT_DIR:-$ROOT/target/pq-guests}
    mkdir -p "$output_dir"
    install -m 0644 "$output" "$output_dir/$filename"
    output="$output_dir/$filename"
  fi
  actual=$(sha256sum "$output" | cut -d' ' -f1)
  actual_id=$(image_id "$output" "$wrapped" | sed -n 's/^image_id=//p')
  [[ -n $actual_id ]] || { echo "$name: failed to compute image ID" >&2; exit 1; }
  if [[ $MODE == build ]]; then
    if [[ $expected_sha != PENDING && $expected_sha != "$actual" ]]; then
      echo "$name: ELF sha256 drift: $actual (manifest $expected_sha); review before updating pins" >&2
      exit 1
    fi
    if [[ $expected_id != PENDING && $expected_id != "$actual_id" ]]; then
      echo "$name: image ID drift: $actual_id (manifest $expected_id); review before updating pins" >&2
      exit 1
    fi
    if [[ $expected_sha == PENDING ]]; then
      mkdir -p "$(dirname "$ROOT/$embedded")"
      install -m 0644 "$output" "$ROOT/$embedded"
      python3 - "$TOOLS/guests.toml" "$name" "$actual" "$actual_id" <<'PY'
import re, sys
path, name, sha, image = sys.argv[1:]
text = open(path, encoding="utf-8").read()
row = re.search(r'(\[\[guest\]\]\n(?:(?!\[\[).)*name = "' + re.escape(name) + r'"(?:(?!\[\[).)*)', text, re.S)
if not row:
    raise SystemExit(f"guest not found: {name}")
replacement = row.group(1).replace('sha256 = "PENDING"', f'sha256 = "{sha}"').replace('image_id = "PENDING"', f'image_id = "{image}"')
open(path, "w", encoding="utf-8").write(text[:row.start(1)] + replacement + text[row.end(1):])
PY
    fi
    expected_sha=$actual
    expected_id=$actual_id
  fi
  [[ $actual == "$expected_sha" ]] || { echo "$name: embedded ELF sha256 drift: $actual != manifest $expected_sha" >&2; exit 1; }
  cmp "$output" "$ROOT/$embedded" || { echo "$name: rebuilt ELF differs byte-for-byte from $embedded" >&2; exit 1; }
  [[ $actual_id == "$expected_id" ]] || { echo "$name: image ID drift: $actual_id != manifest $expected_id" >&2; exit 1; }
  echo "$name: sha256=$actual image_id=$actual_id ($output)"
  [[ $MODE == check ]] || rm -rf "$staging"
}

image_id() {
  local elf=$1 wrap=$2 args=()
  [[ $wrap == false ]] && args+=(--wrap)
  if [[ -n ${PQ_GUEST_IMAGE_ID_BIN:-} ]]; then
    "$PQ_GUEST_IMAGE_ID_BIN" "${args[@]}" "$elf"
  elif command -v cargo >/dev/null; then
    CARGO_TARGET_DIR="$UTILITY_TARGET" cargo run --quiet --locked --manifest-path "$TOOLS/image-id/Cargo.toml" -- "${args[@]}" "$elf"
  else
    echo "cargo or PQ_GUEST_IMAGE_ID_BIN is needed to compute RISC Zero image IDs" >&2
    return 1
  fi
}

guest_rows=$(rows)
[[ -n $guest_rows ]] || { echo "guest registry produced no rows" >&2; exit 1; }
processed=0
while IFS=$'\t' read -r name crate filename embedded wrapped sha id constant; do
  [[ -n $name ]] || continue
  if [[ $TARGET == --all || $TARGET == "$name" ]]; then
    build_one "$name" "$crate" "$filename" "$embedded" "$wrapped" "$sha" "$id" "$constant"
    processed=$((processed + 1))
  fi
done <<<"$guest_rows"
if (( processed == 0 )); then
  if [[ $TARGET != --all ]]; then
    echo "unknown guest: $TARGET" >&2
    exit 2
  fi
  echo "no guests were processed" >&2
  exit 1
fi
