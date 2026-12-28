# Source Preparation, Parsing, and HIR

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/syntax-and-hir.md)

## Overview

Parsing must first establish unambiguous syntactic boundaries. Determining whether an opening brace `{` after an `if` condition begins an extended application on the condition expression or begins the `if` body changes the meaning of the entire program.

By the time a program enters High-Level Intermediate Representation (HIR), all syntactic grouping boundaries are fixed, attribute prefix chains are attached to their exact elements, and language-defined `take view` operations (`'type`, `'bitvec`, `'intrinsic`, and others) have been lowered into dedicated semantic node kinds. Downstream elaboration and checking never need to re-parse raw spelling or guess whether an identifier after `'` is an ordinary field or a special view operator.

## Syntax

```text
attribute -> ^expr
multi_element -> base_element
    | ^expr multi_element
parenthesized_expr -> (expr)
parenthesized_pattern -> (pattern)
extended_application -> expr { (property | expr)* }
extended_application_pattern -> pattern { (property_pattern | pattern)* }
take_view -> expr ' id
```

Here `multi_element` and `base_element` are grammar meta-notations used to describe attribute-prefixed list parsing: `base_element` stands for whatever element production is permitted by the enclosing syntactic list. They do not introduce new surface constructs, and an arbitrary raw token sequence does not automatically become a `multi_element` list merely because it contains repeated separators or tokens.

## Formal Specification

### Input Preparation and Source Identity

Before lexing and parsing begin, the project dependency graph establishes three explicit inputs:

1. **The source file set**: The exact set of source files belonging to each package and module.
2. **The package build instance**: Target metadata, build mode, and explicit configuration values bound to that build instance.
3. **Available construction macros**: Macros supplied by upstream dependency packages or pre-built `scripts/` units.

Two strict boundary rules protect source hygiene during preparation:

- **Explicit admission of generated text**: Any source text emitted by build tasks or macro preparation must be explicitly admitted into the module's source set before it participates in module discovery, name resolution, or type checking.
- **No implicit scope leakage from scripts**: Local bindings declared inside build scripts or construction macro implementations never leak implicitly into the lexical scope of downstream consumer modules.

Static containers (`mod`, `struct`, `enum`, `union` without generic or runtime clauses) and import graphs are interpreted according to [Code Organization](../code-organization/index.md). Identity preservation obeys two dual rules:

- **Same declaration via multiple paths**: When two distinct import or re-export paths resolve to the same underlying declaration, both preserve the exact same declaration identity and origin.
- **Distinct declarations sharing a name**: Two declarations with identical spelling from different origins must never be merged merely because of file scanning or discovery order.

### Attributes on List Elements

In any syntactic list governed by the `multi_element` rule (such as argument lists, parameter lists, struct fields, enum variants, or statement/item lists where attributes are permitted), each individual element may be preceded by an arbitrarily nested chain of prefix attributes `^expr`:

- **No arbitrary fixed syntax depth**: The grammar places no hardcoded limit on how many prefix attributes may stack on a single element.
- **Element-local attachment**: Each prefix attribute decorates the immediately following element—never the enclosing list as a whole. Nested syntactic lists apply the same rule independently to their own elements.
- **No blanket operand prefixing**: Supporting `multi_element` lists does not implicitly allow `^expr` before arbitrary sub-operands inside binary or unary expressions. What base forms and separators are valid remains governed by the specific grammar production at that syntactic position.
- **Evaluation and override order**: Multiple attributes on the same element follow the semantics of the [Attribute System](../comptime/attribute.md): attributes apply from **innermost to outermost**, so an outer attribute overrides matching keys from an inner attribute.
- **Validation stays with consumers**: Syntactic acceptance of an attribute does not mean every key is meaningful on every target; downstream consumers still validate target applicability, key names, and value types.

### Outer Delimiter Boundaries for Expressions and Patterns

Expression and pattern parsing are context-sensitive with respect to outer block delimiters:

1. **Block-headed constructs suppress trailing extended application**: Whenever an enclosing construct expects a `{ ... }` block immediately following a header expression (such as `if cond { ... }`, `while cond { ... }`, or `for x in iter { ... }`), the expression parser must not allow a postfix `extended_application` (`expr { ... }`) at that outer level to consume the opening brace belonging to the enclosing construct.
2. **Propagation into embedded patterns**: This outer block restriction must propagate through constructs such as `matches` into any embedded unclosed pattern position. Without propagation, the outer expression parser would stop before `{`, but an embedded pattern like `.empty` would still greedily parse the `if` body as an `extended_application_pattern` (`.empty { ... }`).
3. **Delimited inner scopes reset the restriction**: Parentheses `( ... )`, call argument lists `( ... )`, indexing brackets `[ ... ]`, and other closed inner delimiters establish fresh, unrestricted parsing contexts for their interiors. Restricting the outer header does not forbid struct literals or extended patterns inside parenthesized sub-expressions.
4. **Parenthesized patterns vs. single-element tuples**: Parentheses around a pattern `(pattern)` serve solely for syntactic grouping and boundary disambiguation; commas continue to distinguish tuple patterns. Thus `(p)` is a grouped pattern, not a one-element tuple pattern.

| Syntactic Position | Outer `{` Belongs To | Extended Application `{ ... }` Allowed? |
|---|---|---|
| Top-level `if <cond> { ... }` header | The `if` body | No (must wrap in `(...)` to construct a struct) |
| Top-level `while <cond> { ... }` header | The `while` body | No (must wrap in `(...)` to construct a struct) |
| Embedded `if x matches <pat> { ... }` pattern | The `if` body | No (propagated from `if` header into `<pat>`) |
| Inside `if (<expr>) { ... }` parentheses | Outer `if` body; inner `{` belongs to `<expr>` | Yes (inner scope is closed by `)`) |
| Inside `if (x matches <pat>) { ... }` parentheses | Outer `if` body; inner `{` belongs to `<pat>` | Yes (inner scope is closed by `)`) |
| Inside `let x = Foo { a: 1 };` initializer | `Foo { a: 1 }` extended application | Yes (no trailing header block expected) |
| Inside call argument `f(Foo { a: 1 })` | `Foo { a: 1 }` extended application | Yes (delimited by call parentheses) |

### Take View Operations

The postfix operator `expr ' id` forms a `take view` operation:

- **Kind determined by view name**: The exact semantic operation (such as `'type`, `'bitvec`, `'intrinsic`, `'attribute`, `'reach`, and other language-defined views) is identified by the view name `id`, and its legality conditions are governed by the corresponding language chapter.
- **No implicit runtime read or privilege escalation**: Observing a value's compile-time type via `expr'type` does not read runtime memory contents, and taking a view never grants additional mutability, ownership, or safety permissions beyond what the underlying operation contract allows.
- **Dedicated HIR classification before evaluation**: Entering HIR fixes the operation kind of every recognized view, even though the operand's type and the view's value may not yet be elaborated or evaluated.
- **Intrinsic `.as(T)` adjacency preserved**: When an intrinsic view invocation is paired with a direct `.as(T)` output-type specification, HIR lowering must preserve that syntactic adjacency according to [Intrinsics and Output Types](../pipeline-projection/intrinsics.md) rather than prematurely desugaring `.as(T)` into an ordinary value cast on an untyped or `void` call.

## Common Examples

### Independent Attribute Chains on Call Arguments

```flurry
use std.prelude.*;

fn keep_flag(value: bool) -> bool {
    value
}

test argument_attribute_chain {
    let result = keep_flag(
        ^{ some_attr: 1 }
        ^{ some_attr: 2 }
        true,
    );
    println("{}", result);
}
```

Here `some_attr` is a user-defined metadata key that introduces no extra runtime behavior. Tracing attachment and merge order step by step:

1. The parser iterates over prefix attributes inside the argument `multi_element`: outer `^{ some_attr: 1 }`, inner `^{ some_attr: 2 }`.
2. Both wrap only the base element `true` (not the enclosing argument list or `keep_flag`).
3. Attributes apply from inner to outer: `{ some_attr: 2 }` first, then `{ some_attr: 1 }` overrides `some_attr` to `1`.
4. The argument `true` evaluates once at runtime and prints `true`.

### Attributes on Nested `multi_element` Lists

```flurry
struct PacketHeader {
    ^{ doc_tag: "outer_version" }
    ^{ doc_tag: "inner_version" }
    version: u8,
    ^{ doc_tag: "flags" }
    flags: u8,
}
```

Each field in `PacketHeader` is an independent `multi_element`. The two-attribute chain attaches exclusively to `version`, while `^{ doc_tag: "flags" }` attaches exclusively to `flags`. Neither chain bleeds across field separators or attaches to `PacketHeader` itself.

### Outer Braces Belong to the `if` Body

```flurry
struct Flag {
    enabled: bool,
}

fn classify(enabled: bool) -> u32 {
    if enabled {
        1
    } else {
        0
    }
}

fn from_object() -> u32 {
    if (Flag { enabled: true }).enabled {
        1
    } else {
        0
    }
}
```

In `classify`, the `{` immediately following `enabled` opens the `if` body; the parser is forbidden from combining `enabled` with `{ 1 }` as an extended application. In `from_object`, the struct construction `Flag { enabled: true }` lies inside parentheses `( ... )`, which temporarily re-enables extended application; once the closing `)` restores the outer boundary, the outer `{` cleanly begins the `if` body.

#### Rejected Example: Unparenthesized Struct Literal in an `if` Header

```flurry
fn invalid_header() -> u32 {
    -- Rejected at parse time: `{` is reserved for the `if` body,
    -- so `Flag` cannot consume `{ enabled: true }` without grouping parentheses.
    if Flag { enabled: true }.enabled {
        1
    } else {
        0
    }
}
```

Without parentheses around `Flag { enabled: true }`, the parser treats the first `{` as the start of the `if` block, producing a parse error on `enabled: true` and `.enabled`.

### Embedded Patterns Inherit the Outer Block Boundary

```flurry
enum Message {
    data { value: u32 },
    empty,
}

fn is_empty(message: Message) -> bool {
    if message matches .empty {
        true
    } else {
        false
    }
}

fn has_data(message: Message) -> bool {
    if (message matches .data { value: _ }) {
        true
    } else {
        false
    }
}
```

In `is_empty`, the block boundary propagates through `matches` to `.empty`, ensuring `{ true }` is parsed as the `if` body rather than a payload pattern on `.empty`. In `has_data`, wrapping `message matches .data { value: _ }` in parentheses creates a closed scope where `.data { value: _ }` can freely consume its payload braces while the outer `{` begins the `if` body.

#### Rejected Example: Unparenthesized Extended Pattern Before an `if` Block

```flurry
fn invalid_pattern_header(message: Message) -> bool {
    -- Rejected at parse time: the outer `if` block restriction propagates
    -- through `matches` into `.data`, so `{ value: _ }` is parsed as the `if` body.
    if message matches .data { value: _ } {
        true
    } else {
        false
    }
}
```

### Composing `take view` Operations

```flurry
pure comptime fn ValueType(quote value: Any) -> Type {
    value'type
}
```

`value'type` observes the type description of `value` without reading runtime memory. Lowering records the dedicated `TypeOf` view operation in HIR so downstream passes never mistake `type` for an ordinary struct field or method lookup. Chained views such as `value'bitvec'type` nest cleanly left-to-right into `TypeOf(BitVecView(value))`.

### Parenthesized Patterns vs. Tuple Patterns

```flurry
fn extract_pair(pair: (u32, u32)) -> u32 {
    let (a, b) = pair;
    let (first) = a;
    first + b
}
```

Here `(a, b)` contains a comma and parses as a two-element tuple pattern destructuring `pair`. By contrast, `(first)` has no comma and parses as a `parenthesized_pattern` grouping `first`—matching `u32` directly rather than expecting a one-element tuple. This grouping property is what allows `(message matches .data { value: _ })` and nested patterns with `or` alternatives (such as `(.empty or .data { value: 0 })`) to disambiguate boundaries cleanly without inventing wrapper tuples.

### Preserving Intrinsic `.as(T)` Adjacency Through HIR Lowering

```flurry
^intrinsic_enum
enum BitOp {
    ctpop,
}

unsafe fn bit_count(x: u32) -> u32 {
    BitOp.ctpop'intrinsic(x).as(u32)
}
```

During AST-to-HIR lowering:

1. `BitOp.ctpop'intrinsic` lowers via the view dispatch table to `IntrinsicView(Tag(BitOp.ctpop))` rather than a generic field lookup.
2. The immediately enclosing call `BitOp.ctpop'intrinsic(x)` paired with `.as(u32)` lowers as an **explicitly typed intrinsic call node** carrying output type `u32`.
3. HIR lowering does **not** prematurely lower `BitOp.ctpop'intrinsic(x)` as a `void`-returning call followed by an ordinary `.as(u32)` value conversion.

### Rejected Example: Invalid Attribute Prefix Before an Arbitrary Binary Sub-Operand

```flurry
fn invalid_operand_attr(a: i32, b: i32) -> i32 {
    -- Rejected at parse time: binary operator operands are not `multi_element`
    -- lists, so `^expr` cannot be attached directly to the right-hand operand of `+`.
    a + ^{ tag: 1 } b
}
```

Prefix attribute chains are governed strictly by `multi_element` grammar positions (parameters, arguments, struct fields, enum variants, and attributed items/statements)—not arbitrary expression sub-operands.

### While-Loop Pattern Conditions Also Respect Outer Block Boundaries

```flurry
fn drain_non_empty(msg: Message) -> u32 {
    var total = 0u32;
    while (msg matches .data { value: _ }) {
        total += 1u32;
        break;
    }
    total
}
```

Just as in `if`, placing `(msg matches .data { value: _ })` inside parentheses resets `stop_before_outer_block` inside the grouping scope so `.data { value: _ }` parses as an `extended_application_pattern`, while the outer `{` after `)` unambiguously opens the `while` loop body.

### Worked Step-by-Step Trace of `parse_multi_element`

Tracing the parser on a two-attribute argument element:

```flurry
^{ a: 1, b: 10 }
^{ b: 20, c: 30 }
flag_expr
```

| Parser Step | Internal Buffer / Action | Resulting Structure |
|---|---|---|
| 1. Loop iteration 1 | Sees `^`; parses `expr` stopping cleanly at `}` without consuming next `^` | `prefixes = [ ^{ a: 1, b: 10 } ]` |
| 2. Loop iteration 2 | Sees `^`; parses `expr` stopping cleanly at `}` without consuming `flag_expr` | `prefixes = [ ^{ a: 1, b: 10 }, ^{ b: 20, c: 30 } ]` |
| 3. Base element | No leading `^`; parses `base_element` (`flag_expr`) and checks list separator | `element = flag_expr` |
| 4. `wrap_from_inner_to_outer` | Applies `prefixes[1]` first (innermost), then `prefixes[0]` (outermost) | Merged metadata: `{ a: 1, b: 10, c: 30 }` attached strictly to `flag_expr` |

Because step 1–2 runs in a flat iterative loop rather than host recursion, even machine-generated code with hundreds of stacked attributes consumes `O(1)` host stack frames while remaining subject to explicit resource budgets.

## Key Differences from Rust, Zig, C, and C++

- **Rust and GCC**: Both `rustc`'s HIR ([Rust HIR](https://rustc-dev-guide.rust-lang.org/hir.html)) and GCC's GENERIC ([GCC GENERIC](https://gcc.gnu.org/onlinedocs/gccint/GENERIC.html)) demonstrate that front-end semantic IRs need not mirror raw parse-tree shapes one-to-one. Flurry uses this separation specifically to normalize `take view` operators, attribute attachment chains, and intrinsic `.as(T)` adjacency before elaboration.
- **Attributes across systems languages**: Rust attributes (`#[...]`), C++ attributes (`[[...]]`), C compiler extensions (`__attribute__`), and Zig's type/comptime constructs serve related configuration roles, whereas Flurry attributes are first-class `meta.Object` expressions with uniform inner-to-outer key merging across `multi_element` lists. See [Attribute System](../comptime/attribute.md#design-comparison-across-systems-languages).

## Runtime Implementation Design Guidance

- **Zero overhead from grouping and metadata**: Parenthesized grouping and attribute prefix attachment generate no extra runtime calls or temporary copies. Runtime code executes only the control flow established by parsing and honors any ABI, layout, or lowering directives validated by attribute consumers.
- **View lowering is operation-specific**: Dedicated HIR nodes for `take view` do not imply that every view emits a machine instruction. Compile-time inspection views such as `'type` are fully consumed during compilation; operational views such as `'bitvec` lower according to their dedicated algebraic and layout contracts.

## Compiler Implementation Guidance

### Parsing Context Flow

```mermaid
flowchart LR
    A["Outer Statement / Header"] -->|"stop_before_outer_block = true"| B["Condition Expr"]
    B -->|"matches"| C["Embedded Pattern (inherits true)"]
    B -->|"enter '(' ... ')'"| D["Delimited Inner Scope (false)"]
    D -->|"exit ')'"| B
    B -->|"outer '{'"| E["Header Body Block"]
```

### List Parsing and Context Propagation

```text
parse_multi_element(context):
    prefixes = read_attribute_prefix_chain(context)
    element = parse_base_element(context)
    check_element_separator(element)
    return wrap_from_inner_to_outer(prefixes, element)

parse_condition_before_block():
    parse_expression(stop_before_outer_block = true)
    propagate that boundary to embedded unclosed pattern positions
    parse the outer block
```

Three implementation invariants prevent subtle parser bugs:

1. **Strict boundary between attribute expressions and target elements**: Reading the `expr` in `^expr` must stop cleanly at the end of the attribute expression so it does not greedily swallow the target element's leading identifier or keyword as a call or postfix suffix.
2. **Scoped context save/restore**: Entering parentheses, call argument lists, or bracketed index expressions pushes a fresh parser context with `stop_before_outer_block = false`; exiting the delimiter unconditionally restores the enclosing context.
3. **Iterative prefix collection**: Collect attribute prefix chains iteratively (into a buffer/slice) rather than via unbounded recursion so deep attribute chains in source code cannot overflow the compiler's host call stack. If a configured resource budget is exceeded, emit a resource-exhaustion diagnostic and fail parsing—never silently truncate the chain and succeed.

### Dedicated HIR Node Kinds

Every language-defined `take view` operator lowers through a dispatch table to its own dedicated HIR node kind. The following names illustrate the semantic distinction rather than mandating exact internal Rust enum identifiers:

| AST Form | Lowered HIR Form | Semantic Role |
|---|---|---|
| `value'type` | `TypeOf(lower(value))` | Compile-time type observation without runtime read |
| `value'bitvec` | `BitVecView(lower(value))` | Fixed-width bit-vector view operation |
| `value'bitvec'type` | `TypeOf(BitVecView(lower(value)))` | Composed view: type of the bit-vector view |
| `tag'intrinsic` | `IntrinsicView(lower(tag))` | Target intrinsic operation tag reference |
| `target'attribute` | `AttributeView(lower(target))` | Compile-time reflection of merged `meta.Object` attributes |
| `value'reach` | `ReachView(lower(value))` | Specification-layer reachability projection |

Lowering dispatches uniformly through the view operation table, carrying both the lowered operand and exact provenance spans. No recognized view may be left as a generic string-keyed field projection; this applies to *all* defined views, not merely as a special case for `'type` and `'bitvec`.

For intrinsics, when an `IntrinsicView` call is immediately followed by `.as(T)`, HIR lowering must preserve their direct syntactic adjacency so elaboration recognizes the explicit output type contract rather than typing the intrinsic call prematurely as `void` and then treating `.as(T)` as an ordinary type conversion.

### Worked Lowering Trace: Chained `take view` Into Nested HIR Nodes

Consider a chained view expression combining bit-vector viewing and type inspection:

```flurry
pure comptime fn BitVecTypeOf(quote value: Any) -> Type {
    value'bitvec'type
}
```

Tracing AST parsing through HIR lowering step by step:

1. **AST**: Left-associative postfix `' id` parses `value'bitvec'type` as `TakeView(TakeView(Ident("value"), "bitvec"), "type")`.
2. **HIR dispatch on inner view**: `"bitvec"` hits the view operation table and lowers to `BitVecView(LocalRef(value))` with the inner `'bitvec` provenance span.
3. **HIR dispatch on outer view**: `"type"` hits the view operation table and lowers to `TypeOf(BitVecView(LocalRef(value)))` with the outer `'type` provenance span.
4. **Downstream elaboration**: Reads the dedicated `TypeOf` and `BitVecView` node kinds directly—never performing an ad-hoc string lookup for fields named `"bitvec"` or `"type"` on `value`.

### Input Preparation, Provenance, and Recovery Checklist

| Concern | Mandatory HIR Guarantee |
|---|---|
| **Declaration identity** | Two import paths pointing to the same item resolve to one `DefId`; two distinct items with identical spelling never collide |
| **Generated source admission** | Only text explicitly admitted into the module's source set enters lexing and parsing; script locals stay isolated |
| **Type-dependent members** | Method calls (`x.m()`) and associated projections remain unresolved typed obligations in HIR, never bound to the first lexical name match |
| **Provenance retention** | Every HIR node retains both source-file relative spans and macro/generation expansion origins |
| **Ephemeral node numbering** | AST/HIR node indices are valid strictly inside their owning representation; caches use stable semantic identities |
| **Cost accounting** | Linear token/structural lowering is metered separately from macro execution, parser error recovery, and downstream semantic queries |

### Acceptance Criteria for Parsing and HIR Lowering

1. Stacked `^expr` attribute chains on `multi_element` lists merge inner-to-outer and attach strictly to their single base element without host stack overflow on deep chains.
2. Outer `{ ... }` headers in `if`, `while`, and `for` never misparse trailing expressions or embedded `matches` patterns as extended applications, while parenthesized inner scopes remain unrestricted.
3. Every defined `take view` lowers through the dispatch table to its dedicated HIR node kind, and `.intrinsic(...).as(T)` preserves direct output-type adjacency.
4. Two import paths to the same item yield identical declaration identities, while identically spelled items from distinct origins remain strictly separate.
