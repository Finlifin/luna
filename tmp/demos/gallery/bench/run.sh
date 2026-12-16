#!/bin/bash
# Run only on a dedicated headless compositor with its own socket directory.
set -euo pipefail
cd "$(dirname "$0")"
gallery=$PWD/../target/luna/gallery
test -x "$gallery"
test -f "$(dirname "$gallery")/libsilver_webgpu.so" || {
    echo "Build Gallery with --wgpu first" >&2
    exit 1
}
work=$(mktemp -d /tmp/silver-gallery-XXXXXXXX)
echo "Traces in $work"
cc -O2 pointer.c -lwayland-client -o "$work/pointer"
cp report.py "$work/"
cd "$work"
unset SWAYSOCK WAYLAND_DISPLAY DISPLAY
mkdir -m700 runtime
export XDG_RUNTIME_DIR=$work/runtime
printf 'output HEADLESS-1 mode --custom 1200x800@%dHz\ndefault_border none\n' "${GALLERY_HZ:-60}" >sway.conf
WLR_BACKENDS=headless WLR_RENDER_DRM_DEVICE="${WLR_RENDER_DRM_DEVICE:-/dev/dri/renderD128}" \
 WLR_RENDERER=gles2 WLR_LIBINPUT_NO_DEVICES=1 sway -c "$work/sway.conf" >sway.log 2>&1 &
sp=$!
trap 'kill "$sp" 2>/dev/null || true' EXIT
for ((i=0;i<50;i++)); do
    sleep .1
    wl=(runtime/wayland-*)
    ipc=(runtime/sway-ipc*)
    if [[ -S ${wl[0]} && -S ${ipc[0]} ]]; then break; fi
done
[[ -S ${wl[0]} && -S ${ipc[0]} ]]
export WAYLAND_DISPLAY=${wl[0]##*/} SWAYSOCK=$work/${ipc[0]}
swaymsg -t get_outputs >outputs.json
click() { printf '%d %d 1\n%d %d 0\n' "$1" "$2" "$1" "$2"; }
for backend in vulkan wgpu; do
    SILVER_TRACE=1 timeout 65 "$gallery" --"$backend" --profile >"$backend.log" 2>&1 &
    pid=$!
    sleep 1
    if ! kill -0 "$pid" 2>/dev/null; then
        cat "$backend.log" >&2
        exit 1
    fi
    if [[ ${GALLERY_COMPARE:-0} == 1 ]]; then
        grim "$backend.png"
        # Ignore only the device label at bottom left.
        magick "$backend.png" -fill black -draw 'rectangle 18,730 211,770' "$backend-check.png"
    fi
    {
        for ((i=1;i<=44;i++)); do click 598 230; done
        for ((i=1;i<=44;i++)); do click 96 $((176+i%2*43)); done
        click 96 563
        for ((i=1;i<=9;i++)); do click 360 370; echo "0 0 -2"; done
        # Flush delayed presentation feedback.
        click 96 176
        click 96 219
    } | timeout 50 ./pointer >"$backend.sent"
    sleep .4
    swaymsg '[app_id=".*"] kill' >/dev/null
    wait "$pid"
    python3 report.py "$backend.log"
done
if [[ ${GALLERY_COMPARE:-0} == 1 ]]; then
    magick compare -metric AE vulkan-check.png wgpu-check.png difference.png
fi
