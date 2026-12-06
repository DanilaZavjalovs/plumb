#!/usr/bin/env bash
# Builds and tests plumb and saves the complete output to verify-output.txt.
# Paste that file (or its last ~150 lines) into the chat when something fails.
# Run from the plumb directory:  ./scripts/verify.sh
cd "$(dirname "$0")/.." || exit 1
out=verify-output.txt
{
  echo "=== versions ==="
  rustc --version 2>&1
  cargo --version 2>&1
  git --version 2>&1
  echo
  echo "=== cargo build ==="
  cargo build 2>&1
  echo
  echo "=== cargo test (all test binaries, even if one fails) ==="
  cargo test --no-fail-fast 2>&1
  echo
  echo "=== done ==="
} > "$out"
echo "Saved to $out ($(wc -l < "$out") lines)."
grep -E "^error|^test result|FAILED|panicked" "$out" | head -20
