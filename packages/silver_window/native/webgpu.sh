#!/bin/sh
# Build the optional WebGPU module next to libsilver_window.so.
set -eu
cd "$(dirname "$0")"
out=$(realpath -m "${1:-../target/native}")
sdk=${SILVER_WGPU_DIR:-$out/sdk/wgpu/resources}
mkdir -p "$out"
if [ ! -f "$sdk/webgpu.h" ]; then
  test -z "${SILVER_WGPU_DIR:-}" || { echo "missing webgpu.h in $sdk" >&2; exit 1; }
  mkdir -p "$out/sdk"
  echo 'wgpu==0.33.0 --hash=sha256:5e13ce9f94350f7c70de9edb0fd2843dd38f474fac5aaaca01611ef6dc011c96' >"$out/sdk/requirements.txt"
  python3 -m pip download --only-binary=:all: --no-deps --require-hashes -r "$out/sdk/requirements.txt" -d "$out/sdk"
  python3 -m zipfile -e "$out"/sdk/wgpu-0.33.0-*-manylinux_2_28_x86_64.whl "$out/sdk"
fi
src=../../silver_draw/native
sed 's/^/"/;s/$/\\n"/' "$src/silver.vert.wgsl" >"$out/web.vert.inc"
glslc --target-env=vulkan1.0 -DSILVER_WEBGPU -DSILVER_GLASS -O -mfmt=c "$src/silver.frag" -o "$out/web.frag.inc"
install -m755 "$sdk/libwgpu_native-release.so" "$out/libwgpu_native-release.so.tmp"
mv "$out/libwgpu_native-release.so.tmp" "$out/libwgpu_native-release.so"
cc -std=c11 -O2 -fPIC -shared -Wall -Wextra -Werror -Wno-unused-parameter -I"$out" -I"$sdk" "$src/webgpu.c" \
  -L"$out" -l:libwgpu_native-release.so -Wl,-z,defs -Wl,-rpath,'$ORIGIN' -o "$out/libsilver_webgpu.so.tmp"
mv "$out/libsilver_webgpu.so.tmp" "$out/libsilver_webgpu.so"
