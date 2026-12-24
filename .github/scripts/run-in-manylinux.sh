#!/usr/bin/env bash
# Shared manylinux Rust + Perl-for-OpenSSL Docker runner used by
# build-core-wheels.yml and build-ts-native.yml.
#
# Usage:
#   run-in-manylinux.sh IMAGE [extra docker run args ...] -- <bash -c script>

set -euo pipefail

image="${1:?container image digest required}"
shift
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

channel=$(sed -nE 's/^channel *= *"([^"]+)".*/\1/p' "$GITHUB_WORKSPACE/rust-toolchain.toml")
[[ -n "$channel" ]]
# Otherwise the next command installs every component of rust-toolchain.toml.
export RUSTUP_AUTO_INSTALL=0
grep -q "^$channel-" <<< "$(rustup toolchain list)" \
  || rustup toolchain install "$channel" --profile minimal --no-self-update
toolchain=$(rustc "+$channel" --print sysroot)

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
    eval "$1"
  ' _ "$container_script"
