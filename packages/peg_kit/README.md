# `lang.flurry.packages.peg_kit`

Compile-time staged PEG (Parsing Expression Grammar) parser generator for Flurry with:

- **Ergonomic raw-string grammar authoring** via `@builtin.str.raw_aligned { ... }` (including `\xHH` escapes such as `\x7b`/`\x7d` for braces inside raw aligned blocks, optional `;` rule terminators, and `--` / `#` comments).
- **Rich PEG surface syntax**: silent trivia rules (`_ws`), atomic lexical rules (`@ident`), diagnostic labels (`rule "human label" <- ...`), cut/commit (`^`), named field projections (`name:expr`), lookahead (`&e`, `!e`), quantifiers (`?`, `*`, `+`, `{n}`, `{m,n}`), ASCII case-insensitive literals (`'kw'i`), character classes (`[^"\\\x00-\x1f]`), valid UTF-8 `.`, `SOI`/`EOI`, and flat iterative **precedence climbing** (`@climb(atom) { ... }`).
- **Strictly O(|G|) compile-time validation & specialization**: direct and hidden-nullable left-recursion cycle detection with exact cycle trace (`A -> B -> A`), nullable infinite-loop rejection, 256-bit `FIRST(e)` computation, `simd.lex` vectorization (`skip_ws_fast`, `find_byte_fast`, `find_any2_fast`, `DelimAndCtrlPolicy`), SWAR multi-byte literals, `staged_lookup.pext_hash` keyword clusters, and disjoint-`FIRST` zero-checkpoint choice dispatch.
- **Four orthogonal API layers**:
  - **Layer A**: `peg_is_valid`, `peg_has_rule`, `is_peg_match`, `check_peg`, `scan_peg_stream` (`#on_peg_token` with 16-byte `PegTokenSpan`).
  - **Layer B**: `PegOutputType`, `peg_is_zero_alloc`, `parse_peg` (synthesizing concrete `StructBuilder` records for named fields or `Tuple<...>` with exact `&input` reachability), and `PegMatcher` (`AsCell` + `TuplePatternView`).
  - **Layer C**: 16-byte flat Arena CST `PegDoc<.A, quote .allocator>` (`OptionCase` niche `PegNodeId`/`PegRuleId`, `&self.nodes_view()` reachability, `parse_peg_doc` and buffer-reusing `parse_peg_doc_into` with `DecideAllocErr`).
  - **Layer D**: `comptime_parse_peg` (`CtPegNode`) and `StagedPeg` implementing Tier 2 `parser_protocol` (`Parser<.peg>`, `AllocParser<.peg>`, `ErrorRecoveringParser<.peg>`, `ComptimeParser<.peg>`, `ComptimeParserCompiler<.peg>`).
- **Two-stage diagnostics**: 1-byte `PegErr` on the zero-overhead `trace = false` hot path, plus cold `trace = true` replay (`diagnose_peg`) with committed `^` rule spans, deduplicated expected sets (excluding `_` silent trivia), multi-label Ariadne rendering via `packages/diagnostic`, and `#emit_item<PegDiagnostic>` multi-error recovery (`parse_peg_recovering`).
