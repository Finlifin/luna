#!/bin/sh
set -eu
out=$(realpath -m "${1:?output directory required}")
cd "$(dirname "$0")"
mkdir -p "$out"
glslc --target-env=vulkan1.1 -O -mfmt=c mesh.comp -o "$out/mesh.inc"
cc -std=c11 -O2 -Wall -Wextra -Werror -fPIC -shared -I"$out" mesh.c \
  $(pkg-config --cflags --libs vulkan) -Wl,-z,defs -o "$out/libsilver_mesh.so.tmp"
mv "$out/libsilver_mesh.so.tmp" "$out/libsilver_mesh.so"
