#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

if [[ $# -eq 0 ]]; then
    echo "error: rustc-wrapper.sh requires the rustc executable as its first argument" >&2
    exit 2
fi

rustc="$1"
shift

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(git -C "$script_dir" rev-parse --show-toplevel 2>/dev/null || true)"

# Version and query invocations do not compile anything; leave them untouched.
query=false
for arg in "$@"; do
    case "$arg" in
        -V|-vV|--version|--print|--print=*|--explain)
            query=true
            ;;
    esac
done

if [[ "$query" == true || -z "$repo_root" ]]; then
    exec "$rustc" "$@"
fi

# Append the flags so the first argument stays in place for wrappers such as
# clippy-driver, which expect the real rustc path as their own first argument.
remap=("--remap-path-prefix=$repo_root=.")
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    target_dir="$CARGO_TARGET_DIR"
    if [[ "$target_dir" != /* ]]; then
        target_dir="$repo_root/$target_dir"
    fi
    remap+=("--remap-path-prefix=$target_dir=target")
fi
sysroot="$("$rustc" --print sysroot 2>/dev/null || true)"
if [[ -n "$sysroot" ]]; then
    remap+=("--remap-path-prefix=$sysroot=/rustc")
fi
exec "$rustc" "$@" "${remap[@]}"
