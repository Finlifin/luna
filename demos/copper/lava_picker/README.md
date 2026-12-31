# Lava pickers

The editor owns one `Picker` for temporary prompts and a separate one for the
file tree. Call `draw` with the available rectangle. Mouse hit testing uses
the last rendered rows. `handle` returns `Choice.stay`, `cancel`, `pick` (the
original list index), or `open` (an absolute path and a zero-based line).
The caller can preview buffer or theme changes using `selected()` and restore
the previous selection on cancellation. Both labels and right-aligned
annotations are searchable. A second tab can introduce multiline preview
text. Supply the current preview on demand via `preview_text(text)`, with
a `>> ` marker for the focus line. `position()` and `move_to(i)` use filtered
indices. `hit(i)` returns the corresponding original index.

- **Lists and files** accept space-separated terms in any order. A term can
  require a prefix (`^lib`, including a basename), suffix (`.fl$`), literal
  substring (`=lib`), or an exclusion (`!test`). An ASCII uppercase letter
  makes the query case-sensitive. Matches are ranked by exact name, prefix,
  initials, substring and subsequence, then by source order.
- **Live Grep** uses a trimmed literal query. `selected_column()` gives the
  zero-based display column for the editor. Long lines scroll to the hit.
  Adjacent hits can reuse the visible preview window. Pump `advance()` while `pending()`
  is true to scan a batch. Changing the query discards prior hits. Return
  waits for at least one result or the end of the scan.
- **Quickfix** uses Ctrl-Q in Find Files or Live Grep. The editor calls
  `Picker.quickfix()` to finish the current scan and return all filtered
  results in display order. No matches yield an empty string. Other picker
  modes return `null`. Each row is `absolute-path:line:column: text` with
  one-based coordinates and either the relative filename or the displayed grep snippet.
  There is no header or trailing newline. Paths escape percent signs, colons,
  tabs and line breaks as percent codes. Use `lava_picker.quickfix_target(row)`
  to recover the path and zero-based line as `Choice.open`, and
  `quickfix_column(row)` to read the display column. Older rows without
  a column are accepted. For other sources use `quickfix_row(path, line,
  column, content)` with zero-based coordinates.
- **Navigation** uses arrows, Ctrl-N / Ctrl-P, Alt-N / Alt-P, Shift-Tab,
  Page Up / Down, Home / End, the wheel, and left click. Tab completes a
  shared prefix or fills in the selection. Return or Ctrl-M accepts.
  Escape, Ctrl-G or Ctrl-D cancels. Ctrl-C clears the query.
- **Editing** uses Ctrl-A / Ctrl-E for the ends, Ctrl-B / Ctrl-F or Left /
  Right for graphemes and Alt-B / Alt-F for words. Ctrl-L removes a path
  segment. Ctrl-W, Alt-D and Ctrl-U cut text. The editor can share the
  kill ring with `insert_text(text)` and `take_killed()`.
- **Dirvish** opens a directory or selects a file inside its parent.
  F or gf searches recursively, Return confirms the filter, gd selects
  the result in its parent and another Return opens it. Use j/k, h/l, gg/G, H/L (history), gh/gr/gp (home, filesystem root,
  starting directory), r (refresh), Tab or zp (view), . or zh (hidden),
  / or zf (filter), and q (quit). Space, mm, t, v and U or uv mark,
  invert or clear selections. Sort by name, size or extension with on,
  os and oe. Reverse with or.
- **Ranger operations** use yy and dd to queue a copy or move, ya and da
  to append, uy to clear the queue and pp to paste. yp, yd and yn copy
  a path, directory or name to the register. Use % or cf to create a file,
  + or mk for a directory. Rename with cw or R (empty), I or A (current
  name), or a (preserve extension). D or dD requests deletion of the
  marked items or current selection.
- **Neo-tree** expands or collapses directories with Return, o or l. Left,
  Backspace or h goes to the parent or collapses an open directory.
  H toggles hidden entries. R refreshes. a creates, r renames and d
  requests deletion. Escape or Ctrl-W returns focus. q closes the tree.
  `tree_reveal(path)` expands the selected file's ancestors.

A trailing slash creates a directory and nested names create missing
parents. Escape cancels. Deletion requires y and accepts regular files
and empty directories only. Pass open paths to `protect_open(paths)`
before mutations to block renaming, moving or deleting those paths or
their ancestors. This check uses normalized names and does not resolve
filesystem aliases.

Copy and move append `_copy` on collision. Renaming uses Linux
`renameat2` with `RENAME_NOREPLACE`. Forced overwrite and cross-device
moves are unavailable. Transfers are synchronous. Failed batches can
leave completed items or partial destinations. Copies reject symlinks,
special files and nesting deeper than 64 levels. The browser does not
invoke Git, remote services or external helper processes.

## Scan budgets and tests

Pump `advance()` while `pending()` is true. Each filesystem page visits
up to 24 directories or 512 entries. There is no global recursive file
count cap. Call `stop_scan()` when leaving to release the directory handle.
Local recursive searches apply nested UTF-8 `.gitignore` files up to
1 MiB from the search root downward. They prune ignored directories and
honor negations within visited directories. They do not inspect the Git
index, global excludes or ancestor ignore files outside the search root.
Recursive searches skip dotfiles by default, target, node_modules,
`__pycache__` and build-cache. Entries with non-UTF-8 names, symlinks and
special files are skipped. Grep scans up to 32 files per batch, skips
files over 1 MiB, rejects binary or invalid UTF-8 content, and stops at
4,096 hits. Ordinary previews read up to 8 KiB, with at most 120 rows
and 2,048 bytes per row.

Run `stage1 test demos/copper/lava_picker --sysroot library -Z backend=tpde -O 0`
from the repository root. Search tests use package sources as read-only
fixtures. File management tests create temporary directories.
