# Flurry for Visual Studio Code (`vscode-flurry`)

Official Visual Studio Code language extension for the **Flurry** programming language (`.fl`), powered by `luna lsp` and its internal [`anar`](../../compiler/anar) service.

## Features

- **Lexical & Semantic Highlighting**:
  - Complete TextMate grammar covering `--` line comments, `--%` formatter directives, nested `{- ... -}` block comments, raw strings (`@builtin.str.raw { ... }`), string interpolation (`$var` / `${...}`), radix & typed-suffix numbers, `BitVec` literals (`0b'...'`), take views (`'bitvec`, `'tag_name`, `'old`, `'attribute`, `'type`, `'intrinsic`, `'tuple_enumerate`, `'tuple_indexed`, `'cell`, `'refcell`, `'unfold`, `'fold`), `%` / `~<...>` staged splices, `^attr` attributes, `impl:name` / `derive:name`, `case` views, and all current Flurry keywords and builtin types (`NoReturn`, `Any`, `Integer`, `Float`, `Symbol`, `f16`, `bf16`, `BitVec`, `Array`, `Slice`, `Tuple`, etc.).
  - Full semantic tokens from `luna lsp`.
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
- **Non-Blocking Code Formatting**: Built-in `Format Document` (`Shift+Alt+F`) and `Format on Save` backed by `compiler/fmt` (`flurryfmt.fl` discovery and `--%` directives). Formatting runs on a dedicated fast path in `luna lsp` independent of HIR analysis, settles immediately on VS Code cancellation/timeout (`flurry.format.timeoutMs`), and falls back cleanly to `luna fmt` when LSP is disabled.

## Zero External Dependencies

`vscode-flurry` uses a self-contained Node.js JSON-RPC 2.0 `Content-Length` client (`src/lsp_client.js`) and requires **no `npm install` step** to run or install.

## Development & Local Installation

1. Build `luna`:
   ```bash
   cargo build --release -p luna
   # or:
   python3 -B development/cargo.py build --release -p luna
   ```
2. Install locally into VS Code (copy or symlink into `~/.vscode/extensions/`):
   ```bash
   ln -sfn /path/to/luna/eco/vscode-flurry ~/.vscode/extensions/flurry-lang.vscode-flurry-0.2.0
   ```
   Or launch an Extension Development Host directly:
   ```bash
   code --extensionDevelopmentPath=/path/to/luna/eco/vscode-flurry /path/to/luna
   ```

## Extension Settings

| Setting | Default | Description |
|---|---|---|
| `flurry.anar.enable` | `true` | Enable the `luna lsp` (`anar`) language server. |
| `flurry.anar.path` | `""` | Explicit path to `luna`, launched as `luna lsp --stdio` (auto-discovers `target/cargo/{release,debug}`, `target/{release,debug}`, dev cache, and `PATH` when empty). |
| `flurry.anar.sysroot` | `""` | Explicit path to Flurry's `library/` directory (auto-discovered when empty). |
| `flurry.anar.extraArgs` | `[]` | Additional CLI flags passed to `luna lsp`. |
| `flurry.diagnostics.ignoreNameResolutionErrors` | `false` | Suppress name-resolution diagnostics (`E4xxx`, e.g. unresolved identifiers/imports) while keeping lexical, syntax, and HIR diagnostics. |
| `flurry.format.enable` | `true` | Enable document formatting through `luna lsp` (or `luna fmt` when LSP is disabled). |
| `flurry.format.timeoutMs` | `5000` | Maximum wait time (ms) for formatting requests before cancelling cleanly so saving never hangs. |
| `flurry.trace.server` | `"off"` | Trace JSON-RPC traffic (`"off"`, `"messages"`, `"verbose"`) in the output channel. |

## Verification

```bash
LUNA_BIN=./target/cargo/release/luna node eco/vscode-flurry/test/smoke_test.js
```

Set `LUNA_BIN` to the executable built for the current checkout when validating
the live protocol. An invalid explicit path fails rather than falling back to an
older workspace binary. Without it, the smoke test discovers a binary and skips
the live portion if none exists.

The `flurry.anar.*` setting names are retained for compatibility. Navigation and
diagnostics use syntax, early resolution, and HIR evidence, not the full
elaboration pipeline.
