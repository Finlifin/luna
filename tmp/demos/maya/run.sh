#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
dir=tmp/demos/maya
out=$dir/target/luna
mkdir -p "$out"
if [ "${1:-}" != "--preview" ] && [ "${1:-}" != "--test" ] && [ "${1:-}" != "--radial" ] && [ "${1:-}" != "--classic" ]; then
    packages/silver_window/native/build.sh
    install -m755 packages/silver_window/target/native/libsilver_window.so "$out/libsilver_window.so"
fi
"${LUNA:-target/release/luna}" build "$dir" --release --cache-dir "$out/cache"
exec "$out/maya" "$@"
