#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
manifest="$repo_root/Cargo.toml"

driver_files=()
while IFS= read -r -d '' file; do
    driver_files+=("$file")
done < <(find "$repo_root/drivers" -mindepth 3 -maxdepth 3 -type f -name driver.toml -print0 | sort -z)

if [[ "${#driver_files[@]}" -eq 0 ]]; then
    echo "error: no driver.toml files found under $repo_root/drivers" >&2
    exit 1
fi

declare -A crate_tests=()
crate_order=()

metadata="$(python3 - "${driver_files[@]}" <<'PY'
import pathlib
import sys
import tomllib

for path_arg in sys.argv[1:]:
    path = pathlib.Path(path_arg)
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as error:
        sys.exit(f"error: {path}: invalid TOML: {error}")

    name = data.get("name")
    if not isinstance(name, str) or not name:
        sys.exit(f"error: {path}: missing driver name")

    quirks = data.get("quirks", [])
    if not isinstance(quirks, list):
        sys.exit(f"error: {path}: quirks must be an array of tables")

    for quirk in quirks:
        if not isinstance(quirk, dict):
            sys.exit(f"error: {path}: invalid quirks entry")
        test_name = quirk.get("test")
        if not isinstance(test_name, str) or not test_name:
            sys.exit(f"error: {path}: quirk missing test name")
        print(f"{name}\t{test_name}")
PY
)"

while IFS=$'\t' read -r crate test_name; do
    [[ -n "$crate" ]] || continue
    if [[ -z "${crate_tests[$crate]+present}" ]]; then
        crate_order+=("$crate")
        crate_tests[$crate]="$test_name"
    else
        crate_tests[$crate]+=$'\n'"$test_name"
    fi
done <<<"$metadata"

checked=0

for crate in "${crate_order[@]}"; do
    list_output="$(cargo --config "$repo_root/.cargo/config.toml" test --manifest-path "$manifest" -p "$crate" -- --list)"
    while IFS= read -r test_name; do
        [[ -n "$test_name" ]] || continue
        if ! grep -qxF -- "$test_name: test" <<<"$list_output"; then
            echo "error: driver '$crate' declares quirk test '$test_name' but it is not listed by cargo test -- --list" >&2
            exit 1
        fi
        echo "checked quirk test $crate::$test_name"
        checked=$((checked + 1))
    done <<<"${crate_tests[$crate]}"
done

echo "quirks check passed ($checked quirks checked)"
