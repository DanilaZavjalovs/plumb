#!/usr/bin/env bash
# Downloads the release of plumb that belongs to this version of the action and
# compares it with the SHA256SUMS of the release.
set -euo pipefail

fail() {
  echo "::error::$1"
  exit 1
}

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$here/../Cargo.toml" | head -n 1)
# The tests of the action have their own release in a folder.
releases=${PLUMB_TEST_RELEASES:-https://github.com/DanilaZavjalovs/plumb/releases/download}

case "$RUNNER_OS-$RUNNER_ARCH" in
  Linux-X64) archive=plumb-x86_64-unknown-linux-musl.tar.gz ;;
  Linux-ARM64) archive=plumb-aarch64-unknown-linux-musl.tar.gz ;;
  macOS-X64) archive=plumb-x86_64-apple-darwin.tar.gz ;;
  macOS-ARM64) archive=plumb-aarch64-apple-darwin.tar.gz ;;
  # Windows on ARM runs programs for x64 too.
  Windows-X64 | Windows-ARM64) archive=plumb-x86_64-pc-windows-msvc.zip ;;
  *) fail "There is no release of plumb for $RUNNER_OS on $RUNNER_ARCH." ;;
esac

# In this folder all names are short: `D:\...` means a host to tar.
rm -rf "$RUNNER_TEMP/plumb-action"
mkdir -p "$RUNNER_TEMP/plumb-action/bin"
cd "$RUNNER_TEMP/plumb-action"

download() {
  curl --fail --silent --show-error --location --retry 3 \
    --proto '=https,file' --proto-redir '=https' \
    --output "$1" "$releases/v$version/$1" ||
    fail "Cannot download $1 of plumb $version."
}
download SHA256SUMS
download "$archive"

expected=$(awk -v name="$archive" '{ sub(/^\*/, "", $2) } $2 == name { print $1 }' SHA256SUMS)
[[ "$expected" =~ ^[0-9a-f]{64}$ ]] || fail "SHA256SUMS of plumb $version has no line for $archive."
if command -v sha256sum > /dev/null; then
  actual=$(sha256sum < "$archive")
else
  actual=$(shasum -a 256 < "$archive")
fi
actual=${actual%% *}
if [ "$actual" != "$expected" ]; then
  rm -f "$archive"
  fail "$archive has the SHA-256 $actual, but the release says $expected."
fi

case "$archive" in
  # The tar of Windows reads zip files. Git for Windows may have no unzip.
  *.zip) "$SYSTEMROOT/System32/tar.exe" -x -f "$archive" -C bin ;;
  *) tar -xzf "$archive" -C bin ;;
esac
./bin/plumb --version
