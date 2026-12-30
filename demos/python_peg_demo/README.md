# Python Parser PEG Demo (`peg_kit`)

A standalone Flurry showcase demonstrating a real multi-line indented Python parser built on `packages/peg_kit`:

- **Grammar authored via `@builtin.str.raw_aligned { ... }`** ([grammar.fl](src/grammar.fl)), using `\x7b`/`\x7d` escapes for brace tokens, `_ws` silent horizontal whitespace and `#` comment skipping, `@rule` atomic tokens, `staged_lookup` PEXT keyword clusters (`@keyword`), `^` cut/commit annotations, and flat iterative `@climb` precedence climbing across all Python expression precedence tiers (`or`, `and`, `not`, comparisons, bitwise, shifts, additive, multiplicative, unary, and right-associative `**`).
- **Offset-preserving Python indentation lexer** ([indent_lexer.fl](src/indent_lexer.fl)) converting significant leading indentation and logical newlines (respecting `()[]{}` implicit line continuation, string literals, and blank/comment lines) into explicit `\x1d` (`INDENT`), `\x1c` (`DEDENT`), and `\x1e` (`NEWLINE`) markers while maintaining an exact 1-to-1 byte-offset map back to the original Python source.
- **Zero-copy 16B flat-arena CST (`PegDoc`) & Ariadne multi-label diagnostics** ([main.fl](src/main.fl)), parsing real Python programs (`@decorator`, `class`, `def` with type annotations & defaults, `if`/`elif`/`else`, `for`/`while`, `import`/`from ... import`, comprehensions/slices/calls/dicts/f-strings) and rendering syntax errors (missing `:` after `def`, unclosed `(` after `^` cut) directly against the original Python source via `packages/diagnostic`.

## Running

```bash
./target/debug/luna check demos/python_peg_demo --sysroot library
./target/debug/luna test demos/python_peg_demo --sysroot library
./target/debug/luna run demos/python_peg_demo --sysroot library
```
