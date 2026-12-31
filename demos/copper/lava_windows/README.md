# Lava windows

`lava_windows` owns local buffers, jumps and tab layouts for the Copper editor.
The application chooses the workspace root, handles input, and tracks visual
scroll offsets by pane ID. Each buffer owns a single `lava_edit.Editing` so
different panes can share text and its revision history.

## Layout

`Workspace.new()` starts with one unnamed buffer and one pane. Call
`layout(area)` to get the active tab's panes in reading order. Each split
reserves one cell for a divider whenever there is room. A pane can have zero
width or height on a tiny terminal. Rendering should clip to its rectangle.

- `split(true)` opens a pane on the right. `split(false)` opens one below.
  The new pane receives focus. `focus` accepts h, j, k, l and w.
- `begin_drag(x, y)` captures the divider hit in the latest layout.
  Use `drag(x, y)` until `end_drag()`. `adjust(delta)` changes the active
  child's share in percentage points. `balance()` restores 50/50 splits.
- Tabs keep their own trees. `close_pane()` and `close_tab()` refuse to
  remove the last pane and tab respectively. Neither discards a buffer.
- Pane IDs stay stable. Buffer indices are dense and change on removal.
  Obtain a new layout after closing a buffer. Reacquire borrowed buffer
  handles after operations that can invalidate workspace storage.
- `switch_to` automatically remembers the previous buffer and byte offset.
  Call `remember()` before a same-buffer jump. Saved cursor positions are
  byte offsets, not edit-tracking markers. Stale offsets outside the text
  or inside a UTF-8 sequence fall back to the end of the document.

## Files

`open(path)` accepts regular UTF-8 files up to 64 MiB by reported size.
A missing path creates an in-memory buffer. Opening a file never writes
it. Explicit saves follow Lava's logical-line model, including the final
terminator for files originally lacking one. A file containing CRLF is
written with CRLF on each line. Invalid UTF-8 is rejected before switching
buffers.

`save("")` writes the current named file. A nonempty argument names the
destination. Regular saves check the previously read contents with a
64-bit fingerprint and reject overwriting a different existing file.
`save_force` bypasses those two checks. Both reject a destination held by
another open buffer under the same path string, symbolic links, and
replacement of hard-linked files. Only successful saves mark revisions
clean. `close_buffer(false)` preserves dirty buffers.

New files use exclusive creation. Existing files are replaced by renaming
a flushed and closed sibling file. Replacement requests the old rwx mode,
subject to umask. Ownership, ACLs and extended attributes are not copied.
The content check is not a lock against concurrent writers. Use ordinary
local directories without concurrent changes to path components.
