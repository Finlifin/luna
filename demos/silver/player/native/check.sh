#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p target/luna
cc -g -fsanitize=address,undefined -pthread -I../../../packages/silver_draw/native native/test.c \
  $(pkg-config --cflags --libs libavformat libavcodec libavutil libswresample libva libpulse-simple) \
  -o target/luna/check
ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=960x540:rate=30 \
  -t 4 -c:v libx264 -threads 4 -preset ultrafast -pix_fmt yuv420p -y target/luna/check.mp4
timeout 15 target/luna/check target/luna/check.mp4
