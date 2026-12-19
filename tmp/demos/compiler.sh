#!/bin/sh
# Run from the checkout root. Use this checkout's library even if the
# compiler binary lives in the main worktree.
set -eu
if [ -n "${LUNA:-}" ]; then
    command -v "$LUNA" || { echo "LUNA is not executable: $LUNA" >&2; exit 1; }
    exit 0
fi
if [ -x target/release/luna ]; then
    echo ./target/release/luna
    exit 0
fi
common=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null || :)
if [ -n "$common" ] && [ -x "$common/../target/release/luna" ]; then
    realpath "$common/../target/release/luna"
    exit 0
fi
echo "Build target/release/luna or set LUNA to a compiler path" >&2
exit 1
