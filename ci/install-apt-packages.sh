#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
# Install a named package set from ci/apt-packages.txt, preferring the cached
# .deb files in <cache-dir> so restored runs never contact apt mirrors.
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 <package-set> <cache-dir>" >&2
  exit 2
fi

set_name=$1
cache_dir=$2
repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
manifest="$repo_root/ci/apt-packages.txt"
debs_dir="$cache_dir/debs"
marker="$cache_dir/manifest.sha256"
apt_options=(
  -o Acquire::ForceIPv4=true
  -o Acquire::http::Timeout=30
  -o Acquire::https::Timeout=30
  -o Acquire::Retries=2
)

mapfile -t specs < <(awk -v set="$set_name" '$1 == set { for (i = 2; i <= NF; i++) print $i }' "$manifest")
if [[ ${#specs[@]} -eq 0 ]]; then
  echo "error: unknown package set: $set_name" >&2
  exit 1
fi

manifest_digest="$(sha256sum "$manifest" | awk '{print $1}')"

is_installed() {
  dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -qx 'install ok installed'
}

spec_satisfied() {
  local alt
  local -a alternatives
  IFS='|' read -r -a alternatives <<< "$1"
  for alt in "${alternatives[@]}"; do
    [[ -n $alt ]] || continue
    if is_installed "$alt"; then
      return 0
    fi
  done
  return 1
}

all_satisfied() {
  local spec
  for spec in "${specs[@]}"; do
    spec_satisfied "$spec" || return 1
  done
  return 0
}

install_cached_debs() {
  local attempt
  local -a debs=("$@")
  for attempt in 1 2 3; do
    if sudo env DEBIAN_FRONTEND=noninteractive dpkg --unpack "${debs[@]}" &&
       sudo env DEBIAN_FRONTEND=noninteractive dpkg --configure -a; then
      if all_satisfied; then
        return 0
      fi
    fi
  done
  return 1
}

if all_satisfied; then
  echo "apt packages for $set_name are already installed"
  exit 0
fi

half_installed=false
if [[ -f $marker && "$(<"$marker")" == "$set_name $manifest_digest" ]]; then
  shopt -s nullglob
  cached_debs=("$debs_dir"/*.deb)
  shopt -u nullglob
  if [[ ${#cached_debs[@]} -gt 0 ]]; then
    echo "installing $set_name packages from cache"
    if install_cached_debs "${cached_debs[@]}"; then
      exit 0
    fi
    echo "warning: cached $set_name packages were incomplete; refreshing from apt" >&2
    half_installed=true
  fi
fi

mkdir -p "$debs_dir"
updated=false
for attempt in 1 2 3; do
  if sudo env DEBIAN_FRONTEND=noninteractive timeout 180 \
      apt-get "${apt_options[@]}" update; then
    updated=true
    break
  fi
  echo "warning: apt-get update failed (attempt $attempt)" >&2
  sleep $((attempt * 5))
done
if [[ "$updated" != true ]]; then
  echo "error: apt-get update failed for $set_name" >&2
  exit 1
fi

# apt refuses everything else while an unpacked package misses a dependency.
if [[ "$half_installed" == true ]]; then
  sudo env DEBIAN_FRONTEND=noninteractive timeout 600 \
    apt-get "${apt_options[@]}" install -y --fix-broken
fi

resolved=()
for spec in "${specs[@]}"; do
  if spec_satisfied "$spec"; then
    continue
  fi
  IFS='|' read -r -a alternatives <<< "$spec"
  chosen=""
  for alt in "${alternatives[@]}"; do
    [[ -n $alt ]] || continue
    if apt-cache show "$alt" >/dev/null 2>&1; then
      chosen=$alt
      break
    fi
  done
  if [[ -z $chosen ]]; then
    echo "error: no installable candidate for $spec" >&2
    exit 1
  fi
  resolved+=("$chosen")
done

if [[ ${#resolved[@]} -eq 0 ]]; then
  printf '%s %s\n' "$set_name" "$manifest_digest" > "$marker"
  exit 0
fi

sudo apt-get clean
sudo env DEBIAN_FRONTEND=noninteractive timeout 600 \
  apt-get "${apt_options[@]}" install -y --download-only "${resolved[@]}"

shopt -s nullglob
downloaded_debs=(/var/cache/apt/archives/*.deb)
shopt -u nullglob
if [[ ${#downloaded_debs[@]} -eq 0 ]]; then
  echo "error: apt downloaded no packages for $set_name" >&2
  exit 1
fi

rm -f "$debs_dir"/*.deb
cp "${downloaded_debs[@]}" "$debs_dir/"
sudo env DEBIAN_FRONTEND=noninteractive timeout 300 \
  apt-get "${apt_options[@]}" install -y --no-download "${resolved[@]}"

if ! all_satisfied; then
  echo "error: package set $set_name is not fully installed" >&2
  exit 1
fi

printf '%s %s\n' "$set_name" "$manifest_digest" > "$marker"
echo "cached $set_name packages in $debs_dir"
