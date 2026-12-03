#!/usr/bin/env bash
# Build and run the Subtensor WASM metadata exporter inside a hardened,
# credential-free Docker container.
#
# The runtime WASM file is staged alone into a read-only mount (`/input:ro`),
# outputs are written to a dedicated temporary directory (`/out:rw`), and the
# runtime container executes with `--network=none`, `--read-only`,
# `--cap-drop=ALL`, and `--security-opt=no-new-privileges`.
#
# Usage:
#   ./scripts/metadata-exporter/export.sh \
#     --wasm <path/to/subtensor.wasm> \
#     --out-dir <output-dir> \
#     [--source <repo-root>] \
#     [--commit <40-hex-sha>] \
#     [--expected-spec-version <spec>] \
#     [--image-tag <docker-tag>] \
#     [--skip-build]

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
DEFAULT_SOURCE="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

source_dir="${DEFAULT_SOURCE}"
wasm_path=""
out_dir=""
commit=""
expected_spec=""
image_tag="subtensor-metadata-exporter:local"
skip_build=false

while [[ $# -gt 0 ]]; do
  case "$1" in
    --source) source_dir="${2:?--source requires a directory}"; shift 2 ;;
    --wasm) wasm_path="${2:?--wasm requires a file}"; shift 2 ;;
    --out-dir) out_dir="${2:?--out-dir requires a directory}"; shift 2 ;;
    --commit) commit="${2:?--commit requires a 40-char lowercase hex SHA}"; shift 2 ;;
    --expected-spec-version) expected_spec="${2:?--expected-spec-version requires an integer}"; shift 2 ;;
    --image-tag) image_tag="${2:?--image-tag requires a value}"; shift 2 ;;
    --skip-build) skip_build=true; shift ;;
    -h|--help) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

[[ -n "$wasm_path" ]] || { echo "--wasm is required" >&2; exit 2; }
[[ -n "$out_dir" ]] || { echo "--out-dir is required" >&2; exit 2; }
[[ -f "$wasm_path" && ! -L "$wasm_path" ]] || { echo "--wasm must be a regular file: $wasm_path" >&2; exit 1; }
[[ -d "$source_dir" ]] || { echo "--source must be a directory: $source_dir" >&2; exit 1; }

if [[ -n "$commit" ]]; then
  [[ "$commit" =~ ^[0-9a-f]{40}$ ]] \
    || { echo "--commit must be a lowercase 40-character hex SHA, got: $commit" >&2; exit 1; }
fi
if [[ -n "$expected_spec" ]]; then
  [[ "$expected_spec" =~ ^[0-9]+$ ]] \
    || { echo "--expected-spec-version must be a non-negative integer, got: $expected_spec" >&2; exit 1; }
fi

command -v docker >/dev/null || { echo "docker is required" >&2; exit 1; }

work_dir=$(mktemp -d "${TMPDIR:-/tmp}/subtensor-metadata-export.XXXXXX")
trap 'chmod -R u+w "$work_dir" 2>/dev/null || true; rm -rf "$work_dir"' EXIT

# Stage ONLY the single WASM blob into an isolated read-only input directory
# so the container never sees sibling artifacts or host directories.
stage_in="$work_dir/input"
stage_out="$work_dir/output"
mkdir -p "$stage_in" "$stage_out"
cp -- "$wasm_path" "$stage_in/subtensor.wasm"
chmod 0444 "$stage_in/subtensor.wasm"
chmod 0555 "$stage_in"

# Never run the runtime exporter container as UID 0, even if the caller is root.
run_uid=$(id -u)
run_gid=$(id -g)
if [[ "$run_uid" -eq 0 ]]; then
  run_uid=10001
  run_gid=10001
  chown "${run_uid}:${run_gid}" "$stage_out"
fi
chmod 0700 "$stage_out"

# Strip ambient tokens/credentials before invoking Docker build or run.
if [[ "$skip_build" != "true" ]]; then
  env -u GITHUB_TOKEN -u GH_TOKEN -u AWS_ACCESS_KEY_ID -u AWS_SECRET_ACCESS_KEY -u AWS_SESSION_TOKEN \
    DOCKER_BUILDKIT=1 docker build \
      --platform=linux/amd64 \
      --file "$SCRIPT_DIR/Dockerfile" \
      --tag "$image_tag" \
      "$source_dir"
fi

extra_args=()
[[ -n "$commit" ]] && extra_args+=(--commit "$commit")
[[ -n "$expected_spec" ]] && extra_args+=(--expected-spec-version "$expected_spec")

env -u GITHUB_TOKEN -u GH_TOKEN -u AWS_ACCESS_KEY_ID -u AWS_SECRET_ACCESS_KEY -u AWS_SESSION_TOKEN \
  docker run --rm \
    --platform=linux/amd64 \
    --network=none \
    --read-only \
    --cap-drop=ALL \
    --security-opt=no-new-privileges \
    --pids-limit=256 \
    --tmpfs /tmp:rw,noexec,nosuid,size=64m \
    --user "${run_uid}:${run_gid}" \
    -v "$stage_in:/input:ro" \
    -v "$stage_out:/out:rw" \
    "$image_tag" \
    --wasm /input/subtensor.wasm \
    --out-dir /out \
    "${extra_args[@]}"

expected_files=(
  "metadata-manifest.json"
  "metadata-v15.scale"
  "metadata-v16.scale"
)

# Verify the container wrote only the exact expected regular files (no symlinks
# or unexpected extras) before copying into the caller's output directory.
mapfile -t actual_files < <(find "$stage_out" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
if [[ "${#actual_files[@]}" -ne "${#expected_files[@]}" ]]; then
  echo "unexpected exporter outputs: ${actual_files[*]}" >&2
  exit 1
fi
for i in "${!expected_files[@]}"; do
  name="${expected_files[$i]}"
  if [[ "${actual_files[$i]}" != "$name" ]]; then
    echo "unexpected exporter output ${actual_files[$i]} (expected $name)" >&2
    exit 1
  fi
  if [[ ! -f "$stage_out/$name" || -L "$stage_out/$name" ]]; then
    echo "exporter output $name must be a regular non-symlink file" >&2
    exit 1
  fi
done

mkdir -p "$out_dir"
for name in "${expected_files[@]}"; do
  cp -- "$stage_out/$name" "$out_dir/$name"
done
