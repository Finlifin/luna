#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
dir=tmp/demos/maya
out=$dir/target/luna
mkdir -p "$out"
case "${1:-}" in
    --cpu*) ;;
    *) packages/silver_draw/native/mesh.sh "$out" ;;
esac
case "${1:-}" in
    --profile|--*preview|--*test|--radial|--classic) ;;
    *)
    packages/silver_window/native/build.sh
    install -m755 packages/silver_window/target/native/libsilver_window.so "$out/libsilver_window.so"
    ;;
esac
compiler=$(sh demos/silver/compiler.sh)
"$compiler" build "$dir" --sysroot library --release --cache-dir "$out/cache"
exec "$out/maya" "$@"
