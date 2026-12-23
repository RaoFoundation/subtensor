#!/usr/bin/env bash
# Puts pinned tools on the PATH of the following steps:
#
#   install-tool.sh TOOL...          TOOL@VERSION also fails if the version below differs
#
# This is the only place with the version of a tool and the SHA-256 of its release
# file. A download with another hash fails and never runs. Our own runners carry the
# tools in their image and download nothing; if the image has no copy of the version
# below, the job downloads it and shows a warning, and the image needs an update.
set -euo pipefail

# tool, version, platform, SHA-256, path of the tool in the archive (- if the file is
# the tool itself), address. VERSION stands for the version. cross has no release of
# this revision: the commit fixes its source, and its Cargo.lock every dependency.
tools='
aws           2.37.8     Linux-x86_64   6a2f98fee0901ff623ff9abb5c80f4d67c40e5c0ac5e2ad7afa2ba756a7d5088  -  https://awscli.amazonaws.com/awscli-exe-linux-x86_64-VERSION.zip
cargo-audit   0.22.2     Linux-x86_64   7fb9497f8594b389e5fce5ef9b92db08432996895b2e0c5a0167a69ed445c428  cargo-audit-x86_64-unknown-linux-musl-vVERSION/cargo-audit  https://github.com/rustsec/rustsec/releases/download/cargo-audit%2FvVERSION/cargo-audit-x86_64-unknown-linux-musl-vVERSION.tgz
cargo-nextest 0.9.140    Linux-x86_64   4ee9aaa0d0171a985a5d0eb735b87355894c1c455972e9674fb9fdbd1387c9a3  cargo-nextest  https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-VERSION/cargo-nextest-VERSION-x86_64-unknown-linux-gnu.tar.gz
cloudflared   2026.7.1   Linux-x86_64   79a0ade7fc854f62c1aaef48424d9d979e8c2fcd039189d24db82b84cd146be1  -  https://github.com/cloudflare/cloudflared/releases/download/VERSION/cloudflared-linux-amd64
cross         64b5bb4d3d34de062552b9a2093affe77b4ad16a  Linux-x86_64  -  -  https://github.com/cross-rs/cross
maturin       1.16.0     Linux-x86_64   804add817bf3b8a3760324ace2e2c39c345f7a99b3ace1296aeed1abc3a1d8c4  maturin  https://github.com/PyO3/maturin/releases/download/vVERSION/maturin-x86_64-unknown-linux-musl.tar.gz
maturin       1.16.0     Linux-aarch64  7b7321340805f90d65f138ba8831c789b706086153f1cfb97d915c5ac6ad6c4d  maturin  https://github.com/PyO3/maturin/releases/download/vVERSION/maturin-aarch64-unknown-linux-musl.tar.gz
maturin       1.16.0     Darwin-arm64   1abe6c9d188b674103a4c3d9bbaa6817cc45c4b7e2ecd5908643624ff5cbf657  maturin  https://github.com/PyO3/maturin/releases/download/vVERSION/maturin-aarch64-apple-darwin.tar.gz
pnpm          10.34.10   Linux-x86_64   e1e379211d52c551571212c14ec5def5de6634ca3833e522088ae0ef9b796bc9  -  https://registry.npmjs.org/pnpm/-/pnpm-VERSION.tgz
sccache       0.15.0     Linux-x86_64   782d2b5dd7ae0a55ebe368ab258114d0928d019ac2d949ab85d5d02f3926709e  sccache-vVERSION-x86_64-unknown-linux-musl/sccache  https://github.com/mozilla/sccache/releases/download/vVERSION/sccache-vVERSION-x86_64-unknown-linux-musl.tar.gz
sccache       0.15.0     Linux-aarch64  3a6a3712b49da3d263bf2d30d702de4302793016019e800bfb81c0c69401d8f8  sccache-vVERSION-aarch64-unknown-linux-musl/sccache  https://github.com/mozilla/sccache/releases/download/vVERSION/sccache-vVERSION-aarch64-unknown-linux-musl.tar.gz
try-runtime   0.10.1     Linux-x86_64   d6fcd586fba4c7245668f4ae2a06ffc94e6da4135fae22cfe24453dd11aee3c3  -  https://github.com/paritytech/try-runtime-cli/releases/download/vVERSION/try-runtime-x86_64-unknown-linux-musl
uv            0.11.28    Linux-x86_64   e490a6464492183c5d4534a5527fb4440f7f2bb2f228162ad7e4afe076dc0224  uv-x86_64-unknown-linux-gnu/uv  https://github.com/astral-sh/uv/releases/download/VERSION/uv-x86_64-unknown-linux-gnu.tar.gz
wasm-bindgen  0.2.104    Linux-x86_64   9553740907c2c1008f9a44bb00ed1f5b39ffc55d9d331581b5aebc891a4b772f  wasm-bindgen-VERSION-x86_64-unknown-linux-musl/wasm-bindgen  https://github.com/rustwasm/wasm-bindgen/releases/download/VERSION/wasm-bindgen-VERSION-x86_64-unknown-linux-musl.tar.gz
wasm-opt      117        Linux-x86_64   3dc677006555b355ea2da5e82602065a161d5e83eaefd3f759afa00b96e83212  binaryen-version_VERSION/bin/wasm-opt  https://github.com/WebAssembly/binaryen/releases/download/version_VERSION/binaryen-version_VERSION-x86_64-linux.tar.gz
wasm-pack     0.13.1     Linux-x86_64   c539d91ccab2591a7e975bcf82c82e1911b03335c80aa83d67ad25ed2ad06539  wasm-pack-vVERSION-x86_64-unknown-linux-musl/wasm-pack  https://github.com/rustwasm/wasm-pack/releases/download/vVERSION/wasm-pack-vVERSION-x86_64-unknown-linux-musl.tar.gz
zepter        1.88.1     Linux-x86_64   62cb27297fca9ccf554346ddbfa4c753969e1fad4e4afd6fafdf1e3971731142  zepter-x86_64-unknown-linux-gnu/zepter  https://github.com/ggwpez/zepter/releases/download/vVERSION/zepter-x86_64-unknown-linux-gnu.tar.xz
'

fail() {
  echo "::error::$1" >&2
  exit 1
}

contract=/etc/fireactions-runner-image/image-contract.env
platform="$(uname -s)-$(uname -m)"
bin="$HOME/.local/bin"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$bin"

for request in "$@"; do
  tool=${request%%@*}
  row=$(awk -v tool="$tool" -v platform="$platform" '$1 == tool && $3 == platform' <<< "$tools")
  [[ -n "$row" ]] || fail "install-tool.sh has no $tool for $platform"
  read -r _ version _ sha256 member url <<< "$row"
  member=${member//VERSION/$version}
  url=${url//VERSION/$version}

  expected=$version
  [[ "$request" != *@* ]] || expected=${request#*@}
  if [[ "$tool" == wasm-bindgen ]]; then
    # wasm-pack downloads the version in Cargo.lock, unchecked, if this one differs.
    expected=$(sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' Cargo.lock)
  fi
  [[ "$expected" == "$version" ]] ||
    fail "this job needs $tool $expected, but install-tool.sh has $version; change its version and hash there"

  target="$bin/$tool"
  in_image="/usr/local/bin/$tool"
  key="$(tr 'a-z-' 'A-Z_' <<< "$tool")_VERSION"
  if [[ "$tool" == sccache ]]; then
    # sccache-action takes it from the tool cache, and downloads what is not there.
    arch=x64
    [[ "$platform" == *-x86_64 ]] || arch=arm64
    target="$RUNNER_TOOL_CACHE/sccache/$version/$arch/sccache"
    in_image=$target
    echo "version=v$version" >> "$GITHUB_OUTPUT"
  elif [[ "$tool" == cross ]]; then
    key=CROSS_SOURCE_REVISION
  fi

  if [[ -r "$contract" ]]; then
    if [[ -x "$in_image" ]] && grep -Fxq "$key=$version" "$contract"; then
      [[ "$target" == "$in_image" ]] || ln -sf "$in_image" "$target"
      echo "$tool $version comes from the runner image"
      continue
    fi
    echo "::warning::$tool $version is not in the runner image; downloading it"
  fi

  file="$tmp/download"
  if [[ "$tool" == cross ]]; then
    cargo install --locked --git "$url" --rev "$version" --root "$tmp/cross" cross
    file="$tmp/cross/bin/cross"
  else
    "$(dirname "${BASH_SOURCE[0]}")/download-url.sh" "$url" "$sha256" "$file"
  fi
  if [[ "$tool" == aws ]]; then
    unzip -q "$file" -d "$tmp"
    "$tmp/aws/install" --bin-dir "$bin" --install-dir "$HOME/.local/share/aws-cli" --update
  elif [[ "$tool" == pnpm ]]; then
    package="$HOME/.local/share/pnpm-$version"
    mkdir -p "$package"
    tar -xzf "$file" -C "$package" --strip-components=1
    chmod +x "$package/bin/pnpm.cjs"
    ln -sf "$package/bin/pnpm.cjs" "$target"
  else
    if [[ "$member" != - ]]; then
      tar -xf "$file" -C "$tmp" "$member"
      file="$tmp/$member"
    fi
    mkdir -p "$(dirname "$target")"
    install -m 755 "$file" "$target"
    [[ "$tool" != sccache ]] || touch "$(dirname "$target").complete"
  fi
  echo "$tool $version downloaded and checked"
done
[[ -z "${GITHUB_PATH:-}" ]] || echo "$bin" >> "$GITHUB_PATH"
