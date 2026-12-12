#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf '%s\n' \
        'Usage: scripts/build-cross.sh [--offline] [--out-dir DIR] [--targets LIST] [--check-msvc]' \
        'Build qiao in release mode and write the selected binaries and SHA256SUMS.txt.' \
        '' \
        '  --offline       Use only cached Cargo dependencies.' \
        '  --out-dir DIR   Output directory (default: ${CARGO_TARGET_DIR:-<repo>/target}/dist).' \
        '  --targets LIST  Comma-separated targets (default: all three listed below).' \
        '                  x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu,' \
        '                  x86_64-pc-windows-gnu' \
        '  --check-msvc    Also type-check qiao for x86_64-pc-windows-msvc.' \
        '  --help          Show this help.'
}

fail() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
target_dir=${CARGO_TARGET_DIR:-$repo_root/target}
[[ $target_dir == /* ]] || target_dir="$PWD/$target_dir"
out_dir="$target_dir/dist"
targets_csv=x86_64-unknown-linux-gnu,aarch64-unknown-linux-gnu,x86_64-pc-windows-gnu
cargo_args=(--locked --package qiao --bin qiao)
check_msvc=false
while (($#)); do
    case "$1" in
        --offline) cargo_args+=(--offline) ;;
        --out-dir|--targets)
            [[ $# -ge 2 && -n $2 && $2 != -* ]] || fail "$1 requires a value"
            if [[ $1 == --targets ]]; then
                targets_csv=$2
            else
                out_dir=$2
            fi
            shift
            ;;
        --check-msvc) check_msvc=true ;;
        --help|-h) usage; exit 0 ;;
        *) fail "Unknown option $1 (see --help)" ;;
    esac
    shift
done
[[ $out_dir == /* ]] || out_dir="$PWD/$out_dir"

case "$targets_csv" in
    ,*|*,|*,,*|*$'\n'*) fail "Empty or invalid target in $targets_csv" ;;
esac
IFS=, read -r -a targets < <(printf '%s\n' "$targets_csv")
seen_targets=,
for target in "${targets[@]}"; do
    case "$target" in
        x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|x86_64-pc-windows-gnu) ;;
        *) fail "Unsupported target $target (see --help)" ;;
    esac
    [[ $seen_targets != *",$target,"* ]] || fail "Duplicate target $target"
    seen_targets+="$target,"
done

if command -v sha256sum >/dev/null; then
    checksum=(sha256sum)
elif command -v shasum >/dev/null; then
    checksum=(shasum -a 256)
else
    fail "Install sha256sum or shasum to verify the distribution"
fi

export CARGO_TARGET_DIR="$target_dir"
mkdir -p "$target_dir/.zig-cache"
cache=$(cd "$target_dir/.zig-cache" && pwd -P)

cache_dir() {
    local requested=$1 fallback=$2 resolved
    if [[ -n $requested && -d $requested && -w $requested ]]; then
        resolved=$(cd -P -- "$requested" && pwd -P) || return 1
        if [[ $resolved == "$cache/"* ]]; then
            printf '%s\n' "$resolved"
            return
        fi
    fi
    mkdir -p "$cache/$fallback" || return 1
    resolved=$(cd -P -- "$cache/$fallback" && pwd -P) || return 1
    [[ $resolved == "$cache/"* && -w $resolved ]] || fail "Expected a writable directory under $cache for $fallback"
    printf '%s\n' "$resolved"
}

CARGO_ZIGBUILD_CACHE_DIR=$(cache_dir "${CARGO_ZIGBUILD_CACHE_DIR:-}" cargo-zigbuild)
ZIG_GLOBAL_CACHE_DIR=$(cache_dir "${ZIG_GLOBAL_CACHE_DIR:-}" global)
ZIG_LOCAL_CACHE_DIR=$(cache_dir "${ZIG_LOCAL_CACHE_DIR:-}" local)
TMPDIR=$(cache_dir "${TMPDIR:-}" tmp)
export CARGO_ZIGBUILD_CACHE_DIR ZIG_GLOBAL_CACHE_DIR ZIG_LOCAL_CACHE_DIR TMPDIR
cd "$repo_root"

files=()
for target in "${targets[@]}"; do
    build_target=$target
    binary=qiao
    build=(cargo zigbuild "${cargo_args[@]}" --release)
    case "$target" in
        *-linux-gnu) build_target="$target.2.28" ;;
        *-windows-gnu)
            binary=qiao.exe
            # Store a content hash in the PE timestamp so identical relinks match.
            flag=-Clink-arg=-Wl,/Brepro
            if [[ ${CARGO_ENCODED_RUSTFLAGS+x} ]]; then
                build=(env "CARGO_ENCODED_RUSTFLAGS=${CARGO_ENCODED_RUSTFLAGS:+$CARGO_ENCODED_RUSTFLAGS$'\x1f'}$flag" "${build[@]}")
            elif [[ ${RUSTFLAGS+x} ]]; then
                build=(env "RUSTFLAGS=${RUSTFLAGS:+$RUSTFLAGS }$flag" "${build[@]}")
            else
                build+=(--config "target.$target.rustflags=['$flag']")
            fi
            ;;
    esac
    "${build[@]}" --target "$build_target"
    path="$target_dir/$target/release/$binary"
    format=$(LC_ALL=C file -b "$path")
    case "$target:$format" in
        x86_64-unknown-linux-gnu:ELF\ 64-bit*executable*x86-64*|\
        aarch64-unknown-linux-gnu:ELF\ 64-bit*executable*aarch64*) ;;
        x86_64-pc-windows-gnu:PE32+\ executable*x86-64*)
            [[ $format == *"MS Windows"* ]] || fail "$path has unexpected format: $format"
            ;;
        *) fail "$path has unexpected format: $format" ;;
    esac
    printf '%s: %s\n' "$target/$binary" "$format"
    files+=("$target/$binary")
done

if "$check_msvc"; then
    cargo check "${cargo_args[@]}" --target x86_64-pc-windows-msvc
fi

mkdir -p "$out_dir"
cd "$out_dir"
for path in "${files[@]}"; do
    target=${path%%/*}
    mkdir -p "$target"
    install -m 755 "$target_dir/$target/release/${path#*/}" "$path"
done
manifest=$(mktemp .SHA256SUMS.txt.XXXXXX)
trap 'rm -f "$manifest"' EXIT
"${checksum[@]}" "${files[@]}" > "$manifest"
"${checksum[@]}" -c "$manifest"
chmod 644 "$manifest"
mv -f "$manifest" SHA256SUMS.txt
printf 'Wrote %s/SHA256SUMS.txt\n' "$out_dir"
