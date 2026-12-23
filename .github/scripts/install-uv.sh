#!/usr/bin/env bash
# Installs the pinned uv for Linux x86_64 into ~/.local/bin, after checking its
# hash, and adds that directory to the PATH of later steps.

set -euo pipefail

version=0.11.28
sha256=e490a6464492183c5d4534a5527fb4440f7f2bb2f228162ad7e4afe076dc0224
name=uv-x86_64-unknown-linux-gnu

[ "$(uname -sm)" = "Linux x86_64" ] || { echo "this script only installs uv for Linux x86_64" >&2; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"$(dirname "${BASH_SOURCE[0]}")/download-url.sh" \
  "https://github.com/astral-sh/uv/releases/download/$version/$name.tar.gz" \
  "$sha256" "$tmp/uv.tar.gz"
tar -xzf "$tmp/uv.tar.gz" -C "$tmp"
mkdir -p "$HOME/.local/bin"
install -m 755 "$tmp/$name/uv" "$HOME/.local/bin/uv"
[ -z "${GITHUB_PATH:-}" ] || echo "$HOME/.local/bin" >> "$GITHUB_PATH"
