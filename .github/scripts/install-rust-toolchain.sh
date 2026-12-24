#!/usr/bin/env bash
# Install or select the pinned Rust toolchain from `rust-toolchain.toml`.
#
# Modes:
#   install-rust-toolchain.sh [EXTRA_COMPONENTS]
#     Installs the full repository toolchain from rust-toolchain.toml plus any
#     comma-separated extra components.
#   install-rust-toolchain.sh --minimal [--target TRIPLE] [--no-override] [--print-sysroot] [--toolchain-file FILE]
#     Installs only the minimal compiler profile for the channel pinned in
#     rust-toolchain.toml (plus optional target), avoiding heavy components.
#   install-rust-toolchain.sh --override-only [--toolchain-file FILE]
#     Sets `rustup override set <channel>` from rust-toolchain.toml without installing.

set -euo pipefail

mode="full"
target=""
do_override=true
print_sysroot=false
toolchain_file="rust-toolchain.toml"
extra_components=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --minimal) mode="minimal"; shift ;;
    --override-only) mode="override-only"; shift ;;
    --target) target="${2:?--target requires a value}"; shift 2 ;;
    --no-override) do_override=false; shift ;;
    --print-sysroot) print_sysroot=true; shift ;;
    --toolchain-file) toolchain_file="${2:?--toolchain-file requires a value}"; shift 2 ;;
    --) shift; break ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) extra_components="$1"; shift ;;
  esac
done

parse_channel() {
  python3 - "$toolchain_file" <<'PY'
import re, sys

path = sys.argv[1]
try:
    import tomllib  # Python >= 3.11
except ModuleNotFoundError:
    tomllib = None

if tomllib is not None:
    with open(path, "rb") as fh:
        data = tomllib.load(fh)
    ch = (data.get("toolchain") or {}).get("channel")
else:
    # L5: fallback for runners with Python < 3.11 (supports bare and quoted headers/keys).
    in_tc, ch = False, None
    with open(path, encoding="utf-8") as fh:
        for raw in fh:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("["):
                hdr = line.split("#", 1)[0].strip()
                in_tc = re.fullmatch(r'\[\s*(?:toolchain|"toolchain"|\'toolchain\')\s*\]', hdr) is not None
                continue
            if in_tc:
                m = re.match(r'^(?:channel|"channel"|\'channel\')\s*=\s*(?:"([^"]+)"|\'([^\']+)\')\s*(?:#.*)?$', line)
                if m:
                    ch = m.group(1) or m.group(2)
                    break

if not isinstance(ch, str) or not ch.strip():
    sys.exit(f"could not parse toolchain.channel from {path}")
print(ch.strip())
PY
}

if [ "$mode" = "override-only" ]; then
  channel=$(parse_channel)
  rustup override set "$channel"
  exit 0
fi

if [ "$mode" = "minimal" ]; then
  channel=$(parse_channel)
  export RUSTUP_AUTO_INSTALL=0
  install_args=("$channel" --profile minimal --no-self-update)
  if [ -n "$target" ]; then
    install_args+=(--target "$target")
    rustup toolchain install "${install_args[@]}" >&2
  elif ! grep -q "^${channel}-" <<< "$(rustup toolchain list)"; then
    rustup toolchain install "${install_args[@]}" >&2
  fi
  if [ "$do_override" = true ]; then
    rustup override set "$channel" >&2
  fi
  if [ "$print_sysroot" = true ]; then
    rustc "+$channel" --print sysroot
  fi
  exit 0
fi

# With no explicit TOOLCHAIN argument rustup installs the active toolchain,
# including the channel, profile, components, and targets selected by the
# repository's rust-toolchain.toml. This is intentionally different from
# installing the moving `stable` alias: an exact version bump must be a slow
# cache miss, never a setup failure caused by installing the wrong compiler.
rustup toolchain install --no-self-update

if [[ -n "${extra_components}" ]]; then
  IFS=',' read -r -a components <<< "${extra_components}"
  for component in "${components[@]}"; do
    component="${component//[[:space:]]/}"
    [[ -z "${component}" ]] && continue
    if [[ ! "${component}" =~ ^[a-z0-9][a-z0-9._-]*$ ]]; then
      echo "invalid Rust component: ${component}" >&2
      exit 2
    fi
    rustup component add "${component}"
  done
fi

# Exercise the repository override now so a malformed or unavailable pinned
# toolchain fails at setup with a useful error, not halfway through a build.
cargo --version
rustc --version
