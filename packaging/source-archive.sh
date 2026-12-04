#!/usr/bin/env bash
set -euo pipefail

if (( $# < 1 || $# > 2 )); then
    printf 'Usage: %s OUTPUT_DIR [GIT_REF]\n' "${0##*/}" >&2
    exit 2
fi

mkdir -p -- "$1"
output=$(cd -- "$1" && pwd)
repo=$(cd -- "$(dirname -- "$0")/.." && pwd)
tree=$(git -C "$repo" rev-parse --verify "${2:-HEAD}^{tree}")
version=$(git -C "$repo" show "$tree:Cargo.toml" | sed -n 's/^version = "\([0-9][0-9.]*\)"$/\1/p')
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    printf 'Cargo.toml must contain a numeric release version.\n' >&2
    exit 1
fi

name="mobility-print-linux-$version"
archive=$(mktemp "$output/.$name.XXXXXX")
trap 'rm -f -- "$archive"' EXIT

# Use a tree and fixed metadata so updating the AUR checksum does not change it.
git -C "$repo" -c tar.umask=0022 archive --format=tar --mtime='2000-01-01T00:00:00Z' \
    --prefix="$name/" "$tree" | gzip -n -9 > "$archive"
chmod 644 "$archive"
mv -- "$archive" "$output/$name.tar.gz"
printf '%s\n' "$output/$name.tar.gz"
