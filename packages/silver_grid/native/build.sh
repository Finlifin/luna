#!/bin/sh
set -eu
cd "$(dirname "$0")"
out=$(realpath -m "${1:-../target/native}")
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for file in grid.vert grid.frag mask.comp; do
  glslangValidator -G "$file" -o "$tmp/test.spv" >/dev/null
  echo "static const char $(echo "$file" | tr . _)[] ="
  sed 's/^/"/;s/$/\\n"/' "$file"
  echo ';'
done > "$tmp/shaders.h"
if [ "${2:-linux}" = windows ]; then
  mkdir -p "$tmp/GL" "$tmp/KHR"
  cp /usr/include/GL/glcorearb.h "$tmp/GL/"
  cp /usr/include/KHR/khrplatform.h "$tmp/KHR/"
  # WGL exposes post-1.1 functions through the current context.
  python3 - >"$tmp/load.h" <<'PY'
import re
names=sorted(set(re.findall(r'\bgl[A-Z]\w*(?=\()',open('grid.c').read())))
for name in names:
    print(f'static PFN{name.upper()}PROC {name};')
print('static bool load_gl(void){ HMODULE dll=GetModuleHandleW(L"opengl32.dll");')
for name in names:
    print(f'{name}=(void*)wglGetProcAddress("{name}"); if(!{name}){name}=(void*)GetProcAddress(dll,"{name}"); if(!{name})return false;')
print('return true;}')
PY
  zig cc -target x86_64-windows-gnu -O2 -shared -Wall -Wextra -Werror -I"$tmp" grid.c -lopengl32 -lgdi32 -luser32 -o "$out/silver_grid.dll"
else
  ../../silver_window/native/build.sh "$out"
  cc -fPIC -shared -O2 -Wall -Wextra -Werror -I"$tmp" grid.c -L"$out" -lsilver_window -Wl,-rpath,'$ORIGIN' -Wl,-z,defs \
    $(pkg-config --cflags --libs egl gl wayland-egl freetype2 fontconfig) -lm -o "$out/libsilver_grid.so"
fi
