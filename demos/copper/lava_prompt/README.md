# Lava minibuffer

Reuse one `Prompt` across requests. `start(prefix, initial, commands, root)`
starts a new input line and resets the active selection. The exported
`Line` provides the same grapheme-aware editing and cursor painting for
other components.

| Prefix | Mode | Optional data supplied by the editor |
| --- | --- | --- |
| `:` | Ex command and argument completion | `.buffers`, `.themes`, `.options`, `.recent` |
| `x` | M-x command selection | The same active command catalog as Ex |
| `/`, `?` | Forward and backward search | `.source`, `.origin`, `.ignore_case`, `.smart_case` |
| `r`, `R` | Query replace and replacement text | Plain text without candidates |

## Candidates

Pass `Kernel.completions()` as the command catalog. Each row contains
tab-separated name, summary with key hints, kind, owner and canonical
name. Short `name\tannotation` rows also work. Ex and M-x show commands
and aliases. The Ex list also groups qualified names into families. Tab
opens the appropriate argument list, including registered subcommands,
paths, open buffers, themes, shell suggestions, help topics, key bindings,
extensions eligible for activation or deactivation and boolean settings.

Buffer and theme rows accept `name\tdetail`. Options use
`name\tcurrent value` and offer both positive and `no` forms. Recent paths
augment the first directory listing. Directory completion caches at most
32,768 entries until changing directories or starting a new request. It
skips names that cannot be represented on one UTF-8 input line.

Whitespace separates query terms that can match in any order. Use
`^prefix`, `suffix$`, `=literal` or `!exclude` to constrain matching.
A capital ASCII letter makes a term case sensitive. Name matches rank
above annotation matches. Recent Ex commands rise in the empty list.

## Interaction

Redraw the panel before calling `draw` with its full rectangle, including
the echo row. Pass the same rectangle to `handle(event, .area = rect)`
for mouse selection and page navigation. The popup shows up to 12 rows.

| Keys | Action |
| --- | --- |
| Up, Down | Walk prefix history and restore the draft |
| Right, End, C-f, C-e at end | Accept the history hint |
| C-a, C-e, C-b, C-f, M-b, M-f | Move to line edges, by cluster or by word |
| C-u, C-k, C-w, C-y | Kill left, right or previous word, yank the last kill |
| C-n, C-p, M-n, M-p, Shift-Tab, wheel | Move through candidates |
| PageUp, PageDown, M-v, C-v | Move by one visible page |
| C-s, C-r | Select search hits or recall the last query on empty input |
| Tab | Complete a candidate, enter an argument list or descend into a directory |
| C-l, M-Backspace | Go up one directory in a path argument |
| Return, C-j, C-m | Submit |
| Escape, C-g, C-c, C-d at end | Cancel |

On `.stay`, inspect `value()` and `preview()` before the next mutation.
The latter returns the full explicitly selected candidate or an empty
string. `count()`, `selected()` and `candidate(index)` expose the active
batch. Search tracks the total match count and keeps up to 256 previews
around the next match. Crossing a batch boundary refreshes the previews.
`match_offset()` returns the byte offset of a manually selected hit,
including after submission. Search starts exclusively from `.origin`
and wraps. Case folding affects ASCII only.

The caller restores the original view on `.cancel`. Only `.submit(text)`
commits a history entry and yields owned text. Untouched file, buffer
and theme arguments retain their typed values, with home expansion on
file submission. M-x submits the highlighted command. Ex accepts the
highlighted Telescope subcommand for a nonempty partial argument.

Use `history_entries(search)` and `restore_history(search, data)` for
oldest-first snapshots of the most recent 100 distinct entries. Ex and
M-x share command history. Forward search, backward search and the query
step of query replace share search history. Replacement text has a
separate in-memory history.
