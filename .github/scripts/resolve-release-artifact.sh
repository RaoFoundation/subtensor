#!/usr/bin/env bash
# Resolve the id of the `mainnet-upgrade-<spec>` workflow artifact, but only
# accept one whose provenance and contents match the immutable release tag and
# the runtime bytes finalized on chain.
#
# Why this matters: GitHub stores artifacts uploaded by *fork* pull requests in
# the *base* repository's artifact store. The artifact name is attacker-
# controlled, so a fork PR can plant `mainnet-upgrade-<spec>` containing an
# attacker `.commit` / wasm. watch-mainnet-release.yml downloads this artifact,
# attaches it to the final GitHub release, force-pushes `mainnet` (publishing
# the production Docker images) without any human approval, and publishes the
# commit to PyPI (`bittensor`) and Vercel. Selecting the artifact by name /
# newest-first (the previous behaviour) would let that planted artifact go
# straight into the release, images, and package registries. Selecting by name
# alone is therefore unsafe.
#
# We require the artifact's producing run to be:
#   * from this repository (not a fork)   — head_repository_id == repo id
#   * a train run on the trunk             — push/workflow_dispatch on main
#   * the release train workflow           — path == release-train.yml
#   * built from the immutable release tag — head_sha == expected commit
#   * built from a commit on main          — head_sha is an ancestor of main
#   * the exact finalized runtime          — BLAKE2b-256(wasm) == :code hash
#
# When `--bind-metadata-dir <dir>` is supplied, the resolver also binds archive
# metadata byte-for-byte against an isolated container export from the verified
# finalized WASM (reused across candidates since all eligible candidates share
# the exact same finalized code hash), continuing to the next eligible artifact
# if a candidate's metadata does not match.
#
# Prints the resolved artifact id to stdout on success; exits non-zero if no
# trustworthy artifact exists.
set -euo pipefail

bind_metadata_dir=""
result_env=""
require_metadata=false
while [[ $# -gt 0 ]]; do
  case "$1" in
    --bind-metadata-dir)
      bind_metadata_dir="${2:?--bind-metadata-dir requires a directory}"
      shift 2
      ;;
    --result-env)
      result_env="${2:?--result-env requires a file path}"
      shift 2
      ;;
    --require-metadata)
      require_metadata=true
      shift
      ;;
    --)
      shift
      break
      ;;
    -*)
      echo "unknown option: $1" >&2
      exit 2
      ;;
    *)
      break
      ;;
  esac
done

spec="${1:?spec_version required}"
expected_commit="${2:?expected commit required}"
expected_code_hash="${3:?expected finalized code hash required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY required}"
: "${GH_TOKEN:?GH_TOKEN required}"

[[ "$spec" =~ ^[0-9]+$ ]] || { echo "spec_version must be an integer" >&2; exit 1; }
[[ "$expected_commit" =~ ^[0-9a-f]{40}$ ]] \
  || { echo "expected commit must be a lowercase 40-byte Git SHA" >&2; exit 1; }
[[ "$expected_code_hash" =~ ^0x[0-9a-f]{64}$ ]] \
  || { echo "expected code hash must be a lowercase 32-byte hex digest" >&2; exit 1; }

repo_id=$(gh api "repos/$GITHUB_REPOSITORY" --jq '.id')
temp_dir=$(mktemp -d)
trap 'rm -rf "$temp_dir"' EXIT

exported_metadata=false
image_tag="subtensor-metadata-exporter:local"
if [[ "${GITHUB_SHA:-}" =~ ^[0-9a-f]{40}$ ]]; then
  image_tag="subtensor-metadata-exporter:${GITHUB_SHA}"
fi
if [[ -n "$bind_metadata_dir" ]]; then
  rm -rf "$bind_metadata_dir"
  mkdir -p "$bind_metadata_dir"
fi

# Newest-first so that, among equally-trusted artifacts, we take the latest.
artifacts=$(gh api \
  "repos/$GITHUB_REPOSITORY/actions/artifacts?name=mainnet-upgrade-${spec}&per_page=100" \
  --paginate \
  | jq -sc '[.[].artifacts[]] | sort_by(.created_at) | reverse')

count=$(jq 'length' <<<"$artifacts")
i=0
while (( i < count )); do
  art=$(jq -c ".[$i]" <<<"$artifacts")
  i=$(( i + 1 ))

  art_id=$(jq -r '.id' <<<"$art")
  expired=$(jq -r '.expired' <<<"$art")
  run_id=$(jq -r '.workflow_run.id // empty' <<<"$art")
  head_branch=$(jq -r '.workflow_run.head_branch // empty' <<<"$art")
  head_repo_id=$(jq -r '.workflow_run.head_repository_id // empty' <<<"$art")
  head_sha=$(jq -r '.workflow_run.head_sha // empty' <<<"$art")

  [[ "$expired" == "true" ]] && continue
  [[ -n "$run_id" ]] || continue
  [[ "$head_repo_id" == "$repo_id" ]] || { echo "skip artifact $art_id: not from this repo (head_repository_id=$head_repo_id)" >&2; continue; }
  [[ "$head_branch" == "main" ]] || { echo "skip artifact $art_id: head_branch=$head_branch != main" >&2; continue; }
  [[ "$head_sha" == "$expected_commit" ]] || { echo "skip artifact $art_id: head_sha=$head_sha != release tag $expected_commit" >&2; continue; }

  run=$(gh api "repos/$GITHUB_REPOSITORY/actions/runs/${run_id}")
  event=$(jq -r '.event' <<<"$run")
  wf_path=$(jq -r '.path' <<<"$run")
  run_sha=$(jq -r '.head_sha // empty' <<<"$run")
  run_repo_id=$(jq -r '.head_repository.id // empty' <<<"$run")
  [[ "$run_repo_id" == "$repo_id" ]] || { echo "skip artifact $art_id: run is not from this repo" >&2; continue; }
  [[ "$event" == "push" || "$event" == "workflow_dispatch" ]] \
    || { echo "skip artifact $art_id: unsupported run event=$event" >&2; continue; }
  [[ "$wf_path" == ".github/workflows/release-train.yml" ]] || { echo "skip artifact $art_id: run workflow=$wf_path" >&2; continue; }
  [[ "$run_sha" == "$expected_commit" ]] || { echo "skip artifact $art_id: run head_sha=$run_sha != release tag $expected_commit" >&2; continue; }

  # head_sha must be reachable from main. Use the compare API so we do not need
  # a full local clone: main is "ahead"/"identical" iff head_sha is an ancestor.
  status=$(gh api "repos/$GITHUB_REPOSITORY/compare/${head_sha}...main" --jq '.status' 2>/dev/null || echo "")
  case "$status" in
    ahead|identical) ;;
    *) echo "skip artifact $art_id: head_sha $head_sha not an ancestor of main (compare status=$status)" >&2; continue ;;
  esac

  archive="$temp_dir/artifact-${art_id}.zip"
  if ! gh api "repos/$GITHUB_REPOSITORY/actions/artifacts/${art_id}/zip" > "$archive"; then
    echo "skip artifact $art_id: could not download archive" >&2
    continue
  fi

  if [[ -n "$bind_metadata_dir" ]]; then
    verified_wasm="$temp_dir/verified-${art_id}.wasm"
    rm -f "$verified_wasm"
    if ! summary=$(python3 .github/scripts/verify-release-artifact.py "$archive" \
        --spec "$spec" \
        --commit "$expected_commit" \
        --code-hash "$expected_code_hash" \
        --repo "$GITHUB_REPOSITORY" \
        --defer-metadata-binding \
        --extract-verified-wasm "$verified_wasm"); then
      echo "skip artifact $art_id: contents do not match finalized release" >&2
      continue
    fi
    has_metadata=$(jq -r 'has("metadata")' <<<"$summary")
    if [[ "$has_metadata" != "true" && "$require_metadata" == "true" ]]; then
      echo "skip artifact $art_id: legacy archive lacks metadata required by existing pre-release" >&2
      continue
    fi
    if [[ "$has_metadata" == "true" ]]; then
      if [[ "$exported_metadata" != "true" ]]; then
        env -u GITHUB_TOKEN -u GH_TOKEN -u AWS_ACCESS_KEY_ID -u AWS_SECRET_ACCESS_KEY -u AWS_SESSION_TOKEN \
          ./scripts/metadata-exporter/export.sh \
            --source . \
            --wasm "$verified_wasm" \
            --out-dir "$bind_metadata_dir" \
            --commit "$expected_commit" \
            --expected-spec-version "$spec" \
            --image-tag "$image_tag" >&2
        exported_metadata=true
      fi
      if ! python3 .github/scripts/verify-release-artifact.py "$archive" \
          --spec "$spec" \
          --commit "$expected_commit" \
          --code-hash "$expected_code_hash" \
          --repo "$GITHUB_REPOSITORY" \
          --require-metadata \
          --expected-metadata-dir "$bind_metadata_dir" >&2; then
        echo "skip artifact $art_id: metadata does not match isolated WASM export" >&2
        continue
      fi
    else
      # Legacy archive without metadata: re-verify fail-closed with no binding override.
      if ! python3 .github/scripts/verify-release-artifact.py "$archive" \
          --spec "$spec" \
          --commit "$expected_commit" \
          --code-hash "$expected_code_hash" \
          --repo "$GITHUB_REPOSITORY" >&2; then
        echo "skip artifact $art_id: legacy archive failed fail-closed verification" >&2
        continue
      fi
      rm -rf "$bind_metadata_dir"
      mkdir -p "$bind_metadata_dir"
    fi
    if [[ -n "$result_env" ]]; then
      {
        echo "artifact_id=$art_id"
        echo "has_metadata=$has_metadata"
      } > "$result_env"
    fi
  else
    # Candidate selection only: validates WASM against the finalized code hash
    # and checks archive structure. watch-mainnet-release.yml's isolated
    # verify-metadata job independently exports V15/V16 from the verified WASM
    # and binds exact digests across eligible candidates before publication.
    req_args=()
    [[ "$require_metadata" == "true" ]] && req_args+=(--require-metadata)
    if ! python3 .github/scripts/verify-release-artifact.py "$archive" \
        --spec "$spec" \
        --commit "$expected_commit" \
        --code-hash "$expected_code_hash" \
        --repo "$GITHUB_REPOSITORY" \
        "${req_args[@]}" \
        --defer-metadata-binding >&2; then
      echo "skip artifact $art_id: contents do not match finalized release" >&2
      continue
    fi
    if [[ -n "$result_env" ]]; then
      echo "artifact_id=$art_id" > "$result_env"
    fi
  fi

  echo "$art_id"
  exit 0
done

echo "no trustworthy mainnet-upgrade-${spec} artifact matches tag commit ${expected_commit} and finalized code hash ${expected_code_hash}" >&2
exit 1
