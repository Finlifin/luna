# Flurry for Visual Studio Code (`vscode-flurry`)

Official Visual Studio Code language extension for the **Flurry** programming language (`.fl`), powered by the `luna` language server.

## Features

- **Lexical & Semantic Highlighting**:
  - Complete TextMate grammar covering `--` line comments, `--%` formatter directives, nested `{- ... -}` block comments, raw strings (`@builtin.str.raw { ... }`), string interpolation (`$var` / `${...}`), radix & typed-suffix numbers, `BitVec` literals (`0b'...'`), take views (`'bitvec`, `'tag_name`, `'old`, `'attribute`, `'type`, `'intrinsic`, `'tuple_enumerate`, `'tuple_indexed`, `'cell`, `'refcell`, `'unfold`, `'fold`), `%` / `~<...>` staged splices, `^attr` attributes, `impl:name` / `derive:name`, `case` views, and all current Flurry keywords and builtin types (`NoReturn`, `Any`, `Integer`, `Float`, `Symbol`, `f16`, `bf16`, `BitVec`, `Array`, `Slice`, `Tuple`, etc.).
  - Character literals such as `'a'`, `'"'`, `'🦀'` and `'\x{22}'` have separate
    character and escape scopes. Template bodies, macro arguments and token
    buffers use the same rules, including inside string interpolation.
    The grammar treats `@builtin.str.raw` and `@builtin.str.raw_aligned` blocks
    and their short forms `@raw` and `@raw_aligned` as verbatim text. TextMate
    cannot resolve renamed imports or detect shadowing of these short names.
  - Full semantic tokens from the language server.
- **Diagnostics**: Live lexical, syntax, early-resolution, and HIR lowering diagnostics across multi-file packages, standalone `.fl` files, and the 6 Flurry sysroot packages (`builtin`, `meta`, `build`, `attrs`, `verification`, `std`), with an optional setting (`flurry.diagnostics.ignoreNameResolutionErrors`) to suppress name-resolution (`E4xxx`) diagnostics while keeping syntax and HIR diagnostics.
- **Navigation & Refactoring**:
  - Go to Definition / Go to Declaration (including cross-file modules, `use` paths, `impl use`, struct fields, enum variants, `case` views, `impl` methods, and sysroot declarations)
  - Find All References & Document Highlights (read/write classification)
  - Document Outline (`Ctrl+Shift+O`) & Workspace Symbol Search (`Ctrl+T`)
  - Safe Rename (`F2` with `prepareRename` validation)
- **Authoring Assistance**:
  - Hover signatures & extracted `---` / `{- ... -}` documentation comments
  - Context-aware Completion (`.` member/module projection, `'` take views, `--%` directives, and lexical/prelude scope bindings)
  - Signature Help (`(`, `,`)
  - Non-blocking Folding Ranges & Idiomatic Flurry Snippets
- **Non-Blocking Code Formatting**: Built-in `Format Document` (`Shift+Alt+F`) and `Format on Save` backed by the selected `luna` formatter (`flurryfmt.fl` discovery and `--%` directives). Formatting runs on a dedicated fast path in the server independent of HIR analysis, settles immediately on VS Code cancellation/timeout (`flurry.format.timeoutMs`), and falls back cleanly to `luna fmt` when LSP is disabled.

## Zero External Dependencies

`vscode-flurry` uses a self-contained Node.js JSON-RPC 2.0 `Content-Length` client (`src/lsp_client.js`) and requires **no `npm install` step** to run or install.

## Installation & Server Discovery

1. Install `luna` on your `PATH`, or configure `flurry.anar.path` in VS Code
   Settings. When starting the language server, the extension resolves `luna`
   in the following order:

   1. Explicit `flurry.anar.path` setting (supports `~` and `${workspaceFolder}`).
   2. Optional `LUNA_BIN` environment variable override.
   3. `luna` (`luna.exe` on Windows) on `PATH`.

   Standalone `luna` auto-discovers its sysroot and cache relative to its own
   binary; set `flurry.anar.sysroot` only when overriding the sysroot
   explicitly. After updating `luna` or changing settings, run
   **Flurry: Restart Language Server** and check the output channel for the
   executable and arguments.
2. Install locally into VS Code (copy or symlink into `~/.vscode/extensions/`):
   ```bash
   ln -sfn /path/to/luna/support/vscode-flurry ~/.vscode/extensions/flurry-lang.vscode-flurry-0.2.2
   ```
   Or launch an Extension Development Host directly:
   ```bash
   code --extensionDevelopmentPath=/path/to/luna/support/vscode-flurry /path/to/luna
   ```

## Editing several files with Neo

Open the defining package and each consumer you want to rename across. Neo
checks for conflicts in the open packages before returning edits. Unopened
downstream packages are outside this search. If another tool edits the workspace
while a rename is pending, wait for the writes to finish and retry with F2.

Open documents supply their unsaved text. Changes to other files on disk reach
the server through file watchers. Formatting results are discarded if the
document changes or reopens before the reply arrives.

## Extension Settings

| Setting | Default | Description |
|---|---|---|
| `flurry.anar.enable` | `true` | Enable the Flurry language server. |
| `flurry.anar.path` | `""` | Path to the `luna` executable (supports `~` and `${workspaceFolder}`). Empty resolves from `LUNA_BIN` or `PATH`. |
| `flurry.anar.sysroot` | `""` | Optional explicit path to the Flurry sysroot directory. Empty lets `luna` auto-discover its sysroot. |
| `flurry.anar.extraArgs` | `[]` | Additional CLI flags passed to the language server. |
| `flurry.diagnostics.ignoreNameResolutionErrors` | `false` | Suppress name-resolution diagnostics (`E4xxx`, e.g. unresolved identifiers/imports) while keeping lexical, syntax, and HIR diagnostics. |
| `flurry.format.enable` | `true` | Enable document formatting through the language server (or `luna fmt` when LSP is disabled). |
| `flurry.format.timeoutMs` | `5000` | Maximum wait time (ms) for formatting requests before cancelling cleanly so saving never hangs. |
| `flurry.trace.server` | `"off"` | Trace JSON-RPC traffic (`"off"`, `"messages"`, `"verbose"`) in the output channel. |

## Verification

To run the smoke test and tokenize fixtures with VS Code's TextMate engine,
install the test dependencies and run the suite from the extension directory.

```bash
cd support/vscode-flurry
npm install
npm test
```

The smoke test also runs on its own from the repository root without npm dependencies.

```bash
node support/vscode-flurry/test/smoke_test.js
```

Set `LUNA_BIN` to an explicit `luna` executable when validating the live
protocol. An invalid explicit path fails rather than falling back to `PATH`.
Without `LUNA_BIN`, the smoke test resolves `luna` from `PATH` and skips the
live portion if none exists.

The `flurry.anar.*` setting names are retained for compatibility. Stage-0
provides syntax, early resolution and HIR diagnostics. Neo can also report
type and verification errors. A semantic request made during the first
workspace check can wait for that check to complete.
