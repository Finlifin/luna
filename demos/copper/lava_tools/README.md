# Lava buffer tools

`lava_tools` provides commands for a `silver_editor.Editor`. The caller owns the
command registry, the selected buffer and the picker. Pass the complete Ex body
without its initial colon to `command(editor, body)`. A missing return value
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
| Select or replace occurrences | `MCSkip`, `MCReplaceAll replacement text` |
| Surround | `Surround )`, `SurroundChange )]`, `SurroundDelete ]` |
| Merge conflicts | `GitConflictNextConflict`, `GitConflictPrevConflict`, `GitConflictChooseOurs`, `GitConflictChooseTheirs`, `GitConflictChooseBoth`, `GitConflictChooseNone` |
| Flurry snippets | `Snippet main`, `SnippetExpand` after a trigger |
| Buffer completion | `complete(editor)`, then `accept(editor, candidate)` |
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
match at identifier boundaries. `MCSkip` selects the next occurrence and
wraps. `MCReplaceAll` requires nonempty literal replacement text and edits
all non-overlapping matches in one transaction. These commands keep one
active selection, without persistent secondary cursors.

Snippet triggers are `fn`, `main`, `struct`, `test`, `if`, `for`, `while`,
`match` and `todo`. Expansion inherits indentation and places the caret at
one editing point. Completion offers up to 100 unique words by proximity.
Each outline associates its display names with zero-based line numbers.
Diagnostics use lexical checks for mismatched delimiters, comments, strings,
merge markers, trailing whitespace and mixed indentation. These local tools
do not call an external formatter, language server, Git process or Nessa VM.
