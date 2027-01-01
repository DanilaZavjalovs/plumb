#!/usr/bin/env bash
# Keeps one comment with the summary in the pull request. Whatever goes wrong
# here is only a warning: the summary of the job has the same text.
set -euo pipefail

work="$RUNNER_TEMP/plumb-action"
# The first line of the comment. It is how the next run finds it.
marker='<!-- plumb-check -->'
issues="repos/$GITHUB_REPOSITORY/issues"

give_up() {
  echo "::warning::$1 The findings are in the summary of this job."
  exit 0
}

if [ "$PR_HEAD_REPOSITORY" != "$GITHUB_REPOSITORY" ]; then
  echo "This pull request comes from a fork, so the token can only read. The findings are in the summary of this job."
  exit 0
fi
command -v gh > /dev/null || give_up "plumb needs the GitHub CLI (gh) for its comment."

# Anybody can write a comment with this first line. Only the own one counts.
mine='.[] | select(.user.login == "github-actions[bot]" and (.body | startswith("<!-- plumb-check -->"))) | .id'
ids=$(gh api --paginate "$issues/$PR_NUMBER/comments?per_page=100" --jq "$mine") ||
  give_up "plumb could not read the comments of this pull request."
id=${ids%%$'\n'*}

if [ -z "$id" ] && grep -q '^### plumb: no findings' "$work/summary.md"; then
  echo "No findings, and no comment to update."
  exit 0
fi

{
  echo "$marker"
  cat "$work/summary.md"
} > "$work/comment.md"

help="Does the job have the permission pull-requests: write?"
if [ -n "$id" ]; then
  gh api --silent --method PATCH "$issues/comments/$id" --field "body=@$work/comment.md" ||
    give_up "plumb could not update its comment. $help"
else
  gh api --silent --method POST "$issues/$PR_NUMBER/comments" --field "body=@$work/comment.md" ||
    give_up "plumb could not write its comment. $help"
fi
