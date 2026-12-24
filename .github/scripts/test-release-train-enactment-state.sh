#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
helper="$script_dir/release-train-enactment-state.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin"

cat > "$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
slurp=false
for arg in "$@"; do
  [ "$arg" = "--slurp" ] && slurp=true
done
endpoint="${!#}"
emit() {
  if [ "$slurp" = true ]; then
    jq -s '.' "$1"
  else
    cat "$1"
  fi
}
case "$endpoint" in
  */actions/workflows/release-train.yml/runs*)
    [ "${MOCK_RUNS_FAIL:-false}" != true ] || { echo 'HTTP 502' >&2; exit 1; }
    if [ -n "${MOCK_RUNS_FAIL_ONCE_FILE:-}" ] && [ -f "$MOCK_RUNS_FAIL_ONCE_FILE" ]; then
      rm -f "$MOCK_RUNS_FAIL_ONCE_FILE"
      echo 'HTTP 502 transient' >&2
      exit 1
    fi
    emit "$MOCK_RUNS"
    ;;
  */actions/runs/*/jobs*)
    run=$(sed -E 's#.*/actions/runs/([0-9]+)/jobs.*#\1#' <<<"$endpoint")
    emit "$MOCK_DIR/jobs-$run.json"
    ;;
  */actions/runs/*/artifacts*)
    [ "${MOCK_ARTIFACTS_FAIL:-false}" != true ] || { echo 'HTTP 502' >&2; exit 1; }
    run=$(sed -E 's#.*/actions/runs/([0-9]+)/artifacts.*#\1#' <<<"$endpoint")
    emit "$MOCK_DIR/artifacts-$run.json"
    ;;
  *) echo "unexpected endpoint: $endpoint" >&2; exit 2 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

export PATH="$tmp/bin:$PATH"
export GITHUB_REPOSITORY=RaoFoundation/subtensor
export MOCK_RUNS="$tmp/runs.json"
export MOCK_DIR="$tmp"
export GH_API_RETRY_DELAY=0
commit=$(printf 'a%.0s' {1..40})

job() { # name status conclusion step step_conclusion [id]
  local jid="${6:-100}"
  jq -n --argjson id "$jid" --arg name "$1" --arg status "$2" --arg conclusion "$3" --arg step "$4" --arg sc "$5" \
    '{id: $id, name: $name, status: $status, conclusion: (if $conclusion == "" then null else $conclusion end),
      steps: [{name: $step, conclusion: (if $sc == "" then null else $sc end)}]}'
}
python_job() { job "Publish stable Python once mainnet runs this upgrade" "$1" "$2" "Publish to PyPI" "$3" 101; }
docs_job() { job "Deploy production docs once mainnet runs this upgrade" "$1" "$2" "Deploy to Vercel (production)" "$3" 102; }
ts_job() { job "Publish stable TypeScript once mainnet runs this upgrade" "$1" "$2" "Publish to npm" "$3" 103; }
jobs_file() { # run python-json docs-json [ts-json]
  if [ $# -ge 4 ]; then
    jq -n --argjson p "$2" --argjson d "$3" --argjson t "$4" '{total_count: 3, jobs: [$p, $d, $t]}' > "$tmp/jobs-$1.json"
  else
    jq -n --argjson p "$2" --argjson d "$3" '{total_count: 2, jobs: [$p, $d]}' > "$tmp/jobs-$1.json"
  fi
}
runs() {
  jq -n --args '{total_count: ($ARGS.positional | length), workflow_runs: [$ARGS.positional[] | {id: (. | tonumber), head_branch: "main"}]}' "$@" > "$MOCK_RUNS"
}

check() {
  local name="$1" python="$2" docs="$3" ts="${4:-false}" out
  out=$("$helper" "$commit" 2>/dev/null)
  if [ "$out" != "$(printf 'train_publishes_python=%s\ntrain_deploys_docs=%s\ntrain_publishes_ts=%s' "$python" "$docs" "$ts")" ]; then
    echo "FAIL $name: got"; echo "$out"; exit 1
  fi
  echo "ok $name"
}

runs 11
jobs_file 11 "$(python_job in_progress "" "")" "$(docs_job in_progress "" "")" "$(ts_job in_progress "" "")"
check still-waiting true true true

jobs_file 11 "$(python_job completed success success)" "$(docs_job completed success success)" "$(ts_job completed success success)"
check published-and-deployed true true true

# Stopped for a newer spec: green jobs whose publish steps were skipped.
jobs_file 11 "$(python_job completed success skipped)" "$(docs_job completed success skipped)" "$(ts_job completed success skipped)"
check stopped-for-newer-spec false false false

jobs_file 11 "$(python_job completed failure "")" "$(docs_job completed failure "")" "$(ts_job completed failure "")"
check gave-up false false false

# Publish step succeeded, but overall job failed (e.g. post-publish verification failed).
jobs_file 11 "$(python_job completed failure success)" "$(docs_job completed failure success)" "$(ts_job completed failure success)"
check publish-step-succeeded-but-job-failed false false false

# Publish step already failed while job is still in_progress running failure handoff.
jobs_file 11 "$(python_job in_progress "" failure)" "$(docs_job in_progress "" failure)" "$(ts_job in_progress "" failure)"
check in-progress-after-publish-step-failed false false false

# Publish step skipped while job is still in_progress (e.g. build_check failed/skipped before upload).
jobs_file 11 "$(python_job in_progress "" skipped)" "$(docs_job in_progress "" skipped)" "$(ts_job in_progress "" skipped)"
check in-progress-publish-step-skipped false false false

# L10: align step fixtures with exact production step names in release-train.yml:
# Python has `Verify complete publication on PyPI` after `Publish to PyPI`; TS has `Publish to npm` as its final step.
py_later_fail=$(jq -n '{id: 101, name: "Publish stable Python once mainnet runs this upgrade", status: "in_progress", conclusion: null, steps: [{name: "Publish to PyPI", conclusion: "success"}, {name: "Verify complete publication on PyPI", conclusion: "failure"}]}')
jobs_file 11 "$py_later_fail" "$(docs_job in_progress "" "")" "$(ts_job in_progress "" "")"
check in-progress-later-step-failed false true true

# Earlier step failed before Publish to npm ran while the job is still wrapping up.
ts_earlier_fail=$(jq -n '{id: 103, name: "Publish stable TypeScript once mainnet runs this upgrade", status: "in_progress", conclusion: null, steps: [{name: "Verify build provenance attestation of stable-ts-dist", conclusion: "failure"}, {name: "Publish to npm", conclusion: null}]}')
jobs_file 11 "$(python_job in_progress "" "")" "$(docs_job in_progress "" "")" "$ts_earlier_fail"
check in-progress-earlier-step-failed true true false

# Single transient API 502 recovers via gh_api retry instead of treating train as idle.
jobs_file 11 "$(python_job in_progress "" "")" "$(docs_job in_progress "" "")" "$(ts_job in_progress "" "")"
touch "$tmp/fail-once"
MOCK_RUNS_FAIL_ONCE_FILE="$tmp/fail-once" check transient-api-blip-recovers true true true

# Older train before TS publish job existed (or ENABLE_NPM_PUBLISH=false).
jobs_file 11 "$(python_job completed success success)" "$(docs_job completed success success)"
check python-and-docs-without-ts true true false

# A later dispatch of the same commit is still waiting.
runs 11 12
jobs_file 12 "$(python_job waiting "" "")" "$(docs_job completed success success)" "$(ts_job waiting "" "")"
check second-run-waiting true true true

# Paginated API responses (two pages of runs, two pages of jobs).
{
  jq -n '{total_count: 2, workflow_runs: [{id: 21, head_branch: "main"}]}'
  jq -n '{total_count: 2, workflow_runs: [{id: 22, head_branch: "main"}]}'
} > "$MOCK_RUNS"
jobs_file 21 "$(python_job completed failure "")" "$(docs_job completed failure "")"
{
  jq -n --argjson p "$(python_job completed success success)" '{total_count: 3, jobs: [$p]}'
  jq -n --argjson d "$(docs_job completed success success)" --argjson t "$(ts_job completed success success)" '{total_count: 3, jobs: [$d, $t]}'
} > "$tmp/jobs-22.json"
check paginated-runs-and-jobs true true true

runs
check deployed-outside-train false false false

export MOCK_RUNS_FAIL=true
check api-failure-falls-back false false false
unset MOCK_RUNS_FAIL

# L19 + H3: single-pass --discover-ts-artifacts collects non-expired attested stable-ts-dist artifact IDs
# via reconciled listings and fails closed via ts_artifact_lookup_err=true on runs/artifacts API outage
# or persistent pagination drift.
attest_job() { job "Attest the stable TypeScript SDK distribution" completed "$1" "Attest" "$1" 104; }
runs 31 32
jq -n --argjson p "$(python_job completed success success)" --argjson d "$(docs_job completed success success)" \
  --argjson t "$(ts_job completed failure "")" --argjson a "$(attest_job success)" \
  '{total_count: 4, jobs: [$p, $d, $t, $a]}' > "$tmp/jobs-32.json"
jq -n --argjson p "$(python_job completed failure "")" --argjson d "$(docs_job completed failure "")" \
  --argjson t "$(ts_job completed failure "")" --argjson a "$(attest_job failure)" \
  '{total_count: 4, jobs: [$p, $d, $t, $a]}' > "$tmp/jobs-31.json"
jq -n '{total_count: 3, artifacts: [{id: 501, expired: false}, {id: 502, expired: true}, {id: 505, expired: false}]}' > "$tmp/artifacts-32.json"

out_disc=$("$helper" "$commit" --discover-ts-artifacts 2>/dev/null)
expected_disc=$(printf 'train_publishes_python=true\ntrain_deploys_docs=true\ntrain_publishes_ts=false\nts_artifact_lookup_err=false\nts_artifact_ids=505,501')
if [ "$out_disc" != "$expected_disc" ]; then
  echo "FAIL discover-ts-artifacts: got"; echo "$out_disc"; exit 1
fi
echo "ok discover-ts-artifacts"

# H3: persistent pagination drift (total_count > returned distinct IDs) fails closed.
jq -n '{total_count: 5, artifacts: [{id: 501, expired: false}]}' > "$tmp/artifacts-32.json"
out_art_drift=$("$helper" "$commit" --discover-ts-artifacts 2>/dev/null)
expected_art_drift=$(printf 'train_publishes_python=true\ntrain_deploys_docs=true\ntrain_publishes_ts=false\nts_artifact_lookup_err=true\nts_artifact_ids=')
if [ "$out_art_drift" != "$expected_art_drift" ]; then
  echo "FAIL discover-ts-artifacts-pagination-drift: got"; echo "$out_art_drift"; exit 1
fi
echo "ok discover-ts-artifacts-pagination-drift"
jq -n '{total_count: 3, artifacts: [{id: 501, expired: false}, {id: 502, expired: true}, {id: 505, expired: false}]}' > "$tmp/artifacts-32.json"

out_art_err=$(MOCK_ARTIFACTS_FAIL=true "$helper" "$commit" --discover-ts-artifacts 2>/dev/null)
expected_art_err=$(printf 'train_publishes_python=true\ntrain_deploys_docs=true\ntrain_publishes_ts=false\nts_artifact_lookup_err=true\nts_artifact_ids=')
if [ "$out_art_err" != "$expected_art_err" ]; then
  echo "FAIL discover-ts-artifacts-api-err: got"; echo "$out_art_err"; exit 1
fi
echo "ok discover-ts-artifacts-api-err"

out_runs_err=$(MOCK_RUNS_FAIL=true "$helper" "$commit" --discover-ts-artifacts 2>/dev/null)
expected_runs_err=$(printf 'train_publishes_python=false\ntrain_deploys_docs=false\ntrain_publishes_ts=false\nts_artifact_lookup_err=true\nts_artifact_ids=')
if [ "$out_runs_err" != "$expected_runs_err" ]; then
  echo "FAIL discover-ts-artifacts-runs-err: got"; echo "$out_runs_err"; exit 1
fi
echo "ok discover-ts-artifacts-runs-err"

echo "all release-train-enactment-state cases passed"
