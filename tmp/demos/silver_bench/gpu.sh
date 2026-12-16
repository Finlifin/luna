#!/bin/bash
set -euo pipefail
script_dir=$(cd "$(dirname "$0")" && pwd)
cd "${1:?benchmark binary directory}"
unset WAYLAND_DISPLAY SWAYSOCK DISPLAY
mkdir -m700 -p runtime
export XDG_RUNTIME_DIR=$PWD/runtime
printf 'output HEADLESS-1 mode --custom 1200x800@240Hz\ndefault_border none\n' >sway.conf
WLR_BACKENDS=headless WLR_RENDER_DRM_DEVICE=/dev/dri/renderD128 WLR_RENDERER=gles2 WLR_LIBINPUT_NO_DEVICES=1 sway -c "$PWD/sway.conf" >sway.log 2>&1 &
sp=$!
trap 'kill "$sp" 2>/dev/null || true' EXIT
for i in {1..60};do
  wl=(runtime/wayland-*);ipc=(runtime/sway-ipc*)
  if [[ -S ${wl[0]} && -S ${ipc[0]} ]];then break;fi
  sleep .1
done
[[ -S ${wl[0]} && -S ${ipc[0]} ]]
export WAYLAND_DISPLAY=${wl[0]##*/} SWAYSOCK=$PWD/${ipc[0]}
swaymsg -t get_outputs >outputs.json
export GSK_RENDERER=vulkan GDK_BACKEND=wayland QT_QPA_PLATFORM=wayland QSG_INFO=1 QT_LOGGING_RULES="qt.scenegraph.general=true;qt.rhi.general=true" GTK_A11Y=none
python3 "$script_dir/gpu.py"
