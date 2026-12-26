#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Runs every check that needs no QEMU, as CI does. See docs/testing.md.

set -euo pipefail
cd "$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

run() {
    echo "== $*"
    "$@"
}

run cargo fmt --all --check
run scripts/check-unsafe.sh
run scripts/check-quirks.sh
run scripts/check-idl.sh
run scripts/check-wording.sh
run cargo test --quiet --workspace --exclude spellx-kernel
run cargo clippy --quiet --workspace --all-targets --exclude spellx-kernel \
    --features framework/test-support

# The kernel has no tests for the host, and the compiler sees only the code of one board.
for toml in devices/*/device.toml; do
    board="$(basename "$(dirname "$toml")")"
    case "$(sed -n 's/^architecture = "\(.*\)"/\1/p' "$toml")" in
        aarch64) target=aarch64-unknown-none ;;
        riscv64) target=riscv64gc-unknown-none-elf ;;
        *)
            echo "error: $toml names no known architecture" >&2
            exit 1
            ;;
    esac
    run cargo clippy --quiet --workspace --lib --bins --exclude bootimg --exclude idl \
        --target "$target" --features "spellx-kernel/$board"
done
echo "all checks passed"
