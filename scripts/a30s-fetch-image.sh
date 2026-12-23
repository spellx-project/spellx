#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

usage() {
    cat <<'EOF'
usage: scripts/a30s-fetch-image.sh [options]

Download the a30s-boot-artifacts artifact from a successful CI workflow run on
main for the commit being tested, verify every sidecar and CI marker, and
install the requested images into the output directory. This script never
creates or modifies CI markers itself.

A run is accepted only when the workflow is CI, the event is push, the head
branch is main, the conclusion is success and the run head SHA matches the
requested commit.

Options:
  --commit SHA         commit to fetch images for (default: git rev-parse HEAD)
  --run-id ID          specific CI run id to use; it is verified before download
  --output DIR         install directory (default: target/a30s)
  --name NAME          boot|boot-selftest|boot-probe|all (default: all)
  -h, --help           show this help

Installed files per image: <image>, <image>.sha256, <image>.ci and a generated
<image>.fetched provenance sidecar. The .ci marker records the CI result; the
.fetched sidecar records where the fetch script obtained and verified the image.
EOF
}

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
artifact_name="a30s-boot-artifacts"
commit=""
run_id=""
output="$repo_root/target/a30s"
name="all"

need_value() {
    if [[ $# -lt 2 ]]; then
        echo "error: $1 requires a value" >&2
        exit 2
    fi
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        --commit)
            need_value "$@"
            commit="$2"
            shift 2
            ;;
        --commit=*)
            commit="${1#*=}"
            shift
            ;;
        --run-id)
            need_value "$@"
            run_id="$2"
            shift 2
            ;;
        --run-id=*)
            run_id="${1#*=}"
            shift
            ;;
        --output)
            need_value "$@"
            output="$2"
            shift 2
            ;;
        --output=*)
            output="${1#*=}"
            shift
            ;;
        --name)
            need_value "$@"
            name="$2"
            shift 2
            ;;
        --name=*)
            name="${1#*=}"
            shift
            ;;
        --*)
            echo "error: unknown option '$1'" >&2
            exit 2
            ;;
        -*)
            echo "error: unknown option '$1'" >&2
            exit 2
            ;;
        *)
            echo "error: unexpected argument '$1'" >&2
            exit 2
            ;;
    esac
done

case "$name" in
    boot)
        images=("boot.img")
        ;;
    boot-selftest)
        images=("boot-selftest.img")
        ;;
    boot-probe)
        images=("boot-probe.img")
        ;;
    all)
        images=("boot.img" "boot-selftest.img" "boot-probe.img")
        ;;
    *)
        echo "error: --name must be boot, boot-selftest, boot-probe or all" >&2
        exit 2
        ;;
esac

if [[ -z "$commit" ]]; then
    if ! command -v git >/dev/null 2>&1; then
        echo "error: git not found; pass --commit SHA" >&2
        exit 1
    fi
    if ! commit="$(git -C "$repo_root" rev-parse HEAD 2>/dev/null)"; then
        echo "error: could not resolve current HEAD; pass --commit SHA" >&2
        exit 1
    fi
fi

if [[ ! "$commit" =~ ^[0-9a-fA-F]{7,64}$ ]]; then
    echo "error: --commit must be 7 to 64 hex characters" >&2
    exit 2
fi

# Expand a locally known abbreviated commit so the GitHub API filter and the
# comparison against the run head SHA use the full object id.
if command -v git >/dev/null 2>&1; then
    resolved_commit="$(git -C "$repo_root" rev-parse --verify "${commit}^{commit}" 2>/dev/null || true)"
    if [[ -n "$resolved_commit" ]]; then
        commit="$resolved_commit"
    fi
fi

if ! command -v gh >/dev/null 2>&1; then
    echo "error: gh CLI not found; install GitHub CLI to fetch CI artifacts" >&2
    exit 1
fi
if ! gh auth status >/dev/null 2>&1; then
    echo "error: gh is not authenticated; run 'gh auth login' first" >&2
    exit 1
fi

gh_cmd() {
    (cd "$repo_root" && gh "$@")
}

commit_matches() {
    local requested="${1,,}"
    local actual="${2,,}"
    [[ "$actual" == "$requested" ]] && return 0
    (( ${#requested} >= 7 && ${#requested} < ${#actual} )) && [[ "$actual" == "$requested"* ]]
}

validate_run_fields() {
    local workflow="$1"
    local event="$2"
    local branch="$3"
    local conclusion="$4"
    local head_sha="$5"
    if [[ "$workflow" != "CI" ]]; then
        echo "error: run workflow is '$workflow', expected 'CI'" >&2
        return 1
    fi
    if [[ "$event" != "push" ]]; then
        echo "error: run event is '$event', expected 'push'" >&2
        return 1
    fi
    if [[ "$branch" != "main" ]]; then
        echo "error: run head branch is '$branch', expected 'main'" >&2
        return 1
    fi
    if [[ "$conclusion" != "success" ]]; then
        echo "error: run conclusion is '$conclusion', expected 'success'" >&2
        return 1
    fi
    if [[ -z "$head_sha" ]]; then
        echo "error: run has no head SHA" >&2
        return 1
    fi
    if ! commit_matches "$commit" "$head_sha"; then
        echo "error: run head SHA '$head_sha' does not match commit '$commit'" >&2
        return 1
    fi
    return 0
}

fields="databaseId,workflowName,event,headBranch,conclusion,headSha"
jq_fields='[.databaseId, .workflowName, .event, .headBranch, .conclusion, .headSha] | @tsv'

if [[ -n "$run_id" ]]; then
    if ! run_line="$(gh_cmd run view "$run_id" --json "$fields" --jq "$jq_fields" 2>&1)"; then
        echo "error: could not read CI run $run_id: $run_line" >&2
        exit 1
    fi
    IFS=$'\t' read -r selected_id selected_workflow selected_event selected_branch selected_conclusion selected_sha <<< "$run_line"
    if [[ -z "${selected_id:-}" || -z "${selected_sha:-}" ]]; then
        echo "error: CI run $run_id returned incomplete metadata" >&2
        exit 1
    fi
    if ! validate_run_fields "$selected_workflow" "$selected_event" "$selected_branch" "$selected_conclusion" "$selected_sha"; then
        echo "error: refusing CI run $run_id" >&2
        exit 1
    fi
else
    if ! run_list="$(gh_cmd run list --workflow CI --event push --branch main --commit "$commit" --status success --limit 20 --json "$fields" --jq ".[] | $jq_fields" 2>&1)"; then
        echo "error: could not list CI runs: $run_list" >&2
        exit 1
    fi
    selected_id=""
    selected_sha=""
    while IFS= read -r run_line; do
        [[ -n "$run_line" ]] || continue
        IFS=$'\t' read -r candidate_id candidate_workflow candidate_event candidate_branch candidate_conclusion candidate_sha <<< "$run_line"
        if validate_run_fields "$candidate_workflow" "$candidate_event" "$candidate_branch" "$candidate_conclusion" "$candidate_sha" 2>/dev/null; then
            selected_id="$candidate_id"
            selected_sha="$candidate_sha"
            break
        fi
    done <<< "$run_list"
    if [[ -z "$selected_id" || -z "$selected_sha" ]]; then
        echo "error: no successful CI workflow run on main found for commit $commit" >&2
        exit 1
    fi
fi

if [[ ! "$selected_id" =~ ^[0-9]+$ ]]; then
    echo "error: CI run id '$selected_id' is not numeric" >&2
    exit 1
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "error: cargo not found; install the pinned Rust toolchain" >&2
    exit 1
fi
cargo --config "$repo_root/.cargo/config.toml" build --quiet --manifest-path "$repo_root/Cargo.toml" --package bootimg
tool="${CARGO_TARGET_DIR:-$repo_root/target}/debug/bootimg"
if [[ ! -x "$tool" ]]; then
    echo "error: bootimg tool not found at $tool after cargo build" >&2
    exit 1
fi

mkdir -p "$output"
tmpdir="$(mktemp -d "${output}/.a30s-fetch.XXXXXX")"
cleanup() {
    if [[ -n "${tmpdir:-}" && -d "$tmpdir" ]]; then
        rm -rf "$tmpdir"
    fi
}
trap cleanup EXIT

artifact_dir="$tmpdir/artifact"
mkdir -p "$artifact_dir"
if ! gh_cmd run download "$selected_id" --name "$artifact_name" --dir "$artifact_dir" >"$tmpdir/download.out" 2>"$tmpdir/download.err"; then
    echo "error: failed to download artifact '$artifact_name' from CI run $selected_id" >&2
    cat "$tmpdir/download.err" >&2 || true
    exit 1
fi

find_artifact_file() {
    local name="$1"
    local matches count
    matches="$(find "$artifact_dir" -type f -name "$name" -print)"
    count="$(printf '%s\n' "$matches" | grep -c . || true)"
    if [[ "$count" -eq 0 ]]; then
        echo "error: artifact '$artifact_name' is missing $name" >&2
        return 1
    fi
    if [[ "$count" -gt 1 ]]; then
        echo "error: artifact '$artifact_name' contains multiple files named $name" >&2
        return 1
    fi
    printf '%s\n' "$matches"
}

field_value() {
    local file="$1"
    local key="$2"
    local skip_first="$3"
    local line k v value="" count=0 first=true
    while IFS= read -r line || [[ -n "$line" ]]; do
        line="${line%$'\r'}"
        if [[ "$skip_first" == true && "$first" == true ]]; then
            first=false
            continue
        fi
        first=false
        [[ -z "$line" ]] && continue
        [[ "$line" == *=* ]] || return 1
        k="${line%%=*}"
        v="${line#*=}"
        if [[ "$k" == "$key" ]]; then
            count=$((count + 1))
            value="$v"
        fi
    done < "$file"
    [[ "$count" -eq 1 ]] || return 1
    printf '%s' "$value"
}

stage="$tmpdir/stage"
mkdir -p "$stage"

for image_name in "${images[@]}"; do
    if ! image_source="$(find_artifact_file "$image_name")"; then
        exit 1
    fi
    if ! sha_source="$(find_artifact_file "${image_name}.sha256")"; then
        exit 1
    fi
    if ! marker_source="$(find_artifact_file "${image_name}.ci")"; then
        exit 1
    fi

    expected_digest=""
    sidecar_name=""
    extra=""
    IFS=$' \t' read -r expected_digest sidecar_name extra < "$sha_source" || true
    expected_digest="${expected_digest//$'\r'/}"
    sidecar_name="${sidecar_name//$'\r'/}"
    if [[ ! "$expected_digest" =~ ^[0-9a-fA-F]{64}$ ]]; then
        echo "error: $image_name.sha256 does not start with a SHA-256 digest" >&2
        exit 1
    fi
    if [[ "$sidecar_name" != "$image_name" || -n "${extra:-}" ]]; then
        echo "error: $image_name.sha256 must have the form '<sha256>  $image_name'" >&2
        exit 1
    fi

    actual_digest="$("$tool" hash "$image_source")"
    if [[ "${expected_digest,,}" != "${actual_digest,,}" ]]; then
        echo "error: $image_name SHA-256 mismatch between sidecar and image" >&2
        exit 1
    fi

    if ! "$tool" ci-verify --image "$image_source" --marker "$marker_source" >/dev/null; then
        echo "error: CI marker verification failed for $image_name" >&2
        exit 1
    fi

    if ! marker_commit="$(field_value "$marker_source" commit true)"; then
        echo "error: $image_name.ci has no unique commit field" >&2
        exit 1
    fi
    if ! marker_run_id="$(field_value "$marker_source" run_id true)"; then
        echo "error: $image_name.ci has no unique run_id field" >&2
        exit 1
    fi
    if [[ "${marker_commit,,}" != "${selected_sha,,}" ]]; then
        echo "error: $image_name.ci commit '$marker_commit' does not match run head SHA '$selected_sha'" >&2
        exit 1
    fi
    if [[ "$marker_run_id" != "$selected_id" ]]; then
        echo "error: $image_name.ci run_id '$marker_run_id' does not match CI run $selected_id" >&2
        exit 1
    fi

    cp "$image_source" "$stage/$image_name"
    cp "$sha_source" "$stage/${image_name}.sha256"
    cp "$marker_source" "$stage/${image_name}.ci"
    cat > "$stage/${image_name}.fetched" <<EOF
source=github-actions
artifact=$artifact_name
commit=$selected_sha
run_id=$selected_id
image_sha256=${actual_digest,,}
EOF
    echo "verified $image_name from CI run $selected_id (commit $selected_sha)"
done

if ! mkdir -p "$output"; then
    echo "error: could not create output directory $output" >&2
    exit 1
fi
for image_name in "${images[@]}"; do
    for suffix in "" ".sha256" ".ci" ".fetched"; do
        mv -f "$stage/${image_name}${suffix}" "$output/${image_name}${suffix}"
    done
done

echo "installed ${images[*]} into $output from CI run $selected_id"
