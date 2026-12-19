#!/bin/sh
# Copyright (c) 2026 Finlifin
# SPDX-License-Identifier: MPL-2.0
set -eu
cd "$(dirname "$0")/../../.."
for arg in "$@"; do
  if [ "$arg" = --wgpu ]; then export SILVER_WEBGPU=1; fi
done
packages/silver_window/native/build.sh
demo=tmp/demos/atelier
compiler=$(sh tmp/demos/compiler.sh)
"$compiler" build "$demo" --sysroot library --release --cache-dir target/silver-demos
libs=libsilver_window.so
if [ "${SILVER_WEBGPU:-0}" = 1 ]; then
  libs="$libs libsilver_webgpu.so libwgpu_native-release.so"
fi
for lib in $libs; do
  install -m755 "packages/silver_window/target/native/$lib" "$demo/target/luna/$lib.tmp"
  mv "$demo/target/luna/$lib.tmp" "$demo/target/luna/$lib"
done
exec "$demo/target/luna/atelier" "$@"
