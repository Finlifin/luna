#!/bin/sh
set -eu
if [ "$#" -gt 1 ]; then echo "Usage: $0 [video file]" >&2; exit 2; fi
if [ "$#" -eq 1 ]; then
  [ -f "$1" ] || { echo "Not a file: $1" >&2; exit 2; }
  film=$(realpath -- "$1")
fi
cd "$(dirname "$0")/../../.."
demo=demos/silver/player
out=$demo/target/luna
packages/silver_window/native/build.sh
"$demo/native/build.sh"
install -m755 packages/silver_window/target/native/libsilver_window.so "$out/libsilver_window.so.tmp"
mv "$out/libsilver_window.so.tmp" "$out/libsilver_window.so"
compiler=$(sh demos/silver/compiler.sh)
"$compiler" build "$demo" --sysroot library --release --cache-dir target/silver-demos
if [ "$#" -eq 0 ]; then
  cd "$out"
  film="Fractal Drift.mp4"
  if [ ! -s "$film" ]; then
    ffmpeg -hide_banner -loglevel error -f lavfi \
      -i "mandelbrot=s=960x540:r=30:maxiter=160:end_scale=0.0004:end_pts=540" \
      -t 18 -c:v libx264 -threads 6 -preset veryfast -g 30 -pix_fmt yuv420p \
      -movflags +faststart -y preview.tmp.mp4
    mv preview.tmp.mp4 "$film"
  fi
  exec ./player "$film"
fi
exec "$out/player" "$film"
