#!/usr/bin/env bash
# Writes the licences of all libraries that plumb is built from for one target:
#   ./scripts/licenses.sh <target> <folder for the two files> [<folder with the sources>]
# Most licences ask for that: their text has to come with the program. The texts
# are read from the sources that cargo has downloaded for this build, so they
# always fit `Cargo.lock`. A library without a licence is an error.
set -euo pipefail

target=${1:?target}
out=${2:?folder for the two files}
sources=${3:-${CARGO_HOME:-$HOME/.cargo}/registry/src}

fail() {
  echo "licenses.sh: $*" >&2
  exit 1
}
out=$(cd "$out" && pwd)
# The form `C:\Users` does not work in a pattern.
if command -v cygpath > /dev/null; then sources=$(cygpath -u "$sources"); fi
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# One line for each library: `name v1.2.3|MIT`. Cargo adds `(proc-macro)` to the
# first part, and ` (*)` to the end if the library was there before. That mark has
# a colour of its own if the environment asks for colours.
cargo tree --color never --locked --target "$target" --edges normal --prefix none --format '{p}|{l}' \
  | sed 's/ (\*)$//; s/ ([^|]*)|/|/' | grep -v '^plumb ' | LC_ALL=C sort -u > "$tmp/libraries"
[ -s "$tmp/libraries" ] || fail "cargo names no libraries"

folders=()
while IFS='|' read -r library license; do
  name=${library%% v*} version=${library##* v}
  folder=''
  for found in "$sources"/*/"$name-$version"; do
    if [ -d "$found" ]; then folder=$found; fi
  done
  [ -n "$folder" ] || fail "no sources of $name $version in $sources"
  folders+=("$folder")
  printf '%s\t%s\t%s\n' "$folder" "$name $version" "$license" >> "$tmp/known"
done < "$tmp/libraries"

# Also in the folders below, for code that a library has taken from elsewhere.
find "${folders[@]}" -type f -size +0 ! -name '*.rs' \( -iname 'licen[cs]e*' \
  -o -iname 'unlicen[cs]e*' -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' \) \
  | LC_ALL=C sort > "$tmp/files"

# Many libraries have the same text. It is there once, and has a number.
LC_ALL=C awk -F '\t' -v target="$target" '
  NR == FNR {
    folder[++count] = $1; library[count] = $2; license[count] = $3
    next
  }
  {
    for (i = 1; i <= count && index($0, folder[i] "/") != 1; i++);
    text = ""
    while ((getline line < $0) > 0) {
      sub(/\r$/, "", line)
      text = text line "\n"
    }
    close($0)
    if (!(text in number)) {
      number[text] = ++texts
      title[texts] = "[" texts "] " substr($0, length(folder[i]) + 2) " of " library[i]
      body[texts] = text
    }
    numbers[i] = numbers[i] " [" number[text] "]"
  }
  END {
    print "plumb for " target " is built from these libraries. Behind each one are its"
    print "license and the numbers of the texts below.\n"
    for (i = 1; i <= count; i++) {
      if (numbers[i] == "") {
        print "licenses.sh: no licence in the sources of " library[i] > "/dev/stderr"
        exit 1
      }
      print library[i] " (" license[i] "):" numbers[i]
    }
    print "\nThe notices of the Rust standard library are in THIRD-PARTY-LICENSES-RUST.html."
    # The C library of Linux. tree-sitter has code of it too, and its licence.
    if (target ~ /-musl$/) {
      for (i = 1; i <= texts && !index(body[i], "Rich Felker, et al"); i++);
      if (i > texts) {
        print "licenses.sh: no licence of musl" > "/dev/stderr"
        exit 1
      }
      print "The C library musl is linked in as well: [" i "]"
    }
    for (i = 1; i <= texts; i++) {
      print "\n=============================================================================="
      print title[i] "\n\n" body[i]
    }
  }
' "$tmp/known" "$tmp/files" > "$tmp/all"

rust="$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html"
[ -s "$rust" ] || fail "the Rust toolchain has no $rust"
cp "$rust" "$out/THIRD-PARTY-LICENSES-RUST.html"
mv "$tmp/all" "$out/THIRD-PARTY-LICENSES.txt"
