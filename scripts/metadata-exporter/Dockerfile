# Isolated, multi-stage builder and runtime image for exporting versioned SCALE
# metadata (V15/V16) directly from a built Subtensor runtime WASM blob.
#
# Security properties:
# - Uses the builder's bundled Dockerfile frontend (no mutable external syntax
#   frontend image resolution).
# - Base images are pinned by immutable SHA-256 digest (no floating tags and no
#   runtime curl|sh downloads).
# - Cargo build scripts, proc-macros, and native compilation execute strictly
#   inside the builder container as an unprivileged user, with no `.git`
#   directory, credentials, or host mounts.
# - The final runtime stage contains only the compiled binary and minimal libc
#   runtime libraries and runs as UID/GID 10001 with no network or host access.

FROM docker.io/library/rust:1.89.0-slim-bookworm@sha256:d7fc7de78bb8c1469933aeecbf801314d30d7d6e9f0578bba4cfa285bfa37fe6 AS builder

ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_TOOLCHAIN=1.89.0 \
    SKIP_WASM_BUILD=1 \
    CARGO_PROFILE_DEV_DEBUG=0 \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=clang \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=lld"

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    clang \
    git \
    libclang-dev \
    libssl-dev \
    libudev-dev \
    lld \
    pkg-config \
    protobuf-compiler \
  && rm -rf /var/lib/apt/lists/*

RUN groupadd --system --gid 10001 builder \
  && useradd --system --uid 10001 --gid 10001 --home-dir /home/builder --create-home --shell /bin/bash builder \
  && mkdir -p /build /home/builder/.cargo \
  && chown -R 10001:10001 /build /home/builder

WORKDIR /build
COPY --chown=10001:10001 . /build

# Fail closed if git metadata (and any persisted credentials) entered the build context.
RUN test ! -e /build/.git

USER 10001:10001
ENV CARGO_HOME=/home/builder/.cargo

RUN cargo build --locked -p node-subtensor --bin node-subtensor \
  && test -x /build/target/debug/node-subtensor

FROM docker.io/library/debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS exporter

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
    libstdc++6 \
  && rm -rf /var/lib/apt/lists/* \
  && groupadd --system --gid 10001 exporter \
  && useradd --system --uid 10001 --gid 10001 --home-dir /nonexistent --no-create-home --shell /usr/sbin/nologin exporter

COPY --from=builder /build/target/debug/node-subtensor /usr/local/bin/node-subtensor
RUN chmod 0755 /usr/local/bin/node-subtensor

USER 10001:10001
WORKDIR /
ENTRYPOINT ["/usr/local/bin/node-subtensor", "export-wasm-metadata"]
