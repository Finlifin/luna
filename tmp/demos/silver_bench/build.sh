#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
out=${1:?output directory}
g++ -std=c++20 -fPIC -O3 -DNDEBUG qt.cpp $(pkg-config --cflags --libs Qt6Quick) -o "$out/qt"
g++ -std=c++20 -fPIC -O3 -DNDEBUG gtk.cpp $(pkg-config --cflags --libs gtk4) -o "$out/gtk"
