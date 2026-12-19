#!/bin/sh
set -eu
cd "$(dirname "$0")"
out=$(realpath -m "${1:-../target/native}")
mkdir -p "$out"
if [ "${2:-linux}" = windows ]; then
  zig cc -target x86_64-windows-gnu -O2 -Wall -Wextra -Werror -shared session.c -o "$out/silver_session.dll"
else
  cc -O2 -fPIC -shared -Wall -Wextra -Werror session.c -lutil -o "$out/libsilver_session.so"
fi
