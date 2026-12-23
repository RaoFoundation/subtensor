#!/usr/bin/env bash
# Put the tools that wasm-pack would otherwise download itself on the PATH of the
# following steps: wasm-pack has no time limit for that, and compiles wasm-bindgen
# when it fails. It takes a wasm-bindgen of the version in Cargo.lock from the
# PATH, and any wasm-opt.
#
# usage: install-wasm-tools.sh [--optimizer]   also wasm-opt, for builds without --no-opt
#
# If this fails, wasm-pack still gets them its own way.
set -uo pipefail

download=$(dirname "${BASH_SOURCE[0]}")/download-url.sh
tools="$RUNNER_TEMP/wasm-tools"
mkdir -p "$tools/bin"

# get URL BINARY: unpack one binary of a release archive into $tools/bin.
get() {
  if "$download" "$1" "$tools/archive.tar.gz" &&
     tar -xzf "$tools/archive.tar.gz" -C "$tools" --strip-components=1; then
    [[ ! -f "$tools/$2" || "$2" == bin/* ]] || mv "$tools/$2" "$tools/bin/"
  else
    echo "::warning::could not download ${2##*/}; wasm-pack will get it"
  fi
}

version=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
if [[ "$(wasm-bindgen --version 2>/dev/null)" != "wasm-bindgen $version" ]]; then
  get "https://github.com/rustwasm/wasm-bindgen/releases/download/$version/wasm-bindgen-$version-x86_64-unknown-linux-musl.tar.gz" \
    wasm-bindgen
fi
if [[ "${1:-}" == --optimizer ]] && ! command -v wasm-opt >/dev/null; then
  # The version that wasm-pack 0.13.1 downloads.
  get https://github.com/WebAssembly/binaryen/releases/download/version_117/binaryen-version_117-x86_64-linux.tar.gz \
    bin/wasm-opt
fi
echo "$tools/bin" >> "$GITHUB_PATH"
