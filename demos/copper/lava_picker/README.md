# Lava pickers

The editor owns one `Picker` for temporary prompts and a separate one for the
file tree. Call `draw` with the available rectangle. Mouse hit testing uses
the last rendered rows. `handle` returns `Choice.stay`, `cancel`, `pick` (the
original list index), or `open` (an absolute path and a zero-based line).
The caller can preview buffer or theme changes using `selected()` and restore
the previous selection on cancellation. List entries use a tab between the
searchable label and an optional right-aligned annotation.

- **Lists and files** accept space-separated terms in any order. A term can
  require a prefix (`^lib`, including a basename), suffix (`.fl$`), literal
  substring (`=lib`), or an exclusion (`!test`). An ASCII uppercase letter
  makes the query case-sensitive. Matches are ranked by exact name, prefix,
  initials, substring and subsequence, then by source order.
- **Live Grep** uses a single literal query. Pump `advance()` while `pending()`
  is true to scan a batch. Changing the query discards prior hits. Return
  waits for at least one result or the end of the scan.
- **Quickfix** uses Ctrl-Q in Find Files or Live Grep. The editor calls
  `Picker.quickfix()` to finish the current scan and return all filtered
  results in display order. No matches yield an empty string. Other picker
  modes return `null`. Each row is `absolute-path:line: text` with a one-based
  line number and either the relative filename or the displayed grep snippet.
  There is no header or trailing newline. Paths escape percent signs, colons,
  tabs and line breaks as percent codes. Use `lava_picker.quickfix_target(row)`
  to recover the path and zero-based line as `Choice.open` on Return.
- **Navigation** uses arrows, Ctrl-N / Ctrl-P, Alt-N / Alt-P, Shift-Tab,
  Page Up / Down, Home / End, the wheel, and left click. Tab completes a
  shared prefix or cycles the candidates. Ctrl-L removes a path segment.
  Escape or Ctrl-G cancels.
- **Dirvish** opens a directory or selects a file inside its parent.
  Use j/k, h/l, gg/G, H/L (history), gh/gr/gp (home, filesystem root,
  starting directory), r (refresh), Tab or zp (view), . or zh (hidden),
  / or zf (filter), and q (quit). Space, mm, t, v and U or uv mark,
  invert or clear selections. Sort by name, size or extension with on,
  os and oe. Reverse with or. The file manager is read-only. Marks are
  local to a listing and disappear on reload. It does not run Git or
  provide a file transfer ring.
- **Neo-tree** expands or collapses directories in place. Left also moves
  to the parent of a collapsed entry.

Workspace discovery walks the filesystem synchronously, up to 32,768 files
and 32,768 queued directories. Recursive searches skip dotfiles, target,
node_modules, __pycache__ and build-cache. Entries with non-UTF-8 names,
symlinks and special files are skipped. Grep skips files over 1 MiB, rejects
binary or invalid UTF-8 content, and stops at 4,096 hits. Ordinary previews
read up to 8 KiB, with at most 120 rows and 2,048 bytes per row. Search and
preview use the Flurry standard library without external helper processes.

Run `stage1 test demos/copper/lava_picker --sysroot library` from the repository
root. Tests use the package's own source files as read-only fixtures.
