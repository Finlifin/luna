#!/bin/sh
set -eu
base=$PWD
cd "$(dirname "$0")/../../.."
demo=tmp/demos/studio
os=linux
exe=studio
if [ "${1:-}" = --wine ]; then
    shift
    os=windows
    exe=studio.exe
fi
build_only=false
if [ "${1:-}" = --build-only ]; then
    build_only=true
fi
out="$PWD/$demo/target/luna/$os"
mkdir -p "$out"
compiler=$(sh tmp/demos/compiler.sh)
packages/silver_grid/native/build.sh "$out" "$os"
packages/silver_vterm/native/build.sh "$out" "$os"
build() {
    "$compiler" build "$demo" --release --sysroot library --cache-dir "target/silver-studio-$os" -o "$out/$exe" "$@"
}
if [ "$os" = windows ]; then
    build --target x86_64-pc-windows-gnu
else
    build
fi
if "$build_only"; then
    exit 0
fi
cd "$base"
if [ "$os" = windows ]; then
    exec wine "$out/$exe" "$@"
fi
exec "$out/$exe" "$@"
