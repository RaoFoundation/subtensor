#!/usr/bin/env bash
# Verify ELF (Linux manylinux) or Mach-O (macOS) linkage, symbol floors, and
# native addon loadability for `@bittensor/sdk` native `.node` binaries.
#
# Usage:
#   verify-ts-native.sh elf   ADDON EXPECTED_MACHINE MAX_GLIBC MAX_GLIBCXX MAX_CXXABI [EXPECT_PQ(true|false)] [CAPABILITY_HELPER] [LOAD_IN_NODE(true|false)]
#   verify-ts-native.sh macho ADDON EXPECTED_ARCH MAX_MINOS EXPECT_PQ(true|false) [CAPABILITY_HELPER] [LOAD_IN_NODE(true|false)]

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
mode="${1:?mode (elf|macho) required}"
addon="${2:?addon path required}"

# L14: delegate dotted-version & ELF symbol-floor checks to shared release_archive.py.
check_version_floor() {
  local kind="${1:?kind required}"
  shift
  case "$kind" in
    le) python3 "$script_dir/release_archive.py" compare-dotted "$@" ;;
    max-in-file) python3 "$script_dir/release_archive.py" max-symbol-version "$@" ;;
    *) echo "unknown check_version_floor kind: $kind" >&2; return 2 ;;
  esac
}

ls -lh "$addon"

case "$mode" in
  elf)
    expected_machine="${3:?EXPECTED_MACHINE required}"
    max_glibc="${4:?MAX_GLIBC required}"
    max_glibcxx="${5:?MAX_GLIBCXX required}"
    max_cxxabi="${6:?MAX_CXXABI required}"
    expect_pq="${7:-true}"
    cap_helper="${8:-sdk/bittensor-ts/scripts/check-pq-prover-disabled.cjs}"
    load_in_node="${9:-true}"
    # L-3 + L-6: use `file -b` (brief, omits filename) so path substrings never spoof ELF.
    file_out=$(file -b "$addon")
    printf '%s\n' "$file_out"
    grep -q "ELF" <<<"$file_out" || { echo "::error::$addon is not an ELF binary: $file_out"; exit 1; }
    hdr_out=$(readelf -h "$addon")
    elf_machine=$(sed -nE 's/^[[:space:]]*Machine:[[:space:]]*(.+[^[:space:]])[[:space:]]*$/\1/p' <<<"$hdr_out" | head -n 1)
    if [ "$elf_machine" != "$expected_machine" ]; then
      echo "::error::unexpected ELF Machine '$elf_machine' in $addon (expected $expected_machine)"
      exit 1
    fi
    ldd "$addon"

    dyn_out=$(readelf -d "$addon")
    # L7: reject embedded DT_RPATH / DT_RUNPATH so published Linux addons never load libraries from build-host paths.
    if grep -qE '\((RPATH|RUNPATH)\)' <<<"$dyn_out"; then
      echo "::error::$addon contains disallowed ELF DT_RPATH/DT_RUNPATH entries"
      grep -E '\((RPATH|RUNPATH)\)' <<<"$dyn_out" >&2 || true
      exit 1
    fi
    needed_libs=$(sed -nE 's/.*\(NEEDED\).*\[([^]]+)\].*/\1/p' <<<"$dyn_out")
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
    if ! awk '$NF == "napi_register_module_v1" && !/\*UND\*/ { found=1 } END { exit(found ? 0 : 1) }' "$dynsym"; then
      echo "::error::$addon does not export napi_register_module_v1"
      exit 1
    fi
    if grep -q 'GLIBC_PRIVATE' "$dynsym"; then
      echo "::error::$addon references private glibc symbols (GLIBC_PRIVATE)"
      exit 1
    fi
    check_version_floor max-in-file "GLIBC" "GLIBC_" "$max_glibc" "true" "$dynsym" "$addon"
    check_version_floor max-in-file "GLIBCXX" "GLIBCXX_" "$max_glibcxx" "false" "$dynsym" "$addon"
    check_version_floor max-in-file "CXXABI" "CXXABI_" "$max_cxxabi" "false" "$dynsym" "$addon"
    if [ "$load_in_node" = "true" ]; then
      node "$cap_helper" "$addon" "$expect_pq"
    fi
    ;;

  macho)
    expected_arch="${3:?EXPECTED_ARCH required}"
    max_minos="${4:?MAX_MINOS required}"
    expect_pq="${5:-true}"
    cap_helper="${6:-sdk/bittensor-ts/scripts/check-pq-prover-disabled.cjs}"
    load_in_node="${7:-true}"
    # L18 + L-6: use `file -b` (brief, omits filename) so path substrings never spoof Mach-O.
    file_out=$(file -b "$addon")
    grep -q "Mach-O" <<<"$file_out" || { echo "::error::$addon is not a Mach-O binary: $file_out"; exit 1; }
    lipo -info "$addon"
    archs_out=$(lipo -archs "$addon")
    grep -qx "$expected_arch" <<<"$archs_out" || { echo "::error::unexpected Mach-O architecture '$archs_out' (expected $expected_arch)"; exit 1; }
    otool_L_out=$(otool -L "$addon")
    printf '%s\n' "$otool_L_out"
    install_name=$(otool -D "$addon" | sed -n '2p' | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    saw_libsystem=false
    while IFS= read -r dylib; do
      [ -n "$dylib" ] || continue
      [ -n "$install_name" ] && [ "$dylib" = "$install_name" ] && continue
      case "$dylib" in
        /usr/lib/libSystem.B.dylib) saw_libsystem=true ;;
        /usr/lib/*|/System/Library/Frameworks/*) ;;
        *) echo "::error::unexpected Mach-O dylib linkage '$dylib' in $addon (outside macOS system allowlist)"; exit 1 ;;
      esac
    done < <(tail -n +2 <<<"$otool_L_out" | awk '{print $1}')
    # L-6: require at least /usr/lib/libSystem.B.dylib (mirroring Linux libc.so.6 check).
    [ "$saw_libsystem" = "true" ] || { echo "::error::expected /usr/lib/libSystem.B.dylib in Mach-O dylib linkage of $addon"; exit 1; }
    # L13: capture otool -l into a variable before awk so early `exit` never triggers SIGPIPE under pipefail.
    otool_l_out=$(otool -l "$addon")
    # M16: reject embedded Mach-O LC_RPATH load commands (mirroring Linux ELF DT_RPATH/DT_RUNPATH check).
    if grep -qE '^[[:space:]]*cmd[[:space:]]+LC_RPATH([[:space:]]|$)' <<<"$otool_l_out"; then
      echo "::error::$addon contains disallowed Mach-O LC_RPATH load commands"
      grep -E -A2 'cmd[[:space:]]+LC_RPATH' <<<"$otool_l_out" >&2 || true
      exit 1
    fi
    minos=$(awk '
      /cmd LC_BUILD_VERSION/ { in_bv=1; next }
      /cmd LC_VERSION_MIN_MACOSX/ { in_min=1; next }
      /cmd LC_/ { in_bv=0; in_min=0 }
      in_bv && $1 == "minos" { print $2; exit }
      in_min && $1 == "version" { print $2; exit }
    ' <<<"$otool_l_out")
    echo "Mach-O minimum macOS version (minos) for $addon: ${minos:-none} (limit: $max_minos)"
    [ -n "$minos" ] || { echo "::error::could not parse Mach-O LC_BUILD_VERSION minos from $addon"; exit 1; }
    cmp_rc=0
    check_version_floor le "$minos" "$max_minos" || cmp_rc=$?
    if [ "$cmp_rc" -eq 1 ]; then
      echo "::error::$addon requires macOS $minos, exceeding deployment target $max_minos"
      exit 1
    elif [ "$cmp_rc" -ne 0 ]; then
      echo "::error::version comparator failed (exit $cmp_rc) while verifying Mach-O minos '$minos' against '$max_minos'"
      exit "$cmp_rc"
    fi
    nm_out=$(nm -gU "$addon")
    if ! grep -qE '(^|[[:space:]])_?napi_register_module_v1$' <<<"$nm_out"; then
      echo "::error::$addon does not export napi_register_module_v1"
      exit 1
    fi
    if [ "$load_in_node" = "true" ]; then
      node "$cap_helper" "$addon" "$expect_pq"
    fi
    ;;

  *)
    echo "unknown mode: $mode" >&2
    exit 2
    ;;
esac
