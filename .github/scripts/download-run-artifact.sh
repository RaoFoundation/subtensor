#!/usr/bin/env bash
# Try fetching an immutable same-run artifact via the host artifact cache
# (read-through coalesced across jobs on the same worker). Writes `local=true`
# to OUTPUT_FILE on verified extraction, or `local=false` so the caller can
# fall back to actions/download-artifact.

set -euo pipefail

if [[ $# -ne 5 ]]; then
  echo "usage: $0 ARTIFACT_ID ARTIFACT_NAME EXPECTED_DIGEST DESTINATION OUTPUT_FILE" >&2
  exit 2
fi

artifact_id="$1"
artifact_name="$2"
expected_digest="$3"
destination="$4"
output_file="$5"

set_local() {
  printf 'local=%s\n' "$1" >> "$output_file"
}

if [[ "${FIREACTIONS_ARTIFACT_CACHE_DISABLE:-false}" == true ]] ||
   [[ -z "${GH_TOKEN:-}" ]] ||
   [[ -z "${GITHUB_REPOSITORY_ID:-}" ]] ||
   [[ ! "$artifact_id" =~ ^[1-9][0-9]*$ ]] ||
   [[ -z "$expected_digest" ]]; then
  set_local false
  exit 0
fi

expected_hex="${expected_digest#sha256:}"
if [[ ! "$expected_hex" =~ ^[0-9a-f]{64}$ ]]; then
  set_local false
  exit 0
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

token_url="${MMDS_TOKEN_URL:-http://169.254.169.254/latest/api/token}"
metadata_url="${ARTIFACT_CACHE_METADATA_URL:-http://169.254.169.254/latest/meta-data/artifact-cache}"

token=$(curl --fail --silent --connect-timeout 1 --max-time 2 \
  --request PUT --header 'X-Metadata-Token-TTL-Seconds: 60' \
  "$token_url" 2>/dev/null || true)
if [[ -z "$token" ]]; then
  set_local false
  exit 0
fi

if ! curl --fail --silent --connect-timeout 1 --max-time 2 \
  --header "X-Metadata-Token: $token" --header 'Accept: application/json' \
  --output "$tmp/meta.json" "$metadata_url" 2>/dev/null; then
  set_local false
  exit 0
fi

endpoint=$(GITHUB_REPOSITORY_ID="$GITHUB_REPOSITORY_ID" python3 -c '
import json, os, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    data = json.load(handle)
if (
    set(data) != {"schema_version", "endpoint", "repository_id"}
    or data.get("schema_version") != 1
    or data.get("endpoint") != "http://192.168.128.1:8093"
    or str(data.get("repository_id")) != os.environ["GITHUB_REPOSITORY_ID"]
):
    raise SystemExit(1)
print(data["endpoint"], end="")
' "$tmp/meta.json" 2>/dev/null || true)

if [[ -z "$endpoint" ]]; then
  set_local false
  exit 0
fi

started=$(date -u +%s)
# On a miss the cache first downloads the artifact itself. If nothing arrives for
# 30 s, GitHub is the faster way.
if ! curl --fail --silent --connect-timeout 2 --max-time 180 --speed-limit 1 --speed-time 30 \
  --header "Authorization: Bearer $GH_TOKEN" \
  --dump-header "$tmp/headers" \
  --output "$tmp/artifact.zip" \
  "$endpoint/v1/artifacts/$artifact_id" 2>/dev/null; then
  set_local false
  exit 0
fi

actual_hex=$(sha256sum "$tmp/artifact.zip" | awk '{print $1}')
if [[ "$actual_hex" != "$expected_hex" ]]; then
  echo "::warning::host artifact cache digest mismatch for $artifact_name ($artifact_id); falling back to GitHub" >&2
  set_local false
  exit 0
fi

mkdir -p "$destination"
python3 - "$tmp/artifact.zip" "$destination" <<'PY'
import pathlib
import stat
import sys
import zipfile

archive, dest = sys.argv[1:]
with zipfile.ZipFile(archive) as payload:
    total = 0
    for member in payload.infolist():
        path = pathlib.PurePosixPath(member.filename)
        mode = member.external_attr >> 16
        if (
            not member.filename
            or member.filename.startswith(("/", "\\"))
            or ".." in path.parts
            or (path.parts and ":" in path.parts[0])
            or stat.S_ISLNK(mode)
        ):
            raise SystemExit("unsafe artifact archive path")
        total += member.file_size
        if total > 4 * 1024 * 1024 * 1024:
            raise SystemExit("artifact archive exceeds extraction limit")
    payload.extractall(dest)
PY

cache_result=$(awk -F': *' 'tolower($1)=="x-fireactions-cache" {gsub("\r", "", $2); print tolower($2)}' "$tmp/headers" | tail -1)
seconds=$(($(date -u +%s) - started))
echo "Downloaded $artifact_name ($artifact_id) via local-${cache_result:-ok} in ${seconds}s."
set_local true
