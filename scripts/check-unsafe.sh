#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
allowlist_file="$repo_root/ci/unsafe-allowlist"

if [[ ! -f "$allowlist_file" ]]; then
    echo "error: allowlist file not found at $allowlist_file" >&2
    exit 1
fi

allowlist=()
while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%%#*}"
    line="$(printf '%s' "$line" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    if [[ -n "$line" ]]; then
        allowlist+=("$line")
    fi
done < "$allowlist_file"

is_allowed() {
    local path="$1"
    local prefix
    for prefix in "${allowlist[@]}"; do
        if [[ "$path" == "$prefix/"* ]]; then
            return 0
        fi
    done
    return 1
}

violations=0

while IFS= read -r file; do
    [[ -n "$file" ]] || continue
    if is_allowed "$file"; then
        continue
    fi
    while IFS= read -r match; do
        [[ -n "$match" ]] || continue
        echo "$file:$match" >&2
        violations=1
    done < <(grep -nE '\bunsafe\b|allow\([[:space:]]*unsafe_code[[:space:]]*\)' "$repo_root/$file" || true)
done < <(cd "$repo_root" && git ls-files --cached --others --exclude-standard -- '*.rs')

while IFS= read -r file; do
    [[ -n "$file" ]] || continue
    if [[ "$file" != "Cargo.toml" && "$file" != */Cargo.toml ]]; then
        continue
    fi
    if is_allowed "$file"; then
        continue
    fi
    while IFS= read -r match; do
        [[ -n "$match" ]] || continue
        echo "$file:$match" >&2
        violations=1
    done < <(grep -nE 'unsafe_code[[:space:]]*=[[:space:]]*"allow"' "$repo_root/$file" || true)
done < <(cd "$repo_root" && git ls-files --cached --others --exclude-standard)

if [[ "$violations" -ne 0 ]]; then
    echo "error: unsafe code or unsafe_code allow attributes found outside allowed directories (see ci/unsafe-allowlist)" >&2
    exit 1
fi

echo "unsafe check passed"
