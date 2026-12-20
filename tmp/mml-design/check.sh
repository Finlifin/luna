#!/bin/bash
set -eu
cd "$(dirname "$0")/../.."
export TMPDIR="$PWD/tmp/mml-design/logs"
mkdir -p "$TMPDIR"
python3 -B development/reproduce.py --binary target/release/luna --timeout 60 -- check "${1:-tmp/mml-design/demo.fl}" --sysroot library --no-cache --no-ansi --max-diagnostics 5
