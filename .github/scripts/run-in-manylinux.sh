#!/usr/bin/env bash
# Shared manylinux Rust + Perl-for-OpenSSL Docker runner used by
# build-core-wheels.yml and build-ts-native.yml.
#
# Usage:
#   run-in-manylinux.sh --print-image <PLATFORM_ABI>
#   run-in-manylinux.sh <IMAGE|PLATFORM_ABI> [extra docker run args ...] -- <bash -c script>

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
resolve_image() {
  jq -er --arg abi "$1" \
    '.targets[] | select(.platformArchABI == $abi) | .manylinuxImage' \
    "$script_dir/ts-targets.json"
}

if [ "${1:-}" = "--print-image" ]; then
  resolve_image "${2:?platform ABI required}"
  exit 0
fi

image_or_abi="${1:?container image digest or platform ABI required}"
shift
if [[ "$image_or_abi" != */* ]]; then
  image=$(resolve_image "$image_or_abi")
else
  image="$image_or_abi"
fi

docker_args=()
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--" ]; then
    shift
    break
  fi
  docker_args+=("$1")
  shift
done
container_script="${1:?container script required}"
: "${GITHUB_WORKSPACE:?GITHUB_WORKSPACE is required}" "${RUNNER_TEMP:?RUNNER_TEMP is required}"

toolchain=$("$script_dir/install-rust-toolchain.sh" \
  --minimal --no-override --print-sysroot \
  --toolchain-file "$GITHUB_WORKSPACE/rust-toolchain.toml")

# openssl-src needs Perl modules omitted from manylinux images; install only
# when OpenSSL compiles, skipping EPEL whose metadata is slow.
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

docker run --rm \
  --volume "$GITHUB_WORKSPACE:$GITHUB_WORKSPACE" \
  --workdir "$PWD" \
  --volume "$toolchain:/opt/rust:ro" \
  --volume "$RUNNER_TEMP/perl-for-openssl:/usr/local/bin/perl-for-openssl:ro" \
  --env OPENSSL_SRC_PERL=/usr/local/bin/perl-for-openssl \
  --env GITHUB_WORKSPACE \
  "${docker_args[@]}" \
  "$image" bash -euo pipefail -c '
    export PATH="/opt/rust/bin:$PATH"
    export LD_LIBRARY_PATH="/opt/rust/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    bash -euo pipefail -c "$1"
  ' _ "$container_script"
