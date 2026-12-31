# Lava sessions

`Session.new(workspace)` uses the absolute, lexically normalized workspace
path as its identity. Lava stores one snapshot per workspace under
`$XDG_STATE_HOME/copper-lava`, falling back to
`$HOME/.local/state/copper-lava`. Use `Session.at(workspace, state_home)`
to supply an absolute state directory explicitly.

The snapshot includes named files, zero-based cursor lines and columns,
the selected file, 20 recent paths, ordered bookmarks, theme and Zen mode.
File contents and unsaved edits stay in the editor. The Copper format
is independent of the original Lava session and Harpoon files.

`load()` does no writes. A missing snapshot leaves the session unchanged.
The decoder checks the workspace key, record counts, UTF-8 paths, and end
of input before replacing the live state. Snapshots are limited to 8 MiB
and 16,384 entries in each of the file and bookmark lists.

`save()` creates a private directory and writes a temporary file with mode
0600. It syncs and closes that file before renaming it into place. Concurrent
saves use separate temporary files and the last rename wins.
