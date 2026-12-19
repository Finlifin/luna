#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
out=tmp/demos/calculator/target/luna
echo 'Orbit: building the Wayland backend...' >&2
packages/silver_window/native/build.sh
mkdir -p "$out"
lib=$(mktemp "$out/.libsilver_window.XXXXXX")
trap 'rm -f "$lib"' EXIT
install -m 755 packages/silver_window/target/native/libsilver_window.so "$lib"
mv -f "$lib" "$out/libsilver_window.so"
echo 'Orbit: building the calculator...' >&2
compiler=$(sh tmp/demos/compiler.sh)
"$compiler" build tmp/demos/calculator --sysroot library --release --cache-dir target/silver-demos
exec "$out/calculator"
