#!/usr/bin/env bash
# Report whether main's CI passed for COMMIT.
#
# Usage: release-train-ci-status.sh COMMIT [WORKFLOW_FILE]
# Exits 0 when all of them passed and 1 otherwise: as soon as one failed or
# was cancelled, once nothing is left to wait for, or after WAIT_MINUTES
# (default 20). Writes the reasons to the job summary. With WORKFLOW_FILE only
# that workflow counts; the devnet deploy waits for it. It must be one that runs
# for every push, so that nothing but main's runs has to be read from GitHub.
#
# A result counts only when it tested the code being released: a run on main at
# COMMIT itself (push, or a manual dispatch). Runtime Checks and Bittensor E2E
# Test run on main only for commits that could be released
# (release-tests-on-main.sh), so for those two:
#   - without a pending release nothing has to be tested. Otherwise, when they
#     did not test COMMIT:
#   - without any run on main, the last run of the pull request that produced
#     COMMIT counts, when the pull request's head has the same tree as COMMIT.
#     CI tests the head merged into main, so equal trees mean main added
#     nothing the pull request had not been tested with. The run must certainly
#     belong to that pull request and have tested it against main: see pr_runs.
#   - then the newest earlier commit on main that they tested counts, when only
#     documentation, website or similar files changed since.
# A run whose tests were skipped succeeds too, but is never a result.

set -uo pipefail

commit="${1:?commit required}"
only="${2:-}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
wait_minutes="${WAIT_MINUTES:-20}"
poll_seconds="${POLL_SECONDS:-30}"
[[ "$wait_minutes" =~ ^[0-9]+$ ]] || { echo "WAIT_MINUTES must be a number" >&2; exit 2; }
repo_url="${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY"

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# name | workflow file | job that must have run, for the two workflows that run
# on main only when a release is pending
workflows=(
  "Check Rust|check-rust.yml|"
  "Bittensor TS Checks (with Shield)|bittensor-ts-e2e.yml|"
  "Runtime Checks (with the mainnet clone upgrade)|runtime-checks.yml|^clone-upgrade "
  "Bittensor E2E Test|check-bittensor-e2e-tests.yml|^rust-e2e shard "
)
subject="Main CI"
effect="This is a warning: it blocks no deploy."
if [ -n "$only" ]; then
  effect="This stops the devnet deploy."
  for i in "${!workflows[@]}"; do
    [[ "${workflows[$i]}" == *"|$only|" ]] || unset "workflows[$i]"
  done
  [ "${#workflows[@]}" -eq 1 ] || { echo "not a workflow that runs for every push: $only" >&2; exit 2; }
  subject="${workflows[*]%%|*}"
fi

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
  [ -z "$only" ] || return 0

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

for_workflow() { # runs-json workflow-file
  jq -c --arg path ".github/workflows/$2" '[.[] | select(.path == $path)] | sort_by(-.id)' <<<"$1"
}

# Prints the names of a run's jobs with one of the given conclusions.
job_names() { # run-id conclusion...
  local run="$1"
  shift
  gh_api --paginate "repos/$GITHUB_REPOSITORY/actions/runs/$run/jobs?filter=latest&per_page=100" \
    --jq '.jobs[] | "\(.conclusion)\t\(.name)"' \
    | awk -F '\t' -v wanted=" $* " 'index(wanted, " " $1 " ") { print $2 }'
}

# Sets run to the newest of the runs that is a result: any run, except those
# that succeeded without running required-job. Those set skipped=true. Returns 1
# when GitHub could not be read.
pick_run() { # runs-json required-job
  local candidate id names
  run="" skipped=false
  while IFS= read -r candidate; do
    id=$(jq -r '.id' <<<"$candidate")
    if [ -n "$2" ] && [ "$(jq -r '.conclusion' <<<"$candidate")" = success ]; then
      if [ -z "${ran_tests[$id]:-}" ]; then
        names=$(job_names "$id" success) || return 1
        if grep -qE "$2" <<<"$names"; then ran_tests[$id]=true; else ran_tests[$id]=false; fi
      fi
      if [ "${ran_tests[$id]}" = false ]; then
        skipped=true
        continue
      fi
    fi
    run="$candidate"
    return 0
  done < <(jq -c '.[]' <<<"$1")
}

# Sets state, detail and url from run.
describe_run() {
  local conclusion names
  url=$(jq -r '.url' <<<"$run")
  if [ "$(jq -r '.status' <<<"$run")" != completed ]; then
    state=waiting detail="still running"
    return
  fi
  conclusion=$(jq -r '.conclusion' <<<"$run")
  case "$conclusion" in
    success) state=passed detail="passed" ;;
    failure)
      names=$(job_names "$(jq -r '.id' <<<"$run")" failure timed_out | head -n 5 | paste -sd ',' - | sed 's/,/, /g')
      state=failed detail="failed${names:+: $names}"
      ;;
    *) state=failed detail="${conclusion//_/ }" ;;
  esac
}

# Sets pending and spec_version; asks again while the answer is unknown.
load_pending() {
  local result
  case "$pending" in true|false) return ;; esac
  result=$(gh_api -H "Accept: application/vnd.github.raw+json" \
    "repos/$GITHUB_REPOSITORY/contents/runtime/src/lib.rs?ref=$commit" \
    | "$script_dir/release-tests-on-main.sh" pending)
  pending=$(sed -n 's/^pending=//p' <<<"$result")
  spec_version=$(sed -n 's/^spec_version=//p' <<<"$result")
}

# Sets earlier to the newest commit on main before COMMIT that the workflow
# tested, run to its result, and code_changed. Returns 1 when GitHub could not
# be read.
find_earlier_run() { # workflow-file required-job
  local runs sha
  run="" earlier="" code_changed=false
  runs=$(gh_api "repos/$GITHUB_REPOSITORY/actions/workflows/$1/runs?branch=main&per_page=50" \
    --jq "[.workflow_runs[] | select(.event == \"push\" or .event == \"workflow_dispatch\") | $run_fields + {sha: .head_sha}] | sort_by(-.id)") \
    || return 1
  for sha in $(jq -r --arg commit "$commit" 'reduce (.[].sha | select(. != $commit)) as $sha ([]; if index($sha) then . else . + [$sha] end) | .[]' <<<"$runs"); do
    [ -n "${relation[$sha]:-}" ] \
      || relation[$sha]=$(gh_api "repos/$GITHUB_REPOSITORY/compare/$sha...$commit?per_page=1" --jq '.status') \
      || return 1
    [ "${relation[$sha]}" = ahead ] || continue # pushed after COMMIT
    pick_run "$(jq -c --arg sha "$sha" '[.[] | select(.sha == $sha)]' <<<"$runs")" "$2" || return 1
    [ -n "$run" ] || continue
    earlier="$sha"
    if [ -z "${unaffected[$sha]:-}" ]; then
      "$script_dir/release-tests-on-main.sh" unaffected "$sha" "$commit"
      case $? in
        0) unaffected[$sha]=true ;;
        1) unaffected[$sha]=false ;;
        *) return 1 ;;
      esac
    fi
    [ "${unaffected[$sha]}" = true ] || code_changed=true
    return 0
  done
}

# Sets state (passed, failed, waiting or missing; only waiting can still
# change by itself), detail, source and url.
evaluate() { # workflow-file required-job
  local run skipped runs earlier code_changed reason
  state=missing detail="" source="" url="$repo_url/actions/workflows/$1"
  unreadable() { state=waiting detail="GitHub's API could not be read" source=""; }

  if [ -n "$2" ]; then
    load_pending
    if [ "$pending" = false ]; then
      state=passed detail="nothing to release: spec_version $spec_version is already live" source="mainnet"
      return
    fi
  fi

  pick_run "$(for_workflow "$main_runs" "$1")" "$2" || { unreadable; return; }
  if [ -n "$run" ]; then
    source="$(jq -r 'if .event == "push" then "push to main" else "manual run on main" end' <<<"$run"), this commit"
    describe_run
    return
  fi
  if [ -z "$2" ] || { [ "$skipped" = false ] && [ "$first_look" = true ]; }; then
    state=waiting detail="no run on main for this commit"
    return
  fi

  reason="its tests were skipped for this commit"
  if [ "$skipped" = false ]; then
    reason="$pr_problem"
    runs=$(for_workflow "$pr_runs" "$1")
    if [ -n "$pr_problem" ]; then
      :
    elif [ "$runs" = "[]" ]; then
      reason="PR #$pr has no run of it"
    elif [ "$(jq -r '.[0].verified' <<<"$runs")" != true ]; then
      reason="not verified: PR #$pr's last run may have tested another pull request or another base branch"
    else
      pick_run "$(jq -c 'map(select(.verified))' <<<"$runs")" "$2" || { unreadable; return; }
      if [ -n "$run" ]; then
        source="PR #$pr, same code as this commit"
        describe_run
        return
      fi
      reason="PR #$pr skipped its tests"
    fi
  fi

  find_earlier_run "$1" "$2" || { unreadable; return; }
  if [ -n "$run" ] && [ "$code_changed" = false ]; then
    source="main at \`${earlier:0:9}\`; nothing it tests changed since"
    describe_run
    return
  fi
  detail="$reason${run:+, and code changed since ${earlier:0:9}, the last commit it tested on main}"
}

pr="" pr_json="" pr_others="[]" pr_since="" pr_problem="" main_runs="[]" pr_runs="[]"
pending="" spec_version=""
declare -A ran_tests relation unaffected # answers that cannot change
# GitHub may list a push's runs a moment after the train started.
first_look=true
[ "$wait_minutes" -gt 0 ] || first_look=false
deadline=$(( $(date +%s) + wait_minutes * 60 ))
while :; do
  rows="" bad="" failed=false waiting=false
  loaded=true
  load_runs || loaded=false
  for workflow in "${workflows[@]}"; do
    IFS='|' read -r name file job <<<"$workflow"
    if [ "$loaded" = true ]; then
      evaluate "$file" "$job"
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
  first_look=false
  echo "Checking again in $poll_seconds seconds."
  sleep "$poll_seconds"
done

if [ -z "$bad" ]; then
  verdict="$subject: green"
else
  verdict="$subject: NOT green"
fi

{
  echo "## \`${commit:0:9}\`: $verdict"
  echo
  echo "| Workflow | Result | Source |"
  echo "| --- | --- | --- |"
  printf '%s' "$rows"
  if [ -n "$bad" ]; then
    echo
    echo "$effect"
    if [ "$failed" = false ] && [ "$waiting" = true ]; then
      echo "The check stopped waiting after $wait_minutes minutes."
    fi
    echo
    if [ -n "$only" ]; then
      echo "Re-run the failed tests in the workflow above. When they pass, choose \"Re-run failed jobs\" here. In an emergency, start the train by hand on main with \`skip_chain_tests\`."
    else
      echo "To turn it green, get the workflows above to pass for this commit: re-run the failed ones, or, while this commit is the head of main, start a missing one by hand on main. Then re-run this check. GitHub allows that only once the train has stopped: before testnet is deployed, reject the testnet approval, wait for the run to finish and choose \"Re-run failed jobs\"."
    fi
  fi
} >> "${GITHUB_STEP_SUMMARY:-/dev/stdout}"

[ -n "$bad" ] || exit 0
echo "::error title=$subject: not green::$(sed 's/^- //; s/: <.*//' <<<"${bad%$'\n'}" | paste -sd ';' - | sed 's/;/; /g'). $effect"
exit 1
