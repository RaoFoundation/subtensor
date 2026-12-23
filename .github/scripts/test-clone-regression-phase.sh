#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
source_script="$repo_root/clones/scripts/run-clone-regression-phase.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/repo/clones/scripts" "$tmp/repo/clones/js-tests" "$tmp/repo/sdk/python" "$tmp/bin" \
  "$tmp/repo/.github/scripts" "$tmp/wheel"
cp "$source_script" "$tmp/repo/clones/scripts/"
cp "$repo_root/.github/scripts/sync-sdk-with-core-wheel.sh" "$tmp/repo/.github/scripts/"

for helper in start-local-clone-and-wait.sh stop-local-clone.sh local-clone-checkpoint.sh; do
  cat > "$tmp/repo/clones/scripts/$helper" <<'EOF'
#!/usr/bin/env bash
printf '%s %s\n' "$(basename "$0")" "$*" >> "$HARNESS_LOG"
EOF
  chmod +x "$tmp/repo/clones/scripts/$helper"
done

cat > "$tmp/bin/npm" <<'EOF'
#!/usr/bin/env bash
printf 'npm %s phase=%s cwd=%s\n' "$*" "${CLONE_REGRESSION_PHASE:-}" "$PWD" >> "$HARNESS_LOG"
if [[ -n "${MOCK_NPM_FAIL_ONCE:-}" && "$*" == *"$MOCK_NPM_FAIL_ONCE"* && ! -e "$MOCK_NPM_STATE" ]]; then
  : > "$MOCK_NPM_STATE"
  exit 1
fi
if [[ -n "${MOCK_NPM_FAIL:-}" && "$*" == *"$MOCK_NPM_FAIL"* ]]; then
  exit 1
fi
EOF
cat > "$tmp/bin/sleep" <<'EOF'
#!/usr/bin/env bash
printf 'sleep %s\n' "$*" >> "$HARNESS_LOG"
EOF
cat > "$tmp/bin/uv" <<'EOF'
#!/usr/bin/env bash
printf 'uv %s cwd=%s\n' "$*" "$PWD" >> "$HARNESS_LOG"
if [[ -n "${MOCK_UV_FAIL:-}" && "$*" == *"$MOCK_UV_FAIL"* ]]; then
  exit 1
fi
EOF
chmod +x "$tmp/bin/npm" "$tmp/bin/sleep" "$tmp/bin/uv" "$tmp/repo/clones/scripts/run-clone-regression-phase.sh"

export PATH="$tmp/bin:$PATH"
export HARNESS_LOG="$tmp/harness.log"
export MOCK_NPM_STATE="$tmp/npm-state"
checkpoint="$tmp/checkpoint.tar"
: > "$checkpoint"

run_phase() {
  : > "$HARNESS_LOG"
  RUN_SDK_DRIFT=false CLONE_CHECKPOINT="$checkpoint" \
    "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" "$1"
}

run_phase pristine
grep -Fq 'start-local-clone-and-wait.sh accelerated' "$HARNESS_LOG"
grep -Fq 'npm run runtime:update:alice' "$HARNESS_LOG"
grep -Fq 'npm run test:clone-regressions phase=pristine' "$HARNESS_LOG"
grep -Fq 'stop-local-clone.sh ' "$HARNESS_LOG"
if grep -Fq 'npm test' "$HARNESS_LOG"; then
  echo "pristine phase unexpectedly ran the smoke test" >&2
  exit 1
fi

run_phase emission
grep -Fq 'npm test phase=' "$HARNESS_LOG"
grep -Fq 'npm run test:clone-regressions phase=emission' "$HARNESS_LOG"

run_phase staking
grep -Fq 'start-local-clone-and-wait.sh accelerated' "$HARNESS_LOG"
grep -Fq 'npm run runtime:update:alice' "$HARNESS_LOG"
grep -Fq 'npm run test:clone-regressions phase=staking' "$HARNESS_LOG"

run_phase combined
[[ $(grep -Fc 'start-local-clone-and-wait.sh accelerated' "$HARNESS_LOG") -eq 2 ]]
grep -Fq "local-clone-checkpoint.sh restore $checkpoint" "$HARNESS_LOG"
grep -Fq 'npm run test:clone-regressions phase=pristine' "$HARNESS_LOG"
grep -Fq 'npm run test:clone-regressions phase=emission' "$HARNESS_LOG"
grep -Fq 'npm run test:clone-regressions phase=staking' "$HARNESS_LOG"

: > "$HARNESS_LOG"
RUN_SDK_DRIFT=true "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" emission
grep -Fq 'uv sync --locked --all-extras --dev cwd=' "$HARNESS_LOG"
grep -Fq 'uv run --no-sync python -m codegen.check --drift ws://127.0.0.1:9944' "$HARNESS_LOG"

# A prebuilt bittensor-core wheel replaces the extension's source build.
wheel="$tmp/wheel/bittensor_core-0.1.0-cp310-abi3-linux_x86_64.whl"
: > "$wheel"
: > "$HARNESS_LOG"
BITTENSOR_CORE_WHEEL_DIR="$tmp/wheel" RUN_SDK_DRIFT=true \
  "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" emission
grep -Fq 'uv sync --locked --all-extras --dev --no-install-package bittensor-core cwd=' "$HARNESS_LOG"
grep -Fq "uv pip install --python .venv --no-deps --reinstall-package bittensor-core $wheel" "$HARNESS_LOG"
grep -Fq 'uv run --no-sync python -m codegen.check --drift ws://127.0.0.1:9944' "$HARNESS_LOG"
rm "$wheel"
: > "$HARNESS_LOG"
if BITTENSOR_CORE_WHEEL_DIR="$tmp/wheel" RUN_SDK_DRIFT=true \
    "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" emission >/dev/null 2>&1; then
  echo "a missing bittensor-core wheel did not fail the phase" >&2
  exit 1
fi
if grep -Fq 'codegen.check --drift' "$HARNESS_LOG"; then
  echo "drift check ran without the bittensor-core wheel" >&2
  exit 1
fi

# The SDK sync runs in the background; its failure must still fail the gate
# and must never let the drift check run against a broken environment.
: > "$HARNESS_LOG"
if MOCK_UV_FAIL=sync RUN_SDK_DRIFT=true \
    "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" emission >/dev/null 2>&1; then
  echo "background SDK sync failure did not fail the phase" >&2
  exit 1
fi
if grep -Fq 'codegen.check --drift' "$HARNESS_LOG"; then
  echo "drift check ran after a failed SDK sync" >&2
  exit 1
fi

: > "$HARNESS_LOG"
rm -f "$MOCK_NPM_STATE"
MOCK_NPM_FAIL_ONCE=runtime:update:alice \
  RUN_SDK_DRIFT=false \
  "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" emission
[[ $(grep -Fc 'npm run runtime:update:alice' "$HARNESS_LOG") -eq 2 ]]
grep -Fq 'sleep 15' "$HARNESS_LOG"

: > "$HARNESS_LOG"
if MOCK_NPM_FAIL=test:clone-regressions \
  RUN_SDK_DRIFT=false \
  "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" pristine; then
  echo "failed clone regression phase unexpectedly succeeded" >&2
  exit 1
fi
grep -Fq 'stop-local-clone.sh ' "$HARNESS_LOG"

if "$tmp/repo/clones/scripts/run-clone-regression-phase.sh" invalid >/dev/null 2>&1; then
  echo "invalid clone phase was accepted" >&2
  exit 1
fi

echo "clone regression phase harness tests passed"
