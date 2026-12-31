# Lava windows

`lava_windows` owns local buffers, jumps and tab layouts for the Copper editor.
The application chooses the workspace root, handles input, and tracks visual
scroll offsets by pane ID. Each buffer owns a single `lava_edit.Editing` so
different panes can share text and its revision history. Snippet fields also
belong to their buffer, so jumping between documents keeps sessions separate.

## Layout

`Workspace.new()` starts with one unnamed buffer and one pane. Call
`layout(area)` to get the active tab's panes in reading order. Each split
reserves one cell for a divider whenever there is room. A pane can have zero
width or height on a tiny terminal. Rendering should clip to its rectangle.

- `split(true)` opens a pane on the right. `split(false)` opens one below.
  The new pane receives focus. `focus` accepts h, j, k and l for geometric
  movement, w and W for cycling, and p for the previous pane in this tab.
- `begin_drag(x, y)` captures the divider hit in the latest layout.
  Use `drag(x, y)` until `end_drag()`. `adjust(delta)` changes the active
  child's share in percentage points. `balance()` restores 50/50 splits.
- Tabs keep their own trees. `close_pane()` and `close_tab()` refuse to
  remove the last pane and tab respectively. Neither discards a buffer.
  `tab_only()` keeps all splits in the current tab. `move_tab(i)` moves
  that tab to a zero-based index, clamped to the last available position.
- Pane IDs stay stable. Buffer indices are dense and change on removal.
  Obtain a new layout after closing a buffer. Reacquire borrowed buffer
  handles after operations that can invalidate workspace storage.
- `switch_to` automatically remembers the previous buffer and byte offset.
  Call `remember()` before a same-buffer jump. Saved cursor positions use
  fixed byte offsets. Stale offsets outside the text
  or inside a UTF-8 sequence fall back to the end of the document.

## Buffers and sessions

`titles()` and `tab_names()` use short labels with suffixes such as
`notes<2>` for name collisions. `names()` keeps full paths for commands.
`scratch("*Help*", text)` refreshes an existing unmodified help page.
Pages named with surrounding asterisks follow this rule. `cycle_buffer`
skips these pages unless they contain unsaved edits. `previous_buffer()`
switches to the last ordinary buffer. `close_buffer_at(i, force)` updates
all tabs and jump histories after removing a buffer.

`snapshot(mapping)` records tabs, focus, split proportions, and selections.
Each mapping entry translates a dense buffer index to a file index in the
saved session. `restore(snapshot, mapping)` takes the reverse mapping and
allocates fresh pane IDs. Use `usize.MAX` for a missing file or excluded
buffer. Affected panes show the current buffer instead. Restore validates
the full tree before replacing any live layouts. The snapshot omits text,
revision history, snippet state, and application-owned viewport offsets.

## Files

`open(path)` accepts regular UTF-8 files up to 64 MiB by reported size.
File paths receive lexical normalization before lookup and writing.
Supply paths relative to a consistent root or pass absolute paths.
A missing path creates an in-memory buffer. Opening a file never writes
it. Explicit saves follow Lava's logical-line model, including the final
terminator for files originally lacking one. A file containing CRLF is
written with CRLF on each line. Invalid UTF-8 is rejected before switching
buffers.

`save("")` writes the current named file. A nonempty argument names the
destination. Regular saves check the previously read contents with a
64-bit fingerprint and reject overwriting a different existing file.
`save_force` bypasses those two checks. Both reject a destination held by
another open buffer under the same normalized path, symbolic links, and
replacement of hard-linked files. Only successful saves mark revisions
clean. `close_buffer(false)` preserves dirty buffers.

`save_all(force)` writes dirty named files in buffer order. It leaves
scratch buffers untouched and returns the number of written files on
success. The first error stops the operation and earlier writes remain
on disk. `reload(force)` rereads the active file. Without force it
rejects dirty buffers. A failed read leaves edits intact in either mode.

New files use exclusive creation. Existing files are replaced by renaming
a flushed and closed sibling file. Replacement requests the old rwx mode,
subject to umask. Ownership, ACLs and extended attributes are not copied.
The content check is not a lock against concurrent writers. Use ordinary
local directories without concurrent changes to path components.

## Folding

Each buffer owns its folds. `fold(name, argument)` runs the named command
and returns a status message. Closing a parent remembers its nested folds.
Moving into hidden text and calling `sync_folds()` opens enclosing folds.
The editor keeps its text and undo history untouched.

| Keys | Commands |
| --- | --- |
| `za`, `zc`, `zo` | `FoldToggle`, `Fold`, `Unfold` |
| `zM`, `zR` | `FoldAll`, `UnfoldAll` |
| `zj`, `zk` | `FoldNext`, `FoldPrev` |
| `z1` through `z5` | `FoldLevel` accepts levels 1 through 9 |

`FoldComments`, `FoldImports` and `FoldRegions` add to the current folds.
Groups of line comments and imports require at least three consecutive
lines. Detection also handles braces, indentation, Markdown and Org
headings, block comments and explicit region markers.

Call `fold_signs(first, rows)` with a document line and a visible row
count. The renderer reads `folds.closed` for disjoint collapsed ranges
and `folds.signs` for candidate headers. Both lists use zero-based,
inclusive line numbers in `Selection.anchor` and `Selection.caret`.
The anchor stays visible. Fold positions follow row numbers. Editing
text above a fold can change which text falls inside it.

For more than 300 lines, gutter scans skip collapsed bodies and include
80 surrounding rows on either side of the viewport. Above 3,000 lines,
explicit fold commands search up to 1,200 rows on either side of the
cursor, matching Lava's search window. A fold crossing a scan boundary
can be missed. Lines larger than 16 KiB including their line terminator
are skipped during detection to bound the cost of minified input.
