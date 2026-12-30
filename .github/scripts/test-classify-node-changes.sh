#!/usr/bin/env bash

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
classifier="$script_dir/classify-node-changes.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

assert_reuse() {
  local expected="$1" output="$tmp/output"
  shift
  : > "$output"
  printf '%s\n' "$@" | "$classifier" "$output" >/dev/null
  diff -u <(printf 'node_reuse=%s\n' "$expected") "$output"
}

assert_image() {
  local expected="$1" workflow="$2" output="$tmp/output"
  shift 2
  : > "$output"
  printf '%s\n' "$@" | "$classifier" --image "$workflow" "$output" >/dev/null
  diff -u <(printf 'image_reuse=%s\n' "$expected") "$output"
}

# Runtime code is rebuilt into the wasm; unlinked files never reach the node.
assert_reuse true runtime/src/lib.rs
assert_reuse true pallets/subtensor/src/staking/add_stake.rs
assert_reuse true pallets/subtensor/src/rpc_info/metagraph.rs
assert_reuse true pallets/subtensor/src/tests/staking.rs
assert_reuse true precompiles/src/staking.rs
assert_reuse true chain-extensions/src/lib.rs
assert_reuse true primitives/safe-math/src/lib.rs
assert_reuse true docs/guides/local-development.mdx README.md ts-tests/suites/dev/a.test.ts
assert_reuse true sdk/python/bittensor/__init__.py clones/scripts/clone-mainnet.sh
assert_reuse true runtime/src/lib.rs website/apps/bittensor-website/package.json
assert_reuse true runtime/src/lib.rs .github/release-notes/runtime/600.json .cargo/audit.toml .gitignore

# Crates the node compiles and calls natively.
assert_reuse false pallets/subtensor/runtime-api/src/lib.rs
assert_reuse false pallets/subtensor/rpc/src/lib.rs
assert_reuse false pallets/swap/runtime-api/src/lib.rs
assert_reuse false pallets/drand/src/lib.rs
assert_reuse false node/src/service.rs
assert_reuse false common/src/lib.rs
assert_reuse false support/macros/src/lib.rs
assert_reuse false vendor/frontier/client/rpc/src/eth/submit.rs

# Manifests, lockfiles, build scripts, and toolchain inputs change how
# everything, including the node, is compiled.
assert_reuse false Cargo.lock
assert_reuse false Cargo.toml
assert_reuse false runtime/Cargo.toml
assert_reuse false runtime/build.rs
assert_reuse false pallets/subtensor/Cargo.toml
assert_reuse false rust-toolchain.toml
assert_reuse false .cargo/config.toml

# CI, packaging, and unknown roots fail closed.
assert_reuse false .github/workflows/bittensor-ts-e2e.yml
assert_reuse false scripts/localnet.sh
assert_reuse false Dockerfile
assert_reuse false some-new-root/file.rs

# One node path anywhere in the PR decides.
assert_reuse false runtime/src/lib.rs node/src/rpc.rs pallets/subtensor/src/lib.rs

# A PR with no changed paths builds nothing new into the node.
: > "$tmp/output"
"$classifier" "$tmp/output" < /dev/null >/dev/null
diff -u <(echo node_reuse=true) "$tmp/output"

publishers=(docker.yml docker-localnet.yml)
for workflow in "${publishers[@]}"; do
  assert_image true "$workflow" docs/guides/local-development.mdx README.md website/package.json
  assert_image true "$workflow" sdk/python/bittensor/__init__.py ts-tests/suites/dev/a.test.ts sudo/diff.js
  assert_image true "$workflow" .github/workflows/sccache-warm.yml .github/scripts/deploy/prod-approval.js
  assert_image true "$workflow" .github/scripts/test-rust-ci-paths.sh scripts/srtool/prebuilt-image
  assert_image false "$workflow" ".github/workflows/$workflow"
  # The image contains the runtime.
  for path in runtime/src/lib.rs pallets/subtensor/src/lib.rs pallets/subtensor/README.md \
    precompiles/src/staking.rs node/src/service.rs vendor/fips204/README.md; do
    assert_image false "$workflow" "$path"
  done
  # Everything not proven irrelevant builds, new directories included.
  for path in Cargo.lock sdk/bittensor-core/Cargo.toml rust-toolchain.toml Dockerfile.prebuilt \
    Dockerfile-localnet .dockerignore chainspecs/raw_spec_finney.json scripts/localnet.sh \
    .github/actions/rust-setup/action.yml .github/scripts/install-tool.sh \
    .github/scripts/classify-node-changes.sh some-new-root/file.rs new-file.json; do
    assert_image false "$workflow" docs/index.mdx "$path"
  done
done
assert_image true docker.yml .github/workflows/docker-localnet.yml
assert_image true docker-localnet.yml .github/workflows/docker.yml

# A test the publisher runs is an input: a changed one must meet an image.
for path in .github/scripts/test-{localnet-image,resolve-localnet-image,publish-localnet-manifest}.sh; do
  assert_image false docker-localnet.yml "$path"
  assert_image true docker.yml "$path"
done

diff -u <(printf '%s\n' docs/a.mdx sdk/b.py) <(printf '%s\n' docs/a.mdx node/src/lib.rs sdk/b.py Cargo.lock |
  "$classifier" --image docker.yml --ignored)

# Nothing that builds or tests an image may use a path that does not count.
for workflow in "${publishers[@]}"; do
  "$script_dir/check-image-inputs.py" "$workflow"
done

# check-image-inputs.py finds each kind of use, in a repository of a few files.
fixture="$tmp/repo"
mkdir -p "$fixture"/{.github/{scripts,workflows},node/src,vendor/dep/src,docs,scripts,sdk/core}
cp "$classifier" "$script_dir/check-image-inputs.py" "$fixture/.github/scripts/"
cd "$fixture"
git init -q
touch build.rs docs/a.md sdk/core/lib.rs scripts/run.sh .github/scripts/test-new.sh .github/scripts/helper.sh
printf '[package]\nname = "root"\n' | tee Cargo.toml node/Cargo.toml vendor/dep/Cargo.toml > sdk/core/Cargo.toml
echo 'FROM base' > Dockerfile.prebuilt
printf 'run: docker build -f Dockerfile.prebuilt .\nrun: .github/scripts/helper.sh\n' > .github/workflows/docker.yml
echo 'const A: &str = "";' | tee node/src/lib.rs > vendor/dep/src/lib.rs

# assert_unused PATH FILE LINE: with LINE in FILE the check fails and names PATH.
assert_unused() {
  local path="$1" file="$2" line="$3" output
  cp "$file" "$tmp/original"
  printf '%b\n' "$line" >> "$file"
  git add -A
  if output=$(.github/scripts/check-image-inputs.py docker.yml 2>&1) || ! grep -qF "$file uses $path" <<< "$output"; then
    printf 'an image input went unnoticed: %s in %s\n%s\n' "$path" "$file" "$output" >&2
    exit 1
  fi
  cp "$tmp/original" "$file"
}
git add -A
.github/scripts/check-image-inputs.py docker.yml > /dev/null
assert_unused .github/scripts/test-new.sh .github/workflows/docker.yml 'run: ./.github/scripts/test-new.sh'
# shellcheck disable=SC2016
assert_unused .github/scripts/test-new.sh .github/scripts/helper.sh '"$script_dir/test-new.sh"'
assert_unused docs/a.md Dockerfile.prebuilt 'COPY docs/ /docs'
assert_unused docs/a.md Dockerfile.prebuilt 'COPY . /build'
assert_unused docs/a.md node/src/lib.rs 'const B: &str = include_str!(\n    "../../docs/a.md"\n);'
assert_unused docs/a.md vendor/dep/src/lib.rs 'const B: &str = include_str!("../../../docs/a.md");'
assert_unused docs/a.md build.rs 'const B: &str = include_str!("docs/a.md");'
assert_unused sdk/core/new vendor/dep/Cargo.toml '[dependencies.core]\npath = "../../sdk/core"'
printf '[dev-dependencies]\ncore = { path = "../sdk/core" }\n' >> node/Cargo.toml
ln -s ../a.md docs/link
git add -A
.github/scripts/check-image-inputs.py docker.yml > /dev/null
ln -s ../../docs node/src/guides
git add -A
if .github/scripts/check-image-inputs.py docker.yml > /dev/null 2>&1; then
  echo "a symbolic link out of the image inputs went unnoticed" >&2
  exit 1
fi

echo "classify-node-changes tests passed"
