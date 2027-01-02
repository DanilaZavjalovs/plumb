#!/bin/sh
# A Stop hook for Claude Code: when Claude thinks that it is done, plumb looks at
# the change. If there is an error, Claude gets the findings and goes on working.
#
# The exit codes mean different things, so this script translates them:
#   plumb:        0 clean, 1 findings, 2 plumb could not do its work
#   Claude Code:  0 fine, 2 back to work (stderr is the reason), other: a notice
#                 for the user, and Claude may stop

# True if Claude is working because of this hook already. It gets one chance,
# otherwise both could go on forever about a change that is meant to be.
case "$(cat)" in
  *'"stop_hook_active":true'* | *'"stop_hook_active": true'*) again=yes ;;
  *) again=no ;;
esac

report=$(plumb check 2>&1)
code=$?

if [ "$code" -eq 0 ]; then
  exit 0
elif [ "$code" -ne 1 ]; then
  printf 'plumb did not check this change:\n%s\n' "$report" >&2
  exit 1
elif [ "$again" = yes ]; then
  echo '{"systemMessage": "plumb still reports errors in this change. To see them, run: plumb check"}'
  exit 0
fi

# Something on stdout is needed. Without it Claude Code takes an error text with
# "No such file" in it for a missing script, and a file can have such a name.
echo "plumb reports errors in this change."
{
  echo "plumb checked your change and reports errors:"
  echo
  # The most severe findings come first.
  printf '%s\n' "$report" | head -c 8000
  echo
  echo "Fix what you did not intend. If the user asked for a change that is reported,"
  echo "keep it and tell the user about the finding. Do not edit plumb.toml to get rid of it."
} >&2
exit 2
