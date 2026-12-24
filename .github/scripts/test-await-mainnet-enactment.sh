#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
waiter="$script_dir/await-mainnet-enactment.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin"

printf 'not really wasm' > "$tmp/subtensor.wasm"
code_hash="0x$(python3 -c '
import hashlib, sys
print(hashlib.blake2b(open(sys.argv[1], "rb").read(), digest_size=32).hexdigest())
' "$tmp/subtensor.wasm")"
other_hash="0x$(printf '%064d' 7)"
release_sha=$(printf 'a%.0s' {1..40})
other_sha=$(printf 'b%.0s' {1..40})

cat > "$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
slurp=false
for arg in "$@"; do
  [ "$arg" = "--slurp" ] && slurp=true
done
endpoint="${!#}"
case "$endpoint" in
  */git/ref/tags/*)
    if [ "${MOCK_TAG_ERROR:-false}" = true ]; then
      echo 'gh: Internal Server Error (HTTP 500)' >&2
      exit 1
    fi
    if [ -z "$MOCK_TAG_SHA" ]; then
      echo 'gh: Not Found (HTTP 404)' >&2
      exit 1
    fi
    jq -n --arg sha "$MOCK_TAG_SHA" --arg t "${MOCK_TAG_TYPE:-commit}" '{object: {type: $t, sha: $sha}}'
    ;;
  */actions/runs/*/jobs*)
    echo jobs >> "$MOCK_GH_CALLS"
    out=$(jq -n --arg status "$MOCK_PROPOSE_STATUS" --arg conclusion "$MOCK_PROPOSE_CONCLUSION" \
      --arg submit "$MOCK_SUBMIT_CONCLUSION" \
      '{total_count: 2, jobs: [
        {id: 1, name: "Publish stable Python packages once mainnet runs this upgrade", status: "in_progress", conclusion: null, steps: []},
        {id: 2, name: "Propose mainnet upgrade (multisig)", status: $status,
         conclusion: (if $conclusion == "" then null else $conclusion end),
         steps: [
           {name: "Reserve immutable release tag", conclusion: "success"},
           {name: "Submit multisig proposal (CI half of deployment multisig)",
            conclusion: (if $submit == "" then null else $submit end)}
         ]}
      ]}')
    if [ "$slurp" = true ]; then
      jq -s '.' <<<"$out"
    else
      printf '%s\n' "$out"
    fi
    ;;
  */contents/runtime/src/lib.rs*)
    echo main >> "$MOCK_GH_CALLS"
    printf '    spec_version: %s,\n' "$MOCK_MAIN_SPEC"
    ;;
  *) echo "unexpected endpoint: $endpoint" >&2; exit 2 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

# Each probe call consumes the next "spec hash" line; "fail" simulates an RPC
# error and the last line repeats once the sequence runs out.
cat > "$tmp/probe" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
calls=0
[[ ! -f "$MOCK_PROBE_CALLS" ]] || calls=$(cat "$MOCK_PROBE_CALLS")
calls=$((calls + 1))
echo "$calls" > "$MOCK_PROBE_CALLS"
line=$(sed -n "${calls}p" "$MOCK_PROBE_SEQUENCE")
[ -n "$line" ] || line=$(tail -n 1 "$MOCK_PROBE_SEQUENCE")
[ "$line" != fail ] || exit 1
read -r spec hash <<<"$line"
[ "${MOCK_PROBE_SLEEP:-0}" -gt 0 ] && sleep "$MOCK_PROBE_SLEEP"
printf 'finalized_head=0x%064d\nspec_version=%s\ncode_hash=%s\n' 1 "$spec" "$hash"
EOF
chmod +x "$tmp/probe"

export PATH="$tmp/bin:$PATH"
export GH_TOKEN=test-token
export GITHUB_REPOSITORY=RaoFoundation/subtensor
export GITHUB_RUN_ID=777
export SPEC=493
export WASM="$tmp/subtensor.wasm"
export RELEASE_SHA="$release_sha"
export RUNTIME_PROBE="$tmp/probe"
export POLL_SECONDS=0
export MAIN_EVERY=5
export MOCK_PROBE_SEQUENCE="$tmp/sequence"
export MOCK_PROBE_CALLS="$tmp/probe-calls"
export MOCK_GH_CALLS="$tmp/gh-calls"

gh_calls() {
  grep -cx "$1" "$MOCK_GH_CALLS" || true
}

run_case() {
  local name="$1" expected_status="$2" expected_live="$3"
  local sequence="$4"
  rm -f "$MOCK_PROBE_CALLS"
  : > "$MOCK_GH_CALLS"
  printf '%b\n' "$sequence" > "$MOCK_PROBE_SEQUENCE"
  export GITHUB_OUTPUT="$tmp/output-$name"
  : > "$GITHUB_OUTPUT"
  local status=0
  "$waiter" > "$tmp/log-$name" 2>&1 || status=$?
  if [ "$status" -ne "$expected_status" ]; then
    echo "FAIL $name: exit $status, expected $expected_status" >&2
    cat "$tmp/log-$name" >&2
    exit 1
  fi
  local live
  live=$(sed -n 's/^live=//p' "$GITHUB_OUTPUT")
  if [ "$live" != "$expected_live" ]; then
    echo "FAIL $name: live='$live', expected '$expected_live'" >&2
    cat "$tmp/log-$name" >&2
    exit 1
  fi
  echo "ok $name"
}

defaults() {
  export WAIT_MINUTES=5
  export MOCK_TAG_SHA="$release_sha"
  export MOCK_TAG_TYPE=commit
  export MOCK_PROBE_SLEEP=0
  export MOCK_PROPOSE_STATUS=completed
  export MOCK_PROPOSE_CONCLUSION=success
  export MOCK_SUBMIT_CONCLUSION=success
  export MOCK_MAIN_SPEC=493
}

# Twelve polls before the upgrade: the proposal job is read once (it already
# succeeded) and main's spec on polls 1, 6 and 11.
defaults
run_case live-after-waiting 0 true "$(printf '492 %s\\n' "$other_hash"{,,,,,,,,,,,})493 $code_hash"
[ "$(cat "$MOCK_PROBE_CALLS")" -eq 13 ] || { echo "FAIL live-after-waiting: expected 13 probes" >&2; exit 1; }
[ "$(gh_calls jobs)" -eq 1 ] || { echo "FAIL live-after-waiting: read the jobs API $(gh_calls jobs) times, expected 1" >&2; exit 1; }
[ "$(gh_calls main)" -eq 3 ] || { echo "FAIL live-after-waiting: read main $(gh_calls main) times, expected 3" >&2; exit 1; }
grep -qx "code_hash=$code_hash" "$tmp/output-live-after-waiting" \
  || { echo "FAIL live-after-waiting: code_hash output missing for the pre-publish recheck" >&2; exit 1; }

# A proposal job that is still running is read on every poll until it ends.
defaults
export MOCK_PROPOSE_STATUS=in_progress MOCK_PROPOSE_CONCLUSION=""
run_case proposal-still-running 0 true "492 $other_hash\n492 $other_hash\n493 $code_hash"
[ "$(gh_calls jobs)" -eq 2 ] || { echo "FAIL proposal-still-running: read the jobs API $(gh_calls jobs) times, expected 2" >&2; exit 1; }

defaults
run_case transient-rpc-error 0 true "fail\n493 $code_hash"

defaults
run_case superseded-on-chain 0 false "494 $other_hash"

# vSPEC on this commit but another wasm live under SPEC: refuse loudly.
defaults
run_case other-runtime-at-spec 1 "" "493 $other_hash"

# A stale train at the live spec (no bump, different wasm, tag elsewhere) is
# not this train's release and must not fail.
defaults
export MOCK_TAG_SHA="$other_sha"
run_case stale-train-at-live-spec 0 false "493 $other_hash"

defaults
export MOCK_TAG_SHA="$other_sha"
run_case tag-names-another-commit 0 false "493 $code_hash"

defaults
export MOCK_TAG_SHA=""
run_case tag-missing 0 false "493 $code_hash"

defaults
export MOCK_PROPOSE_CONCLUSION=failure MOCK_SUBMIT_CONCLUSION=skipped
run_case proposal-failed 1 "" "492 $other_hash"

# The multisig went on chain, then a later step of propose-mainnet failed:
# keep waiting and publish when it executes.
defaults
export MOCK_PROPOSE_CONCLUSION=failure MOCK_SUBMIT_CONCLUSION=success
run_case proposal-failed-after-submit 0 true "492 $other_hash\n492 $other_hash\n493 $code_hash"
grep -q '^::warning::propose-mainnet finished as .failure. after the multisig was submitted' "$tmp/log-proposal-failed-after-submit" \
  || { echo "FAIL proposal-failed-after-submit: missing warning" >&2; exit 1; }
[ "$(gh_calls jobs)" -eq 1 ] || { echo "FAIL proposal-failed-after-submit: expected 1 jobs read" >&2; exit 1; }

defaults
export MOCK_PROPOSE_CONCLUSION=skipped MOCK_SUBMIT_CONCLUSION=""
run_case proposal-skipped 0 false "492 $other_hash"

defaults
export MOCK_MAIN_SPEC=494
run_case newer-train-queued 0 false "492 $other_hash"
grep -q '^::warning::main now carries spec 494.*scheduled watcher asks for the PyPI and docs approval' "$tmp/log-newer-train-queued" \
  || { echo "FAIL newer-train-queued: missing warning with publish guidance" >&2; exit 1; }

defaults
export WAIT_MINUTES=0
run_case deadline 1 "" "492 $other_hash"
grep -q '^::error::spec 493 is not live on mainnet after 0 minutes.*dispatch watch-mainnet-release.yml' "$tmp/log-deadline" \
  || { echo "FAIL deadline: missing retry guidance" >&2; exit 1; }

# Without WAIT_MINUTES the deadline is 20 hours, so a pending upgrade keeps
# waiting; stop the probe after a few polls by superseding on chain.
defaults
unset WAIT_MINUTES
run_case default-deadline-keeps-waiting 0 false "492 $other_hash\n492 $other_hash\n494 $other_hash"
[ "$(cat "$MOCK_PROBE_CALLS")" -eq 3 ] || { echo "FAIL default-deadline-keeps-waiting: expected 3 probes" >&2; exit 1; }

# L8: never succeed with live=true when a slow probe finishes strictly past the configured deadline.
defaults
export WAIT_MINUTES=0
export MOCK_PROBE_SLEEP=2
run_case live-after-deadline-rejected 1 "" "493 $code_hash"
grep -q 'after the configured deadline' "$tmp/log-live-after-deadline-rejected" \
  || { echo "FAIL live-after-deadline-rejected: missing deadline error" >&2; exit 1; }

# L2: annotated (non-commit) tag is rejected by gh_resolve_lightweight_tag and never treated as live.
defaults
export WAIT_MINUTES=0
export MOCK_TAG_TYPE=tag
run_case annotated-tag-rejected 1 "" "493 $code_hash"
grep -q 'lightweight Git tag' "$tmp/log-annotated-tag-rejected" \
  || { echo "FAIL annotated-tag-rejected: missing lightweight tag error" >&2; exit 1; }

echo "all await-mainnet-enactment cases passed"
