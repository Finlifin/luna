#!/bin/sh
# Observe what the interactive line editor actually submitted through the PTY.
set -eu
cd "$(dirname "$0")"
command -v fish >/dev/null
./run.sh --build-only
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cat > "$dir/shell" <<'WRAPPER'
#!/bin/sh
export fish_history=''
exec fish --no-config -i -C 'function record_command --on-event fish_preexec
    printf "%s\n" "$argv[1]" >"$SILVER_REPLAY_LOG"
end'
WRAPPER
chmod +x "$dir/shell"
SHELL="$dir/shell" SILVER_REPLAY_LOG="$dir/command" timeout 20 target/luna/linux/studio --replay
printf '%s\n' 'echo Silver OK' > "$dir/expected"
diff -u "$dir/expected" "$dir/command"
