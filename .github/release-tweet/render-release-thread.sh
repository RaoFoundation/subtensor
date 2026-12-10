#!/usr/bin/env bash
# Render a final GitHub release from its committed runtime summary.
# Usage: render-release-thread.sh SPEC [EXPECTED_RELEASE_SHA]

set -euo pipefail

SPEC=${1:?spec version is required}
EXPECTED_SHA=${2:-}
[[ "$SPEC" =~ ^[0-9]+$ ]] || { echo "Spec version must contain only digits." >&2; exit 1; }
if [ -n "$EXPECTED_SHA" ]; then
  [[ "$EXPECTED_SHA" =~ ^[0-9a-f]{40}$ ]] || { echo "Release SHA must be a full commit hash." >&2; exit 1; }
else
  tag_json=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/tags/v${SPEC}" | jq -c .)
  [ "$(jq -er '.object.type' <<<"$tag_json")" = commit ] \
    || { echo "Release tag must be a lightweight Git tag." >&2; exit 1; }
  EXPECTED_SHA=$(jq -er '.object.sha | select(test("^[0-9a-f]{40}$"))' <<<"$tag_json")
fi

release_json=$(gh api "repos/$GITHUB_REPOSITORY/releases/tags/v${SPEC}" | jq -c .)
jq -er --arg tag "v${SPEC}" --arg sha "$EXPECTED_SHA" '
  select(.tag_name == $tag and .target_commitish == $sha) |
  select(.draft == false and .prerelease == false) |
  .html_url | strings | select(test("^https://github.com/"))
' <<<"$release_json" > release-url.txt

git fetch --no-tags --depth=1 origin "$EXPECTED_SHA"
notes=".github/release-notes/runtime/${SPEC}.json"
git cat-file -e "${EXPECTED_SHA}:${notes}" \
  || { echo "Missing ${notes} at ${EXPECTED_SHA}" >&2; exit 1; }
git show "${EXPECTED_SHA}:${notes}" | jq -er '.summary | select(length > 0)' > summary.txt

# Both workflows render the same live inputs. NOTES_URL is an optional dry-run
# override; its default is the live upgrade-notes location.
python3 .github/release-tweet/build-thread.py \
  --version "v${SPEC}" \
  --spec-version " (spec ${SPEC})" \
  --release-url "$(cat release-url.txt)" \
  --summary-file summary.txt \
  --notes-url "${NOTES_URL:-https://docs.bittensor.com/releases/v${SPEC}-upgrade}" \
  --output tweets.json
