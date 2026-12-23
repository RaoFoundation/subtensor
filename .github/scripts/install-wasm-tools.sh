#!/usr/bin/env bash
# Put the tools that wasm-pack would otherwise download itself on the PATH of the
# following steps: wasm-pack checks no digest and has no time limit. It takes a
# wasm-bindgen of the version in Cargo.lock from the PATH, and any wasm-opt.
#
# usage: install-wasm-tools.sh [--optimizer]   also wasm-opt, for builds without --no-opt
#
# A new version in Cargo.lock needs the digest of its release archive here.
set -euo pipefail

WASM_BINDGEN_VERSION=0.2.104
WASM_BINDGEN_SHA256=9553740907c2c1008f9a44bb00ed1f5b39ffc55d9d331581b5aebc891a4b772f
# The version that wasm-pack 0.13.1 downloads.
BINARYEN_VERSION=117
BINARYEN_SHA256=3dc677006555b355ea2da5e82602065a161d5e83eaefd3f759afa00b96e83212

bin="$RUNNER_TEMP/wasm-tools"
archive="$RUNNER_TEMP/wasm-tools.tar.gz"
mkdir "$bin"

# get URL SHA256 MEMBER: unpack only MEMBER of a release archive into $bin.
get() {
  "$(dirname "${BASH_SOURCE[0]}")/download-url.sh" "$1" "$2" "$archive"
  tar -xzf "$archive" -C "$bin" --no-same-owner --transform='s|.*/||' "$3"
  rm "$archive"
}

version=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
if [[ "$(wasm-bindgen --version 2>/dev/null)" != "wasm-bindgen $version" ]]; then
  if [[ "$version" != "$WASM_BINDGEN_VERSION" ]]; then
    echo "::error file=$0::Cargo.lock has wasm-bindgen $version; set WASM_BINDGEN_VERSION and WASM_BINDGEN_SHA256 here to match"
    exit 1
  fi
  name="wasm-bindgen-$version-x86_64-unknown-linux-musl"
  get "https://github.com/rustwasm/wasm-bindgen/releases/download/$version/$name.tar.gz" \
    "$WASM_BINDGEN_SHA256" "$name/wasm-bindgen"
fi
if [[ "${1:-}" == --optimizer ]] && ! command -v wasm-opt >/dev/null; then
  name="binaryen-version_$BINARYEN_VERSION"
  get "https://github.com/WebAssembly/binaryen/releases/download/version_$BINARYEN_VERSION/$name-x86_64-linux.tar.gz" \
    "$BINARYEN_SHA256" "$name/bin/wasm-opt"
fi
echo "$bin" >> "$GITHUB_PATH"
