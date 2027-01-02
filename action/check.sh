#!/usr/bin/env bash
# Runs `plumb check`. The step itself does not fail: the exit code goes into the
# output `code`, so that the comment can be updated first.
set -euo pipefail

work="$RUNNER_TEMP/plumb-action"

finish() {
  cat "$work/summary.md" >> "$GITHUB_STEP_SUMMARY"
  echo "code=$1" >> "$GITHUB_OUTPUT"
  exit 0
}

# Never let a change that was not checked look like a clean one.
not_checked() {
  echo "::error::$1"
  cat > "$work/summary.md" <<EOF
### plumb: this change was not checked

plumb could not do its work. The [log of the job]($GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID) says why.
EOF
  finish 2
}

if [ "$GITHUB_EVENT_NAME" = pull_request_target ]; then
  # Its checkout is the base branch, so there would be nothing to find. And with
  # the code of the pull request, the job would have secrets next to that code.
  not_checked "Use the event pull_request. With pull_request_target plumb does not run."
fi

if [ -n "$PLUMB_BASE" ]; then
  base=$PLUMB_BASE
elif [ -n "${GITHUB_BASE_REF:-}" ]; then
  base="origin/$GITHUB_BASE_REF"
else
  not_checked "This is not a pull request. Set the input base, for example to origin/main."
fi

code=0
"$work/bin/plumb" check --base="$base" --fail-on="$PLUMB_FAIL_ON" --format markdown \
  --evidence "$work/plumb.json" > "$work/summary.md" 2> "$work/errors.txt" || code=$?

# Names in these texts must not be read as commands to the runner.
token="plumb-$RANDOM$RANDOM$RANDOM"
echo "::stop-commands::$token"
cat "$work/errors.txt" "$work/summary.md"
echo "::$token::"

case "$code" in
  0) ;;
  1) echo "::error::plumb found problems. See the summary of this job." ;;
  *)
    if [ "$(git rev-parse --is-shallow-repository 2> /dev/null)" = true ]; then
      not_checked "plumb needs the history of the repository: set fetch-depth to 0 for actions/checkout."
    fi
    not_checked "plumb could not check this change. The lines above say why."
    ;;
esac
echo "report=$work/plumb.json" >> "$GITHUB_OUTPUT"
finish "$code"
