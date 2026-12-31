#!/usr/bin/env bash
set -euo pipefail
if [[ $# -gt 0 && $1 != test && $1 != stress && $1 != lsp ]]; then
    echo "Usage: $0 [test [--reference /path/to/lava] | stress [--scale smoke|regular|soak] | lsp [--stress N]]" >&2
    exit 2
fi
if [[ -n ${STAGE1:-} ]]; then STAGE1=$(realpath "$STAGE1"); fi
cd "$(dirname "$0")/../.."
if [[ -z ${STAGE1:-} ]]; then
    for compiler in target/bootstrap-*/stage1; do
        if [[ -x $compiler && ( -z ${STAGE1:-} || $compiler -nt $STAGE1 ) ]]; then
            STAGE1=$compiler
        fi
    done
fi
if [[ ! -x ${STAGE1:-} ]]; then
    echo 'Set STAGE1 to an executable stage-1 compiler.' >&2
    exit 1
fi

STAGE1=$(realpath "$STAGE1")
out=target/copper
mkdir -p "$out"
jobs=${JOBS:-8}

compile() {
    python3 -B development/luna_safe.py --luna-bin "$STAGE1" \
        --max-jobs "$jobs" --timeout 240 -- "$@" -j "$jobs" --sysroot library \
        --cache-dir "$out/cache" -Z backend=tpde -O 0
}

compile build demos/copper/lava -o "$out/lava"
if [[ ${1:-} == stress ]]; then
    shift
    exec python3 -B demos/copper/tests/stress.py --bin "$out/lava" "$@"
elif [[ ${1:-} == lsp ]]; then
    shift
    exec python3 -B demos/copper/tests/lsp.py --bin "$out/lava" --stage1 "$STAGE1" "$@"
elif [[ ${1:-} == test ]]; then
    shift
    for package in packages/{silver_editor,copper_input,copper_host,copper_surface,copper_runtime,copper_runtime/async,copper_ui,copper_tui,copper_pty} demos/copper/lava*; do
        compile test "$package"
    done
    compile build packages/copper_tui/examples/counter -o "$out/counter"
    compile build packages/copper_host/tests/probe -o "$out/host-probe"
    timeout 60 python3 -B packages/copper_tui/tests/test_counter.py "$out/counter"
    timeout 60 python3 -B packages/copper_host/tests/test_pty.py "$out/host-probe"
    python3 -B packages/copper_ui/tests/properties.py "$STAGE1"
    python3 -B demos/copper/lava_core/tests/compile.py "$STAGE1"
    python3 -B demos/copper/tests/plugins.py --bin "$out/lava"
    python3 -B demos/copper/tests/accept.py --bin "$out/lava" "$@"
fi
