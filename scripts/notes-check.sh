#!/bin/sh
# Stops a release while the READMEs or the release notes still have a comment: it marks text that waits for something,
# and on GitHub anyone can read it. Run it before pushing a release tag; the release workflow runs it too.
#   scripts/notes-check.sh
set -eu
cd "$(dirname "$0")/.."
code=0
grep -rn -e '<!--' README.md README.zh.md docs/release || code=$?
case $code in
  0) echo "Settle these comments and take them out before the release." >&2; exit 1 ;;
  1) echo "No comments left in the READMEs and release notes." ;;
  *) exit "$code" ;;
esac
