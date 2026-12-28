#!/bin/bash
set -euo pipefail
cd "${1:?benchmark binary directory}"
export QT_QPA_PLATFORM=offscreen
names=(silver_bench qt gtk)
for ((r=0;r<3;r++)); do
    for ((k=0;k<3;k++)); do
        name=${names[$(((r+k)%3))]}
        timeout 30 "./$name" 2>"$name-$r.cpu"
    done
done
