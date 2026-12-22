#!/usr/bin/env bash
# Report whether the important CI workflows passed for COMMIT.
#
# Usage: release-train-ci-status.sh COMMIT
# Exits 0 when all of them passed and 1 otherwise: as soon as one failed or
# was cancelled, once nothing is left to wait for, or after WAIT_MINUTES
# (default 20). Writes the reasons to the job summary, and a short plain-text
# version to MESSAGE_FILE when it is set.
#
# A result counts only when it tested the code being released:
#   - a run on main at COMMIT itself (push, or a manual dispatch), or
#   - for workflows that do not run on pushes, the last run of the pull
#     request that produced COMMIT, when the pull request's head has the same
#     tree as COMMIT. CI tests the head merged into main, so equal trees mean
#     main added nothing the pull request had not been tested with.
#     The run must certainly belong to that pull request and have tested it
#     against main: see pr_runs.

set -uo pipefail

commit="${1:?commit required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
wait_minutes="${WAIT_MINUTES:-20}"
poll_seconds="${POLL_SECONDS:-30}"
[[ "$wait_minutes" =~ ^[0-9]+$ ]] || { echo "WAIT_MINUTES must be a number" >&2; exit 2; }
repo_url="${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY"

# name | workflow file | event it normally runs on | job that must have run |
# pull request label that skips that job
workflows=(
  "Check Rust|check-rust.yml|push||"
  "Bittensor TS Checks (with Shield)|bittensor-ts-e2e.yml|push||"
  "Runtime Checks (with the mainnet clone upgrade)|runtime-checks.yml|pull_request|^clone-upgrade |skip-clone-upgrade"
  "Bittensor E2E Test|check-bittensor-e2e-tests.yml|pull_request|^rust-e2e shard |skip-bittensor-e2e-tests"
)

gh_api() {
  if command -v timeout >/dev/null 2>&1; then
    timeout 60 gh api "$@"
  else
    gh api "$@"
  fi
}

run_fields='{id, path, event, status, conclusion, url: .html_url}'

# Sets main_runs, and pr_problem or the pr_* fields and pr_runs. Returns 1
# when GitHub could not be read.
load_runs() {
  local pull commit_tree head_tree head pushed manual
  # One request per event: events such as issue comments also count as runs
  # of main's head, hundreds of them, and would push these off the page.
  pushed=$(gh_api "repos/$GITHUB_REPOSITORY/actions/runs?head_sha=$commit&branch=main&event=push&per_page=100" \
    --jq "[.workflow_runs[] | $run_fields]") || return 1
  manual=$(gh_api "repos/$GITHUB_REPOSITORY/actions/runs?head_sha=$commit&branch=main&event=workflow_dispatch&per_page=100" \
    --jq "[.workflow_runs[] | $run_fields]") || return 1
  main_runs=$(jq -c --argjson manual "$manual" '. + $manual' <<<"$pushed") || return 1

  if [ -z "$pr" ]; then
    pull=$(gh_api "repos/$GITHUB_REPOSITORY/commits/$commit/pulls" \
      | jq -c --arg sha "$commit" --arg repo "$GITHUB_REPOSITORY" \
        'first(.[] | select(.merged_at != null and .merge_commit_sha == $sha
          and .base.ref == "main" and .base.repo.full_name == $repo)) // {}') \
      || return 1
    if [ "$pull" = "{}" ]; then
      pr_problem="no pull request merged into main produced this commit"
      return 0
    fi
    head=$(jq -r '.head.sha' <<<"$pull")
    # Every other pull request from the same branch (null when they cannot all
    # be listed, as for a deleted fork), and the last time this one was opened
    # or moved to another base branch.
    pr_others=$(gh_api --method GET "repos/$GITHUB_REPOSITORY/pulls" -f state=all -F per_page=100 \
      -f head="$(jq -r '.head | "\(.repo.owner.login):\(.ref)"' <<<"$pull")" \
      | jq -c --argjson pull "$pull" \
        'if length == 100 or all(.number != $pull.number) then null
          else [.[] | select(.number != $pull.number) | {created_at, closed_at}] end') \
      || return 1
    pr_since=$(gh_api --paginate "repos/$GITHUB_REPOSITORY/issues/$(jq -r '.number' <<<"$pull")/events?per_page=100" \
      --jq '.[] | select(.event == "base_ref_changed" or .event == "automatic_base_change_succeeded") | .created_at' \
      | jq -Rnr --argjson pull "$pull" '[inputs, $pull.created_at] | max') \
      || return 1
    commit_tree=$(gh_api "repos/$GITHUB_REPOSITORY/git/commits/$commit" --jq '.tree.sha') || return 1
    head_tree=$(gh_api "repos/$GITHUB_REPOSITORY/git/commits/$head" --jq '.tree.sha') || return 1
    pr=$(jq -r '.number' <<<"$pull")
    pr_json="$pull"
    pr_problem=""
    [ "$commit_tree" = "$head_tree" ] \
      || pr_problem="PR #$pr was tested without changes that were already on main, so this exact code was not tested"
  fi

  [ -z "$pr_problem" ] || return 0
  head=$(jq -r '.head.sha' <<<"$pr_json")
  # A run does not say which pull request it tested: GitHub empties its
  # pull_requests once that one is closed, and lists later ones from the same
  # branch. So `verified` means that no other pull request from the branch was
  # open when the run started, and that this one already targeted main.
  pr_runs=$(gh_api "repos/$GITHUB_REPOSITORY/actions/runs?head_sha=$head&event=pull_request&per_page=100" \
    | jq -c --argjson pull "$pr_json" --argjson others "$pr_others" --arg since "$pr_since" \
      "[.workflow_runs[] | select(.head_branch == \$pull.head.ref and .created_at <= \$pull.merged_at)
        | . as \$run | $run_fields + {verified: (
            \$pull.head.repo.full_name != null
            and \$run.head_repository.full_name == \$pull.head.repo.full_name
            and \$run.created_at > \$since
            and \$others != null
            and (\$others | all(.created_at > \$run.created_at
              or (.closed_at != null and .closed_at < \$run.created_at))))}]") \
    || return 1
}

latest() { # runs-json workflow-file
  jq -c --arg path ".github/workflows/$2" \
    '[.[] | select(.path == $path)] | max_by(.id) // empty' <<<"$1"
}

# Prints the names of a run's jobs with one of the given conclusions.
job_names() { # run-id conclusion...
  local run="$1"
  shift
  gh_api --paginate "repos/$GITHUB_REPOSITORY/actions/runs/$run/jobs?filter=latest&per_page=100" \
    --jq '.jobs[] | "\(.conclusion)\t\(.name)"' \
    | awk -F '\t' -v wanted=" $* " 'index(wanted, " " $1 " ") { print $2 }'
}

# Sets state (passed, failed, waiting or missing; only waiting can still
# change by itself), detail, source and url.
evaluate() { # workflow-file event required-job skip-label
  local run="" from_pr=false id conclusion names
  state=missing detail="" source="" url="$repo_url/actions/workflows/$1"

  run=$(latest "$main_runs" "$1")
  # A partial manual run (try_runtime_only) is not a result.
  if [ -n "$run" ] && [ -n "$3" ] && [ "$(jq -r '.conclusion' <<<"$run")" = success ]; then
    names=$(job_names "$(jq -r '.id' <<<"$run")" success) || { state=waiting detail="could not read its jobs"; return; }
    grep -qE "$3" <<<"$names" || run=""
  fi
  if [ -n "$run" ]; then
    source="$(jq -r 'if .event == "push" then "push to main" else "manual run on main" end' <<<"$run"), this commit"
  elif [ "$2" = push ]; then
    state=waiting detail="no run on main for this commit"
    return
  elif [ -n "$pr_problem" ]; then
    detail="$pr_problem"
    return
  else
    run=$(latest "$pr_runs" "$1")
    source="PR #$pr, same code as this commit"
    from_pr=true
    if [ -z "$run" ]; then
      detail="PR #$pr has no run of it"
      return
    fi
    if [ "$(jq -r '.verified' <<<"$run")" != true ]; then
      detail="not verified: PR #$pr's last run may have tested another pull request or another base branch"
      source="" url=$(jq -r '.url' <<<"$run")
      return
    fi
  fi

  id=$(jq -r '.id' <<<"$run")
  url=$(jq -r '.url' <<<"$run")
  if [ "$(jq -r '.status' <<<"$run")" != completed ]; then
    state=waiting detail="still running"
    return
  fi
  conclusion=$(jq -r '.conclusion' <<<"$run")
  if [ "$conclusion" != success ]; then
    state=failed detail="${conclusion//_/ }"
    if [ "$conclusion" = failure ]; then
      names=$(job_names "$id" failure timed_out | head -n 5 | paste -sd ',' - | sed 's/,/, /g')
      detail="failed${names:+: $names}"
    fi
    return
  fi

  state=passed detail="passed"
  if [ "$from_pr" = true ] && [ -n "$3" ] && [[ "$confirmed" != *" $id "* ]]; then
    names=$(job_names "$id" success) || { state=waiting detail="could not read its jobs"; return; }
    if ! grep -qE "$3" <<<"$names"; then
      if jq -e --arg label "$4" 'any(.labels[]; .name == $label)' <<<"$pr_json" >/dev/null; then
        state=missing detail="its tests were skipped by the label \`$4\`"
      else
        detail="passed; its tests were not needed for the files PR #$pr changes"
      fi
    else
      confirmed+=" $id "
    fi
  fi
}

pr="" pr_json="" pr_others="[]" pr_since="" pr_problem="" main_runs="[]" pr_runs="[]"
confirmed="" # pull request runs already seen to have run their tests
deadline=$(( $(date +%s) + wait_minutes * 60 ))
while :; do
  rows="" bad="" failed=false waiting=false
  loaded=true
  load_runs || loaded=false
  for workflow in "${workflows[@]}"; do
    IFS='|' read -r name file event job label <<<"$workflow"
    if [ "$loaded" = true ]; then
      evaluate "$file" "$event" "$job" "$label"
    else
      state=waiting detail="GitHub's API could not be read" source="" url="$repo_url/actions/workflows/$file"
    fi
    echo "$name: $detail${source:+ [$source]}"
    case "$state" in
      failed) failed=true ;;
      waiting) waiting=true ;;
    esac
    if [ "$state" = passed ]; then
      rows+="| [$name]($url) | $detail | $source |"$'\n'
    else
      rows+="| [$name]($url) | **$detail** | ${source:--} |"$'\n'
      bad+="- $name: $detail: <$url>"$'\n'
    fi
  done
  [ "$failed" = false ] && [ "$waiting" = true ] && [ "$(date +%s)" -lt "$deadline" ] || break
  echo "Checking again in $poll_seconds seconds."
  sleep "$poll_seconds"
done

if [ -z "$bad" ]; then
  verdict="all important CI passed"
else
  verdict="important CI is NOT green"
fi

{
  echo "## \`${commit:0:9}\`: $verdict"
  echo
  echo "| Workflow | Result | Source |"
  echo "| --- | --- | --- |"
  printf '%s' "$rows"
  if [ -n "$bad" ]; then
    echo
    echo "This is a warning: it blocks no deploy."
    if [ "$failed" = false ] && [ "$waiting" = true ]; then
      echo "The check stopped waiting after $wait_minutes minutes."
    fi
    echo
    echo "To turn it green, get the workflows above to pass for this commit: re-run the failed ones, or, while this commit is the head of main, start a missing one by hand on main. Then re-run this check. GitHub allows that only once the train has stopped: before testnet is deployed, reject the testnet approval, wait for the run to finish and choose \"Re-run failed jobs\"."
  fi
} >> "${GITHUB_STEP_SUMMARY:-/dev/stdout}"

[ -n "$bad" ] || exit 0
printf '%s' "$bad" > "${MESSAGE_FILE:-/dev/null}"
echo "::error title=Important CI is not green::$(sed 's/^- //; s/: <.*//' <<<"${bad%$'\n'}" | paste -sd ';' - | sed 's/;/; /g'). This blocks no deploy."
exit 1
