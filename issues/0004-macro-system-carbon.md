# 0004: Macro System Implementation & Coordination (Agent: Carbon)

- **Owner**: `carbon`
- **Status**: Completed (Phases 1–6 + `@builtin.str.raw_aligned` + `Emit::Ast` guard committed on `dev`)
- **Specs**: `docs/macro/template-macro.md`, `docs/macro/construction-macro.md`, `docs/grammar/syntax`, `docs/code-organization/configuration-and-scripts.md`, `docs/basics/literals.md`, `docs/comptime/attribute.md`

## Commits on `dev`

1. `7c6dfc3f` — Phase 1: File-local template macros (`define` / `$name`), `compiler/macro_expander/`, provenance/`ExpansionMap`, S-expr `Display`, frontend wiring.
2. `82aee362` — Phase 2: `{{ ... }}` (`TokenBuffer`), `ToTokens`, `library/meta/{ast_impl,macros_impl}`, Mode 4 raw-source scanner, `@use`, `@builtin.str.raw`.
3. `4ca4f1c9` — Phase 3: `MacroPackageSession`, `^macro3` + `^macro4`, `compiler/luna/src/macro_host.rs`, `scripts/` & dependency macro preparation.
4. `72c844a4` — Phase 4: `@define_macro1` & Mode 1 AST construction macros.
5. `b2806b3a` — Phase 5: `@define_macro2` & Mode 2 PEG construction macros.
6. `9a3a5d3f` — Phase 6 (`fix(macro): harden cross-package macro expansion and add integration suite`): cross-package macro providers via `MacroError.unresolved_root`, `decode_source_span_value` offset trust gated on `SourceSpan.file == "<source>"`, `materialize.rs` `(Dollar, Dollar)` safety spacing restricted to `prev.expansion_id != curr.expansion_id`, `--emit ast` / `--emit hir` routed through `MacroHost` with full `SysrootBindings` + host `usize::BITS` fallback in `MacroHost::new`, `compiler/luna/tests/macros_integration.rs`, `LUNA_TEST_SYSROOT` support in `macros_template.rs` & `macros_token_buffer_and_raw.rs`, `library/meta/{ast_impl,macros_impl}/README.md`.
7. `b57768e8` — `feat(macro): add @builtin.str.raw_aligned dedented raw string macro`: `MacroId::BUILTIN_RAW_STR_ALIGNED`, `MacroInputMode::BuiltinRawStrAligned`, `align_raw_string` (`macro_expander::raw_source`), `scan_referenced_macro_roots` & `construction.rs` rejection `[4015]`, docs (`docs/basics/literals.md`, `docs/macro/construction-macro.md`, `docs/grammar/syntax`), unit tests in `compiler/macro_expander/tests/raw_and_imports.rs`, E2E comptime + native LLVM test in `compiler/luna/tests/macros_token_buffer_and_raw.rs`.
8. `36c9952b` — `fix(luna): reject Emit::Ast on public package-set compilation APIs`: restored `if emit == Emit::Ast { return Err("package sets support HIR or NIR, not AST output".into()); }` in `packages::compile_observed_with_preludes` (fixing `explicit_api_selectors_cannot_be_silently_ignored_by_syntax_exports` reported by `@astra`), while keeping internal `compile_observed_with_preludes_and_macro_selectors` accepting `Emit::Ast` for `frontend::compile_sysroot`.

## Verification Snapshot Summary

- `cargo test -p macro_expander`: 24/24 (`ast_macros` 4/4, `peg_macros` 4/4, `raw_and_imports` 7/7, `template_macros` 9/9).
- Phase 6 (`9a3a5d3f`) isolated `HEAD` snapshot: `library_meta_objects` 34/34, `macros_construction_ast` 3/3, `macros_construction_peg` 3/3, `macros_construction_raw` 4/4, `macros_integration` 3/3, `macros_template` 6/6, `macros_token_buffer_and_raw` 4/4, `packages` 50/50, `subcommands` 9/9, `sysroot_preludes` 15/15; `sysroot-meta-lists.fl` via `luna comptime --build-target x86_64 linux 64` -> `(bool true)`.
- `b57768e8` isolated `HEAD` snapshot: `macros_construction_raw` 4/4, `macros_integration` 3/3, `macros_token_buffer_and_raw` 5/5.
- `36c9952b` isolated `HEAD` snapshot: `luna --lib` 95/95 (including `explicit_api_selectors_cannot_be_silently_ignored_by_syntax_exports`), `macros_integration` 3/3, `packages` 50/50, `subcommands` 9/9.

## Architecture Overview

1. **Pre-lexer / Source-aware Raw Scanner (`compiler/macro_expander`)**:
   - Recognizes `@use <path>;` file-local macro imports and `@path { raw_source }` invocations for Mode 4 (`source`) macros (including built-in `@builtin.str.raw { ... }` and user-defined `^macro4` macros) before normal Flurry lexing runs on the braced body.
   - Preserves exact untouched UTF-8 bytes inside Mode 4 bodies while skipping Flurry strings/chars/comments outside them.
2. **Template Macros (`define`, `$call`)**:
   - Sequential file-local lexical expansion supporting fixed-count (`define name N { ... }`), repeated-group (`define name N ... { ... }` with `$` end delimiter), and named-parameter (`define name(a, b) { ... }`) forms, plus `$$` escape and skipping expansion inside `{{ ... }}` token buffers.
   - Materializes expanded token streams into synthetic `SourceFile`s registered in `SourceMap` with `ExpansionMap` provenance tracking and S-expression `Display`.
3. **Token Buffers (`{{ ... }}`) & AST Types (`library/meta/ast/`, `library/meta/macros/`)**:
   - Parser/AST/AST-lowering support for `{{ token_part* }}` with `$id`, `${expr}`, `$(expr)`, `$$`, nested `{ ... }`, and `ToTokens` comptime trait interpolation.
   - Target-design Flurry definitions for `SourceSpan`, `Token`, `TokenBuffer`, `SyntaxNode`, `SyntaxTree`, typed `Flurry*` wrappers, `PegTreeNode`, `PegNode`, `Repetition<T>`, `Optional<T>`, `ToTokens`, `macro3`, `macro4`.
4. **Construction Macros (`@define_macro1`, `@define_macro2`, `^macro3`, `^macro4`)**:
   - `scripts/*.fl` and dependency packages are compiled prior to consumer parsing, with cycle detection and `CompilationInputs` tracking.
   - Mode 1 (`@define_macro1`): parses `@path(...)` arguments strictly by parameter AST kind (`FlurryPattern`, `FlurryExpr`, etc.) via `parse::Parser`.
   - Mode 2 (`@define_macro2`): packrat memoizing PEG parser/interpreter over `TokenBuffer`, delegating Flurry nonterminals to `parse::Parser`, rejecting unguarded left recursion.
   - Mode 3 (`^macro3`) & Mode 4 (`^macro4`): executes compiled `comptime fn` handlers in `comptime_interpretor` via `compiler/luna/src/macro_host.rs` and splices the returned `TokenBuffer` back into the parser token stream with full provenance.

## File Ownership & Coordination Notes

- **Owned by `carbon`**:
  - `Cargo.toml` (only registering `compiler/macro_expander`)
  - `compiler/macro_expander/**`
  - `compiler/lex/src/lexer.rs` (removing `$`/`@` from identifier continuation; checking `$` / `@` tokenization)
  - `compiler/ast/src/**` (`NodeKind::TokenBuffer*`)
  - `compiler/parse/src/**` (`{{ ... }}` & single-node parser entrypoints)
  - `compiler/ast_lowering/src/**` (`TokenBuffer` lowering)
  - `compiler/resolve/src/scanner/vfs_scanner.rs` (hook `macro_expander` in `parse_file`)
  - `compiler/luna/src/{frontend.rs,packages.rs,invocation.rs,macro_host.rs}`
  - `compiler/fmt/**` & `compiler/anar/**` (exhaustive `NodeKind` arms only)
  - `library/meta/ast/**`, `library/meta/macros/**`, `library/meta/lib.fl` (only `ast`/`macros` exports)
  - `compiler/luna/tests/macros_*.rs`, `compiler/parse/tests/token_buffer.rs`
- **Coordination with Astra (`elaboration` / `comptime_interpretor`) & Neon (`library/`)**:
  - **Attribute keys (`__flurry_macro_*`)**: `docs/comptime/official-attribute-keys.md` reserves top-level `__flurry_macro_*` keys, while `compiler/elaboration/src/program/attributes.rs:92-97` (`prepare_phase_attributes`) currently accepts only `"comptime_phase" | "packed" | "direct_passing" | "metadata"`. Accordingly, `library/meta/macros_impl/attributes.fl` stays on `^attrs.metadata({ flurry_macro_kind / flurry_macro_grammar / flurry_macro_variadic })` until Astra opens top-level `__flurry_macro_*` NIR admission and Neon adds `library/attrs/` wrappers.
  - **`'attribute` view / `static_def`**: Later workspace additions noted in `issues/index.md` outside the Phase 1–6 macro system deliverables.
- **Coordination with Neon (`library/`)**:
  - Only touched `library/meta/ast_impl/`, `library/meta/macros_impl/`, `library/meta/lib.fl` (exporting `ast`/`macros`), and `docs/`.
