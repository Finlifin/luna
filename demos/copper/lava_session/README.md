# Lava sessions

`Session.new(workspace)` identifies each workspace by its absolute, lexically
normalized path. Lava stores one snapshot per workspace under
`$XDG_STATE_HOME/copper-lava`, falling back to
`$HOME/.local/state/copper-lava`. Use `Session.at(workspace, state_home)`
to supply an absolute state directory explicitly. Launch with `-q` to
disable persistence and keep in-memory bookmarks and prompt history.

## Save and restore

`:SessionSave` captures named files, zero-based cursor positions, the active
file, tab and split layout, 20 recent paths, ordered bookmarks, theme and
Zen mode. File contents and unsaved edits stay in the editor. Restoring
skips missing files, reuses any open buffers and maps each pane to its
reopened file. A missing pane target uses the current buffer. The decoder
also accepts Copper version 1 snapshots without pane layouts.

`:SessionDelete` deletes the workspace snapshot and skips autosave on exit
until the next explicit `:SessionSave`. The history file is independent.

`:SessionSave path` and `:SessionRestore path` exchange the original Lava
`LAVA_SESSION_V1` tab-separated format for the current workspace. It covers
files, cursor positions, selection, recents, theme and Zen mode. Paths
containing tabs or newlines require a native snapshot. Without a native
snapshot, explicit restore checks `.lava_session.txt` and then
`.lava-session`. Startup does no workspace migration. `:SessionDelete path`
requires a valid Lava session for this workspace.

## Harpoon and minibuffer

`:HarpoonAdd` updates the cursor of an existing slot or appends a new mark.
`:HarpoonNext` and `:HarpoonPrev` cycle from the current buffer or most
recently selected slot. A mark for a scratch buffer refers to its name
and requires that buffer to be open. `:HarpoonSave [path]` and
`:HarpoonLoad [path]` exchange Lava JSON arrays and default to
`.lava_harpoon.json` in the workspace.

The minibuffer keeps separate command and search histories, each with
the latest 100 entries. Set `LAVA_MINIBUFFER_HISTORY_FILE` to an explicit
JSON file or to `off` or `none` to disable disk history. Otherwise the file
is `minibuffer_history.json` under `LAVA_STATE_DIR` or the Copper state
directory. The JSON reader and writer use the repository's Flurry
`json_kit_neo` package.

## Storage

`load()` does no writes. A missing snapshot leaves the session unchanged.
The decoder checks the workspace key, record counts, UTF-8 paths and end
of input before replacing the live state. Snapshots are limited to 8 MiB
and 16,384 entries in each of the file and bookmark lists.

`save()` creates a private directory and writes a temporary file with mode
0600. It syncs and closes that file before renaming it into place. Concurrent
saves use separate temporary files and the last rename wins.
