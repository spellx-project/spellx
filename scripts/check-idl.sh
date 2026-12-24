#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

# Check that the generated interface code matches the .idl files.
set -euo pipefail

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
cd "$repo_root"

fresh="$(mktemp)"
trap 'rm -f "$fresh"' EXIT

cargo run -q -p idl -- generate --output "$fresh" idl/display.idl idl/input.idl idl/shell.idl

if ! diff -u idl/generated/spellx_ipc.rs "$fresh"; then
    echo "error: idl/generated/spellx_ipc.rs is out of date; see idl/README.md" >&2
    exit 1
fi
echo "idl check passed"
