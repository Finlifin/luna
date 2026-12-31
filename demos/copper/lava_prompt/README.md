# Lava minibuffer

`Prompt` owns one editable UTF-8 line and two in-memory histories. Reuse it
across requests. Call `start` with `':'` for Ex, `'/'` for forward search,
or `'?'` for backward search. Supply the active kernel's command catalog
(`name\tannotation` per row), workspace root and optional `.buffers` list.
Search requests can pass an empty catalog.

Pass each decoded event to `handle`. On `.stay`, read `value()` before the
next mutation to update incremental search. On `.cancel`, restore the
previous view. Only `.submit(text)` commits a history entry and yields owned
text for execution by the caller. The caller redraws the underlying panel
before calling `draw` with its full rectangle, including the echo row.

| Keys | Action |
| --- | --- |
| Up, Down | Walk prefix history and restore the draft |
| Right, End, C-f, C-e at end | Accept the history hint |
| C-a, C-e, C-b, C-f, M-b, M-f | Move to line edges, by cluster or by word |
| C-u, C-k, C-w, C-y | Kill left, right or previous word, yank the last kill |
| C-n, C-p, M-n, M-p, Shift-Tab, wheel | Move through the candidate list |
| Tab | Complete the verb, then its argument. Descend into directories |
| C-l, M-Backspace | Go up one directory in a path argument |
| Return, C-j, C-m | Submit the text or the explicitly selected candidate |
| Escape, C-g, C-c, C-d at end | Cancel |

File completion reads at most 32,768 entries from a local directory and
caches that listing until changing directories or starting a new request.
It skips names that cannot be represented on one UTF-8 input line. A typed
path remains literal on Return unless a candidate was explicitly chosen.
The editor supplies previews and handles file operations. Histories keep up
to 100 distinct entries each for Ex and search for the lifetime of the prompt.
