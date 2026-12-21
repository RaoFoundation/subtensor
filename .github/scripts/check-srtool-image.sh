#!/bin/bash
# Checks a locally built srtool builder image before it is published:
# platform, labels (including the recipe hash build-srtool-image.sh compares
# before using a pinned image), the pinned toolchain, and the tools srtool
# runs. Usage: check-srtool-image.sh IMAGE
set -euo pipefail

image="${1:?usage: check-srtool-image.sh IMAGE}"
repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
srtool_dir="$repo_root/scripts/srtool"

expected_rustc="$(grep -Eo 'RUSTC_VERSION="[0-9.]+"' "$srtool_dir/build-srtool-image.sh" | head -n 1 | grep -Eo '[0-9.]+')"
: "${expected_rustc:?could not read RUSTC_VERSION from build-srtool-image.sh}"
expected_recipe="$(cat "$srtool_dir/Dockerfile" "$srtool_dir/build-srtool-image.sh" | sha256sum | cut -d ' ' -f 1)"

label() {
  docker image inspect "$image" --format "{{index .Config.Labels \"$1\"}}"
}

test "$(docker image inspect "$image" --format '{{.Os}}/{{.Architecture}}')" = "linux/amd64"
test "$(label subtensor.srtool.recipe-sha256)" = "$expected_recipe"
test "$(label org.opencontainers.image.title)" = "Subtensor srtool"
test "$(label org.opencontainers.image.source)" = "https://github.com/RaoFoundation/subtensor"
test "$(label org.opencontainers.image.licenses)" = "Apache-2.0"

docker run --rm --platform linux/amd64 --entrypoint bash "$image" -ec '
  . "${CARGO_HOME}/env"
  test "$(tr -d "[:space:]" < /srtool/RUSTC_VERSION)" = "'"$expected_rustc"'"
  rustc -V | grep -F "rustc '"$expected_rustc"'"
  rustup target list --installed | grep -Fxq wasm32-unknown-unknown
  rustup target list --installed | grep -Fxq wasm32v1-none
  /srtool/version
  subwasm --version
  tera --version
  toml --version
  jq --version
  clang --version
  protoc --version
'
echo "srtool image $image: rustc $expected_rustc, recipe $expected_recipe"
