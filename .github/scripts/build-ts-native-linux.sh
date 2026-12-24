#!/usr/bin/env bash
# Build a manylinux-compatible `@bittensor/sdk` native `.node` addon inside the
# pinned manylinux container (mirroring build-core-wheels.yml).
#
# Usage: build-ts-native-linux.sh IMAGE TARGET PLATFORM_ABI

set -euo pipefail

image="${1:?container image digest required}"
target="${2:?rust target triple required}"
platform_abi="${3:?platform ABI required}"

channel=$(sed -nE 's/^channel *= *"([^"]+)".*/\1/p' rust-toolchain.toml)
[[ -n "$channel" ]]
export RUSTUP_AUTO_INSTALL=0
grep -q "^$channel-" <<< "$(rustup toolchain list)" \
  || rustup toolchain install "$channel" --profile minimal --no-self-update
toolchain=$(rustc "+$channel" --print sysroot)

cat > "$RUNNER_TEMP/perl-for-openssl" <<'EOF'
#!/bin/bash
set -euo pipefail
if ! perl -MIPC::Cmd -e 1 2>/dev/null; then
  for attempt in 1 2 3; do
    yum install -y --disablerepo='epel*' perl-core >&2 && break
    [ "$attempt" -lt 3 ] || exit 1
    sleep $((attempt * 10))
  done
fi
exec perl "$@"
EOF
chmod +x "$RUNNER_TEMP/perl-for-openssl"

mkdir -p ts-native-out
docker run --rm \
  --volume "$GITHUB_WORKSPACE:$GITHUB_WORKSPACE" \
  --workdir "$GITHUB_WORKSPACE" \
  --volume "$toolchain:/opt/rust:ro" \
  --volume "$RUNNER_TEMP/perl-for-openssl:/usr/local/bin/perl-for-openssl:ro" \
  --env OPENSSL_SRC_PERL=/usr/local/bin/perl-for-openssl \
  --env TARGET="$target" \
  --env PLATFORM_ABI="$platform_abi" \
  --env GITHUB_WORKSPACE \
  --env CARGO_INCREMENTAL=0 \
  --env CARGO_PROFILE_RELEASE_BUILD_OVERRIDE_OPT_LEVEL=0 \
  --env CARGO_PROFILE_RELEASE_STRIP=symbols \
  "$image" bash -euo pipefail -c '
    export PATH="/opt/rust/bin:$PATH"
    export LD_LIBRARY_PATH="/opt/rust/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    mkdir -p "$GITHUB_WORKSPACE"/{ts-native-out,target}
    trap "chown -R --reference=\"$GITHUB_WORKSPACE\" \"$GITHUB_WORKSPACE\"/{ts-native-out,target}" EXIT
    cargo build --release --locked --manifest-path sdk/bittensor-ts/native/Cargo.toml --target "$TARGET" --all-features
    cp "target/$TARGET/release/libbittensor_ts_native.so" "ts-native-out/bittensor_sdk.${PLATFORM_ABI}.node"
  '
