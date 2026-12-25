# `parser_protocol` (`lang.flurry.parser_protocol`)

Official **Tier 2 thin protocol package** for grammar-parameterized runtime parsers, token streams, error-recovering parsers, and compile-time CMTT parser generators.

## Package Boundary

Tier 1 `builtin` and `std` intentionally restrict parsing to primitive `FromStr` scalar parsers and `builtin.text` UTF-8 scanning, while `meta.ast`/`meta.macros` serve compiler macro syntax only. General-purpose language, DSL, and protocol parsing lives in Tier 2 (`parser_protocol`) and Tier 3 implementations.

### Explicitly Excluded (Tier 3 Responsibility)

- Concrete PEG, Packrat, LL(k), LR/LALR, GLR, Earley, or Pratt execution engines
- Grammar DSL compilers (BNF/EBNF/PEG parser generators)
- Concrete lexer state machines, memoization tables, or AST arenas
- Default derivation strategies (`^attrs.derivation.default`) for open `Symbol` grammars
- Implicit global heap allocation or hardcoded `SystemAllocator`

## Exported APIs

- **Errors**: `ParseErr`
- **Value Descriptors & Location**: `TextLocation` (zero-alloc CRLF-aware line/column/offset with `Display`), `ParseSpan`, `CursorCheckpoint`, `ParseCursor`, `Associativity`, `PrecedenceLevel`, `ParseStep`, `ParseDiagnostic`
- **Dual-Mode Staged Diagnostic Tracing (`comptime trace: bool`)**: `ExpectedToken`, `DiagnosticTrace`, `TraceRecorder`, `DiagnosticCursor`, `trace_step`, `trace_cursor_step`
- **Runtime Traits**: `TokenSource`, `Parser<grammar: Symbol>`, `AllocParser<grammar: Symbol>`, `StreamingParser<grammar: Symbol>`, `ErrorRecoveringParser<grammar: Symbol>`, `DiagnosticCursor`
- **Compile-Time / CMTT Protocols**: `CompiledParserCode`, `ComptimeParser<grammar: Symbol>`, `ComptimeParserCompiler<grammar: Symbol>`
- **Domain Attributes** (`parser_protocol.attrs`, plain non-`__flurry_*` keys): `grammar`, `precedence`, `token_alias`, `skip_whitespace`

## Tier 3 Usage Sketch

```flurry
use builtin.{str, i64}
use parser_protocol.{ParseCursor, ParseErr, Parser}

fn parse_expression(parser: *P, source: str) -> !ParseErr i64
where
    P :- Parser<.pratt>,
    requires P.as(Parser<.pratt>).Output == i64,
{
    var cursor = ParseCursor.new(source);
    parser.parse_prefix(cursor.ref)
}
```
