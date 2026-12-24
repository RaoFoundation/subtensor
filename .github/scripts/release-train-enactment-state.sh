#!/usr/bin/env bash
# Report whether a release-train run for COMMIT is active or has already
# reported success publishing stable Python, stable TypeScript, and docs (L3, L9, L11).

set -uo pipefail
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

commit="${1:?commit required}"
shift
discover_ts_artifacts=false
while [ "$#" -gt 0 ]; do
  case "$1" in
    --discover-ts-artifacts) discover_ts_artifacts=true; shift ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"

python=false; docs=false; ts=false
found_ids=()
artifact_lookup_err=false

handles() {
  jq -r --arg job "$2" --arg step "$3" "${JQ_PAGES} "'
    [pages | .jobs[]?
      | select(.name == $job)
      | (first(.steps[]? | select(.name == $step) | .conclusion) // "") as $sc
      | ([.steps[]? | .conclusion] | any(. == "failure" or . == "cancelled")) as $any_failed
      | ((.status != "completed") and ($any_failed | not) and ($sc != "skipped"))
        or ((.conclusion == "success") and ($sc == "success"))]
    | any' <<<"$1"
}

# L19 + L20: single pass over release-train runs + jobs per commit, returning enactment
# state (fail-open on API outage so live releases are never stranded) and optionally
# collecting non-expired attested `stable-ts-dist` artifact IDs (fail-closed via
# `ts_artifact_lookup_err=true` so watcher never rebuilds over an attested artifact).
if runs=$(gh_api_jq "repos/$GITHUB_REPOSITORY/actions/workflows/release-train.yml/runs?head_sha=${commit}&per_page=100" \
    '[pages | .workflow_runs[]? | select(.head_branch == "main")] | sort_by(.id) | reverse | .[].id'); then
  for run in $runs; do
    if ! jobs=$(gh_api --paginate --slurp "repos/$GITHUB_REPOSITORY/actions/runs/${run}/jobs?filter=latest&per_page=100"); then
      [ "$discover_ts_artifacts" = "true" ] && artifact_lookup_err=true
      continue
    fi
    [ "$(handles "$jobs" "$TS_TRAIN_PYTHON_PUBLISH_JOB" "$TS_TRAIN_PYTHON_PUBLISH_STEP")" = true ] && python=true
    [ "$(handles "$jobs" "$TS_TRAIN_DOCS_DEPLOY_JOB" "$TS_TRAIN_DOCS_DEPLOY_STEP")" = true ] && docs=true
    [ "$(handles "$jobs" "$TS_TRAIN_PUBLISH_JOB" "$TS_PUBLISH_STEP")" = true ] && ts=true
    if [ "$discover_ts_artifacts" = "true" ] && [ "$artifact_lookup_err" != "true" ]; then
      attested=$(jq -r --arg attest_job "$TS_TRAIN_ATTEST_JOB" "${JQ_PAGES} "'
        [pages | .jobs[]? | select(.name == $attest_job and .conclusion == "success")] | any
      ' <<<"$jobs")
      if [ "$attested" = "true" ]; then
        if run_aids=$(gh_api_jq \
            "repos/$GITHUB_REPOSITORY/actions/runs/${run}/artifacts?name=stable-ts-dist&per_page=100" \
            '[pages | .artifacts[]? | select(.expired == false)] | sort_by(.id) | reverse | .[].id'); then
          while IFS= read -r aid; do
            [ -n "$aid" ] && found_ids+=("$aid")
          done <<< "$run_aids"
        else
          artifact_lookup_err=true
        fi
      fi
    fi
  done
else
  echo "could not list release-train runs for $commit; assuming the train is not publishing" >&2
  [ "$discover_ts_artifacts" = "true" ] && artifact_lookup_err=true
fi

echo "train_publishes_python=$python"
echo "train_deploys_docs=$docs"
echo "train_publishes_ts=$ts"
if [ "$discover_ts_artifacts" = "true" ]; then
  if [ "$artifact_lookup_err" = "true" ]; then
    echo "ts_artifact_lookup_err=true"
    echo "ts_artifact_ids="
  else
    echo "ts_artifact_lookup_err=false"
    echo "ts_artifact_ids=$(IFS=,; echo "${found_ids[*]}")"
  fi
fi
