#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
classifier="$script_dir/classify-typescript-e2e-changes.sh"
extractor="$script_dir/extract-pull-file-paths.sh"
workflow="$script_dir/../workflows/bittensor-ts-e2e.yml"
suite_registry="$repo_root/ts-tests/e2e-suite-ownership.json"
scheduled_smoke_workflow="$repo_root/.github/workflows/scheduled-smoke-tests.yml"
output=$(mktemp)
paths=$(mktemp)
mutated_config=
validation_error=
trap 'rm -f "$output" "$paths" "${mutated_config:-}" "${validation_error:-}"' EXIT

value() {
  sed -n "s/^$1=//p" "$output"
}

classify() {
  : > "$output"
  printf '%s\n' "$@" | PULL_FILES="${pull_files:-}" "$classifier" "$output"
}

assert_value() {
  local key=$1 expected=$2 actual
  actual=$(value "$key")
  if [[ "$actual" != "$expected" ]]; then
    echo "expected $key=$expected, got $actual" >&2
    cat "$output" >&2
    exit 1
  fi
}

classify README.md
assert_value e2e false
assert_value topology_audit false

for path in sdk/bittensor-ts/src/index.ts sdk/bittensor-core/src/client.rs sdk/bittensor-core-wasm/src/lib.rs; do
  classify "$path"
  assert_value e2e true
  assert_value plain_release true
  for suite in evm staking coldkey_swap dev subnets shield; do
    assert_value "$suite" true
  done
done

classify sdk/python/bittensor/client.py
assert_value e2e false

classify Cargo.lock
assert_value e2e true
assert_value evm true
assert_value staking true
assert_value shield true
assert_value topology_audit false
assert_value plain_release false

classify .cargo/config.toml
assert_value e2e true
assert_value evm true
assert_value shield true

classify .github/scripts/rust-setup-preflight.sh .github/scripts/install-rust-toolchain.sh
assert_value e2e true
assert_value evm true
assert_value shield true
assert_value topology_audit false

# GitHub reports only the destination as filename for a rename. Preserve the
# previous path so moving production code out of a covered tree cannot bypass
# the E2E matrix.
printf '%s\n%s\n' \
  '[{"filename":"docs/moved.rs","previous_filename":"pallets/subtensor/src/staking.rs"}]' \
  '[{"filename":"README.md"}]' \
  | "$extractor" 2 > "$paths"
grep -qx 'docs/moved.rs' "$paths"
grep -qx 'pallets/subtensor/src/staking.rs' "$paths"
: > "$output"
"$classifier" "$output" < "$paths"
assert_value evm true
assert_value shield true

if printf '%s\n' '[{"filename":"README.md"}]' | "$extractor" 2 >/dev/null 2>&1; then
  echo "expected an incomplete pull-file response to fail closed" >&2
  exit 1
fi

classify ts-tests/suites/zombienet_evm/precompile.test.ts
assert_value evm true
assert_value staking false
assert_value shield false

classify ts-tests/suites/zombienet_staking/staking.test.ts ts-tests/suites/zombienet_shield/shield.test.ts
assert_value staking true
assert_value shield true
assert_value evm false

classify ts-tests/suites/zombienet_coldkey_swap/swap.test.ts ts-tests/suites/zombienet_subnets/register.test.ts
assert_value coldkey_swap true
assert_value subnets true
assert_value dev false

classify ts-tests/suites/dev/staking.test.ts
assert_value dev true
assert_value evm false

# The ownership registry is the structural completeness boundary. Every suite
# directory must be present, every PR-owned suite must route through its named
# selector, and scheduled suites stay explicitly visible instead of becoming
# an accidental omission hidden by the generic ts-tests fallback.
actual_suites=$(
  for directory in "$repo_root"/ts-tests/suites/*; do
    [[ -d "$directory" ]] && basename "$directory"
  done | sort
)
registered_suites=$(jq -r '.suites | keys[]' "$suite_registry")
if [[ "$actual_suites" != "$registered_suites" ]]; then
  echo "TypeScript E2E suite ownership is incomplete." >&2
  diff -u <(printf '%s\n' "$registered_suites") <(printf '%s\n' "$actual_suites") >&2 || true
  echo "Fix: add or remove the matching entry in ts-tests/e2e-suite-ownership.json." >&2
  echo "For PR coverage, set owner=pull_request and add its selector to the classifier and e2e-shard-plan.mjs; for scheduled smoke coverage, set owner=scheduled and selector=null." >&2
  echo "Verify: node ts-tests/scripts/validate-e2e-config.mjs && node ts-tests/scripts/test-e2e-shard-plan.mjs && .github/scripts/test-classify-typescript-e2e-changes.sh" >&2
  exit 1
fi

while IFS=$'\t' read -r suite selector; do
  classify "ts-tests/suites/$suite/future.test.ts"
  assert_value e2e true
  assert_value "$selector" true
  if ! grep -Fq "steps.filter.outputs.$selector" "$workflow"; then
    echo "PR-owned TypeScript E2E selector is not wired into the workflow: $selector" >&2
    echo "Fix: expose steps.filter.outputs.$selector to the planner in .github/workflows/bittensor-ts-e2e.yml." >&2
    echo "Verify: .github/scripts/test-classify-typescript-e2e-changes.sh" >&2
    exit 1
  fi
done < <(jq -r '.suites | to_entries[] | select(.value.owner == "pull_request") | [.key, .value.selector] | @tsv' "$suite_registry")

while IFS= read -r environment; do
  if ! grep -Fq "$environment" "$scheduled_smoke_workflow"; then
    echo "Scheduled Moonwall environment has no executing workflow: $environment" >&2
    echo "Fix: add $environment to the test matrix in .github/workflows/scheduled-smoke-tests.yml, or change its ownership in ts-tests/e2e-suite-ownership.json." >&2
    echo "Verify: .github/scripts/test-classify-typescript-e2e-changes.sh" >&2
    exit 1
  fi
done < <(jq -r '.suites[] | select(.owner == "scheduled") | .environments[]' "$suite_registry")

# Core production code is cross-suite and must retain the complete selection.
for path in \
  pallets/subtensor/src/staking/stake.rs \
  pallets/subtensor/src/subnets/registration.rs \
  pallets/subtensor/src/swap/swap_stake.rs; do
  classify "$path"
  assert_value plain_release false
  for suite in evm staking coldkey_swap dev subnets shield; do
    assert_value "$suite" true
  done
done

classify precompiles/subtensor/src/lib.rs
assert_value evm true
assert_value dev false
assert_value shield false
assert_value plain_release false

classify pallets/shield/src/lib.rs
assert_value shield true
assert_value dev true
assert_value evm false
assert_value plain_release false

classify ts-tests/utils/shield_accounts.ts
assert_value e2e true
assert_value plain_release true

for path in \
  pallets/subtensor/src/tests/staking.rs \
  pallets/shield/src/tests.rs \
  pallets/drand/src/mock.rs \
  chain-extensions/src/tests.rs \
  chain-extensions/src/mock.rs \
  precompiles/src/mock.rs \
  node/tests/chain_spec.rs \
  runtime/tests/metadata.rs \
  support/macros/tests/tests.rs \
  support/procedural-fork/src/pallet/parse/tests/tasks.rs \
  pallets/subtensor/src/migrations/migrate_staking.rs; do
  classify "$path"
  assert_value e2e false
done

for path in \
  ts-tests/e2e-shards.json \
  ts-tests/e2e-suite-ownership.json \
  ts-tests/moonwall.config.json \
  ts-tests/configs/zombie_single_node.json \
  ts-tests/configs/zombie_extended.json \
  ts-tests/scripts/e2e-shard-plan.mjs \
  .github/workflows/bittensor-ts-e2e.yml \
  .github/actions/run-typescript-e2e/action.yml; do
  classify "$path"
  assert_value e2e true
  assert_value topology_audit true
  assert_value evm true
  assert_value shield true
done

# Pull requests run the Shield suite with 2 s blocks, unless they change Shield,
# block production, finality or block-time code.
for path in \
  pallets/shield/src/extension.rs \
  vendor/polkadot-sdk/substrate/client/shield/src/key_rotation.rs \
  vendor/polkadot-sdk/substrate/primitives/shield/src/lib.rs \
  vendor/polkadot-sdk/substrate/client/basic-authorship/src/basic_authorship.rs \
  vendor/polkadot-sdk/substrate/client/consensus/slots/src/lib.rs \
  vendor/polkadot-sdk/substrate/primitives/consensus/grandpa/src/lib.rs \
  vendor/polkadot-sdk/substrate/frame/timestamp/src/lib.rs \
  node/src/consensus/aura_consensus.rs \
  node/src/service.rs \
  runtime/src/check_mortality.rs \
  sdk/bittensor-core/src/mlkem/mod.rs \
  sdk/bittensor-ts/src/shield-carrier.ts \
  ts-tests/suites/zombienet_shield/03-timing.test.ts \
  ts-tests/utils/shield_helpers.ts \
  ts-tests/utils/transactions.ts \
  ts-tests/scripts/patch-shield-genesis.mjs \
  ts-tests/configs/zombie_extended.json; do
  classify pallets/subtensor/src/lib.rs "$path"
  assert_value shield_12s true
done
for path in \
  pallets/subtensor/src/staking/stake.rs \
  pallets/proxy/src/lib.rs \
  pallets/transaction-fee/src/lib.rs \
  pallets/shield/src/tests.rs \
  node/src/rpc.rs \
  vendor/polkadot-sdk/substrate/client/network/src/service.rs \
  sdk/bittensor-ts/src/index.ts \
  ts-tests/utils/staking.ts \
  runtime/src/check_nonce.rs \
  Cargo.lock \
  rust-toolchain.toml; do
  classify pallets/subtensor/src/lib.rs "$path"
  assert_value shield true
  assert_value shield_12s false
done

# These two files hold the block time and consensus configuration among much
# else, so their hunks decide. Without hunks they count as changed.
pull_files=$(mktemp)
for file in runtime/src/lib.rs common/src/lib.rs; do
  classify "$file"
  assert_value shield_12s true
  while IFS=$'\t' read -r expected patch; do
    jq -n --arg file "$file" --arg patch "$patch" \
      '[{filename: "README.md", patch: "+slot"}, {filename: $file} + if $patch == "" then {} else {patch: $patch} end]' > "$pull_files"
    classify "$file"
    assert_value shield_12s "$expected"
  done <<< "true	
true	@@ -801,3 +801,3 @@ impl pallet_aura::Config for Runtime {
true	+    pub const MILLISECS_PER_BLOCK: u64 = 6000;
false	@@ -230,3 +230,3 @@ pub const VERSION: RuntimeVersion = RuntimeVersion { +    spec_version: 602,"
done
rm -f "$pull_files"
unset pull_files

# Only this workflow may build the 2 s runtime, and only for the Shield jobs of
# pull requests: pushes, the label and a missing classifier output select 12 s.
two_second_users=$(git -C "$repo_root" grep -l 'two-second-blocks' -- ':!*.md' ':!*.mdx' | sort)
if [[ "$two_second_users" != "$(printf '%s\n' \
  .github/scripts/test-classify-typescript-e2e-changes.sh \
  .github/workflows/bittensor-ts-e2e.yml \
  common/Cargo.toml common/src/lib.rs node/Cargo.toml runtime/Cargo.toml \
  ts-tests/utils/shield_helpers.ts | sort)" ]]; then
  echo "two-second-blocks is for the pull-request Shield jobs only; found it in:" >&2
  echo "$two_second_users" >&2
  exit 1
fi
grep -Fq "shield_suffix: \${{ github.event_name == 'pull_request' && !contains(github.event.pull_request.labels.*.name, 'shield-12s') && steps.filter.outputs.shield_12s == 'false' && '-2s' || '' }}" "$workflow"
grep -Fq 'types: [labeled, unlabeled, synchronize, opened, reopened]' "$workflow"

: > "$output"
"$classifier" --all "$output"
assert_value e2e true
assert_value plain_release true
assert_value shield_12s true
while IFS= read -r selector; do
  assert_value "$selector" true
done < <(jq -r '.suites[] | select(.owner == "pull_request") | .selector' "$suite_registry")
assert_value topology_audit false

# Canonical environments must discover their complete owned directory. A
# partial include allowlist would otherwise make Moonwall pass while silently
# omitting tests that are not represented in the sharded manifest.
mutated_config=$(mktemp)
validation_error=$(mktemp)
jq '(.environments[] | select(.name == "zombienet_coldkey_swap")).include = ["suites/zombienet_coldkey_swap/00-coldkey-swap.test.ts"]' \
  "$repo_root/ts-tests/moonwall.config.json" > "$mutated_config"
if E2E_CONFIG_PATH="$mutated_config" node "$repo_root/ts-tests/scripts/validate-e2e-config.mjs" >"$validation_error" 2>&1; then
  echo "expected a partial canonical include list to fail E2E ownership validation" >&2
  exit 1
fi
grep -Fq 'canonical environment "zombienet_coldkey_swap" may not define include' "$validation_error"
rm -f "$mutated_config" "$validation_error"
mutated_config=
validation_error=

# Both the E2E and Runtime classifiers treat these conventional Rust paths as
# unit-test-only. Fail this routing contract if a future pallet introduces one
# without a file- or module-level cfg(test) gate.
assert_cfg_test_module() {
  local lib="$1" module="$2"
  MODULE="$module" perl -0777 -e '
    my $module = quotemeta($ENV{MODULE});
    my $source = <>;
    my $pattern = qr/#\[cfg\(test\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+$module\s*;/s;
    exit($source =~ $pattern ? 0 : 1);
  ' "$lib"
}

shopt -s nullglob
for file in "$repo_root"/pallets/*/src/mock.rs "$repo_root"/pallets/*/src/tests.rs; do
  module=${file##*/}
  module=${module%.rs}
  lib=${file%/*}/lib.rs
  if ! grep -Eq '^[[:space:]]*#!\[cfg\(test\)\][[:space:]]*$' "$file" &&
     ! assert_cfg_test_module "$lib" "$module"; then
    echo "classifier-ignored path is not cfg(test)-gated: ${file#"$repo_root"/}" >&2
    exit 1
  fi
done
for directory in "$repo_root"/pallets/*/src/tests; do
  lib=${directory%/tests}/lib.rs
  if ! assert_cfg_test_module "$lib" tests; then
    echo "classifier-ignored directory is not cfg(test)-gated: ${directory#"$repo_root"/}" >&2
    exit 1
  fi
done
for file in \
  "$repo_root"/chain-extensions/src/mock.rs \
  "$repo_root"/chain-extensions/src/tests.rs \
  "$repo_root"/precompiles/src/mock.rs; do
  module=${file##*/}
  module=${module%.rs}
  lib=${file%/*}/lib.rs
  if ! assert_cfg_test_module "$lib" "$module"; then
    echo "classifier-ignored path is not cfg(test)-gated: ${file#"$repo_root"/}" >&2
    exit 1
  fi
done
if ! assert_cfg_test_module \
  "$repo_root/support/procedural-fork/src/pallet/parse/mod.rs" tests; then
  echo "classifier-ignored path is not cfg(test)-gated: support/procedural-fork/src/pallet/parse/tests" >&2
  exit 1
fi

# Routing policy and matrix topology must be separate: trusted base code picks
# suites, while a trusted generic builder expands the proposed data manifest.
# If those helpers are missing on the trusted base, fail closed. Do not run a
# PR-controlled splitter or planner from the trusted routing job.
grep -Fq 'ref: ${{ github.event_name == '\''pull_request'\'' && github.event.pull_request.base.sha || github.sha }}' "$workflow"
grep -Fq '.trusted-e2e-filter/ts-tests/scripts/e2e-shard-plan.mjs' "$workflow"
grep -Fq '.proposed-e2e-plan/ts-tests/e2e-shards.json' "$workflow"
grep -Fq '.trusted-e2e-filter/.github/scripts/split-typescript-e2e-plan.sh' "$workflow"
grep -Fq 'refusing to run PR-controlled bootstrap' "$workflow"
if grep -Fq '.proposed-e2e-plan/.github/scripts/split-typescript-e2e-plan.sh' "$workflow"; then
  echo "trusted routing job must not execute a PR-controlled plan splitter" >&2
  exit 1
fi
grep -Fq 'matrix: ${{ fromJSON(needs.changes.outputs.shield_matrix) }}' "$workflow"
grep -Fq 'matrix: ${{ fromJSON(needs.changes.outputs.fast_state_matrix) }}' "$workflow"
grep -Fq 'matrix: ${{ fromJSON(needs.changes.outputs.release_state_matrix) }}' "$workflow"
grep -Fq 'needs: [changes, build-fast, run-fast-e2e-tests, sharding-audit-fast]' "$workflow"
grep -Fq 'needs: [changes, build-release, build-release-metadata-hash, build-release-2s, run-shield-tests, run-shield-metadata-hash-tests, sharding-audit-release]' "$workflow"
grep -Fq 'plain_release: ${{ steps.filter.outputs.plain_release }}' "$workflow"
grep -Fq 'fast_build: ${{ steps.lanes.outputs.fast_build }}' "$workflow"
grep -Fq 'release_build: ${{ steps.lanes.outputs.release_build }}' "$workflow"
grep -Fq 'name: Audit canonical unsharded ${{ matrix.test }}' "$workflow"
grep -Fq 'EVM_SELECTED: ${{ needs.changes.outputs.evm }}' "$workflow"
grep -Fq 'SHIELD_SELECTED: ${{ needs.changes.outputs.shield }}' "$workflow"
# Hash-enabled lanes reuse the matching ordinary node instead of rebuilding it.
for features in metadata-hash fast-runtime,metadata-hash; do
  if ! awk -v cmd="            -- cargo build --profile release --features $features -p node-subtensor" '
      /build-node-reusing-base.py/ { start = $0 }
      $0 == cmd { found = 1; if (start !~ /--wasm-only|--bundle build\/runtime --node-features ""/) bad = 1 }
      END { exit !(found && !bad) }' "$workflow" ||
    grep -Eq "cargo build .*--features $features( |$)" <(grep -v -- '-- cargo build' "$workflow"); then
    echo "Metadata-hash lanes must build only the runtime wasm and reuse the matching node executable." >&2
    exit 1
  fi
done
e2e_action="$repo_root/.github/actions/run-typescript-e2e/action.yml"
grep -Fq 'RUNTIME: ${{ steps.artifacts.outputs.early_runtime }}' "$e2e_action"
grep -Fq 'fetch-run-artifact.sh "runtime-$RUNTIME"' "$e2e_action"
grep -Fq 'python3 .github/scripts/verify-base-node-runtime.py' "$e2e_action"
# E2E workers check out the tested commit and share one way to get dependencies.
python3 - "$workflow" "$e2e_action" "$repo_root/.github/actions/typescript-e2e-dependencies/action.yml" <<'PYTEST'
import pathlib
import re
import sys
workflow = pathlib.Path(sys.argv[1]).read_text()
action = pathlib.Path(sys.argv[2]).read_text()
dependencies = pathlib.Path(sys.argv[3]).read_text()
workers = re.findall(r"^  ((?:run-(?:fast|release|shield)[a-z0-9-]*tests|sharding-audit-(?:fast|release))):\n(.*?)(?=^  [a-z][a-z0-9-]*:|\Z)", workflow, re.M | re.S)
assert len(workers) == 8, [name for name, _ in workers]
for name, job in workers:
    # Without a `ref`, checkout takes the run's own commit in every job.
    assert job.count("actions/checkout@") == 1 and "ref:" not in job, name
    assert "uses: ./.github/actions/run-typescript-e2e" in job, name
    # Set-up overlaps the builds; the action waits for their artifacts.
    assert "needs: [changes]" in job, name
# The action waits on producers by job name, so the names must stay in step.
producers = set(re.findall(r'node_job="([^"]+)"', action))
assert len(producers) == 2, producers
producers |= {"Build runtime (release-metadata-hash)", "Build runtime (fast-metadata-hash)", "Build bittensor-ts package"}
assert '"Build runtime ($RUNTIME)"' in action and '"Build bittensor-ts package"' in action
for producer in producers:
    assert f"    name: {producer}\n" in workflow, f"missing artifact producer {producer!r}"
# The 2 s runtimes come from a matrix, whose variants name the job and artifact.
two_second_job = re.search(r"^  build-release-2s:\n(.*?)(?=^  [a-z][a-z0-9-]*:|\Z)", workflow, re.M | re.S).group(1)
assert "    name: Build runtime (${{ matrix.variant }})\n" in two_second_job
assert "          name: runtime-${{ matrix.variant }}\n" in two_second_job
assert 'build-node-reusing-base.py --bundle build/runtime --node-features ""' in two_second_job
variants = set(re.findall(r'"(release-2s[a-z-]*)"', two_second_job))
assert variants == {"release-2s", "release-2s-metadata-hash"}, variants
assert "release|release-metadata-hash|release-2s|release-2s-metadata-hash)" in action
# The Shield jobs of pull requests may use them, the audits may not.
suffix = "${{ needs.changes.outputs.shield_suffix }}"
for name, job in workers:
    expected = {"run-shield-tests": f"binary: ${{{{ matrix.binary }}}}{suffix}\n",
                "run-shield-metadata-hash-tests": f"binary: ${{{{ matrix.binary }}}}{suffix}-metadata-hash\n"}.get(name)
    assert (expected in job) if expected else ("shield_suffix" not in job), name
for artifact in ("node-subtensor-release", "node-subtensor-fast", "runtime-release-metadata-hash", "runtime-fast-metadata-hash", "bittensor-ts"):
    assert f"          name: {artifact}\n" in workflow, f"missing artifact {artifact!r}"
assert "uses: ./.github/actions/typescript-e2e-dependencies" in action
assert "ts-tests/node_modules/.bin" in dependencies
# A dependency tree may only be reused for exactly the files it came from.
assert "restore-keys" not in dependencies
key = re.search(r"hashFiles\((.*?)\)", dependencies, re.S).group(1)
for source in ("ts-tests/.nvmrc", "ts-tests/package.json", "ts-tests/pnpm-lock.yaml",
               "ts-tests/pnpm-workspace.yaml", "ts-tests/patches/**",
               "sdk/bittensor-ts/package.json", "sdk/bittensor-ts/package-lock.json",
               ".github/actions/typescript-e2e-dependencies/action.yml"):
    assert f"'{source}'" in key, f"dependency cache key must cover {source}"

# Browser smoke tests must use the maintained ubuntu-latest runner image rather
# than downloading signing keys or installing third-party browser packages.
def job_code(name):
    match = re.search(rf"^  {re.escape(name)}:\n(.*?)(?=^  [a-z][a-z0-9-]*:|\Z)", workflow, re.M | re.S)
    assert match, f"missing workflow job {name}"
    return "\n".join(line for line in match.group(1).splitlines() if not line.lstrip().startswith("#"))

for forbidden in ("linux_signing_key.pub", "/etc/apt/keyrings", "dl.google.com/linux/chrome/deb", "/etc/apt/sources.list.d/google-chrome"):
    assert forbidden not in workflow, f"unexpected third-party browser install token: {forbidden}"

build_job = job_code("build-bittensor-ts")
for forbidden in ("sudo ", "apt-get", "curl ", "gpg "):
    assert forbidden not in build_job, f"build-bittensor-ts must not run {forbidden!r}"
assert "npm --prefix sdk/bittensor-ts run build" in build_job
# The package tests consume the built artifact so that E2E shards never wait for them.
assert "node --test" not in build_job
package_test_job = job_code("test-bittensor-ts-node")
assert "needs: [changes, build-bittensor-ts]" in package_test_job
assert "node: [22, 24]" in package_test_job
assert "node --test sdk/bittensor-ts/test/*.test.cjs" in package_test_job
for packaged in ("dist/browser.mjs", "dist/extension-dapp.js", "dist/wasm/bittensor_core_wasm_bg.wasm"):
    assert packaged in build_job, f"build-bittensor-ts must verify packaged {packaged}"

browser_job = job_code("test-bittensor-ts-browser")
assert "runs-on: ubuntu-latest" in browser_job
assert "needs: [changes, build-bittensor-ts]" in browser_job
assert "node sdk/bittensor-ts/scripts/browser-smoke.cjs" in browser_job
assert "persist-credentials: false" in browser_job
for forbidden in ("sudo ", "apt-get", "curl ", "gpg "):
    assert forbidden not in browser_job, f"test-bittensor-ts-browser must not run {forbidden!r}"
PYTEST
if grep -Eq '^  build:$' "$workflow"; then
  echo "TypeScript E2E consumers must not depend on a combined build matrix." >&2
  exit 1
fi

echo "typescript E2E change classifier tests passed"
