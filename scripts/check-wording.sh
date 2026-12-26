#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

# Build the forbidden word at runtime so this script never contains it.
forbidden="$(printf '\x6d\x69\x6c\x65\x73\x74\x6f\x6e\x65')"

# Build local-detail patterns at runtime so this script never contains them.
home_marker="$(printf '\x2f\x68\x6f\x6d\x65\x2f')"
users_marker="$(printf '\x2f\x55\x73\x65\x72\x73\x2f')"
tilde_marker="$(printf '\x7e\x2f')"
user_name="$(id -un)"

local_args=(-e "$home_marker" -e "$users_marker" -e "$tilde_marker")
# The name of the administrator is an ordinary word in the sources.
if [[ -n "$user_name" && "$user_name" != root ]]; then
    local_args+=(-e "$user_name")
fi

violations=0

while IFS= read -r -d '' file; do
    [[ -f "$repo_root/$file" ]] || continue
    while IFS= read -r line; do
        [[ -n "$line" ]] || continue
        echo "$file:$line" >&2
        violations=$((violations + 1))
    done < <(grep -nIi -- "$forbidden" "$repo_root/$file" || true)
    while IFS= read -r line; do
        [[ -n "$line" ]] || continue
        echo "$file:$line" >&2
        violations=$((violations + 1))
    done < <(grep -nIF "${local_args[@]}" -- "$repo_root/$file" || true)
done < <(cd "$repo_root" && git ls-files -z --cached --others --exclude-standard)

if [[ "$violations" -ne 0 ]]; then
    echo "error: forbidden wording or local details found in tracked files" >&2
    exit 1
fi

echo "wording check passed"
