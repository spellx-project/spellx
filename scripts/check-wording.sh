#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Build the forbidden word at runtime so this script never contains it.
forbidden="$(printf '\x6d\x69\x6c\x65\x73\x74\x6f\x6e\x65')"

violations=0

while IFS= read -r -d '' file; do
    [[ -f "$repo_root/$file" ]] || continue
    while IFS= read -r line; do
        [[ -n "$line" ]] || continue
        echo "$file:$line" >&2
        violations=$((violations + 1))
    done < <(grep -nIi -- "$forbidden" "$repo_root/$file" || true)
done < <(cd "$repo_root" && git ls-files -z --cached --others --exclude-standard)

if [[ "$violations" -ne 0 ]]; then
    echo "error: forbidden wording found in tracked files" >&2
    exit 1
fi

echo "wording check passed"
