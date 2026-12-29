# Proposal 0011 — Agent-Friendly Luna CLI, Semantic Queries, Test Rendering, and Native MCP Server

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0011-luna-agent-cli-and-mcp.md)

2026-12-13 · Phased implementation · Built for the pure-FCU `luna` single-binary toolchain, complementing [FL3 symbol mangling](0009-symbol-mangling.md) and [native debug information](0010-debug-information.md).

**Current Scope.** This proposal specifies the unified output contract, structured diagnostic schema, modernized `luna test` renderer, virtual file overlays, semantic query and inspection subcommands (`query {outline, expand, symbol, def, refs, impls, type, item, verify}`, `dev dump`, `explain`, `eval`, `refactor rename`), and native stdio MCP server (`serve mcp`) that allow `luna` to serve human developers and AI coding agents through a single toolchain binary. Every capability builds directly on the existing pure-FCU compilation pipeline (`Fcu`, `SemanticPool`, `DenseDeclTable`, `FnVerificationSummary`, zero-copy `.flimg` package images, and `fcu_iir`). No parallel frontend is introduced, and the retired legacy NIR pipeline is not restored.

> **CLI Alignment Note (`compiler-neo` Stage-1 `luna`).** The redesigned `compiler-neo` `luna` CLI organizes the command surface into orthogonal namespaces (`pkg {add, tree, lock, info}`, `query {outline, expand, symbol, def, refs, impls, type, item, verify}`, `refactor rename`, `eval`, `explain`, `serve {lsp, mcp, rpc}`, `dev {dump, demangle, symbolize, help-z}`), replaces `--no-ansi` with `--color <auto|always|never>`, replaces `--pkg` with `-C, --dir <PATH>`, replaces `--build-target`/`--target-cpu`/`--member` with `--target`/`--cpu`/`--package`, and consolidates compiler-internal knobs under `-Z <KEY[=VAL]>` (discoverable via `luna dev help-z`). Stage-0 Rust `luna` retains the earlier top-level spellings during bootstrap.

---

## 1. Motivation and Design Principles

### 1.1 Why Flurry Requires a Semantic-Level Agent Toolchain

Flurry is a newly designed systems programming language with an unusually cohesive set of static and compile-time mechanisms, and it is **not represented in the pretraining corpora of mainstream large language models**. Relying solely on traditional human-oriented terminal output forces coding agents to operate by textual heuristics and trial-and-error across five structural blind spots that plain text search cannot resolve:

1. **Language Conventions and Syntactic Boundaries**
   Flurry does not provide `Option` or `Result` standard-library enums; instead it uses language-native optional types `?T` and error-qualified types `!E T` / `![E1, E2] T` (see [Error Handling](../algebraic-effect-and-delimited-continuation/error-handling.md)). All module and item paths are dot-separated (`std.mem.Allocator`) rather than double-colon-separated. Error types are declared with `enum` in `PascalCase` ending with `Err` and `PascalCase` variants (for example `enum AllocErr { OutOfMemory, InvalidLayout, }`), whereas ordinary enum variants use `snake_case`. Generic parameters on `struct`, `enum`, `trait`, and ordinary `fn` declarations live in `where` clauses rather than angle-bracket declaration headers. Without direct access to compiler explanations, outlines, and machine-applicable diagnostics, an agent guessing from prior habits incurs repeated syntax and resolution round trips.

   ```flurry
   -- Idiomatic Flurry: dot-separated paths, native ?T and !E T, enum *Err with PascalCase variants
   use std.mem.Allocator;

   pub enum ParseErr {
       UnexpectedEof,
       InvalidDigit,
   }

   pub fn parse_first_digit(input: str) -> !ParseErr ?u8 {
       if input.len() == 0 {
           return error ParseErr.UnexpectedEof;
       }
       -- Native optional return without wrapper enum constructors
       let ch: u8 = input.byte_at(0);
       if ch >= 48 and ch <= 57 {
           ch - 48
       } else {
           null
       }
   }
   ```

2. **Two-Phase Compilation (`comptime` vs. `runtime`) Semantics**
   In Flurry, the same type can participate in both runtime and compile-time contexts (see [Two-Level Type System](../type/2-level-type.md)). User-invoked operations such as equality or hashing may be provided separately by a runtime `trait` and a `pure comptime trait`, with compile-time contexts preferring the latter without adding `comptime_` prefixes. Compiler protocol traits (such as pattern views or variadic collectors) use a single-trait two-phase strategy: comptime-phase members are marked with `^attrs.comptime_phase`, fulfilled by `impl` for runtime and `comptime impl` for compile time. Moreover, compile-time execution has **no pointers**—`comptime` methods operate on value-reference `self` semantics rather than `*self`. Lexical grep over source files cannot tell whether a method call resolves to an inherent `impl`, a runtime trait `impl`, or a `comptime impl`, nor why a trait bound fails in only one phase.

   ```flurry
   -- Two-phase protocol pattern: compiler selects the phase based on call context
   pub trait PatternView {
       fn match_len(self) -> usize;

       ^attrs.comptime_phase
       pure comptime fn match_len(self) -> usize;
   }
   ```

3. **Runtime-Dependent Types and the Allocator Paradigm**
   Allocating containers such as `Box`, `Vec`, and `String` carry their allocator through optional default type parameters and `quote` runtime-dependent parameters (see [Runtime-Dependent Types](../type/runtime-dependent-type.md)):

   ```flurry
   pub struct Buffer
   where
       T,
       .A: Type = std.mem.DefaultAllocator,
       requires A :- std.mem.Allocator,
       quote .allocator: lift *A = std.mem.DefaultAllocator.default,
   {
       ptr: *T,
       len: usize,
       cap: usize,
   }
   ```

   Under this paradigm, the default global allocator incurs zero per-instance storage overhead and eliminates `AllocErr` from the error row via `std.mem.DecideAllocErr(allocator)` (reducing `!DecideAllocErr(allocator) T` to `![] T`, i.e., `T`, with `builtin.control.runtime_abort()` on OOM). A custom allocator carries a distinct runtime identity `std.mem.Id<allocator>`, retains `![AllocErr]`, and synthesizes an environment delivery plan for methods and `Drop`. Because the effective return error row and implicit arguments depend on the compile-time identity of the supplied allocator expression, only the compiler's elaboration engine can answer what signature and error row apply at a specific call site.

4. **Error Rows and Algebraic Effect Rows**
   Error rows deduplicate and merge labels by identity (set-like), whereas algebraic effect rows preserve scoped-label multiplicity and handler routing order (see [Rows](../type/rows.md) and [Direct Passing](../algebraic-effect-and-delimited-continuation/direct-passing.md)). At any given call site, knowing which errors remain unhandled, which effects remain open, and which `implicit` / direct-passing capabilities are supplied from enclosing scopes cannot be reconstructed reliably from a single file's raw text.

   ```flurry
   pub enum IoErr {
       BrokenPipe,
       UnexpectedEof,
   }

   pub effect log(msg: str) -> void;

   pub fn emit_packet(payload: str) -> #log !IoErr usize {
       log(payload)#;
       if payload.len() == 0 {
           return error IoErr.UnexpectedEof;
       }
       payload.len()
   }

   pub fn run_logged(payload: str) -> usize {
       -- Effect handler eliminates #log; error handler eliminates !IoErr
       emit_packet(payload)# {
           log(msg) => resume,
       }! {
           IoErr.BrokenPipe => 0usize,
           IoErr.UnexpectedEof => 0usize,
       }
   }
   ```

5. **Affine Resources (`Once`) and Static Verification**
   Initialization tracking, affine move semantics (`Once`), partial field moves, re-initialization, failure-path cleanup, `Drop` responsibility transfer, memory effects, and reachability views are enforced by the FCU verification layer (see [Once, Clone, and Copy](../resource-management/once-clone-copy.md), [Memory Views](../resource-management/memory-views.md), and [Proposal 0012](0012-ho-dosl-nir-verification.md)). When verification rejects a function with an `E7xxx` diagnostic, an agent needs direct structured access to the function-level verification summary (`FnVerificationSummary`)—which bindings are moved, partially moved, or dropped, which memory effects were inferred, and what purity/safety tier applies—rather than inferring state transitions from prose alone.

   ```flurry
   pub struct Handle {
       fd: i32,
   }

   pub struct Session {
       primary: Handle,
       backup: Handle,
   }

   pub fn split_session(s: Session) -> Handle {
       -- Moves `s.primary` out; `s` is now partially moved
       let taken = s.primary;
       -- Only the remaining live field `s.backup` may still be moved or dropped;
       -- passing whole `s` here triggers an E7xxx partial-move verification error
       taken
   }
   ```

In addition, `luna test` historically emitted an internal debugging S-expression format (`(test-results ...)` and `(test-inventory ...)`). That format made terminal failure triage slow for human developers and forced external automation to maintain bespoke S-expression parsers. Standardizing test rendering alongside structured diagnostics removes that impedance mismatch for both audiences.

### 1.2 Core Design Principles

Every CLI subcommand, output mode, and MCP tool in this proposal adheres to five architectural invariants:

- **Bounded Output.** Diagnostics, API outlines, symbol searches, reference queries, macro expansions, and IR dumps all accept explicit budget limits (`--max-diagnostics`, `--max-items`, `--max-results`, `--max-lines`). Whenever truncation occurs, the response MUST surface explicit truncation metadata (`truncated: true` and `truncated_count` or `total_*` in structured modes, and an explicit truncation footer in text/Flurry modes). Information is never silently dropped, and unbounded dumps cannot accidentally overflow an agent's context window.
- **Strict Stream Separation (`stdout` vs. `stderr`).** `stdout` is reserved exclusively for the primary command payload or wire protocol frames (structured JSON/JSONL, Flurry outlines, test reports, or MCP NDJSON messages). Runtime trace logs, cache diagnostics, progress indicators, and unstructured internal warnings go strictly to `stderr`. Machine consumers MUST be able to parse `stdout` directly without stripping log prefixes.
- **Single Engine Serving Three Surfaces (LSP + CLI + MCP).** `luna lsp`, `luna query`/`outline`/`inspect`/`refactor`, and `luna mcp` share the same semantic backend: the live in-memory `anar::WorkspaceAnalyzer` index and the pure-FCU compiler (`fcu_driver`, `fcu`, `fcu_elab`, `fcu_verify`, and `.flimg` package images). Semantic queries read hot in-memory state and FCU artifacts first; whenever syntax or incomplete-edit errors prevent full FCU elaboration, queries degrade gracefully and explicitly disclose provenance (`"fcu_elab"` vs. `"hir_fallback"`). There is never a split-brain second frontend.
- **Zero-Pollution Speculation.** Virtual file overlays (`--overlay` / `--overlay-json`) and isolated temporary evaluation (`luna eval`) let agents type-check candidate edits, inspect modified outlines, query types on hypothetical code, or evaluate compile-time/layout expressions without mutating any file in the real workspace on disk.
- **Determinism and Reproducibility.** All structured lists are sorted by stable keys (canonical file path, source span start, qualified symbol name). Line and column coordinates are uniformly **1-based** across CLI and MCP (matching human diagnostics), and every JSON envelope carries an explicit `schema_version` integer to support forward-compatible evolution.

---

## 2. Unified Output and Execution Contract

### 2.1 Global Output Control Options

The following flags form the shared CLI contract integrated into `check`, `build`, `test`, `explain`, and the semantic query/inspection subcommands (each subcommand supports the subset relevant to its output domain):

| Option | Values and Default | Behavioral Contract |
|---|---|---|
| `-C, --dir <PATH>` | Directory path (default `.`) | Sets the project root for context-dependent commands (`pkg *`, `query *`, `refactor *`, `eval`). |
| `--format <fmt>` | `text` \| `concise` \| `json` \| `jsonl` (default `text`; `pkg info` defaults to `json`) | Selects the primary `stdout` output representation. Selecting `json` or `jsonl` implicitly disables all ANSI escape sequences regardless of TTY status and wraps payloads in a single-layer `schema_version: 1` envelope without double-escaping. |
| `--max-diagnostics <N>` | Positive integer (when omitted, uses command default or full set) | Caps the number of emitted diagnostics. Omitted entries are counted in `truncated_count`, while `error_count` and `warning_count` ALWAYS reflect the true untruncated totals. |
| `--color <mode>` | `auto` \| `always` \| `never` (default `auto`) | Controls ANSI color and terminal styling (`--color never` disables all ANSI escapes; `auto` honors `NO_COLOR` and TTY detection). |
| `-q, --quiet` | Boolean flag | Suppresses non-error informational notices and redundant progress output, retaining only essential results or error summaries. |
| `-Z <KEY[=VAL]>` | Repeatable internal knob | Sets compiler-internal options (`backend`, `hydrate`, `hydrate-mem-budget`, `fuel`, `no-sysroot`, `diag-order`, `diag-focus`, `lsp-ignore-resolve-errors`); list all keys via `luna dev help-z`. |

**Subcommand Format Matrix:**

| Subcommand | Supported `--format` Values | Default | Supports `--max-diagnostics` | Supports `--overlay` / `--overlay-json` |
|---|---|---|---|---|
| `luna check` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna build` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | No (disk build) |
| `luna test` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes (compile failures) | No (disk test target) |
| `luna query outline` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna query symbol\|def\|refs\|impls\|type` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna query item\|verify` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna query expand` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna dev dump <STAGE> <PATH>` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna explain` | `text` \| `concise` \| `json` \| `jsonl` | `text` | No | No |
| `luna eval` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna refactor rename` | `text` \| `concise` \| `json` \| `jsonl` | `text` | Yes | Yes |
| `luna pkg info` | `text` \| `concise` \| `json` \| `jsonl` | `json` | No | No |

### 2.2 Error Code Partitioning and Stage Mapping

Diagnostics follow the established error-code bases in `compiler/diagnostic/src/lib.rs`. The formatted prefix letter is determined by diagnostic severity (`E` for `Error`, `Note`, and `Help`; `W` for `Warning`), followed by a 4-digit decimal number (for example `E6012` or `W4001`):

| Code Range | Base Constant | `stage` Field Value | Compiler Stage Coverage |
|---|---|---|---|
| `1000..=1999` | `LEX_BASE` | `"lex"` | Lexical analysis, literals, comments, and operator whitespace rules |
| `2000..=2999` | `PARSE_BASE` | `"parse"` | Syntactic parsing, grammar productions, and structural error recovery |
| `3000..=3999` | `MACRO_BASE` | `"macro"` | Template macros, construction macros, and attribute/derive expansion |
| `4000..=4999` | `RESOLVE_BASE` | `"resolve"` | Package graph, dot-separated module paths, imports/re-exports, visibility, and name resolution |
| `5000..=5999` | `LOWERING_BASE` | `"lowering"` | AST-to-HIR lowering and syntactic desugaring |
| `6000..=6999` | `ELAB_BASE` | `"elab"` | FCU elaboration, type/normal-form/PTC solving, two-phase trait resolution, and comptime evaluation |
| `7000..=7999` | `VERIF_BASE` | `"verify"` | Initialization, affine moves, `Once`, partial moves, `Drop`, reachability, and memory-effect verification |
| `8000..=8999` | `BACKEND_BASE` | `"backend"` | IIR lowering, monomorphization, FL3 mangling, debug info, and LLVM code generation |
| Other / Unnumbered | — | `"general"` | Driver orchestration, CLI invocation, I/O, or unclassified diagnostics |

Agents can use `stage` and `code_num` directly for triage without regex-matching English message text: for instance, `stage == "parse"` indicates structural repair is required before trusting semantic queries, whereas `stage == "verify"` indicates a well-typed program that should be investigated with `luna inspect verify`.

### 2.3 Structured Diagnostic JSON Schema

`compiler/diagnostic` exposes a dependency-light plain data model (`StructuredDiagnostic`, `StructuredSpan`, `StructuredLabel`, `StructuredSuggestion`) without pulling heavy serialization frameworks into the core diagnostic crate. `luna::agent::format` renders these values through `anar::json::JsonValue` into `json`, `jsonl`, `concise`, and `text` outputs.

**Coordinate System Invariant.** Every structured source position emitted by the CLI or MCP server uses **1-based `line` and `col`** coordinates, paired with UTF-8 half-open byte offsets `[byte_start, byte_end)` within the file. Conversion between 1-based external coordinates and `anar`'s internal 0-based `LspPosition` occurs exclusively at the `luna::agent` boundary layer.

Canonical shape of a single diagnostic object:

```json
{
  "code": "E6012",
  "code_num": 6012,
  "stage": "elab",
  "severity": "error",
  "message": "mismatched error row: unhandled `AllocErr`",
  "file": "src/buf.fl",
  "span": {
    "file": "src/buf.fl",
    "line": 42,
    "col": 13,
    "end_line": 42,
    "end_col": 28,
    "byte_start": 1024,
    "byte_end": 1039
  },
  "labels": [
    {
      "span": {
        "file": "src/buf.fl",
        "line": 42,
        "col": 13,
        "end_line": 42,
        "end_col": 28,
        "byte_start": 1024,
        "byte_end": 1039
      },
      "message": "call may fail with `AllocErr` under custom allocator",
      "level": "error",
      "is_primary": true
    }
  ],
  "notes": [
    "allocator is not provably `std.mem.DefaultAllocator.default`"
  ],
  "helps": [
    "propagate `![AllocErr]` or use `std.mem.DecideAllocErr(allocator)` in the return type"
  ],
  "suggestions": [
    {
      "file": "src/buf.fl",
      "span": {
        "file": "src/buf.fl",
        "line": 40,
        "col": 30,
        "end_line": 40,
        "end_col": 34,
        "byte_start": 960,
        "byte_end": 964
      },
      "replacement": "!DecideAllocErr(allocator) void",
      "message": "add conditional allocator error row",
      "applicability": "maybe-incorrect"
    }
  ],
  "rendered": "error[E6012]: mismatched error row: unhandled `AllocErr`\n..."
}
```

**Field Constraints and Nullability Rules:**

- `code`: Formatted code string (such as `"E6012"` or `"W4001"`) or `null` when unnumbered; `code_num`: corresponding unsigned integer or `null`.
- `stage`: One of the nine stage strings defined in Section 2.2.
- `severity`: One of `"error"`, `"warning"`, `"note"`, or `"help"`.
- `file` and `span`: Primary diagnostic location; both are `null` when a diagnostic has no source span (such as a package-manifest error or `DUMMY_SP`).
- `labels`, `notes`, `helps`, `suggestions`: Always JSON arrays (empty `[]` when absent), eliminating defensive null checks in downstream tooling.
- `suggestions[].applicability`: Indicates whether an automated tool may safely apply the replacement verbatim:

| Applicability Value | Automated Patching Policy |
|---|---|
| `"machine-applicable"` | Semantically sound and syntactically complete; safe for unattended application (e.g., missing dot-path qualification or typo fix). |
| `"maybe-incorrect"` | Plausible repair that depends on developer intent (e.g., propagating `![AllocErr]` vs. handling it locally); agent SHOULD review before applying. |
| `"has-placeholders"` | Replacement contains template placeholders that require further completion before compilation. |
| `"unspecified"` | Applicability could not be classified; treat conservatively as non-automatic. |

- `rendered`: Optional ANSI-stripped plain-text fallback string. For legacy plain-text FCU diagnostics that have not yet migrated to direct `StructuredDiagnostic` construction, `parse_rendered_fcu_diagnostic` performs best-effort extraction of `severity`, `code`, `stage`, `message`, and `file:line:col`, while preserving the complete original string in `rendered` so zero diagnostic information is ever lost.

**Top-Level Output Shapes Across All Four Formats:**

1. **`--format json`** (for example `luna check --format json`):
   ```json
   {
     "schema_version": 1,
     "kind": "diagnostics",
     "command": "check",
     "ok": false,
     "error_count": 2,
     "warning_count": 1,
     "truncated_count": 0,
     "elapsed_ms": 18.4,
     "diagnostics": [ ... ]
   }
   ```
   `ok` is `true` if and only if `error_count == 0` (warnings alone keep `ok: true`). When `--max-diagnostics N` truncates the array, `diagnostics.len() == N`, `truncated_count == total_diagnostics - N`, and `error_count` / `warning_count` still report the full pre-truncation counts.

2. **`--format jsonl`** (streaming newline-delimited JSON):
   Emits one `{"kind":"diagnostic", ...}` object per retained diagnostic, followed by a single terminal summary record:
   ```json
   {"kind":"diagnostic","code":"E6012","code_num":6012,"stage":"elab","severity":"error","message":"mismatched error row: unhandled `AllocErr`","file":"src/buf.fl","span":{...},"labels":[...],"notes":[...],"helps":[...],"suggestions":[...],"rendered":"..."}
   {"kind":"summary","schema_version":1,"command":"check","ok":false,"error_count":2,"warning_count":1,"truncated_count":0,"elapsed_ms":18.4}
   ```

3. **`--format concise`** (token-minimal human/agent text):
   Compresses each diagnostic onto a single line `file:line:col: severity[code]: message` (appending a short ` (help: ...)` suffix when a primary `help` is present), followed by one summary line:
   ```text
   src/buf.fl:42:13: error[E6012]: mismatched error row: unhandled `AllocErr` (help: propagate `![AllocErr]` or use `std.mem.DecideAllocErr(allocator)` in the return type)
   check: 2 errors, 1 warning (0 truncated)
   ```
   When checking succeeds with zero errors and zero warnings, the entire output is a single line:
   ```text
   ok (18.4ms)
   ```

4. **`--format text`** (default interactive view):
   Retains the existing Ariadne source-snippet highlighting renderer, honoring `--no-ansi`, `NO_COLOR`, and TTY detection, and prints an explicit truncation notice when `--max-diagnostics` elides trailing diagnostics.

### 2.4 Exit Code Contract

Aligned with `compiler/luna/src/main.rs`, `luna` enforces a strict three-tier exit code contract:

| Exit Code | Meaning | Applicable Scenarios |
|---|---|---|
| `0` | Success | `check`/`build` succeeded with zero errors; `test` passed all cases or `--list` succeeded; `outline`/`query`/`inspect`/`expand`/`dump`/`explain`/`eval`/`refactor` succeeded; `lock --check` reported no drift; `mcp` exited cleanly after `shutdown` (or clean EOF). |
| `1` | Compilation, verification, test, or execution failure | Any compiler error (`E1xxx`–`E8xxx`); `luna test` had one or more failing test cases (`failed > 0`); `eval` failed to compile or evaluate; target symbol or item was not found; filesystem/I/O error during execution. |
| `2` | CLI argument parsing or usage error | Unknown subcommand or flag; missing required positional/flag argument; mutually exclusive options; invalid `--overlay` syntax or duplicate `-` stdin sources (matching `cli::parse` returning `Err` -> `ExitCode::from(2)` in `main.rs`). |

**Explicit Boundary Cases:**

- **`luna run`**: Returns `1` if compilation fails prior to execution. Once the target binary executes, `luna run` forwards the target program's actual process exit code verbatim (which may be `0`, `1`, `2`, or any OS-valid exit status).
- **`luna test`**: Both assertion/runtime test failures and compilation failures return exit code `1`. **Exit code `2` is never reused for test failures**, preventing ambiguity with CLI argument errors. Machine and agent consumers distinguish test-execution failures from pre-execution compilation failures by inspecting the `--format json` envelope's `kind` field:
  - `kind == "test_results"` (or `"workspace_test_results"`): compilation succeeded and tests ran; inspect `ok`, `failed`, and `cases`.
  - `kind == "diagnostics"`: compilation failed before tests could execute; inspect `error_count` and `diagnostics`.

### 2.5 Virtual File Overlays

To let agents type-check candidate edits, preview API outlines, expand macros, evaluate expressions, or inspect verification summaries without modifying files on disk, supporting subcommands accept two overlay flags:

```sh
luna check . --format json --overlay src/math.fl=/tmp/candidate_math.fl
luna query type src/math.fl:14:9 --overlay src/math.fl=- < candidate.fl
luna check . --format json --overlay-json overlays.json
luna check . --format json --overlay-json - < batch_overlays.json
```

**Input Specification:**

- **`--overlay <target>=<source>`** (repeatable): Replaces the workspace file at `<target>` with the contents of `<source>` for the duration of the command. Setting `<source>` to `-` reads replacement contents from `stdin`. At most one `-` input source (across `--overlay` and `--overlay-json`) is permitted per CLI invocation; specifying `-` more than once fails immediately with exit code `2`.
- **`--overlay-json <path|->`**: Loads a batch overlay manifest from a file or `stdin` (`-`). Both JSON representations are accepted:
  - **Object map**: `{ "src/a.fl": "pub fn f() -> u32 { 1 }", "src/b.fl": "..." }`
  - **Entry array**: `[ { "path": "src/a.fl", "content": "..." } ]`
- **Merge Order and Precedence**: Overlays are applied in command-line order. When the same normalized `<target>` path appears multiple times (either across repeated `--overlay` flags or between `--overlay-json` and `--overlay`), the later entry overwrites the earlier entry.
- **Path Safety Boundary**: Relative `<target>` paths are resolved against the workspace root; absolute `<target>` paths must still canonicalize inside the workspace root. Any normalized path that escapes the workspace root (for example via `..` traversal segments) or targets a directory/invalid path is rejected immediately before analysis or compilation begins.

**Overlay Validation and Rejection Matrix:**

| Condition | Result | Exit Code |
|---|---|---|
| `--overlay src/a.fl=cand.fl --overlay src/a.fl=cand2.fl` | Valid; `cand2.fl` overwrites `cand.fl` for `src/a.fl`. | `0` (if command succeeds) |
| `--overlay src/a.fl=- --overlay src/b.fl=-` | Rejected; at most one `-` (`stdin`) source is permitted per invocation. | `2` |
| `--overlay-json - --overlay src/a.fl=-` | Rejected; `-` is consumed twice across overlay flags. | `2` |
| `--overlay ../outside.fl=cand.fl` | Rejected; target path escapes workspace root after normalization. | `1` or `2` (usage/path validation error) |
| `--overlay src/dir=cand.fl` where `src/dir` is an existing directory | Rejected; overlay target must denote a file path. | `1` |
| `--overlay-json bad.json` with malformed JSON or wrong schema | Rejected with parse/schema error on `stderr` (or JSON diagnostic envelope). | `2` |

**Accepted `--overlay-json` Manifest Forms:**

```json
{
  "src/math.fl": "pub fn add(a: i32, b: i32) -> i32 { a + b }",
  "src/main.fl": "use demo.math.add;\npub fn main() -> i32 { add(1i32, 2i32) }"
}
```

```json
[
  {
    "path": "src/math.fl",
    "content": "pub fn add(a: i32, b: i32) -> i32 { a + b }"
  },
  {
    "path": "src/main.fl",
    "content": "use demo.math.add;\npub fn main() -> i32 { add(1i32, 2i32) }"
  }
]
```

**Dual-Path Implementation and Zero-Pollution Guarantee:**

1. **In-Memory Analysis Path (`anar::WorkspaceAnalyzer`)**: Used by `luna outline` (when backed by analyzer), `luna query`, and MCP semantic tools. Overlay contents are injected directly into in-memory document buffers via `open_document` under an RAII `OverlayAnalyzerGuard`, which snapshots prior buffer state and restores or closes every overlaid document on drop. Disk files are never touched.
2. **Pure-FCU Compilation Path (`check`, `inspect`, `eval`, `dump`, `query type` FCU pass)**: Constructs an isolated temporary overlay workspace directory. Unmodified workspace files are projected via hard links (falling back to read-only copies across filesystems; symbolic links are deliberately avoided so package source scanners and canonical path comparisons observe identical real-file semantics). Overlaid targets are written as regular files inside the temporary view, and all compilation and cache indexing read exclusively from that isolated tree. The temporary workspace is removed automatically before the command returns. in no case are real workspace files created, modified, or truncated by an overlay invocation.

---

## 3. Modernized `luna test` Output Specification

### 3.1 Retiring Legacy S-Expression Output

Historically, `fcu_driver::format_test_report` emitted S-expression payloads such as `(test-results (count 4) (failures 1) ...)` and `(test-inventory ...)`. This proposal replaces that format completely with a four-mode renderer in `luna::agent::test_render` operating uniformly on `FcuTestReport`, designed for rapid terminal scanning by humans and zero-ambiguity parsing by agents.

### 3.2 Default `text` Mode

**Single-Package / Single-File Execution:**

```text
running 4 tests (1 filtered out)
test math.add ... ok (0.4ms)
test math.sub ... ok (0.3ms)
test math.mul ... ok (0.5ms)
test math.div_zero ... FAILED (1.2ms)

failures:

---- math.div_zero ----
exit code: 1
stdout:
  probing divisor=0
stderr:
  assertion failed: expected error `DivByZero`

test result: FAILED. 3 passed; 1 failed; 1 filtered out; finished in 14.2ms
```

**Normative Rendering Rules:**

- **Header line**: Prints `running <total> test` (singular when `total == 1`) or `running <total> tests` (otherwise). Appends ` (<filtered_out> filtered out)` if and only if `filtered_out > 0`.
- **Per-case line**: Each executed test occupies a single line `test <case.name> ... <status> (<duration_ms>ms)` where `<status>` is `ok` or `FAILED` and `<duration_ms>` is formatted to 1 decimal place (e.g., `(0.4ms)`).
- **Failure details block**: Emitted after the case list if and only if `failed > 0`. Begins with `failures:` followed by one `---- <case.name> ----` section per failed case:
  - Prints `exit code: <code>` only when `exit_code != Some(0)` (when terminated by a signal with no numeric exit code, prints `exit code: <signal/none>`);
  - Prints an indented `stdout:` section only when `stdout` is non-empty;
  - Prints an indented `stderr:` section only when `stderr` is non-empty.
- **Footer line**: Always prints:
  `test result: ok|FAILED. <passed> passed; <failed> failed; <filtered_out> filtered out; finished in <total_ms>ms`
- **ANSI styling**: Enabled only when `!no_ansi && NO_COLOR is unset && stdout.is_terminal()`. Uses green for `ok`, red for `FAILED`, and dim styling for durations.

**`--list` Test Discovery Inventory (`text` Mode):**

```text
Discovered 3 tests (1 filtered out):
  math.add
  math.sub
  math.mul
```

When zero tests match:
- If `filtered_out > 0`: prints `No tests found (<filtered_out> filtered out).`
- Otherwise: prints `No tests found.`

**`--workspace` Multi-Package Aggregation (`text` Mode):**

Executes workspace members in dependency topological order, printing one summary status line per package (package name, version, passed/failed counts, and package duration), followed by failure details for failing packages, and concludes with a unified workspace summary line:

```text
pkg core 0.1.0 ... ok (12 passed; 0 failed; 41.2ms)
pkg json 0.1.0 ... FAILED (8 passed; 1 failed; 28.7ms)
  ... (failed package details)

workspace test result: FAILED. 2 packages (1 passed, 1 failed); 20 passed; 1 failed; 0 filtered out; finished in 74.5ms
```

### 3.3 `concise` Mode

Designed specifically for token-efficient agent test loops. `concise` omits every passing test line, printing only failure sections (with leading/trailing whitespace trimmed from `stdout`/`stderr`, plus exit code when non-zero) and the final `test result:` line. When every test passes, the entire output is a single line:

```text
test result: ok. 4 passed; 0 failed; 1 filtered out; finished in 14.2ms
```

When one test fails:

```text
FAILED math.div_zero (exit code: 1)
  stdout: probing divisor=0
  stderr: assertion failed: expected error `DivByZero`
test result: FAILED. 3 passed; 1 failed; 1 filtered out; finished in 14.2ms
```

### 3.4 `json` and `jsonl` Modes

**`--format json` (Single Package Execution — `kind: "test_results"`):**

```json
{
  "schema_version": 1,
  "kind": "test_results",
  "package": "demo",
  "ok": false,
  "total": 4,
  "passed": 3,
  "failed": 1,
  "filtered_out": 1,
  "duration_ms": 14.2,
  "cases": [
    {
      "name": "math.add",
      "status": "ok",
      "passed": true,
      "exit_code": 0,
      "duration_ms": 0.4,
      "stdout": "",
      "stderr": ""
    },
    {
      "name": "math.div_zero",
      "status": "failed",
      "passed": false,
      "exit_code": 1,
      "duration_ms": 1.2,
      "stdout": "probing divisor=0\n",
      "stderr": "assertion failed: expected error `DivByZero`\n"
    }
  ]
}
```

**`--format json --list` (`kind: "test_inventory"`):**

```json
{
  "schema_version": 1,
  "kind": "test_inventory",
  "package": "demo",
  "ok": true,
  "total": 3,
  "filtered_out": 1,
  "tests": [
    "math.add",
    "math.sub",
    "math.mul"
  ]
}
```

**`--workspace --format json` (`kind: "workspace_test_results"` or `"workspace_test_inventory"`):**

Aggregates package-level counters (`packages_total`, `packages_passed`, `packages_failed`, `total`, `passed`, `failed`, `filtered_out`, `duration_ms`, `ok`) alongside a `packages: [ ... ]` array where each element follows the exact single-package `test_results` (or `test_inventory`) schema:

```json
{
  "schema_version": 1,
  "kind": "workspace_test_results",
  "ok": false,
  "packages_total": 2,
  "packages_passed": 1,
  "packages_failed": 1,
  "total": 21,
  "passed": 20,
  "failed": 1,
  "filtered_out": 0,
  "duration_ms": 74.5,
  "packages": [
    {
      "schema_version": 1,
      "kind": "test_results",
      "package": "core",
      "version": "0.1.0",
      "ok": true,
      "total": 12,
      "passed": 12,
      "failed": 0,
      "filtered_out": 0,
      "duration_ms": 41.2,
      "cases": [ ... ]
    },
    {
      "schema_version": 1,
      "kind": "test_results",
      "package": "json",
      "version": "0.1.0",
      "ok": false,
      "total": 9,
      "passed": 8,
      "failed": 1,
      "filtered_out": 0,
      "duration_ms": 28.7,
      "cases": [ ... ]
    }
  ]
}
```

**Pre-Execution Compilation Failure Under `luna test --format json`:**

If the test target fails to compile before any test case executes, `luna test` exits with code `1` and emits a standard diagnostic envelope (`"kind": "diagnostics"`, `"command": "test"`) rather than an empty `test_results` object:

```json
{
  "schema_version": 1,
  "kind": "diagnostics",
  "command": "test",
  "ok": false,
  "error_count": 1,
  "warning_count": 0,
  "truncated_count": 0,
  "elapsed_ms": 15.8,
  "diagnostics": [ ... ]
}
```

**`--format jsonl` (Streaming Events, One JSON Object per Line):**

```json
{"kind":"suite_start","schema_version":1,"package":"demo","total":4,"filtered_out":1}
{"kind":"case","name":"math.add","status":"ok","passed":true,"exit_code":0,"duration_ms":0.4,"stdout":"","stderr":""}
{"kind":"case","name":"math.div_zero","status":"failed","passed":false,"exit_code":1,"duration_ms":1.2,"stdout":"probing divisor=0\n","stderr":"assertion failed: expected error `DivByZero`\n"}
{"kind":"suite_end","package":"demo","ok":false,"total":4,"passed":3,"failed":1,"filtered_out":1,"duration_ms":14.2}
```

In `--list --format jsonl` mode, each discovered test emits `{"kind":"inventory_item","package":"demo","name":"math.add"}` followed by `{"kind":"inventory_end","schema_version":1,"package":"demo","total":3,"filtered_out":1}`.

---

## 4. Semantic Query, API Outline, Deep Inspection, and Macro Expansion CLI

All subcommands in this section share `--overlay`, `--overlay-json`, `--sysroot`, and `--cache-dir`, and call directly into `luna::agent::*` service functions that are reused verbatim by the Section 6 MCP server.

### 4.1 `luna query outline` — Body-Stripped API Outlines

```sh
luna query outline [PATH] [--format text|concise|json|jsonl] [--private] [--no-expand] [--max-results <N>]
```

**Purpose.** Enables an agent to inspect the complete public API surface of a file, module, workspace package, or sysroot built-in package (such as `std.collections` or `builtin.types`) at a fraction of the token cost of reading thousands of lines of implementation bodies.

**Extraction Scope:**

- **Macro awareness**: Runs `macro_expander::expand_source_file` by default so derived `impl` blocks and macro-generated declarations appear in the outline. Passing `--no-expand` disables expansion and outlines the raw parsed source directly.
- **Included declaration kinds**:
  - `module` blocks;
  - `struct` declarations (including field visibility, names, types, and `where` / `requires` clauses);
  - `enum` declarations (both ordinary enums with `snake_case` variants and error enums `FooErr` with `PascalCase` variants, including payloads);
  - `union`, `newtype`, and `typealias` declarations;
  - `trait` declarations (including supertraits `:-`, methods, `assoc` types/constants, `^attrs.comptime_phase` two-phase annotations, and `where` / `requires` constraints);
  - `impl` and `comptime impl` blocks (target type, implemented trait if any, `where` / `requires` clauses, and method signatures);
  - `fn`, `comptime fn`, and `pure comptime fn` declarations (complete parameter lists including optional defaults `.p: T = val`, `implicit` and `quote` clauses, `where` / `requires` / `outcomes` clauses, return type, error row, and effect row);
  - `const`, `static`, `effect` (including `inline effect` and `effect enum`), error declarations, doc comments, and `^attrs.*` typed attributes.
- **Strict Body Stripping**: Function bodies and value-expression initializers are stripped completely. In `--format flurry`, stripped bodies are rendered as `{ ... }` (or `;` for signature-only items).

**Visibility, Ordering, and Bounded Truncation:**

- By default, only `pub` items and package-root exports are emitted. Passing `--private` includes package-internal and `private` items.
- Items are emitted in deterministic order sorted by canonical file path and 1-based source position.
- When the item count exceeds `--max-items`, output stops at `M` items:
  - In `--format json`: sets `"truncated": true`, `"shown_items": M`, and `"total_items": N`.
  - In `--format flurry`: appends a Flurry line comment at the end:
    ```flurry
    -- ... truncated: showing 50 of 184 items (pass --max-items to adjust)
    ```

**Example `--format flurry` Output:**

```flurry
-- File: src/ring.fl
pub enum RingErr {
    Full,
    Empty,
}

pub struct RingBuf
where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    head: usize,
    tail: usize,
    len: usize,
}

impl RingBuf<T, .A = A, .allocator = allocator>
where
    T,
    A: Type,
    requires A :- std.mem.Allocator,
    quote allocator: lift *A,
{
    pub fn push(*self, value: T) -> !DecideAllocErr(allocator) !RingErr void { ... }
    pub fn pop(*self) -> ?T { ... }
}
```

**Example `--format json` Output:**

```json
{
  "schema_version": 1,
  "kind": "outline",
  "target": "src/ring.fl",
  "expanded": true,
  "include_private": false,
  "shown_items": 3,
  "total_items": 3,
  "truncated": false,
  "items": [
    {
      "kind": "enum",
      "name": "RingErr",
      "qualified_name": "demo.ring.RingErr",
      "visibility": "pub",
      "file": "src/ring.fl",
      "range": { "line": 1, "col": 1, "end_line": 4, "end_col": 2 },
      "signature": "pub enum RingErr { Full, Empty, }",
      "attributes": [],
      "doc": null
    },
    {
      "kind": "struct",
      "name": "RingBuf",
      "qualified_name": "demo.ring.RingBuf",
      "visibility": "pub",
      "file": "src/ring.fl",
      "range": { "line": 6, "col": 1, "end_line": 17, "end_col": 2 },
      "signature": "pub struct RingBuf where T, .A: Type = std.mem.DefaultAllocator, requires A :- std.mem.Allocator, quote .allocator: lift *A = std.mem.DefaultAllocator.default",
      "attributes": [],
      "doc": null
    },
    {
      "kind": "impl",
      "name": "RingBuf",
      "qualified_name": "demo.ring.RingBuf",
      "visibility": "pub",
      "file": "src/ring.fl",
      "range": { "line": 19, "col": 1, "end_line": 48, "end_col": 2 },
      "signature": "impl RingBuf<T, .A = A, .allocator = allocator>",
      "methods": [
        "pub fn push(*self, value: T) -> !DecideAllocErr(allocator) !RingErr void",
        "pub fn pop(*self) -> ?T"
      ],
      "attributes": [],
      "doc": null
    }
  ]
}
```

### 4.2 `luna query` — Five Semantic Query Subcommands

Unified command shape:

```sh
luna query <subcommand> [args...] [--format text|json] [--overlay ...] [--overlay-json ...]
```

#### (1) `luna query symbol <pattern> [<path>] [--max-results <N>]`

Searches declared symbols across the active workspace and the loaded sysroot (`builtin`, `meta`, `build`, `attrs`, `verification`, `std`), supporting both prefix and substring matching via `anar::WorkspaceAnalyzer` and the package symbol index.

- **JSON Response Shape**:
  ```json
  {
    "schema_version": 1,
    "kind": "query_symbol",
    "pattern": "DecideAllocErr",
    "total": 1,
    "truncated": false,
    "results": [
      {
        "name": "DecideAllocErr",
        "qualified_name": "std.mem.DecideAllocErr",
        "kind": "pure_comptime_fn",
        "file": "library/std/mem/allocator.fl",
        "range": { "line": 131, "col": 1, "end_line": 131, "end_col": 84 },
        "signature": "pub pure comptime fn DecideAllocErr(quote allocator: lift Type.vars.Any) -> meta.List<Type>",
        "visibility": "pub",
        "package": "std"
      }
    ]
  }
  ```

#### (2) `luna query def <file>:<line>:<col>`

Resolves the identifier, field, method, or dot-separated path segment at the 1-based `<file>:<line>:<col>` position to its canonical definition site, including cross-package and sysroot definitions.

- **JSON Response Shape**:
  ```json
  {
    "schema_version": 1,
    "kind": "query_def",
    "query": { "file": "src/main.fl", "line": 22, "col": 14 },
    "found": true,
    "definitions": [
      {
        "symbol": "push",
        "qualified_name": "std.collections.Vec.push",
        "kind": "method",
        "file": "library/std/collections/vec.fl",
        "range": { "line": 112, "col": 5, "end_line": 112, "end_col": 78 },
        "signature": "pub fn push(*self, value: T) -> !DecideAllocErr(allocator) void",
        "doc": "Appends an element to the back of the vector."
      }
    ]
  }
  ```

#### (3) `luna query refs <target> [--max-results <N>]`

Finds all workspace references to a symbol bound to the same declaration identity. `<target>` accepts either a 1-based `<file>:<line>:<col>` location or a dot-separated qualified symbol name (such as `std.mem.Allocator`).

- **JSON Response Shape**:
  ```json
  {
    "schema_version": 1,
    "kind": "query_refs",
    "target": "std.mem.Allocator",
    "total": 2,
    "truncated": false,
    "references": [
      {
        "file": "src/buf.fl",
        "range": { "line": 5, "col": 18, "end_line": 5, "end_col": 35 },
        "line_text": "    requires A :- std.mem.Allocator,",
        "is_definition": false
      },
      {
        "file": "src/arena.fl",
        "range": { "line": 19, "col": 6, "end_line": 19, "end_col": 23 },
        "line_text": "impl std.mem.Allocator for Arena {",
        "is_definition": false
      }
    ]
  }
  ```

#### (4) `luna query impls <target> [<path>] [--why-not <Trait>]`

Inspects inherent and trait implementations, built specifically around Flurry's two-phase trait system and constraint solver:

- **When `<target>` is a type**: Groups implementations into three explicit lists:
  - `inherent_impls`: Inherent `impl Type` blocks and their method signatures;
  - `runtime_trait_impls`: Runtime `impl Trait for Type` implementations;
  - `comptime_trait_impls`: Compile-time `comptime impl Trait for Type` implementations and `pure comptime trait` implementations.
- **When `<target>` is a trait**: Performs the reverse lookup, listing every implementing type together with its phase (`"runtime"`, `"comptime"`, or `"both"`).
- **Example JSON Response (Type Target)**:
  ```json
  {
    "schema_version": 1,
    "kind": "query_impls",
    "target": "demo.Point",
    "target_kind": "type",
    "inherent_impls": [
      {
        "file": "src/point.fl",
        "range": { "line": 9, "col": 1, "end_line": 15, "end_col": 2 },
        "methods": [
          "pub fn norm_sq(self) -> i64"
        ]
      }
    ],
    "runtime_trait_impls": [
      {
        "trait": "builtin.protocols.eq.Eq",
        "phase": "runtime",
        "file": "src/point.fl",
        "range": { "line": 17, "col": 1, "end_line": 22, "end_col": 2 },
        "methods": [
          "fn eq(self, other: Self) -> bool"
        ]
      }
    ],
    "comptime_trait_impls": [
      {
        "trait": "builtin.protocols.eq.ComptimeEq",
        "phase": "comptime",
        "file": "src/point.fl",
        "range": { "line": 24, "col": 1, "end_line": 29, "end_col": 2 },
        "methods": [
          "pure comptime fn eq(self, other: Self) -> bool"
        ]
      }
    ]
  }
  ```
- **`--why-not <Trait>` Diagnostic Mode**: When `<target>` does not satisfy `<Trait>`, compares `<Trait>`'s definition against candidate implementations—checking required methods, `assoc` items, `^attrs.comptime_phase` phase obligations, and `where`/`requires` predicates (including `Once`/`Copy`, error rows, and allocator constraints)—and returns a structured explanation:
  ```json
  {
    "schema_version": 1,
    "kind": "query_impls_why_not",
    "satisfied": false,
    "trait": "std.fmt.Display",
    "target": "demo.Point",
    "missing_methods": ["fmt"],
    "missing_associated_items": [],
    "unmet_constraints": ["requires T :- Copy"],
    "phase_mismatch": null,
    "candidate_impls_checked": 2
  }
  ```
  If a runtime `impl` exists when a `comptime` context requires a `comptime impl` (or vice versa), `phase_mismatch` explicitly reports the expected vs. available phase (for example `"required comptime phase, found only runtime impl"`).

#### (5) `luna query type <file>:<line>:<col>`

Returns the complete static type and Flurry semantic context at any expression, binding, parameter, or call site:

- **Resolution Strategy**: First executes pure-FCU elaboration on the owning package via `prepare_fcu_inspect_snapshot` and reads exact elaborated types, rows, implicit arguments, and dispatch targets from `Fcu`. If syntax or incomplete-edit errors prevent FCU elaboration from finishing, automatically falls back to `anar`'s HIR / local type inference and marks `"source": "hir_fallback"` so the caller knows the exact confidence level.
- **JSON Response Shape**:
  ```json
  {
    "schema_version": 1,
    "kind": "query_type",
    "source": "fcu_elab",
    "location": { "file": "src/main.fl", "line": 18, "col": 9 },
    "symbol": "buf.push",
    "type": "fn(u8) -> ![] void",
    "phase": "runtime",
    "error_row": [],
    "effect_row": [],
    "implicit_args": [
      {
        "name": "allocator",
        "type": "lift *SystemAllocator",
        "value": "std.mem.DefaultAllocator.default"
      }
    ],
    "dispatch_target": "std.collections.Vec.push",
    "doc": "Appends an element to the back of the vector."
  }
  ```

**Field Semantics:**

| Field | Values / Structure | Meaning |
|---|---|---|
| `source` | `"fcu_elab"` \| `"hir_fallback"` | Distinguishes authoritative FCU elaboration from best-effort HIR fallback on broken files. |
| `phase` | `"runtime"` \| `"comptime"` \| `"pure_comptime"` \| `"unknown"` | Execution phase of the queried expression or resolved callee. |
| `error_row` | Array of normalized error-type paths | Resolved error labels after comptime evaluation (e.g., `[]` when `DecideAllocErr(allocator)` reduces for `DefaultAllocator.default`, or `["std.mem.AllocErr"]` under a custom arena allocator). |
| `effect_row` | Ordered array of effect labels | Open algebraic effects preserving scoped-label multiplicity and order. |
| `implicit_args` | Array of `{ name, type, value }` | Resolved `implicit` parameters, direct-passing effect handlers, and runtime-dependent `quote` arguments (such as `allocator`). |
| `dispatch_target` | Qualified path or `null` | Resolved inherent method, trait `impl` method, or dynamic interface slot. |

**Comparison: Default Allocator vs. Custom Allocator and Fallback Provenance:**

- On `buf.push(1u8)` where `buf` uses `std.mem.DefaultAllocator.default`, `query type` reports `"source": "fcu_elab"`, `"error_row": []`, and `implicit_args` carrying `std.mem.DefaultAllocator.default`.
- On `arena_buf.push(1u8)` where `arena_buf` carries `quote .allocator = arena.ref`, `query type` reports `"source": "fcu_elab"`, `"type": "fn(u8) -> ![std.mem.AllocErr] void"`, `"error_row": ["std.mem.AllocErr"]`, and `implicit_args` carrying `arena.ref`.
- When the file currently has an unclosed brace or syntax error preventing full FCU elaboration, `query type` still answers using `anar`'s HIR / local inference and sets `"source": "hir_fallback"`, signaling to the agent that comptime row reductions (`DecideAllocErr`) and full implicit argument resolution may be incomplete until syntax errors are repaired.

### 4.3 `luna query item` and `luna query verify` — FCU Declaration Metadata and Verification Summary

#### `luna query item <qualified_path> [-C <path>] [--format text|concise|json|jsonl]`

Directly queries declaration metadata emitted by pure-FCU elaboration (`DenseDeclTable`, `SemanticPool`, and `ColdMetaStore`):

- Returns the item's `DeclId`, canonical dot-separated path, `DeclKind`, `DeclFlags` and `ImplPhase`, attribute bitflags plus raw attribute list (`^attrs.*`), fully normalized signature, resolved error and effect rows, owning package and source span, and the list of directly referenced dependency declarations.
- **Example JSON Payload**:
  ```json
  {
    "schema_version": 1,
    "kind": "inspect_item",
    "item": "demo.buf.RingBuf.push",
    "decl_id": 417,
    "decl_kind": "fn",
    "phase": "runtime",
    "flags": ["pub", "method", "has_where_clause"],
    "attributes": ["attrs.inline.hint"],
    "signature": "pub fn push(*self, value: T) -> !DecideAllocErr(allocator) !RingErr void",
    "error_row": ["demo.buf.RingErr"],
    "effect_row": [],
    "package": "demo",
    "span": { "file": "src/ring.fl", "line": 24, "col": 5, "end_line": 39, "end_col": 6 },
    "dependencies": [
      "demo.buf.RingBuf",
      "demo.buf.RingErr",
      "std.mem.DecideAllocErr"
    ]
  }
  ```

#### `luna query verify <qualified_path> [-C <path>] [--format text|concise|json|jsonl]`

Exposes the pure-FCU resource verification layer (`fcu_verify` and the 96-byte Pod `FnVerificationSummary`) directly for any target function, enabling agents to diagnose `E7xxx` failures or confirm safety and purity contracts without guesswork:

| JSON Field | Type / Enum | Description |
|---|---|---|
| `item` | `string` | Qualified path of the verified function. |
| `status` | `"verified"` \| `"failed"` \| `"skipped"` | Overall verification outcome (`"skipped"` when upstream elaboration failed before verification could run). |
| `safety_level` | `"safe"` \| `"unsafe"` \| `"verified"` | Safety tier matching [Safety Tiers](../program-verification/safety.md). |
| `purity_tier` | `string` (`PurityTier`) | Inferred/checked runtime purity tier (e.g., P0–P4). |
| `memory_effects` | `array<string>` (`MemoryEffect`) | Declared and inferred memory effects (`read`, `write`, `kill`, `move`, `connect`, `system`, etc.). |
| `verify_flags` | `array<string>` | Summary bitflags covering initialization, affine move, `Once`, `Drop` elaboration, and reachability checks. |
| `continuation_layout` / `stack_bound` | `object \| null` | Algebraic effect continuation frame layout and statically bounded stack depth when applicable. |
| `findings` | `array<object>` | Per-variable / per-path records of initialization state, partial field moves, move sites, `Drop` cleanup plans, and reachability view checks. |
| `diagnostics` | `array<StructuredDiagnostic>` | Structured `E7xxx` diagnostics scoped strictly to this function. |

**Example JSON Payload:**

```json
{
  "schema_version": 1,
  "kind": "inspect_verify",
  "item": "demo.tx.commit_buffer",
  "status": "failed",
  "safety_level": "safe",
  "purity_tier": "P1_local_mutation",
  "memory_effects": ["read(buf)", "write(buf)", "move(handle)"],
  "verify_flags": ["tracks_partial_move", "has_drop_glue", "reachability_checked"],
  "continuation_layout": null,
  "stack_bound": null,
  "findings": [
    {
      "binding": "tx.handle",
      "kind": "partial_move",
      "state": "moved",
      "span": { "file": "src/tx.fl", "line": 31, "col": 19, "end_line": 31, "end_col": 28 },
      "detail": "field `handle` moved out of `tx`; whole binding `tx` cannot be used without re-initialization"
    }
  ],
  "diagnostics": [ ... ]
}
```

### 4.4 `luna query expand` — Macro and Attribute Expansion Inspection

```sh
luna query expand [PATH] [--item <qualified_path>] [--line <n>] [--max-results <N>] [--format text|concise|json|jsonl]
```

- Runs `macro_expander::expand_source_file` to expand template macros, construction macros, and derive attributes (`^attrs.*`).
- Supports narrowing large files via `--item <qualified_path>` (filters by generated declaration name) or `--line <n>` (filters by the 1-based line number of the triggering macro invocation in the source file).
- **`--format flurry`**: Prints readable expanded Flurry source annotated with provenance comments (`-- expanded from ^attrs.derive(Eq) at src/point.fl:3:1`).
- **`--format json`**: Returns structured expansion records containing the pre-expansion span, macro name and expansion role (`provenance`), expanded Flurry source text, and any `E3xxx` macro diagnostics produced during expansion:
  ```json
  {
    "schema_version": 1,
    "kind": "expand",
    "file": "src/point.fl",
    "filter_item": null,
    "filter_line": 3,
    "expansions": [
      {
        "macro_name": "attrs.derive.Eq",
        "provenance": "derive_attribute",
        "source_span": { "file": "src/point.fl", "line": 3, "col": 1, "end_line": 3, "end_col": 21 },
        "generated_items": ["demo.point.Point"],
        "expanded_source": "impl Eq for Point {\n    fn eq(self, other: Point) -> bool {\n        self.x == other.x and self.y == other.y\n    }\n}"
      }
    ],
    "diagnostics": []
  }
  ```

### 4.5 `luna dev dump` — Pure-FCU Stage Inspection

```sh
luna dev dump <ast|hir|iir|flow-ir|mach-ir|flprod|wasm|llvm|asm> <PATH> [--entry <FN>] [-O <0|1|2|3|s|z>]
```

- Under the pure-FCU architecture, `--emit` accepts only `ast`, `hir`, `iir`, `llvm`, and `asm`. The legacy `--emit nir` option is permanently retired.
- **`--item <qualified_path>`**: Extracts only the requested item instead of dumping an entire compilation unit:
  - For `ast`, `hir`, and `iir`: filters by top-level item or function block header matching `<qualified_path>`.
  - For `llvm` and `asm`: decodes mangled symbols using Proposal 0009's `fcu_iir::fl3::decode` ([0009-symbol-mangling.md](0009-symbol-mangling.md)), matching the logical dot-separated path directly without forcing users or agents to guess hashed `_FL3...` linkage names.
- **`--with-deps`**: Expands the slice to include direct synthetic helpers and same-package callees required to understand the item—such as generated `Drop` glue, lifted closure environments, effect-handler thunks, and directly called same-package functions.
- **`--max-lines <N>`**: Caps the output line count. When clipped, appends an explicit truncation notice reporting shown vs. total lines:
  ```text
  ... (truncated: showing 120 of 4820 lines; pass --max-lines to adjust)
  ```

**Example Precision Slicing Workflow:**

```sh
# Inspect only the lowered LLVM IR for RingBuf.push plus its synthesized Drop glue and helpers,
# capped to 120 lines so it fits comfortably inside an agent context window:
luna dump . --emit llvm --item demo.ring.RingBuf.push --with-deps --max-lines 120
```

Because `fcu_iir::fl3::decode` reverses FL3 mangling on every LLVM `define` / `declare` header and assembly symbol label, `--item demo.ring.RingBuf.push` matches every monomorphized specialization of `demo.ring.RingBuf.push` without requiring the caller to know package hashes or specialization digests ahead of time.

### 4.6 `luna explain` — Built-In Error Code Encyclopedia

```sh
luna explain <code_or_num> [--format text|json]
luna explain --list [--stage <lex|parse|macro|resolve|lowering|elab|verify|backend>] [--format text|json]
```

- Accepts case-insensitive code inputs: `E6001`, `6001`, `W4001`, `e7002`, etc.
- Encyclopedia entries cover real compiler diagnostic codes (`E1xxx`–`E8xxx`) and high-frequency Flurry-specific rules:
  - Dot-separated paths (never `::`);
  - Native `?T` and `!E T` without `Option`/`Result`;
  - Error rows and `std.mem.DecideAllocErr(allocator)`;
  - Compile-time value-reference `self` semantics without comptime pointers;
  - `Once` affine moves and partial field moves;
  - Runtime-dependent allocator parameters;
  - Non-unfolding normal-form heads (e.g., `Identity<T>` does not reduce to `T`).
- **`--format json` Entry Schema**:
  ```json
  {
    "schema_version": 1,
    "kind": "explain",
    "code": "E6012",
    "stage": "elab",
    "title": "Unhandled error label in error row",
    "summary": "A fallible expression produces an error type that is neither handled by `! { ... }` nor declared in the enclosing function's return error row.",
    "flurry_rule": "Error rows are sets of error enum types (`!E T` or `![E1, E2] T`). Under custom allocators, `std.mem.DecideAllocErr(allocator)` evaluates to `[AllocErr]` and must be propagated or eliminated.",
    "bad_example": "pub fn alloc_one(quote allocator: lift *A) -> u32 where A :- std.mem.Allocator {\n    -- E6012: unhandled AllocErr\n    let b = std.mem.Box.new(1u32, .allocator = allocator)!;\n    b.*\n}",
    "good_example": "pub fn alloc_one(quote allocator: lift *A) -> !std.mem.DecideAllocErr(allocator) u32 where A :- std.mem.Allocator {\n    let b = std.mem.Box.new(1u32, .allocator = allocator)!;\n    b.*\n}",
    "related_codes": ["E6011", "E6013", "E6040"]
  }
  ```
- **`--format text`**: Renders a concise, terminal-readable reference card containing the title, rule explanation, rejected and accepted Flurry examples, and related codes.
- **`--list`**: Lists all registered encyclopedia codes, optionally filtered by `--stage`.

---

## 5. Ephemeral Evaluation and Deterministic Refactoring

### 5.1 `luna eval` — Zero-Pollution Expression Evaluation and Layout Probing

```sh
luna eval [EXPR] [-C <path>] [--entry <FN>] [--layout] [--format text|concise|json|jsonl] [--overlay ...]
```

**Problem Solved.** When authoring generic code, compile-time computations, conditional error rows (`DecideAllocErr`), or low-level memory layouts, developers and agents frequently need to observe the compiler's exact evaluation result for a single expression or type. Previously, this required editing a source file, writing a temporary test, running `luna test`, and reverting the edit.

**Execution Modes:**

| Mode | Flag | Execution Mechanism |
|---|---|---|
| Compile-time expression | `<EXPR>` (default) | Evaluates `<EXPR>` inside an isolated temporary overlay module importing `-C/--dir` and the default preludes without touching real workspace files. |
| Compile-time entry function | `--entry <FN> [PATH]` | Invokes a named compile-time function in `PATH` (replacing legacy `luna comptime`). |
| Type layout probe | `--layout <TYPE_EXPR>` | Evaluates `<TYPE_EXPR>` as a type expression in the target layout context and reports exact `size` (bytes), `align` (bytes), and target triple. Supports `--target` and `--cpu` overrides for cross-target layout inspection. |

**JSON Response (Comptime Mode):**

```json
{
  "schema_version": 1,
  "kind": "eval",
  "ok": true,
  "mode": "comptime",
  "expr": "std.mem.is_default_allocator(std.mem.DefaultAllocator.default)",
  "value": "true",
  "type": "bool",
  "diagnostics": [],
  "duration_ms": 11.6
}
```

**JSON Response (Layout Mode):**

```json
{
  "schema_version": 1,
  "kind": "eval",
  "ok": true,
  "mode": "layout",
  "expr": "?u64",
  "size": 16,
  "align": 8,
  "target": "x86_64-unknown-linux-gnu",
  "diagnostics": [],
  "duration_ms": 9.3
}
```

**JSON Response (Runtime Mode):**

```json
{
  "schema_version": 1,
  "kind": "eval",
  "ok": true,
  "mode": "runtime",
  "expr": "demo.math.add(19i32, 23i32)",
  "value": "42",
  "type": "i32",
  "exit_code": 0,
  "stdout": "",
  "stderr": "",
  "diagnostics": [],
  "duration_ms": 68.4
}
```

**Isolation Guarantees:** Every `luna eval` invocation creates its synthetic probe module and any compiled temporary executable inside a private ephemeral directory and removes that directory before returning. Neither the workspace's source tree nor its committed cache indices are modified. When compilation or evaluation fails, `ok` is `false`, `diagnostics` carries the structured `StructuredDiagnostic` entries, and the CLI returns exit code `1`.

### 5.2 `luna refactor rename` — Deterministic Cross-File Semantic Rename

```sh
luna refactor rename <file>:<line>:<col> <new_name> [--dry-run] [--format text|json]
```

**Behavioral Contract:**

- **Binding-identity precision**: Powered by `anar::WorkspaceAnalyzer`'s full symbol table and reference resolution. Only occurrences bound to the exact same declaration identity are rewritten; identically named symbols in unrelated scopes, string literals, and comments are never touched.
- **Coordinate conversion**: Accepts 1-based `<file>:<line>:<col>` and converts to 0-based `LspPosition` internally before computing workspace edits.
- **Pre-flight validation**: Before computing or applying edits, validates that `<new_name>` is a lexically valid Flurry identifier and does not collide with any reserved Flurry keyword (such as `fn`, `where`, `requires`, `outcomes`, `static`, `comptime`, `match`, `or`). Invalid names are rejected with exit code `1` and a clear error diagnostic.
- **Preview and Atomic Application**:
  - Passing `--dry-run` computes and prints the complete edit set without writing to disk (recommended default for agent workflows prior to confirmation).
  - Without `--dry-run`, edits are sorted in reverse offset order per file, applied in memory, and written atomically per file so partial writes cannot corrupt source files.
- **JSON Response Shape**:
  ```json
  {
    "schema_version": 1,
    "kind": "refactor_rename",
    "ok": true,
    "old_name": "compute_hash",
    "new_name": "hash_bytes",
    "dry_run": true,
    "files_changed": 2,
    "total_edits": 5,
    "edits": [
      {
        "file": "src/hash.fl",
        "range": { "line": 12, "col": 8, "end_line": 12, "end_col": 20 },
        "old_text": "compute_hash",
        "new_text": "hash_bytes"
      }
    ]
  }
  ```

---

## 6. Native MCP Server (`luna serve mcp`)

### 6.1 Startup Invocation and Wire Framing Protocol

```sh
luna serve mcp [--stdio] [-C <dir>] [--sysroot <dir>] [--cache-dir <dir>]
```

- **Transport Framing**: **Newline-delimited JSON-RPC 2.0 (NDJSON)** over `stdin` / `stdout`. Every JSON-RPC message occupies a single line terminated by `\n`, strictly conforming to the MCP stdio transport specification (without LSP `Content-Length:` headers). On the read side, the server skips empty lines and may optionally tolerate clients that inadvertently send `Content-Length` headers, while the write side ALWAYS emits strict single-line NDJSON.
- **Silent `stdout` Invariant**: Throughout the entire lifetime of `luna mcp`, no compiler diagnostic, cache log, progress banner, or internal panic trace may be written to `stdout`. All non-protocol telemetry is routed exclusively to `stderr`.
- **Protocol Version Negotiation**: Supports `"2024-11-05"` and `"2025-03-26"`. Upon receiving `initialize`, if the client's requested `protocolVersion` is in the supported set, the server echoes that exact version; otherwise it falls back to `"2024-11-05"`.

### 6.2 JSON-RPC 2.0 Lifecycle Methods

| Method | Message Kind | Response and Behavior |
|---|---|---|
| `initialize` | Request | Returns `{ protocolVersion, capabilities: { tools: { listChanged: false } }, serverInfo: { name: "luna", version: <CARGO_PKG_VERSION> } }`. |
| `notifications/initialized` | Notification | Marks the session as initialized; **emits no response**. |
| `ping` | Request | Returns `{}`. |
| `tools/list` | Request | Returns all 16 tools with `name`, `description`, and standard JSON Schema `inputSchema`. |
| `tools/call` | Request | Executes the requested tool inside `McpSession` and returns `{ content: [{ type: "text", text: <json_string> }], structuredContent: <json_value>, isError: <bool> }`. |
| `shutdown` | Request | Returns `{}` and exits the server loop cleanly with process exit code `0`. |
| Unknown notification | Notification | Silently ignored (per JSON-RPC 2.0). |
| Unknown method | Request | Returns JSON-RPC error `-32601` (`Method not found`). |
| Malformed JSON / invalid params | Request | Returns JSON-RPC error `-32700` (`Parse error`) or `-32602` (`Invalid params`), respectively. |

**Dual-Compatibility Tool Result Envelope.** Every `tools/call` response populates BOTH:
- `content[0]`: `{ "type": "text", "text": "<compact JSON string>" }` for MCP clients that consume text content blocks; and
- `structuredContent`: the identical parsed JSON value for newer MCP clients that consume typed structured outputs directly.

**Transport Errors vs. Semantic Failures.** Domain-level compilation errors, verification failures, missing symbols, or failing tests are returned as normal JSON-RPC `result` objects carrying `isError: true` (and `ok: false` inside the JSON payload). JSON-RPC `error` objects are reserved strictly for protocol, framing, method-dispatch, and parameter-schema violations:

```text
# Protocol error: unknown JSON-RPC method (-32601)
<- {"jsonrpc":"2.0","id":9,"error":{"code":-32601,"message":"Method not found: tools/unknown"}}

# Protocol error: missing required tool argument (-32602)
<- {"jsonrpc":"2.0","id":10,"error":{"code":-32602,"message":"Invalid params: missing required field `expr`"}}

# Semantic failure: valid JSON-RPC result with isError: true
<- {"jsonrpc":"2.0","id":11,"result":{"content":[{"type":"text","text":"{\"schema_version\":1,\"kind\":\"diagnostics\",\"command\":\"check\",\"ok\":false,\"error_count\":1,\"warning_count\":0,\"truncated_count\":0,\"elapsed_ms\":14.2,\"diagnostics\":[...]}"}],"structuredContent":{"schema_version":1,"kind":"diagnostics","command":"check","ok":false,"error_count":1,"warning_count":0,"truncated_count":0,"elapsed_ms":14.2,"diagnostics":[...]},"isError":true}}
```

**Example Wire Transcript (Handshake + Speculative Check):**

```json
-> {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"agent","version":"1.0"}}}
<- {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"luna","version":"0.1.0"}}}
-> {"jsonrpc":"2.0","method":"notifications/initialized"}
-> {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"flurry_check","arguments":{"path":".","overlays":{"src/buf.fl":"pub fn f() -> u32 { 1u32 }"},"max_diagnostics":20}}}
<- {"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"{\"schema_version\":1,\"kind\":\"diagnostics\",\"command\":\"check\",\"ok\":true,\"error_count\":0,\"warning_count\":0,\"truncated_count\":0,\"elapsed_ms\":12.1,\"diagnostics\":[]}"}],"structuredContent":{"schema_version":1,"kind":"diagnostics","command":"check","ok":true,"error_count":0,"warning_count":0,"truncated_count":0,"elapsed_ms":12.1,"diagnostics":[]},"isError":false}}
-> {"jsonrpc":"2.0","id":3,"method":"shutdown"}
<- {"jsonrpc":"2.0","id":3,"result":{}}
```

### 6.3 Built-In Tool Catalog and Input Schemas

All 16 MCP tools map 1-to-1 onto CLI subcommands and share `crate::agent::*` implementations without duplicating logic:

| # | Tool Name | CLI Counterpart | Parameter Schema (`*` = required) | Return Summary |
|---|---|---|---|---|
| 1 | `flurry_check` | `luna check` | `path?: string`, `overlays?: object\|array`, `max_diagnostics?: int` | Structured diagnostic envelope (`ok`, `error_count`, `diagnostics`) |
| 2 | `flurry_test` | `luna test` | `path?: string`, `filter?: string`, `list_only?: bool`, `workspace?: bool`, `package?: string` | Modernized test results or discovery inventory JSON (with per-case status and failure outputs) |
| 3 | `flurry_outline` | `luna query outline` | `path*: string`, `include_private?: bool`, `no_expand?: bool`, `max_results?: int`, `overlays?: object\|array` | Body-stripped API outline plus truncation counters |
| 4 | `flurry_query_symbol` | `luna query symbol` | `pattern*: string`, `path?: string`, `max_results?: int` | Matching workspace and sysroot symbols |
| 5 | `flurry_query_def` | `luna query def` | `file*: string`, `line*: int`, `col*: int`, `overlays?: object\|array` | Definition site(s), signature, and doc comment for a 1-based cursor position |
| 6 | `flurry_query_refs` | `luna query refs` | `target?: string`, `file?: string`, `line?: int`, `col?: int`, `max_results?: int`, `overlays?: object\|array` | Workspace-wide references (accepts qualified symbol name or `file`+`line`+`col`) |
| 7 | `flurry_query_impls` | `luna query impls` | `target*: string`, `path?: string`, `why_not?: string`, `overlays?: object\|array` | Inherent impls, runtime/comptime trait impls, and structured `--why-not` diagnosis |
| 8 | `flurry_query_type` | `luna query type` | `file*: string`, `line*: int`, `col*: int`, `overlays?: object\|array` | Type, phase, error/effect rows, implicit args, dispatch target, and `source` |
| 9 | `flurry_inspect_item` | `luna query item` | `item*: string`, `path?: string`, `overlays?: object\|array` | FCU declaration metadata, normalized signature, attributes, and dependencies |
| 10 | `flurry_inspect_verify` | `luna query verify` | `item*: string`, `path?: string`, `overlays?: object\|array` | `FnVerificationSummary` with init/move/`Once`/`Drop` findings and `E7xxx` diagnostics |
| 11 | `flurry_expand` | `luna query expand` | `path*: string`, `item?: string`, `line?: int`, `overlays?: object\|array` | Macro/derive expansion output, provenance, and `E3xxx` diagnostics |
| 12 | `flurry_dump` | `luna dev dump` | `path?: string`, `stage?: "ast"\|"hir"\|"iir"\|"flow-ir"\|"mach-ir"\|"flprod"\|"wasm"\|"llvm"\|"asm"`, `entry?: string` | Stage IR/artifact dump |
| 13 | `flurry_eval` | `luna eval` | `expr?: string`, `entry?: string`, `path?: string`, `layout?: bool`, `overlays?: object\|array` | Zero-pollution expression/entry evaluation result or target type layout |
| 14 | `flurry_explain` | `luna explain` | `code?: string`, `list?: bool`, `stage?: string` | Error-code encyclopedia entry or stage catalog |
| 15 | `flurry_refactor_rename` | `luna refactor rename` | `file*: string`, `line*: int`, `col*: int`, `new_name*: string`, `dry_run?: bool` | Semantic rename edit set (agents SHOULD preview with `dry_run: true` first) |
| 16 | `flurry_metadata` | `luna pkg info` | `path?: string` | Resolved package graph, build targets, and umbrella workspace metadata |

**Recommended Agent Edit-Verify Loop Over MCP:**

1. Orient on unfamiliar modules with `flurry_outline` and `flurry_query_symbol` instead of loading full implementation files.
2. Check exact error rows, implicit allocator arguments, and two-phase trait satisfaction via `flurry_query_type` and `flurry_query_impls(why_not=...)`.
3. Validate candidate patches speculatively via `flurry_check(overlays=...)` before touching disk.
4. When `E7xxx` verification errors arise, inspect `flurry_inspect_verify` and `flurry_explain(code=...)` to see exact partial-move or memory-view findings.
5. Apply edits (or deterministic `flurry_refactor_rename`) and confirm behavior with `flurry_test`.

### 6.4 Shared In-Memory Cache and `.flimg` Coordination Architecture

```text
                    ┌──────────────────┐     ┌──────────────────┐
                    │  CLI Subcommands │     │  luna lsp (LSP)  │
                    │  (one-shot)      │     │  (long-lived)    │
                    └────────┬─────────┘     └────────┬─────────┘
                             │                        │
                             ▼                        ▼
┌──────────────────┐   ┌──────────────────────────────────────────┐
│  luna mcp        │──▶│     luna::agent::*  (Unified Service)    │
│  (McpSession)    │   └──────────────┬───────────────┬───────────┘
└────────┬─────────┘                  │               │
         │ persistent hot session     ▼               ▼
         │              ┌─────────────────────┐ ┌─────────────────────────┐
         └─────────────▶│ anar::Workspace-    │ │ Pure FCU Driver         │
                        │ Analyzer (in-mem)   │ │ (Fcu / Elab / Verify)   │
                        └──────────┬──────────┘ └───────────┬─────────────┘
                                   │                        │
                                   └───────────┬────────────┘
                                               ▼
                                ┌──────────────────────────────┐
                                │ Disk Cache: .flimg (FLIM v1) │
                                │ & Incremental CGU Artifacts  │
                                └──────────────────────────────┘
```

- **Hot Session State (`McpSession`)**: Persistently holds `anar::WorkspaceAnalyzer`, `workspace_root`, `sysroot`, and `cache_dir`. After the first request loads the sysroot (`builtin`, `meta`, `build`, `attrs`, `verification`, `std`) and workspace package graph, subsequent `flurry_outline`, `flurry_query_*`, and `flurry_refactor_rename` calls hit the warm in-memory symbol index and incremental document buffers directly.
- **Disk Image Coordination**: Tools that require full FCU elaboration, verification, or codegen (`flurry_check`, `flurry_inspect_*`, `flurry_test`, `flurry_eval`, `flurry_dump`) reuse zero-copy `mmap` `.flimg` (FLIM v1) package images and incremental CGU/shared-library artifacts inside `cache_dir`. Unmodified upstream packages and sysroot crates require zero recompilation.
- **Per-Request Overlay Isolation**: Whenever an MCP tool call supplies `overlays`, `McpSession` applies transactional temporary overlays to `WorkspaceAnalyzer`—saving prior document state before invocation and restoring or closing temporary buffers immediately upon completion—so a speculative `flurry_check(overlays)` never leaks state into subsequent non-overlaid tool calls.
- **On-Disk Staleness Refresh**: Because an external editor or agent file-write tool may modify workspace files between MCP calls, `McpSession` checks file modification metadata before servicing workspace queries and refreshes changed documents in `WorkspaceAnalyzer` while keeping unchanged sysroot and dependency symbols warm in memory.
- **Testable Transport Interface**: `McpServer` provides both `run_stdio()` for production CLI execution and a generic `run<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W)` method, allowing unit and integration tests to drive complete JSON-RPC lifecycles, framing edge cases, and all 16 tools deterministically in memory.

---

## 7. Phased Implementation Roadmap and Compatibility

### 7.1 Phased Delivery Plan

1. **Phase 1 — Structured Diagnostics, Modernized Test Rendering, and Error Encyclopedia**
   - Add `StructuredDiagnostic`, `StructuredSpan`, `StructuredLabel`, `StructuredSuggestion`, and `DiagnosticContext::structured_diagnostics()` in `compiler/diagnostic/src/structured.rs`, preserving full backwards compatibility with all existing diagnostic APIs.
   - Implement unified `OutputFormat` (`text|json|jsonl|concise`), modernized `luna test` rendering, and the `luna explain` encyclopedia in `compiler/luna/src/agent/{format.rs, test_render.rs, explain.rs}`.
   - Wire global `--format`, `--max-diagnostics`, `--no-ansi`, and `--quiet` into `cli` and `main.rs`, and cut `luna test` over completely to the new renderer.

2. **Phase 2 — Virtual File Overlays, API Outlines, and Semantic Queries**
   - Implement `compiler/luna/src/agent/{overlay.rs, outline.rs, query.rs}` delivering `--overlay` / `--overlay-json`, `luna outline`, and all five `luna query` subcommands (`symbol`, `def`, `refs`, `impls` with `--why-not`, `type`).
   - Integrate `anar::WorkspaceAnalyzer` and expose a read-only FCU elaboration snapshot API (`prepare_fcu_inspect_snapshot` / `FcuInspectSnapshot`) from `fcu_driver`, powering two-phase trait queries, `--why-not` diagnostics, and explicit `source: "fcu_elab" | "hir_fallback"` provenance reporting.

3. **Phase 3 — Deep Inspection, Macro Expansion, Precision Slicing, Ephemeral Eval, and Semantic Refactoring**
   - Implement `compiler/luna/src/agent/inspect.rs` and wire `luna inspect item|verify`, `luna expand`, `luna dump --item|--with-deps|--max-lines`, `luna eval` (`--comptime`, `--layout`, `--runtime`), and `luna refactor rename` (`--dry-run`).
   - Integrate Proposal 0009's `fcu_iir::fl3::decode` ([0009-symbol-mangling.md](0009-symbol-mangling.md)) for function-level slicing of LLVM IR and assembly output.

4. **Phase 4 — Native `luna mcp` Server and Warm Session Cache**
   - Implement `compiler/luna/src/mcp/{mod.rs, protocol.rs, tools.rs}` covering NDJSON JSON-RPC 2.0 framing, protocol version negotiation (`"2024-11-05"` and `"2025-03-26"`), registration of all 16 tools, and persistent `McpSession` caching.
   - Add end-to-end CLI and MCP integration tests exercising the real sysroot, multi-package workspaces, overlay isolation, and diagnostic/error paths.

### 7.2 Compatibility, Breaking Changes, and Retired Interfaces

- **BREAKING CHANGE (`luna test` output format)**: The legacy S-expression formats `(test-results ...)` and `(test-inventory ...)` are permanently removed. External scripts and test harnesses that previously parsed legacy S-expression output MUST migrate to `luna test --format json` (or `--format jsonl`) and consume stable schema fields rather than scraping human terminal text.
- **Pure-FCU Boundary**: This proposal does not restore or maintain compatibility with interfaces retired alongside the legacy NIR pipeline—specifically `--emit nir`, `--packages-stream-v1`, legacy `interpret`, and legacy `analyze`. Their replacement workflows are:

| Retired Legacy Interface | Pure-FCU Replacement |
|---|---|
| `luna dump --emit nir` | `luna dump --emit iir\|llvm\|asm` (with `--item`, `--with-deps`, `--max-lines`) |
| `luna interpret` | `luna eval --comptime` / `luna eval --runtime` |
| `luna analyze` | `luna inspect verify` / `luna query *` / `luna mcp` |
| `--packages-stream-v1` | Zero-copy `.flimg` (FLIM v1) package images managed by `fcu_driver` |

- **Existing Command Compatibility**: `luna check`, `build`, `run`, `fmt`, `lsp`, `demangle`, `symbolize`, `init`, `new`, `add`, `tree`, `lock`, `metadata`, and `clean` retain their existing default behavior and exit-code contracts whenever the new flags are not passed. All new JSON outputs include `"schema_version": 1`; future additions follow additive, backwards-compatible schema evolution within a major `schema_version`.
