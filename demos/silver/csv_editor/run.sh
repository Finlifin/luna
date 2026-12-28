#!/bin/sh
set -eu
start=$PWD
cd "$(dirname "$0")/../../.."
demo=demos/silver/csv_editor
out=$demo/target/luna
binary="$PWD/$out/csv_editor"
backend=$out/libsilver_window.so
compiler=$(sh demos/silver/compiler.sh)

# Reuse the local build on ordinary launches. Force a clean check after
# deleting sources or changing build flags with LEDGER_REBUILD=1.
needs_build() {
    [ "${LEDGER_REBUILD:-0}" = 1 ] || [ ! -x "$binary" ] || [ ! -f "$backend" ] ||
    [ "$compiler" -nt "$binary" ] ||
    [ -n "$(find packages library ecosystem "$demo" demos/silver/shared -name target -prune -o \
        -name '*.fl' -newer "$binary" -print -quit)" ] ||
    [ -n "$(find packages/silver_window/native -type f -newer "$backend" -print -quit)" ]
}

if needs_build; then
    echo 'Ledger: building the Wayland backend...' >&2
    packages/silver_window/native/build.sh
    mkdir -p "$out"
    lib=$(mktemp "$out/.libsilver_window.XXXXXX")
    trap 'rm -f "$lib"' EXIT
    install -m 755 packages/silver_window/target/native/libsilver_window.so "$lib"
    echo 'Ledger: building the csv_editor...' >&2
    "$compiler" build "$demo" --sysroot library --release --cache-dir target/silver-demos
    mv -f "$lib" "$backend"
fi
cd "$start"
exec "$binary" "$@"
