#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
classifier="$script_dir/classify-runtime-changes.sh"
runtime_workflow="$script_dir/../workflows/runtime-checks.yml"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

assert_classification() {
  local path="$1" expected="$2" output="$tmp/output"
  : > "$output"
  printf '%s\n' "$path" | "$classifier" "$output" >/dev/null
  diff -u <(printf '%s\n' "$expected") "$output"
}

all_false=$'runtime=false\ndocs=false\npython_sdk=false\nsdk_drift=false\nsnapshot_ci=false'
runtime_only=$'runtime=true\ndocs=false\npython_sdk=false\nsdk_drift=false\nsnapshot_ci=false'
runtime_and_sdk=$'runtime=true\ndocs=false\npython_sdk=false\nsdk_drift=true\nsnapshot_ci=false'
runtime_sdk_python=$'runtime=true\ndocs=false\npython_sdk=true\nsdk_drift=true\nsnapshot_ci=false'
runtime_and_docs=$'runtime=true\ndocs=true\npython_sdk=false\nsdk_drift=false\nsnapshot_ci=false'
runtime_and_snapshot_only=$'runtime=true\ndocs=false\npython_sdk=false\nsdk_drift=false\nsnapshot_ci=true'
runtime_and_snapshot=$'runtime=true\ndocs=true\npython_sdk=true\nsdk_drift=false\nsnapshot_ci=true'
docs_and_python=$'runtime=false\ndocs=true\npython_sdk=true\nsdk_drift=false\nsnapshot_ci=false'
python_only=$'runtime=false\ndocs=false\npython_sdk=true\nsdk_drift=false\nsnapshot_ci=false'
docs_only=$'runtime=false\ndocs=true\npython_sdk=false\nsdk_drift=false\nsnapshot_ci=false'

assert_classification README.md "$all_false"
assert_classification pallets/subtensor/src/tests/staking.rs "$all_false"
assert_classification pallets/shield/src/tests.rs "$all_false"
assert_classification pallets/drand/src/mock.rs "$all_false"
assert_classification chain-extensions/src/tests.rs "$all_false"
assert_classification chain-extensions/src/mock.rs "$all_false"
assert_classification precompiles/src/mock.rs "$all_false"
assert_classification node/tests/chain_spec.rs "$all_false"
assert_classification runtime/tests/metadata.rs "$all_false"
assert_classification support/macros/tests/tests.rs "$all_false"
assert_classification support/procedural-fork/src/pallet/parse/tests/tasks.rs "$all_false"
assert_classification .github/actions/rust-setup/action.yml "$runtime_only"
assert_classification .github/actions/sccache-setup/action.yml "$runtime_only"
assert_classification .github/scripts/rust-setup-preflight.sh "$runtime_only"
assert_classification .github/scripts/install-rust-toolchain.sh "$runtime_only"
assert_classification .github/scripts/sccache-report.sh "$runtime_only"
assert_classification .github/scripts/classify-runtime-changes.sh "$runtime_and_snapshot_only"
assert_classification .github/scripts/test-runtime-change-filter.sh "$runtime_and_snapshot_only"
assert_classification .github/scripts/prewarm-exact-runtime.sh "$runtime_and_snapshot_only"
assert_classification .github/scripts/test-prewarm-exact-runtime.sh "$runtime_and_snapshot_only"
assert_classification .github/scripts/benchmark-sccache-paired.sh "$runtime_and_snapshot_only"
assert_classification .github/scripts/benchmark-artifact-cache.sh "$runtime_and_snapshot_only"
assert_classification .github/scripts/publish-current-run-artifact-mirror.sh "$runtime_and_snapshot_only"
assert_classification clones/scripts/start-local-clone-and-wait.sh "$runtime_only"
assert_classification clones/scripts/run-clone-regression-phase.sh "$runtime_and_snapshot_only"
assert_classification .github/scripts/test-clone-regression-phase.sh "$runtime_and_snapshot_only"
assert_classification .github/workflows/refresh-mainnet-snapshot.yml "$runtime_and_snapshot_only"
assert_classification .github/workflows/runtime-checks.yml "$runtime_and_snapshot"
assert_classification website/apps/bittensor-website/scripts/generate-metadata.mjs "$runtime_and_docs"
assert_classification docs/concepts/client.mdx "$docs_only"
assert_classification sdk/bittensor-core/src/lib.rs "$python_only"
assert_classification .github/scripts/prepare-sdk-dist.py "$python_only"
assert_classification .github/scripts/test_prepare_sdk_dist.py "$python_only"
assert_classification Cargo.lock "$runtime_sdk_python"
assert_classification .cargo/config.toml "$runtime_and_sdk"
assert_classification future-runtime-crate/src/lib.rs "$runtime_and_sdk"
assert_classification rust-toolchain.toml "$runtime_and_sdk"
assert_classification $'README.md\nsdk/python/example.py' "$docs_and_python"
assert_classification $'README.md\nnode/src/renamed-service.rs' "$runtime_and_sdk"

# The snapshot-backed clone split must remain fail-closed: all independent
# phases run when a trusted artifact exists, while planner/fresh-state fallback
# preserves the complete sequential suite. These are static workflow contract
# checks; snapshot selection itself is exercised by test-snapshot-artifact.sh.
phases=$(sed -n 's/^const CLONE_REGRESSION_PHASES = \(\[.*\]\) as const;$/\1/p' \
  "$script_dir/../../clones/js-tests/scripts/run-clone-regressions.ts" | tr -d ' ')
[[ "$phases" == *'"pristine"'* ]]
grep -Fq "matrix={\"phase\":$phases}" "$runtime_workflow"
grep -Fq 'matrix={"phase":["combined"]}' "$runtime_workflow"
grep -Fq "needs.clone-plan.outputs.matrix || '{\"phase\":[\"combined\"]}'" "$runtime_workflow"
grep -Fq './clones/scripts/run-clone-regression-phase.sh "${{ matrix.phase }}"' "$runtime_workflow"
grep -Fq 'RUN_SDK_DRIFT: ${{ github.event_name != '\''pull_request'\'' || needs.changes.outputs.sdk_drift == '\''true'\'' }}' "$runtime_workflow"
grep -Fq 'artifact_id: ${{ steps.plan.outputs.artifact_id }}' "$runtime_workflow"
grep -Fq 'ARTIFACT_ID: ${{ needs.clone-plan.outputs.artifact_id }}' "$runtime_workflow"
grep -Fq 'gh api "repos/$GITHUB_REPOSITORY/actions/artifacts/$ARTIFACT_ID"' "$runtime_workflow"
grep -Fq '"$(jq -er '\''.digest'\'' "$metadata")"' "$runtime_workflow"
grep -Fq '"$(jq -er '\''.size_in_bytes'\'' "$metadata")"' "$runtime_workflow"

# A transient Files API outage must fail closed by selecting the full matrix,
# not fail the classifier before required aggregate contexts can be reported.
grep -Eq 'if ! pages=\$\(gh api "repos/\$GITHUB_REPOSITORY/pulls/\$PR_NUMBER/files[^"]*" --paginate --slurp\); then' "$runtime_workflow"
grep -Fq '::warning::PR file listing failed; enabling every check.' "$runtime_workflow"
grep -Fq 'Runtime classifier failed or emitted invalid outputs; enabling every check.' "$runtime_workflow"
grep -Fq 'RUNTIME_RELEVANT: ${{ needs.changes.outputs.runtime }}' "$runtime_workflow"
grep -Fq '[ "$RUNTIME_RELEVANT" = "false" ]' "$runtime_workflow"

# On main, Runtime Checks and Bittensor E2E Test run in full for every commit
# that could be released, and not at all otherwise.
mkdir -p "$tmp/bin"
cat > "$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  *contents/runtime/src/lib.rs*) echo "    spec_version: $MOCK_SPEC," ;;
  *compare/*) jq -Rn --arg status "$MOCK_STATUS" '{status: $status, files: [inputs | {filename: .}]}' <<<"$MOCK_FILES" ;;
  *) exit 2 ;;
esac
EOF
cat > "$tmp/bin/curl" <<'EOF'
#!/usr/bin/env bash
[ -n "$MOCK_MAINNET" ] || exit 28
echo "{\"result\":{\"specVersion\":$MOCK_MAINNET}}"
EOF
chmod +x "$tmp/bin/gh" "$tmp/bin/curl"

assert_needed() { # name expected spec mainnet files [compare-status]
  local actual status=0
  actual=$(PATH="$tmp/bin:$PATH" GITHUB_REPOSITORY=RaoFoundation/subtensor \
    MOCK_SPEC="$3" MOCK_MAINNET="$4" MOCK_FILES="$5" MOCK_STATUS="${6:-ahead}" \
    "$script_dir/release-tests-on-main.sh" needed base head 2>/dev/null) || status=$?
  # The workflows run everything when the script fails.
  [[ "$actual $status" == "$2 0" ]] || { echo "$1: expected $2, got '$actual' (exit $status)" >&2; exit 1; }
}

assert_needed "docs-only push" false 601 601 docs/concepts/client.mdx
assert_needed "code without a pending release" false 601 601 pallets/subtensor/src/lib.rs
assert_needed "the bump" true 602 601 runtime/src/lib.rs
assert_needed "a fix after the bump" true 602 601 pallets/subtensor/src/lib.rs
assert_needed "docs after the bump" false 602 601 $'docs/concepts/client.mdx\nREADME.md\nwebsite/package.json'
assert_needed "docs and code after the bump" true 602 601 $'docs/concepts/client.mdx\nnode/src/service.rs'
assert_needed "SDK change after the bump" true 602 601 sdk/python/bittensor/core.py
assert_needed "mainnet unreadable" true 601 "" pallets/subtensor/src/lib.rs
assert_needed "docs-only push, mainnet unreadable" false 601 "" docs/concepts/client.mdx
assert_needed "force push" true 602 601 docs/concepts/client.mdx diverged
assert_needed "truncated file list" true 602 601 "$(printf 'docs/%s.mdx\n' {1..300})"

# Newer pushes must not cancel a run on main: check-rust and the TypeScript
# suite count for the release too.
for workflow in runtime-checks check-bittensor-e2e-tests check-rust bittensor-ts-e2e; do
  grep -Eq "^  group: [a-z0-9-]+-\\$\\{\\{ github.ref == 'refs/heads/main' && github.run_id \\|\\| github.ref \\}\\}$" \
    "$script_dir/../workflows/$workflow.yml"
done
# With nothing to release, only the deciding job starts.
python3 - "$runtime_workflow" <<'PY'
import re, sys

_, *jobs = re.split(r"^  (?=[\w-]+:\n)", open(sys.argv[1], encoding="utf-8").read().split("\njobs:\n", 1)[1], flags=re.M)
gated = re.compile(r"needs\.changes\.outputs\.\w+ == 'true'")
for job in jobs:
    name = re.search(r"([\w-]+):\n", job).group(1)
    head = job.split("\n    steps:", 1)[0]
    condition = re.search(r"\n    if:(.*(?:\n      .*)*)", head)
    if name in ("changes", "try-runtime"):  # try-runtime follows its build
        continue
    assert condition and gated.search(condition.group(1)), f"{name} would run on every push to main"
    assert "github.event_name != 'pull_request'" not in condition.group(1), name
PY

echo "runtime change filter tests passed"
