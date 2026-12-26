#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

# Links for the bare-metal targets. The kernel is linked twice: the second time with a
# list of the functions in the first result, so that a panic can print names. The list
# comes behind the code and does not move it.
set -euo pipefail

tools="$(dirname "$(rustc --print target-libdir)")/bin"

output=""
previous=""
for arg in "$@"; do
    if [[ "$previous" == "-o" ]]; then
        output="$arg"
    fi
    previous="$arg"
done

"$tools/rust-lld" "$@"

if [[ -z "$output" ]] || ! "$tools/llvm-nm" "$output" | grep ' __symbols_start$' >/dev/null; then
    exit 0
fi

# One line for each function: its address and its name, in the order of the addresses.
# Assembly files and the linker script leave labels that are no functions.
list_functions() {
    "$tools/llvm-nm" --demangle --defined-only --numeric-sort "$1" | awk '
        $2 ~ /^[tTwW]$/ && $3 !~ /^(\.L|\$|__)/ && $1 != last {
            last = $1
            $2 = ""
            sub("  ", " ")
            sub(/ \(\.llvm\.[0-9]+\)$/, "")
            print (length($0) > 217 ? substr($0, 1, 214) "..." : $0)
        }'
}

# The linker makes names out of this path, which should not depend on the computer.
symbols="${output#"$PWD"/}.symbols"
trap 'rm -f "$symbols"' EXIT
list_functions "$output" >"$symbols"
"$tools/rust-lld" "$@" --format=binary "$symbols" --format=default

if ! cmp -s "$symbols" <(list_functions "$output"); then
    echo "error: the list of functions moved the code it describes" >&2
    exit 1
fi
