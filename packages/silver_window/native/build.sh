#!/bin/sh
set -eu
cd "$(dirname "$0")"
out=$(realpath -m "${1:-../target/native}")
mkdir -p "$out"
for stage in vert frag; do
  glslc --target-env=vulkan1.3 --target-spv=spv1.5 -O -mfmt=c "../../silver_draw/native/viewport.$stage" -o "$out/viewport.$stage.inc"
  glslc --target-env=vulkan1.3 --target-spv=spv1.5 -O -mfmt=c "../../silver_draw/native/silver.$stage" -o "$out/silver.$stage.inc"
done
glslc --target-env=vulkan1.3 --target-spv=spv1.5 -O -mfmt=c -DSILVER_VIDEO ../../silver_draw/native/silver.frag -o "$out/silver.video.inc"
glslc --target-env=vulkan1.3 --target-spv=spv1.5 -O -mfmt=c -DSILVER_GLASS ../../silver_draw/native/silver.frag -o "$out/silver.glass.inc"
protocols=$(pkg-config --variable=pkgdatadir wayland-protocols)
set --
for path in unstable/xdg-foreign/xdg-foreign-unstable-v2 staging/xdg-dialog/xdg-dialog-v1 \
            stable/presentation-time/presentation-time stable/xdg-shell/xdg-shell stable/viewporter/viewporter \
            staging/cursor-shape/cursor-shape-v1 unstable/tablet/tablet-unstable-v2 \
            staging/fractional-scale/fractional-scale-v1 \
            unstable/xdg-decoration/xdg-decoration-unstable-v1 \
            unstable/text-input/text-input-unstable-v3; do
  name=${path##*/}
  wayland-scanner client-header "$protocols/$path.xml" "$out/$name.h"
  wayland-scanner private-code "$protocols/$path.xml" "$out/$name.c"
  set -- "$@" "$out/$name.c"
done
cc -std=c11 -O2 -fPIC -shared -Wall -Wextra -Werror -Wno-unused-parameter -I"$out" wayland.c "$@" \
  $(pkg-config --cflags --libs wayland-client xkbcommon wayland-cursor vulkan glib-2.0 pangocairo libportal atk-bridge-2.0 atk) -Wl,-z,defs,-z,nodelete -o "$out/libsilver_window.so.tmp"
mv "$out/libsilver_window.so.tmp" "$out/libsilver_window.so"

if [ "${SILVER_WEBGPU_TEST:-0}" = 1 ] || [ "${SILVER_WEBGPU:-0}" = 1 ]; then
  ./webgpu.sh "$out"
fi
if [ "${SILVER_WINDOW_TEST:-0}" = 1 ]; then
  cc -std=c11 -g -fsanitize=address,undefined -I"$out" test.c "$@" \
    $(pkg-config --cflags --libs fontconfig wayland-client xkbcommon wayland-cursor vulkan glib-2.0 pangocairo libportal atk-bridge-2.0 atk) -o "$out/smoke"
  timeout 8 "$out/smoke"
fi
