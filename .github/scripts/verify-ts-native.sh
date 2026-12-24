#!/usr/bin/env bash
# Verify ELF (Linux manylinux) or Mach-O (macOS) linkage, symbol floors, and
# native addon loadability for `@bittensor/sdk` native `.node` binaries.
#
# Usage:
#   verify-ts-native.sh elf   ADDON MAX_GLIBC MAX_GLIBCXX MAX_CXXABI [LOAD_IN_NODE(true|false)]
#   verify-ts-native.sh macho ADDON EXPECTED_ARCH MAX_MINOS EXPECT_PQ(true|false) [PQ_DISABLED_HELPER] [LOAD_IN_NODE(true|false)]

set -euo pipefail

mode="${1:?mode (elf|macho) required}"
addon="${2:?addon path required}"

check_max_version() {
  local label="$1" prefix="$2" limit="$3" required="$4" file="$5"
  local max_seen
  max_seen=$(grep -oE "${prefix}[0-9]+(\.[0-9]+)+" "$file" | sed "s/${prefix}//" | sort -V | tail -n 1 || true)
  echo "Max ${label} symbol version in $addon: ${max_seen:-none} (limit: $limit)"
  if [ "$required" = "true" ] && [ -z "$max_seen" ]; then
    echo "::error::no ${prefix}* symbol versions found in objdump -T output for $addon"
    exit 1
  fi
  if [ -n "$max_seen" ] && [ "$(printf '%s\n%s\n' "$limit" "$max_seen" | sort -V | tail -n 1)" != "$limit" ]; then
    echo "::error::$addon requires ${prefix}${max_seen}, exceeding floor ${prefix}${limit}"
    exit 1
  fi
}

load_enabled_addon() {
  node -e '
    const path = require("node:path");
    const addon = require(path.resolve(process.argv[1]));
    if (typeof addon.bindingVersion !== "function" || typeof addon.bindingVersion() !== "string") throw new Error("missing bindingVersion");
    if (!addon.ledgerEnabled()) throw new Error("expected ledgerEnabled() === true");
    if (!addon.pqProverEnabled()) throw new Error("expected pqProverEnabled() === true");
    console.log("Loaded", process.argv[1], "arch=", process.arch, "bindingVersion=", addon.bindingVersion());
  ' "$1"
}

ls -lh "$addon"

case "$mode" in
  elf)
    max_glibc="${3:?MAX_GLIBC required}"
    max_glibcxx="${4:?MAX_GLIBCXX required}"
    max_cxxabi="${5:?MAX_CXXABI required}"
    load_in_node="${6:-true}"
    file "$addon"
    ldd "$addon"

    needed_libs=$(readelf -d "$addon" | sed -nE 's/.*\(NEEDED\).*\[([^]]+)\].*/\1/p')
    echo "ELF NEEDED libraries:"
    [ -n "$needed_libs" ] || { echo "::error::could not parse ELF NEEDED libraries from $addon"; exit 1; }
    saw_libc=false
    while IFS= read -r lib; do
      [ -n "$lib" ] || continue
      printf '  %s\n' "$lib"
      case "$lib" in
        libc.so.6) saw_libc=true ;;
        libm.so.6|libdl.so.2|librt.so.1|libpthread.so.0|libgcc_s.so.1|libstdc++.so.6|ld-linux-x86-64.so.2|ld-linux-aarch64.so.1) ;;
        *) echo "::error::unexpected ELF NEEDED library '$lib' in $addon (outside manylinux allowlist)"; exit 1 ;;
      esac
    done <<< "$needed_libs"
    [ "$saw_libc" = "true" ] || { echo "::error::expected libc.so.6 in ELF NEEDED libraries of $addon"; exit 1; }

    dynsym=$(mktemp)
    trap 'rm -f "$dynsym"' EXIT
    objdump -T "$addon" > "$dynsym"
    if grep -q 'GLIBC_PRIVATE' "$dynsym"; then
      echo "::error::$addon references private glibc symbols (GLIBC_PRIVATE)"
      exit 1
    fi
    check_max_version "GLIBC" "GLIBC_" "$max_glibc" "true" "$dynsym"
    check_max_version "GLIBCXX" "GLIBCXX_" "$max_glibcxx" "false" "$dynsym"
    check_max_version "CXXABI" "CXXABI_" "$max_cxxabi" "false" "$dynsym"
    if [ "$load_in_node" = "true" ]; then
      load_enabled_addon "$addon"
    fi
    ;;

  macho)
    expected_arch="${3:?EXPECTED_ARCH required}"
    max_minos="${4:?MAX_MINOS required}"
    expect_pq="${5:-true}"
    pq_helper="${6:-sdk/bittensor-ts/scripts/check-pq-prover-disabled.cjs}"
    load_in_node="${7:-true}"
    file "$addon" | grep -q "Mach-O"
    lipo -info "$addon"
    lipo -archs "$addon" | grep -qx "$expected_arch"
    otool -L "$addon"
    install_name=$(otool -D "$addon" | sed -n '2p' | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    while IFS= read -r dylib; do
      [ -n "$dylib" ] || continue
      [ -n "$install_name" ] && [ "$dylib" = "$install_name" ] && continue
      case "$dylib" in
        /usr/lib/*|/System/Library/Frameworks/*) ;;
        *) echo "::error::unexpected Mach-O dylib linkage '$dylib' in $addon (outside macOS system allowlist)"; exit 1 ;;
      esac
    done < <(otool -L "$addon" | tail -n +2 | awk '{print $1}')
    minos=$(otool -l "$addon" | awk '
      /cmd LC_BUILD_VERSION/ { in_bv=1; next }
      /cmd LC_VERSION_MIN_MACOSX/ { in_min=1; next }
      /cmd LC_/ { in_bv=0; in_min=0 }
      in_bv && $1 == "minos" { print $2; exit }
      in_min && $1 == "version" { print $2; exit }
    ')
    echo "Mach-O minimum macOS version (minos) for $addon: ${minos:-none} (limit: $max_minos)"
    [ -n "$minos" ] || { echo "::error::could not parse Mach-O LC_BUILD_VERSION minos from $addon"; exit 1; }
    if [ "$(printf '%s\n%s\n' "$max_minos" "$minos" | sort -V | tail -n 1)" != "$max_minos" ]; then
      echo "::error::$addon requires macOS $minos, exceeding deployment target $max_minos"
      exit 1
    fi
    if ! nm -gU "$addon" | grep -qE '(^|[[:space:]])_?napi_register_module_v1$'; then
      echo "::error::$addon does not export napi_register_module_v1"
      exit 1
    fi
    if [ "$load_in_node" = "true" ]; then
      if [ "$expect_pq" = "true" ]; then
        load_enabled_addon "$addon"
      else
        node "$pq_helper" "$addon"
      fi
    fi
    ;;

  *)
    echo "unknown mode: $mode" >&2
    exit 2
    ;;
esac
