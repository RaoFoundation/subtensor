#!/usr/bin/env bash
# Decide whether a pull request may run its E2E suites on the base commit's
# prebuilt node binary with the pull request's runtime wasm, instead of
# building a new node. Reads changed paths (one per line) on stdin and appends
# `node_reuse=true|false` to OUTPUT_FILE.
#
# Reuse is allowed only when every changed path is runtime code (compiled into
# the wasm the job still builds) or is not compiled into the node at all.
# Anything else fails closed to a full node build, including every manifest,
# lockfile, build script, toolchain setting, CI file, and unknown root.
#
# Runtime-side crates the node also links natively are covered as follows:
# - Runtime API traits (`pallets/*/runtime-api`) and the custom RPC crates
#   (`pallets/*/rpc`) are node code: any change forces a full build.
# - Types that runtime API methods take or return may live anywhere in the
#   runtime crates. verify-base-node-runtime.py compares every runtime API
#   method signature of the base and PR wasm and rejects reuse on any change.
# - `pallet_drand::KEY_TYPE` is read natively by the node's offchain keystore
#   setup, so `pallets/drand` is node code.
# - The staged BABE constants (`BABE_GENESIS_EPOCH_CONFIG`,
#   `EPOCH_DURATION_IN_SLOTS`) are read natively only after the runtime
#   reports BABE authorities; the verifier requires `BabeApi_configuration`
#   to be unchanged.
# - `TransactionConverter` is used only when `ConvertTransactionRuntimeApi`
#   is missing; the verifier requires every runtime API version to match.
# - `EXISTENTIAL_DEPOSIT` and `pallet_subtensor` are used natively only by the
#   `benchmark` subcommand, which no E2E suite runs.
#
# With `--image WORKFLOW` the question is whether the image that WORKFLOW
# (docker.yml or docker-localnet.yml) publishes stays the same, and the script
# appends `image_reuse=true|false` instead. The image also contains the runtime,
# so runtime code counts like node code. CI files that neither publisher uses do
# not count; check-image-inputs.py checks that they stay unused. With `--ignored`
# instead of OUTPUT_FILE, the script prints the paths that do not count.

set -euo pipefail

output_key=node_reuse
publisher=
if [[ "${1:-}" == --image && $# -eq 3 ]]; then
  output_key=image_reuse
  publisher="$2"
  shift 2
fi
if [[ $# -ne 1 ]]; then
  echo "usage: classify-node-changes.sh [--image WORKFLOW] OUTPUT_FILE" >&2
  echo "       classify-node-changes.sh --image WORKFLOW --ignored" >&2
  exit 2
fi

output_file="$1"
reuse=true
reason=

while IFS= read -r path; do
  [[ -n "$path" ]] || continue
  case "$path" in
    pallets/*/rpc/*|pallets/*/runtime-api/*|pallets/drand/*)
      verdict=node ;;
    */Cargo.toml|*/build.rs)
      verdict=node ;;
    pallets/*|runtime/*|precompiles/*|chain-extensions/*|primitives/*)
      verdict=runtime ;;
    .github/release-notes/*|.github/actionlint.yaml|.cargo/audit.toml|.gitignore)
      verdict=unlinked ;;
    *.md|LICENSE|docs/*|website/*|sdk/*|ts-tests/*|eco-tests/*|clones/*|ink-contract/*|.maintain/*|.vscode/*|.agents/*|.claude/*)
      verdict=unlinked ;;
    *)
      verdict=node ;;
  esac
  if [[ -n "$publisher" ]]; then
    case "$path" in
      ".github/workflows/$publisher")
        verdict=node ;;
      # The localnet publisher runs these: a new test must meet an image.
      .github/scripts/test-*localnet*.sh)
        [[ "$publisher" == docker-localnet.yml ]] && verdict=node || verdict=unlinked ;;
      .github/workflows/*|.github/scripts/deploy/*|.github/scripts/test[-_]*|scripts/srtool/*)
        verdict=unlinked ;;
      .github/ai-review/*|.github/docs-preview-vercel/*|.github/release-tweet/*|.github/vercel/*|sudo/*)
        verdict=unlinked ;;
      # Source code can include its Markdown files.
      vendor/*|support/*|common/*|node/*)
        verdict=node ;;
    esac
    [[ "$verdict" != runtime ]] || verdict=node
    if [[ "$output_file" == --ignored ]]; then
      [[ "$verdict" == node ]] || printf '%s\n' "$path"
      continue
    fi
  fi
  if [[ "$verdict" == node && "$reuse" == true ]]; then
    reuse=false
    reason="$path"
  fi
done
[[ -z "$publisher" || "$output_file" != --ignored ]] || exit 0

if [[ "$reuse" == false ]]; then
  echo "$output_key=false: $reason can change the result"
elif [[ -n "$publisher" ]]; then
  echo "$output_key=true: no changed path reaches the image of $publisher"
else
  echo "$output_key=true: no changed path is compiled into the node natively"
fi
echo "$output_key=$reuse" >> "$output_file"
