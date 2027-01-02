#!/usr/bin/env bash
# Tests the scripts of the GitHub Action without GitHub: with a release in a
# folder, a stand-in for `gh`, and temporary repositories.
#   cargo build && bash action/test.sh
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0
# On GitHub, what failed is shown at the top of the run, not only in the log.
mark=''
if [ -n "${GITHUB_ACTIONS:-}" ]; then mark='::error::'; fi
trap 'echo "${mark}action/test.sh stopped in line $LINENO"' ERR

check() { # <what> <command...>
  local what=$1
  shift
  if "$@" > /dev/null 2>&1; then
    echo "ok      $what"
  else
    echo "${mark}FAILED  $what"
    failures=$((failures + 1))
  fi
}
not() { ! "$@"; }
has() { grep -qF -- "$2" "$1"; }
count() { [ "$(grep -cF -- "$2" "$1")" = "$3" ]; }

# ------------------------------------------------------------ a release

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) os=Linux arch=X64 target=x86_64-unknown-linux-musl ;;
  Linux-aarch64) os=Linux arch=ARM64 target=aarch64-unknown-linux-musl ;;
  Darwin-x86_64) os=macOS arch=X64 target=x86_64-apple-darwin ;;
  Darwin-arm64) os=macOS arch=ARM64 target=aarch64-apple-darwin ;;
  MINGW*-x86_64 | MSYS*-x86_64) os=Windows arch=X64 target=x86_64-pc-windows-msvc ;;
  *) echo "no tests for $(uname -sm)" && exit 1 ;;
esac
# Git for Windows 2.56 came without unzip, so nothing here may need it.
mkdir "$tmp/bin"
printf '#!/bin/sh\necho "unzip: command not found" >&2\nexit 127\n' > "$tmp/bin/unzip"
chmod +x "$tmp/bin/unzip"
export PATH="$tmp/bin:$PATH"

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
release="$tmp/releases/v$version"
# As on GitHub: the output of cargo has colours although nobody looks at it.
export CARGO_TERM_COLOR=always
packaged=$("$root/scripts/package.sh" "$target" "$root/target/debug" "$release")
archive=$(basename "$(tail -n 1 <<< "$packaged")")
sha256() { if command -v sha256sum > /dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi; }
(cd "$release" && sha256 "$archive" > SHA256SUMS)

# ----------------------------------------------------------- the archive

mkdir "$tmp/unpacked"
case "$archive" in
  *.zip) (cd "$release" && "$SYSTEMROOT/System32/tar.exe" -x -f "$archive" -C ../../unpacked) ;;
  *) tar -xzf "$release/$archive" -C "$tmp/unpacked" ;;
esac
licenses="$tmp/unpacked/THIRD-PARTY-LICENSES.txt"
# Every library that is linked in, as `name 1.2.3`.
libraries=$(cd "$root" && cargo tree --color never --locked --target "$target" --edges normal --prefix none \
  | sed -n 's/^\([^ ]*\) v\([^ ]*\).*/\1 \2/p' | grep -v '^plumb ' | LC_ALL=C sort -u)
named=$(LC_ALL=C sed -n 's/^\([^ ]* [0-9][^ ]*\) (.*): \[.*/\1/p' "$licenses" || true)
check "there are libraries" grep -q '^tree-sitter ' <<< "$libraries"
check "the archive names all of them" test "$named" = "$libraries"
check "the archive has their licences" grep -q "Copyright (c) 2018 Max Brunsfeld" "$licenses"
check "the archive has the licence of plumb" cmp "$root/LICENSE" "$tmp/unpacked/LICENSE"
check "the archive has the notices of the Rust library" \
  grep -q "Rust Standard Library" "$tmp/unpacked/THIRD-PARTY-LICENSES-RUST.html"
case "$target" in
  *-musl) check "the archive has the licence of musl" grep -q "Rich Felker, et al" "$licenses" ;;
esac
# Not `not grep`: a grep that fails has not found anything either.
has_none() { # <file> <text...>
  local file=$1 text code
  shift
  for text in "$@"; do
    code=0
    grep -qF -e "$text" "$file" || code=$?
    [ "$code" = 1 ] || return 1
  done
}
check "no folder of this computer is in it" \
  has_none "$licenses" "$HOME" "$root" "${CARGO_HOME:-.cargo/registry}" '.cargo\registry'

# Without the text of a licence there must be no archive.
sources="$tmp/sources/registry"
sed "s|\(.*\) |$sources/\1-|" <<< "$libraries" | xargs mkdir -p
while read -r name version; do
  echo "the text of $name, and of musl: Rich Felker, et al." > "$sources/$name-$version/LICENSE"
done <<< "$libraries"
mkdir "$tmp/licenses"
collect() { "$root/scripts/licenses.sh" "$target" "$tmp/licenses" "$tmp/sources" > "$tmp/collected" 2>&1; }
check "the licences are found in the sources" collect
rm "$sources"/strsim-*/LICENSE
check "a library without a licence is refused" not collect
check "and it is named" has "$tmp/collected" "no licence in the sources of strsim"
rmdir "$sources"/strsim-*
check "a library without sources is refused" not collect
check "and it is named too" has "$tmp/collected" "no sources of strsim"

# On Windows the runner gives paths such as D:\a\_temp.
url_path=$tmp runner=$tmp
if [ "$os" = Windows ]; then
  url_path="/$(cygpath -m "$tmp")"
  runner=$(cygpath -w "$tmp")
fi
export PLUMB_TEST_RELEASES="file://$url_path/releases"

# ------------------------------------------------------------ the runner

export RUNNER_OS=$os RUNNER_ARCH=$arch RUNNER_TEMP="$runner/runner"
export GITHUB_SERVER_URL=https://github.com GITHUB_REPOSITORY=acme/shop GITHUB_RUN_ID=7
export GITHUB_STEP_SUMMARY="$runner/job-summary" GITHUB_OUTPUT="$runner/output"
export PR_NUMBER=5 PR_HEAD_REPOSITORY=acme/shop
export GIT_CONFIG_GLOBAL="$tmp/no-such-gitconfig" GIT_CONFIG_NOSYSTEM=1
mkdir -p "$RUNNER_TEMP"

# The comments of the pull request are the files of a folder: <id>.<author>
comments="$tmp/comments"
mkdir "$comments"
export COMMENTS="$comments" CALLS="$tmp/calls"
cat > "$tmp/bin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "$CALLS"
if [ -n "${GH_FAILS:-}" ]; then echo "HTTP 403" >&2; exit 1; fi
method=GET path='' filter='' body=''
shift # api
while [ $# -gt 0 ]; do
  case "$1" in
    --method) method=$2; shift ;;
    --jq) filter=$2; shift ;;
    --field) body=${2#body=@}; shift ;;
    --paginate | --silent) ;;
    *) path=$1 ;;
  esac
  shift
done
case "$method $path" in
  "GET repos/acme/shop/issues/5/comments?per_page=100")
    for file in "$COMMENTS"/*; do
      [ -e "$file" ] || continue
      name=$(basename "$file")
      if command -v jq > /dev/null; then
        # The file is the input, because Git Bash does not translate a path with
        # brackets in it for a program of Windows.
        jq -Rs --arg id "${name%%.*}" --arg login "${name#*.}" \
          '[{id: ($id | tonumber), user: {login: $login}, body: .}]' < "$file" |
          jq -r "$filter" | tr -d '\r'
      elif [ "${name#*.}" = "github-actions[bot]" ] && [ "$(head -n 1 "$file")" = "<!-- plumb-check -->" ]; then
        echo "${name%%.*}"
      fi
    done
    ;;
  "POST repos/acme/shop/issues/5/comments")
    cp "$body" "$COMMENTS/$((100 + $(ls "$COMMENTS" | wc -l))).github-actions[bot]"
    ;;
  "PATCH repos/acme/shop/issues/comments/"*)
    cp "$body" "$COMMENTS/${path##*/}.github-actions[bot]"
    ;;
  *) echo "unexpected: $method $path" >&2 && exit 1 ;;
esac
GH
chmod +x "$tmp/bin/gh"

install() { bash "$root/action/install.sh"; }

# Runs the steps in a repository, as action.yml does; the exit code is in $code.
action() { # <folder> [<base>] [<fail-on>]
  rm -f "$GITHUB_STEP_SUMMARY" "$GITHUB_OUTPUT" "$CALLS"
  touch "$GITHUB_STEP_SUMMARY" "$GITHUB_OUTPUT" "$CALLS"
  (cd "$1" && PLUMB_BASE="${2:-}" PLUMB_FAIL_ON="${3:-error}" bash "$root/action/check.sh") > "$tmp/log" 2>&1
  bash "$root/action/comment.sh" >> "$tmp/log" 2>&1
  code=$(sed -n 's/^code=//p' "$GITHUB_OUTPUT")
}

# ------------------------------------------------------------ install.sh

check "the release is installed" install
check "the program runs" "$RUNNER_TEMP/plumb-action/bin/plumb" --version

cp "$release/SHA256SUMS" "$tmp/sums"
sed 's/^...../00000/' "$tmp/sums" > "$release/SHA256SUMS"
check "another SHA-256 is refused" not install
check "and nothing is unpacked" not test -e "$RUNNER_TEMP/plumb-action/bin/plumb"
echo "0123  other.tar.gz" > "$release/SHA256SUMS"
check "a missing SHA-256 is refused" not install
cat "$tmp/sums" "$tmp/sums" > "$release/SHA256SUMS"
check "two lines for one file are refused" not install
rm "$release/SHA256SUMS"
check "a release without SHA256SUMS is refused" not install
cp "$tmp/sums" "$release/SHA256SUMS"
RUNNER_ARCH=S390X check "an unknown system is refused" not install
install > /dev/null

# ------------------------------------------------- check.sh and comment.sh

repo="$tmp/repo"
git init -q "$repo"
cd "$repo"
git config user.name test
git config user.email test@example.invalid
git config core.autocrlf false
git symbolic-ref HEAD refs/heads/main
echo one > a.txt
git add -A
git commit -qm base
git update-ref refs/remotes/origin/main HEAD
git checkout -qb feature
export GITHUB_EVENT_NAME=pull_request GITHUB_BASE_REF=main

echo two > a.txt
git commit -qam change
action .
check "a clean change passes" test "$code" = 0
check "its summary says so" has "$GITHUB_STEP_SUMMARY" "### plumb: no findings"
check "a clean change gets no comment" test -z "$(ls "$comments")"

printf '<!-- plumb-check -->\nnot by plumb\n' > "$comments/1.somebody"
printf 'by another workflow\n' > "$comments/2.github-actions[bot]"
echo '{}' > .mcp.json
git add -A
git commit -qm agent
action .
mine="$comments/102.github-actions[bot]"
check "a finding gives the exit code 1" test "$code" = 1
check "the finding is in the summary" has "$GITHUB_STEP_SUMMARY" '`.mcp.json`'
check "the finding is in a new comment" has "$mine" '`.mcp.json`'
check "the comment of somebody else stays" has "$comments/1.somebody" "not by plumb"
check "the comment of another workflow stays" has "$comments/2.github-actions[bot]" "by another workflow"
check "the report is an output" has "$GITHUB_OUTPUT" "report=$RUNNER_TEMP/plumb-action/plumb.json"
check "the report is there" has "$RUNNER_TEMP/plumb-action/plumb.json" '"risky-file"'

action . origin/main warning
check "a second run adds no comment" test "$(ls "$comments" | wc -l)" -eq 3

git rm -q .mcp.json
git commit -qm fixed
action .
check "after the fix the check passes" test "$code" = 0
check "and the same comment says so" has "$mine" "### plumb: no findings"
check "without the old finding" not has "$mine" mcp

echo '::error::x' > '.mcp.json'
mkdir -p .github/workflows
echo x > '.github/workflows/$(touch pwned) @team.yml'
git add -A
git commit -qm names
action .
check "odd names are only text" has "$mine" '`.github/workflows/$(touch pwned) @team.yml`'
check "nothing in a name is run" test ! -e pwned

rm "$mine"
PR_HEAD_REPOSITORY=stranger/shop action .
check "a fork fails the same way" test "$code" = 1
check "a fork has its findings in the summary" has "$GITHUB_STEP_SUMMARY" '`.mcp.json`'
check "a fork does not touch the comments" test ! -s "$CALLS"
PR_HEAD_REPOSITORY='' action .
check "a deleted fork is a fork" test ! -s "$CALLS"

GH_FAILS=1 action .
check "a comment that fails is a warning" has "$tmp/log" "::warning::"
check "and changes no result" test "$code" = 1

GITHUB_EVENT_NAME=pull_request_target action .
check "pull_request_target is refused" test "$code" = 2
check "and says so" has "$GITHUB_STEP_SUMMARY" "was not checked"
GITHUB_BASE_REF='' action .
check "without a base nothing is checked" test "$code" = 2
action . no-such-branch
check "an unknown base is not a clean change" test "$code" = 2
check "the comment says that it was not checked" has "$comments/102.github-actions[bot]" "was not checked"
check "then there is no report" not has "$GITHUB_OUTPUT" report=
action . --help
check "a base cannot be an option" test "$code" = 2

git clone -q --depth 1 --no-single-branch "file://$url_path/repo" "$tmp/shallow" 2> /dev/null
action "$tmp/shallow"
check "a shallow clone is not a clean change" test "$code" = 2
check "and the log says what to do" has "$tmp/log" "fetch-depth"

echo
if [ "$failures" -gt 0 ]; then
  echo "$failures failed. The last log:"
  cat "$tmp/log"
  exit 1
fi
echo "all passed"
