#!/usr/bin/env bash
# Tests plumb.sh as Claude Code would start it, without Claude Code.
#   cargo build && bash examples/claude-code/test.sh
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export GIT_CONFIG_GLOBAL="$tmp/no-such-gitconfig" GIT_CONFIG_NOSYSTEM=1
export CLAUDE_PROJECT_DIR="$tmp/a project"
without_plumb=$PATH
export PATH="$root/target/debug:$PATH"
failures=0

# The command of settings.json, read without a JSON parser.
command=$(sed -n 's/^ *"command": "\(.*\)",$/\1/p' "$root/examples/claude-code/settings.json" | sed 's/\\"/"/g')

run() { # <stop_hook_active>
  code=0
  printf '{"session_id":"s","hook_event_name":"Stop","stop_hook_active":%s,"last_assistant_message":"%s"}' \
    "$1" 'I set \"stop_hook_active\":true' |
    bash -c "$command" > "$tmp/out" 2> "$tmp/err" || code=$?
}
expect() { # <what> <exit code> <text on stdout> <text on stderr>; `-` for none
  local ok=yes
  [ "$code" = "$2" ] || ok=no
  if [ "$3" = - ]; then [ ! -s "$tmp/out" ] || ok=no; else grep -qF -- "$3" "$tmp/out" || ok=no; fi
  if [ "$4" = - ]; then [ ! -s "$tmp/err" ] || ok=no; else grep -qF -- "$4" "$tmp/err" || ok=no; fi
  if [ "$ok" = yes ]; then
    echo "ok      $1"
  else
    echo "FAILED  $1: exit code $code"
    cat "$tmp/out" "$tmp/err"
    failures=$((failures + 1))
  fi
}

git init -q "$CLAUDE_PROJECT_DIR"
cd "$CLAUDE_PROJECT_DIR"
git symbolic-ref HEAD refs/heads/main
git config core.autocrlf false
mkdir -p .claude/hooks
cp "$root/examples/claude-code/plumb.sh" .claude/hooks/
cp "$root/examples/claude-code/settings.json" .claude/
git add -A
git -c user.name=t -c user.email=t@example.invalid commit -qm base
git checkout -qb feature

run false
expect "a clean change lets Claude stop" 0 - -
echo '{}' > .mcp.json
run false
expect "an error sends Claude back" 2 "plumb reports errors" ".mcp.json"
run true
expect "but only once, then the user is told" 0 '{"systemMessage": "plumb still reports errors' -
mkdir -p src && cd src
run false
expect "it works in a folder of the project" 2 "plumb reports errors" ".mcp.json"
cd ..
rm .mcp.json
echo '{}' > global.json
run false
expect "a warning lets Claude stop" 0 - -
echo '[[broken' > plumb.toml
run false
expect "if plumb fails, the user is told" 1 - "plumb did not check this change"
rm plumb.toml
PATH=$without_plumb run false
if command -v plumb > /dev/null && PATH=$without_plumb command -v plumb > /dev/null; then
  echo "skipped plumb is installed on this computer"
else
  expect "if plumb is not installed, the user is told" 1 - "plumb did not check this change"
fi

[ "$failures" -eq 0 ] || exit 1
echo "all passed"
