#!/usr/bin/env bash
# Puts a build of plumb into the archive that a release offers for one target:
#   ./scripts/package.sh <target> <folder with the program> <folder for the archive>
# The name has no version, so that links to the latest release stay valid.
set -euo pipefail

target=${1:?target}
built=${2:?folder with the program}
out=${3:?folder for the archive}

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
mkdir -p "$out"
out=$(cd "$out" && pwd)
staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
mkdir "$staging/files" "$staging/check"
cp "$root/LICENSE" "$staging/files/"

case "$target" in
  *-windows-*)
    archive="plumb-$target.zip"
    cp "$built/plumb.exe" "$staging/files/"
    cd "$staging/files"
    # The tar of Windows reads and writes zip files, the one of Git does not.
    # And some versions of Git for Windows have no unzip.
    zip="$SYSTEMROOT/System32/tar.exe"
    "$zip" -a -c -f "../$archive" plumb.exe LICENSE
    "$zip" -x -f "../$archive" -C ../check
    ;;
  *)
    archive="plumb-$target.tar.gz"
    cp "$built/plumb" "$staging/files/"
    cd "$staging/files"
    tar -czf "../$archive" plumb LICENSE
    tar -xzf "../$archive" -C ../check
    ;;
esac

# What people get is the archive, not the build.
"../check/plumb" --version
mv -f "../$archive" "$out/$archive"
echo "$out/$archive"
