#!/usr/bin/env bash
# Verify ELF (Linux manylinux) or Mach-O (macOS) linkage, symbol floors, and
# native addon loadability for `@bittensor/sdk` native `.node` binaries.
#
# Usage:
#   verify-ts-native.sh elf   ADDON MAX_GLIBC MAX_GLIBCXX MAX_CXXABI [EXPECT_PQ(true|false)] [CAPABILITY_HELPER] [LOAD_IN_NODE(true|false)]
#   verify-ts-native.sh macho ADDON EXPECTED_ARCH MAX_MINOS EXPECT_PQ(true|false) [CAPABILITY_HELPER] [LOAD_IN_NODE(true|false)]

set -euo pipefail

mode="${1:?mode (elf|macho) required}"
addon="${2:?addon path required}"

# L5 + L24: strict dotted-version comparator using packaging.version.Version when installed
# (falling back to numeric tuple zip_longest(fillvalue=0) so 11.0.0 == 11.0).
check_version_floor() {
  python3 - "$@" <<'PY'
import itertools, re, sys

VER_RE = re.compile(r"^[0-9]+(?:\.[0-9]+)*$")
try:
    from packaging.version import Version as _PkgVersion
except ImportError:
    _PkgVersion = None

def parse_ver(v: str):
    if not VER_RE.fullmatch(v):
        raise SystemExit(f"::error::invalid dotted version: {v!r}")
    return _PkgVersion(v) if _PkgVersion is not None else tuple(int(x) for x in v.split("."))

def ver_le(a: str, b: str) -> bool:
    pa, pb = parse_ver(a), parse_ver(b)
    if _PkgVersion is not None:
        return pa <= pb
    for x, y in itertools.zip_longest(pa, pb, fillvalue=0):
        if x != y:
            return x < y
    return True

kind = sys.argv[1]
if kind == "le":
    raise SystemExit(0 if ver_le(sys.argv[2], sys.argv[3]) else 1)
if kind == "max-in-file":
    label, prefix, limit, required, path, addon = sys.argv[2:8]
    vers = re.findall(re.escape(prefix) + r"([0-9]+(?:\.[0-9]+)+)", open(path, encoding="utf-8", errors="ignore").read())
    max_seen = ""
    for v in vers:
        if not max_seen or not ver_le(v, max_seen):
            max_seen = v
    print(f"Max {label} symbol version in {addon}: {max_seen or 'none'} (limit: {limit})")
    if required == "true" and not max_seen:
        print(f"::error::no {prefix}* symbol versions found in objdump -T output for {addon}")
        raise SystemExit(1)
    if max_seen and not ver_le(max_seen, limit):
        print(f"::error::{addon} requires {prefix}{max_seen}, exceeding floor {prefix}{limit}")
        raise SystemExit(1)
    raise SystemExit(0)
raise SystemExit(2)
PY
}

ls -lh "$addon"

case "$mode" in
  elf)
    max_glibc="${3:?MAX_GLIBC required}"
    max_glibcxx="${4:?MAX_GLIBCXX required}"
    max_cxxabi="${5:?MAX_CXXABI required}"
    expect_pq="${6:-true}"
    cap_helper="${7:-sdk/bittensor-ts/scripts/check-pq-prover-disabled.cjs}"
    load_in_node="${8:-true}"
    file "$addon"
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
    # L18: capture command outputs before grepping so `grep -q` closing stdin early
    # never triggers SIGPIPE (exit 141) under `set -o pipefail`.
    file_out=$(file "$addon")
    grep -q "Mach-O" <<<"$file_out" || { echo "::error::$addon is not a Mach-O binary: $file_out"; exit 1; }
    lipo -info "$addon"
    archs_out=$(lipo -archs "$addon")
    grep -qx "$expected_arch" <<<"$archs_out" || { echo "::error::unexpected Mach-O architecture '$archs_out' (expected $expected_arch)"; exit 1; }
    otool_L_out=$(otool -L "$addon")
    printf '%s\n' "$otool_L_out"
    install_name=$(otool -D "$addon" | sed -n '2p' | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    while IFS= read -r dylib; do
      [ -n "$dylib" ] || continue
      [ -n "$install_name" ] && [ "$dylib" = "$install_name" ] && continue
      case "$dylib" in
        /usr/lib/*|/System/Library/Frameworks/*) ;;
        *) echo "::error::unexpected Mach-O dylib linkage '$dylib' in $addon (outside macOS system allowlist)"; exit 1 ;;
      esac
    done < <(tail -n +2 <<<"$otool_L_out" | awk '{print $1}')
    # L13: capture otool -l into a variable before awk so early `exit` never triggers SIGPIPE under pipefail.
    otool_l_out=$(otool -l "$addon")
    minos=$(awk '
      /cmd LC_BUILD_VERSION/ { in_bv=1; next }
      /cmd LC_VERSION_MIN_MACOSX/ { in_min=1; next }
      /cmd LC_/ { in_bv=0; in_min=0 }
      in_bv && $1 == "minos" { print $2; exit }
      in_min && $1 == "version" { print $2; exit }
    ' <<<"$otool_l_out")
    echo "Mach-O minimum macOS version (minos) for $addon: ${minos:-none} (limit: $max_minos)"
    [ -n "$minos" ] || { echo "::error::could not parse Mach-O LC_BUILD_VERSION minos from $addon"; exit 1; }
    if ! check_version_floor le "$minos" "$max_minos"; then
      echo "::error::$addon requires macOS $minos, exceeding deployment target $max_minos"
      exit 1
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
