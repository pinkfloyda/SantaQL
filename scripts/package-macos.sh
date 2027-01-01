#!/usr/bin/env bash
set -euo pipefail

version=${1:?Usage: bash scripts/package-macos.sh VERSION [OUTPUT_DIRECTORY]}
if [[ $(uname -s) != Darwin || $(uname -m) != arm64 || ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo 'Run on Apple Silicon macOS and pass a version such as 0.0.4.' >&2
  exit 1
fi

cd "$(dirname "${BASH_SOURCE[0]}")/.."
output=${2:-__release/v$version}
package="santaql-$version-macos-arm64"
binary="${CARGO_TARGET_DIR:-target}/release/santaql"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
root="$stage/$package"

cargo fmt --all -- --check
cargo test --locked --all-features
cargo test --locked --no-default-features
cargo build --locked --release
for example in openalex earthquakes; do
  python3 "examples/$example/check.py" "$binary"
done
python3 scripts/check_division.py "$binary"
test "$("$binary" --version)" = "santaql $version"
mkdir -p "$root/examples/travel/hotels" "$root/examples/travel/nycflights/data"
install -m 755 "$binary" "$root/santaql"
cp LICENSE "$root/"
cp -R examples/travel/hotels/quickstart "$root/examples/travel/hotels/"
cp examples/travel/nycflights/data/Flights.parquet "$root/examples/travel/nycflights/data/"
cp examples/travel/nycflights/route-delays.santaql "$root/examples/travel/nycflights/"
COPYFILE_DISABLE=1 tar -czf "$stage/$package.tar.gz" -C "$stage" "$package"

(
  cd "$stage"
  shasum -a 256 "$package.tar.gz" > SHA256SUMS
  shasum -a 256 -c SHA256SUMS
  mkdir smoke
  tar -xzf "$package.tar.gz" -C smoke
  cd "smoke/$package"
  test "$(./santaql --version)" = "santaql $version"
  ./santaql examples/travel/hotels/quickstart/data -q 'Hotel { name } | order by name' |
    python3 -c 'import json, sys; assert json.load(sys.stdin) == [{"name": "Harbor Hotel"}, {"name": "Park Hotel"}]'
  ./santaql examples/travel/nycflights/data examples/travel/nycflights/route-delays.santaql |
    python3 -c 'import json, sys; assert json.load(sys.stdin)'
)

python3 scripts/smoke-ssh.py "$stage/smoke/$package/santaql" \
  "$stage/smoke/$package/examples/travel/hotels/quickstart/data"

mkdir -p "$output"
install -m 644 "$stage/$package.tar.gz" "$stage/SHA256SUMS" "$output/"
printf 'Verified macOS archive and SHA256SUMS written to %s\n' "$output"
