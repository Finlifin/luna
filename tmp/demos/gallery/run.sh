#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
packages/silver_window/native/build.sh
demo=tmp/demos/gallery
target/cargo/debug/luna build "$demo" --release
install -m755 packages/silver_window/target/native/libsilver_window.so "$demo/target/luna/libsilver_window.so.tmp"
mv "$demo/target/luna/libsilver_window.so.tmp" "$demo/target/luna/libsilver_window.so"
exec "$demo/target/luna/gallery" "$@"
