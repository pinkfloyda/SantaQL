#!/usr/bin/env bash
set -euo pipefail

archive=${1:?Usage: bash scripts/smoke-linux-release.sh ARCHIVE}
filename=$(basename "$archive")
if [[ $(uname -s) != Linux || ! $filename =~ ^(santaql-([0-9]+\.[0-9]+\.[0-9]+)-linux-(arm64|x86_64))\.tar\.gz$ ]]; then
  echo 'Run on Linux with a SantaQL release archive and its adjacent .sha256 file.' >&2
  exit 1
fi
package=${BASH_REMATCH[1]}
version=${BASH_REMATCH[2]}
arch=${BASH_REMATCH[3]}
machine=$(uname -m)
case "$machine" in
  aarch64) machine=arm64 ;;
esac
if [[ $arch != "$machine" ]]; then
  printf 'The archive targets %s. This Linux guest reports %s.\n' "$arch" "$machine" >&2
  exit 1
fi

read -r expected listed_archive < "$archive.sha256"
digest=$(sha256sum < "$archive")
if [[ $listed_archive != "$filename" || ${digest%% *} != "$expected" ]]; then
  echo "Checksum mismatch for $filename" >&2
  exit 1
fi

stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
tar -xzf "$archive" -C "$stage"
root="$stage/$package"
test "$("$root/santaql" --version)" = "santaql $version"
python3 "$(dirname "${BASH_SOURCE[0]}")/smoke-ssh.py" "$root/santaql" \
  "$root/examples/travel/hotels/quickstart/data"
