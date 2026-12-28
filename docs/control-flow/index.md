# Control Flow

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/control-flow/index.md)

Flurry's control-flow constructs are expression-oriented, statically typed, and tightly integrated with occurrence typing, affine resource cleanup, and first-class pattern matching. The control-flow specification is organized into three chapters:

| Document | Scope |
|----------|-------|
| [Basic Control Flow](./basic.md) | `if` / `when`, `for` / `while`, loop labels, `return` / `break` / `continue`, and control-flow forms of `is` / `match` |
| [Pattern Matching](./pattern-matching/index.md) | Pattern syntax and semantics, structural destructuring, custom `PatternView`, guards, and exhaustiveness checking |
| [BitVector Patterns](./pattern-matching/bitvec.md) | Segmented `BitVec` matching, base types, width checking, and cross-element bit matching |

---

## Compile-Time vs. Runtime Control Flow

Standard control-flow constructs (`if`, `when`, `for`, `while`, `match`) execute at runtime in `U₀` (or dynamically within a `comptime` function body when operating on `U₁` values).

When branching or iteration must be resolved statically during elaboration—for example, selecting branches whose types differ, inspecting compile-time type predicates, or statically unrolling over a compile-time tuple or list—use Flurry's **`inline` control-flow forms** (`inline if`, `inline when`, `inline for`). Their branch-checking, unfolding, and runtime residual rules are specified in [Comptime Blocks and `inline` Control Flow](../comptime/inlining-comptime-code.md).

---

## Interaction with Other Subsystems

Control flow interacts directly with several core Flurry subsystems:

- **Occurrence typing and PTC:** Conditional guards, `if ... is ... do`, `when` arms, and `match` arms refine type-level propositions along each branch. See [Occurrence Typing](../type/propositional-constraints/occurrence-typing.md).
- **Drop elaboration and initialization:** Early exits (`return`, `break`, `continue`) and divergent branches run deterministic reverse-order cleanup for initialized live bindings. See [Drop Elaboration](../resource-management/drop-elaboration.md) and [Moves and Initialization](../resource-management/moves-and-initialization.md).
- **Error and effect propagation:** Postfix `!`, `?`, `catch`, and algebraic effect handlers interact with normal control transfer while preserving structured cleanup. See [Errors and `catch`](../algebraic-effect-and-delimited-continuation/error-handling.md).
