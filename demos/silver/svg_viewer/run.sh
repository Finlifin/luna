#!/bin/sh
set -eu
demo=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH='' cd -- "$demo/../../.." && pwd)
out="$demo/target/luna"
(
  cd "$root"
  packages/silver_window/native/build.sh
  compiler=$(sh demos/silver/compiler.sh)
  "$compiler" build demos/silver/svg_viewer --sysroot library --release --cache-dir "$demo/target/cache"
  install -m755 packages/silver_window/target/native/libsilver_window.so "$out/libsilver_window.so.tmp"
  mv "$out/libsilver_window.so.tmp" "$out/libsilver_window.so"
)
# Resolve user-supplied relative paths from the caller's working directory.
sample="$root/packages/silver_svg/examples/landscape/valley.svg"
if [ "$#" -eq 0 ]; then
  set -- "$sample"
elif [ "$1" = --bench ] && [ "$#" -eq 1 ]; then
  set -- "$@" "$sample"
elif [ "$1" = --snapshot ] && [ "$#" -eq 2 ]; then
  set -- "$@" "$sample"
fi
exec "$out/svg_viewer" "$@"
