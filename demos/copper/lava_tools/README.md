# Lava buffer tools

`lava_tools` provides commands for a `silver_editor.Editor`. The caller owns the
command registry, the selected buffer and the picker. Store a
`SnippetSession.new()` per buffer and call `session.command(editor, body, path)`.
The Ex body omits the initial colon. The standalone `command(editor, body)`
defaults to Flurry syntax and discards the session after each call.
A missing return value
lets the next command handler try. A present string is the user-facing status,
including failures. After an edit, record the new revision with
`editing.checkpoint()` when using Lava's branching history.

| Operation | Accepted body or API |
| --- | --- |
| Replace | `s/old/new/`, `%s/old/new/g`, `2,$substitute#(foo)#<\1>#gi` |
| Lines | `sort`, `sort!`, `trim`, `Indent`, `Outdent`, `Comment`, `Duplicate` |
| Move a line or selected lines | `MoveLineUp`, `MoveLineDown` |
| Split or join a bracketed expression | `TSJToggle`, `TSJSplit`, `TSJJoin` |
| Change the next token on the line | `DialIncrement`, `DialDecrement` |
| Unified diff navigation | `DiffNextHunk`, `DiffPrevHunk` |
| Multiple selections | `MCAddNext`, `MCSkip`, `MCSelectAll`, `MCAddUp`, `MCAddDown`, `MCClear` |
| Bulk editing | `MCInsert replacement text`, `MCReplaceAll replacement text` |
| References | `illuminate-next-ref`, `illuminate-prev-ref` |
| Comments | `Comment`, `comment-toggle-block`, `comment-toggle-block-visual` |
| Local inspection | `cmp-signature-help`, `TSInspect`, `TSNode` |
| Heading and checkbox tasks | `org-todo` |
| Surround | `Surround )`, `SurroundChange )]`, `SurroundDelete ]` |
| Merge conflicts | `GitConflictNextConflict`, `GitConflictPrevConflict`, `GitConflictChooseOurs`, `GitConflictChooseTheirs`, `GitConflictChooseBoth`, `GitConflictChooseNone` |
| Snippets | `snippets(path)`, `Snippet main`, `SnippetExpand`, `snippet-jump-next`, `snippet-jump-prev` |
| Completion | `complete_for(editor, path)`, then `accept_for(editor, candidate, path)` |
| Symbols | `outline(editor, false)`, `aerial-next-symbol`, `aerial-prev-symbol` |
| Task comments | `outline(editor, true)`, `todo-next`, `todo-prev` |
| Diagnostics | `trouble(editor)`, `trouble-next`, `trouble-prev` |

Each edit publishes a single undo entry. Substitutions use the repository's
Flurry regex engine on each addressed line. The default range is the cursor
line or the whole lines of a selection. Addresses accept decimal line numbers,
`.`, `$`, a comma-separated pair, `'<,'>` and `%`. Flag `g` replaces all
matches per line. Flag `i` folds unescaped ASCII letters outside character
classes, and `I` forces case sensitivity. Replacements support `&`, `\0` to
`\9`, escaped separators, tabs and newlines. Captures that split UTF-8 scalars
are rejected before editing. Sorting and trimming default to the full buffer.
Opening surround delimiters request a space on each side. Conflict resolution
understands ordinary and diff3 markers and only edits the active buffer.

The split/join scanner chooses the innermost pair of parentheses, brackets
or braces around the caret, or the next pair on that line. It splits after
top-level commas and semicolons, preserves nested expressions and quoted
commas, and conservatively skips nodes containing comment markers. Joining
removes whitespace around the top-level items while preserving punctuation.
Dial handles signed decimal and hexadecimal integers, common Boolean and
keyword pairs, comparisons and logical operators.

Diff navigation wraps between `@@ -… +… @@` headers in the active patch.
Occurrence commands use the selection or word at the caret. Whole words
match at identifier boundaries. `MCSkip` advances the primary selection.
`MCReplaceAll` requires nonempty text and replaces all non-overlapping matches.
`MCInsert` edits only active selections, leaving a caret at the end of each
insertion. An empty argument deletes selected text. A host can forward
typing via `session.insert_all(editor, text)` and dismiss secondary cursors
with `session.clear_multi()`. If the revision or primary selection differs
from the last operation, the next insertion declines the stale ranges.
Vertical cursors use Silver's display columns, including wide characters.
`session.cursor_count(editor)` and `session.cursor(editor, index)` expose the
active ranges in document order. Adjacent selections that collapse to the
same position after deletion leave a single caret.

Snippet triggers depend on the file extension. Flurry, Nessa, Rust, Python,
JavaScript, TypeScript, C, C++, Go, shell and Markdown have built-in
templates. The picker lists the triggers for the current buffer.
Expansion inherits indentation and line endings. `session.active()` and
`session.jump(editor, backward)` allow host key bindings to visit editable
fields. A change outside the active field invalidates the session.
Fields are independent, including repeated names in C declarations.

Completion combines nearby buffer words, triggers and language keywords.
Paths such as `./src/` and `../package.f` are resolved relative to the edited
file and replace only the final component. Results are capped at 100.
Each outline associates display names with zero-based line and byte offsets
in `lines` and `columns`. Convert offsets to screen coordinates with
`editor.position_at`. Diagnostics use lexical checks for mismatched
delimiters, comments, strings, merge markers, trailing whitespace and
mixed indentation. Local token inspection and signature help also use
lexical scans, so they cannot resolve types, overloads or imports.
No external parser, formatter, language server, Git process or Nessa VM is
required by this package.
