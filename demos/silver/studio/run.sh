#!/bin/sh
set -eu
base=$PWD
cd "$(dirname "$0")/../../.."
demo=demos/silver/studio
os=linux
exe=studio
if [ "${1:-}" = --wine ]; then
    shift
    os=windows
    exe=studio.exe
fi
build_only=false
if [ "${1:-}" = --build-only ]; then
    build_only=true
fi
out="$PWD/$demo/target/luna/$os"
build_dir="$PWD/$demo/target/build/$os"
mkdir -p "$out" "$build_dir"
compiler=$(sh demos/silver/compiler.sh)
packages/silver_grid/native/build.sh "$build_dir" "$os"
packages/silver_vterm/native/build.sh "$build_dir" "$os"
build() {
    "$compiler" build "$demo" --release --sysroot library --cache-dir "target/silver-studio-$os" -o "$build_dir/$exe" "$@"
}
if [ "$os" = windows ]; then
    build --target x86_64-pc-windows-gnu
else
    build
fi
# Stage only runtime files. Keep generated sources and debug symbols in
# the build tree. Rename each file so running instances keep their images.
if [ "$os" = windows ]; then
    libs="silver_grid.dll silver_session.dll"
else
    libs="libsilver_window.so libsilver_grid.so libsilver_session.so"
fi
for file in $libs "$exe"; do
    cp "$build_dir/$file" "$out/$file.tmp"
    mv "$out/$file.tmp" "$out/$file"
done
if "$build_only"; then
    exit 0
fi
cd "$base"
if [ "$os" = windows ]; then
    # Prefer a physical-pixel Wayland surface to XWayland bitmap scaling.
    # Do not change the user's Wine registry or guess across mixed outputs.
    if [ -n "${WAYLAND_DISPLAY:-}" ] && [ "${SILVER_WINE_X11:-0}" != 1 ]; then
        if (
            unset DISPLAY
            if [ -z "${SILVER_GRID_DPI:-}" ] && command -v wlr-randr >/dev/null; then
                SILVER_GRID_DPI=$(LC_ALL=C wlr-randr 2>/dev/null | awk '
                    $1 == "Enabled:" { active = $2 == "yes" }
                    active && $1 == "Scale:" {
                        value = int($2 * 96 + 0.5)
                        if (dpi && value != dpi) mixed = 1
                        dpi = value
                    }
                    END { if (dpi && !mixed) print dpi }')
                export SILVER_GRID_DPI
            fi
            exec wine "$out/$exe" "$@"
        ); then
            exit 0
        else
            # A running X11 wineserver may have locked the display driver.
            rc=$?
            case "$rc" in 33|41) ;; *) exit "$rc" ;; esac
        fi
    fi
    exec wine "$out/$exe" "$@"
fi
exec "$out/$exe" "$@"
