#!/usr/bin/env bash
# Copyright (c) 2026 Finlifin
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail
cd "$(dirname "$0")/../../.."
demo=demos/silver/atelier
out=${SILVER_ATELIER_OUT:-$demo/target/luna}
native=$PWD/$demo/target/native
compiler=$(sh demos/silver/compiler.sh)
mkdir -p "$out" "$native"
exec 9>"$demo/target/build.lock"
flock 9

# Keep a private native build directory. Never truncate an executable or DSO
# mapped into a live window. Rename each completed file on its own filesystem.
libs=(libsilver_window.so)
if [[ ${SILVER_WEBGPU:-0} == 1 ]]; then
  libs+=(libsilver_webgpu.so libwgpu_native-release.so)
fi
stage=$(mktemp -d "$out/.build.XXXXXXXX")
trap 'rm -f -- "$stage"/*; rmdir -- "$stage"' EXIT

# Include additions, removals and compiler replacements. Capture the inputs
# before building so a concurrent edit still invalidates the next launch.
fingerprint() {
  find -L "$@" -name target -prune -o -type f -printf '%p %s %T@ %C@\n' |
    LC_ALL=C sort | sha256sum
}
{
  printf '%s\n' "${SILVER_WEBGPU:-0}" "${SILVER_WGPU_DIR:-}"
  fingerprint packages/silver_window/native packages/silver_draw/native "$demo/build.sh"
  if [[ -n ${SILVER_WGPU_DIR:-} ]]; then
    fingerprint "$SILVER_WGPU_DIR"
  fi
} >"$stage/native.inputs"
if [[ ${SILVER_REBUILD:-0} == 1 || ! -s $out/libsilver_window.so ]] ||
   ! cmp -s "$stage/native.inputs" "$out/.native.inputs" ||
   [[ ${SILVER_WEBGPU:-0} == 1 && ( ! -s $out/libsilver_webgpu.so || ! -s $out/libwgpu_native-release.so ) ]]; then
  packages/silver_window/native/build.sh "$native"
  for lib in "${libs[@]}"; do
    install -m755 "$native/$lib" "$stage/$lib"
  done
fi

{
  fingerprint "$compiler" "$demo/src" "$demo/package.fl" "$demo/build.sh" demos/silver/shared library
  find packages -name target -prune -o -type f -name '*.fl' -printf '%p %s %T@ %C@\n' |
    LC_ALL=C sort | sha256sum
} >"$stage/luna.inputs"
if [[ ${SILVER_REBUILD:-0} == 1 || ! -x $out/atelier ]] ||
   ! cmp -s "$stage/luna.inputs" "$out/.luna.inputs"; then
  "$compiler" build "$demo" --sysroot library --release --cache-dir target/silver-demos -o "$stage/atelier"
fi
if ! cmp -s "$demo/assets/court.r8" "$out/court.r8"; then
  install -m644 "$demo/assets/court.r8" "$stage/court.r8"
fi
for file in "${libs[@]}" court.r8 atelier; do
  if [[ -f $stage/$file ]]; then mv -fT "$stage/$file" "$out/$file"; fi
done
mv -fT "$stage/native.inputs" "$out/.native.inputs"
mv -fT "$stage/luna.inputs" "$out/.luna.inputs"
