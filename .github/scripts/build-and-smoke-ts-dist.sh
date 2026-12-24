#!/usr/bin/env bash
# Shared builder/verifier/smoke-tester for the 5 `@bittensor/sdk` npm tarballs.
# Required env: TS_VERSION, SOURCE_COMMIT, NATIVE_DIGESTS_JSON

set -euo pipefail

scripts_dir="${SCRIPTS_DIR:-.github/scripts}"
native_dir="${NATIVE_DIR:-ts-native-artifacts}"
out_dir="${OUT_DIR:-ts-dist}"
: "${TS_VERSION:?}" "${SOURCE_COMMIT:?}" "${NATIVE_DIGESTS_JSON:?}"

# 1. Discover preinstalled browser via shared browser-smoke-lib.cjs (L18).
browser_lib="./sdk/bittensor-ts/scripts/browser-smoke-lib.cjs"
[ -f "$browser_lib" ] || browser_lib="${scripts_dir}/browser-smoke-lib.cjs"
chrome_bin=$(node -e 'console.log(require(process.argv[1]).findChrome())' "$browser_lib")
"$chrome_bin" --version
export CHROME_BIN="$chrome_bin"

# 2. Install Rust wasm32 target + pinned wasm tools (validated against this commit's Cargo.lock).
channel=$(sed -nE 's/^channel *= *"([^"]+)".*/\1/p' rust-toolchain.toml)
[[ -n "$channel" ]]
rustup toolchain install "$channel" --profile minimal --no-self-update --target wasm32-unknown-unknown
rustup override set "$channel"
"$scripts_dir/install-tool.sh" wasm-pack wasm-bindgen wasm-opt
export PATH="$HOME/.local/bin:$PATH"

# 3. Verify all 6 cross-job native addon and binding SHA-256 digests.
jq -er --arg d "$native_dir" '
  [
    ["linux_x64_sha256", "bittensor_sdk.linux-x64-gnu.node"],
    ["linux_arm64_sha256", "bittensor_sdk.linux-arm64-gnu.node"],
    ["darwin_arm64_sha256", "bittensor_sdk.darwin-arm64.node"],
    ["darwin_x64_sha256", "bittensor_sdk.darwin-x64.node"],
    ["native_cjs_sha256", "native.cjs"],
    ["native_dts_sha256", "native.generated.d.ts"]
  ] as $map | . as $obj | $map[] | ($obj[.[0]] // error("missing digest " + .[0])) + "  " + $d + "/" + .[1]
' <<<"$NATIVE_DIGESTS_JSON" | sha256sum -c -

# 4. Install JS deps and build TypeScript + browser WASM without tokens in env.
unset GITHUB_TOKEN GH_TOKEN
npm --prefix sdk/bittensor-ts ci
npm --prefix sdk/bittensor-ts run build:ts
npm --prefix sdk/bittensor-ts run build:wasm
cp "${native_dir}/native.cjs" "${native_dir}/native.generated.d.ts" "${native_dir}/bittensor_sdk.linux-x64-gnu.node" sdk/bittensor-ts/
npm --prefix sdk/bittensor-ts run check:policy-catalog
npm --prefix sdk/bittensor-ts run check:binding-parity
rm -f sdk/bittensor-ts/*.node

# 5. Stage and pack all 5 tarballs into $out_dir + record manifest digest.
prepare_args=(--sdk-dir sdk/bittensor-ts --native-dir "$native_dir" --out-dir "$out_dir" --license LICENSE --version "$TS_VERSION" --source-commit "$SOURCE_COMMIT")
[ -n "${WORKFLOW_COMMIT:-}" ] && prepare_args+=(--workflow-commit "$WORKFLOW_COMMIT")
node "$scripts_dir/prepare-ts-dist.cjs" "${prepare_args[@]}"
manifest_sha256=$(sha256sum "${out_dir}/manifest.json" | awk '{print $1}')

# 6. Smoke-test clean consumer install (Node + nested-route browser + local registry).
node "$scripts_dir/smoke-test-ts-tarballs.cjs" \
  --dist-dir "$out_dir" --platform-abi linux-x64-gnu \
  --golden-json sdk/python/tests/fixtures/golden.json --esbuild-from sdk/bittensor-ts

# 7. Run the full Node test suite against the packed optionalDependency layout.
rm -f sdk/bittensor-ts/*.node sdk/bittensor-ts/native.cjs sdk/bittensor-ts/native.generated.d.ts
rm -rf sdk/bittensor-ts/dist sdk/bittensor-ts/node_modules/@bittensor
tar -xzf "${out_dir}/bittensor-sdk-${TS_VERSION}.tgz" --strip-components=1 -C sdk/bittensor-ts package/dist package/native.cjs package/native.generated.d.ts
mkdir -p sdk/bittensor-ts/node_modules/@bittensor/sdk-linux-x64-gnu
tar -xzf "${out_dir}/bittensor-sdk-linux-x64-gnu-${TS_VERSION}.tgz" --strip-components=1 -C sdk/bittensor-ts/node_modules/@bittensor/sdk-linux-x64-gnu
test -z "$(find sdk/bittensor-ts -maxdepth 1 -name '*.node')"
node --test sdk/bittensor-ts/test/*.test.cjs

# 8. Re-verify manifest.json and all 5 tarballs immediately before upload.
[ "$(sha256sum "${out_dir}/manifest.json" | awk '{print $1}')" = "$manifest_sha256" ] \
  || { echo "::error::${out_dir}/manifest.json changed before upload"; exit 1; }
jq -r --arg d "$out_dir" '.packages[] | "\(.sha256)  \($d)/\(.filename)"' "${out_dir}/manifest.json" | sha256sum -c -
[ -n "${GITHUB_OUTPUT:-}" ] && echo "manifest_sha256=$manifest_sha256" >> "$GITHUB_OUTPUT"
