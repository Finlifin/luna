#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p target/luna
cc -std=c11 -O2 -Wall -Wextra -Werror -Wno-unused-parameter -fPIC -shared -pthread \
  -I../../../packages/silver_draw/native native/player.c \
  $(pkg-config --cflags --libs libavformat libavcodec libavutil libswresample libva libpulse-simple) \
  -Wl,-z,defs -o target/luna/libsilver_player.so.tmp
mv target/luna/libsilver_player.so.tmp target/luna/libsilver_player.so
