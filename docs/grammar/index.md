# Grammar Style

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/grammar/index.md)

Flurry's surface syntax adopts a familiar systems-language brace-and-keyword aesthetic while making deliberate, uniform choices in four areas: dot-separated projection paths, postfix expression chains, prefix type constructors, and whitespace-sensitive infix operators. This chapter explains the rationale and concrete syntactic conventions behind those rules. For the working formal grammar productions, see [syntax](./syntax).

## What You Will Learn

- How paths and type-level method calls are written uniformly as dot projections
- Why value expressions favor postfix syntax while type expressions favor prefix syntax
- Rules for `take view` (`'`), comments, separators, semicolon elision, outer construct boundaries, infix whitespace, boolean/bitwise operators, and explicit safety/encapsulation declarations
- Recommended naming conventions (for complete idioms and performance patterns, see [Code Style and High-Performance Engineering](../style/index.md))

---

## Paths and Types

All namespace, module, member, and associated-item paths use **dot projection** syntax: `a.b.c` selects `c` from `a.b`. Flurry does not use `::` for paths.

Because **types are compile-time expressions** in Flurry, type expressions and value expressions share a single unified syntax. To call an operation defined on the metatype `Type` itself—rather than looking up an associated member on a specific type value—write `Type` explicitly as the receiver:

```flurry
let usize_bytes: usize = Type.size_of(usize);
let align: usize = Type.align_of(u64);
```

Using `Type.size_of(T)` avoids any ambiguity between calling a method belonging to `Type` and projecting a user-defined associated member named `size_of` on `T`.

```flurry
-- Valid: dot-separated module and associated-item paths
use std.prelude.*;
use std.io.IoErr;

let nan = f64.NaN;
let default_alloc = std.mem.DefaultAllocator.default;
```

---

## Expressions: Postfix-Oriented

Value expressions strongly prefer **postfix** forms. Postfix chaining keeps left-to-right dataflow readable without nested parentheses and simplifies incremental parsing and IDE completion:

| Operation | Postfix Form | Notes |
|-----------|--------------|-------|
| Address-of | `some_val.ref` | Produces a pointer `*T` to the place |
| Dereference | `some_val.*` | Reads or accesses through a pointer `*T` |
| Optional / error / effect propagation & elimination | Postfix operators (`?`, `!`, `! { ... }`, `.use(...)`) | Integrates directly into method chains |
| Pattern matching | Postfix `match` (`expr match { ... }`) | Evaluates scrutinee first, then branches |
| Type conversion | `some_val.as(usize)` | `as` is a keyword with call-like syntax |
| Borrowed dynamic interface | `some_val.ref.dyn(TraitExpr)` | `dyn` is a keyword with call-like syntax |

Both `as` and `dyn` are reserved keywords whose postfix invocation mimics method-call syntax so they chain cleanly alongside ordinary `.method(...)` calls:

```flurry
let kind = age match {
    ..= 18 => "child",
    ..= 60 => "adult",
    _ => "elder",
}

let raw_addr = value.ref.as(usize);
let reader = buf.ref.dyn(Reader);
```

### Take View (`'`)

A systems language cannot—and should not—reserve a new keyword for every specialized projection or inspection perspective on a value. Inspired by Ada's attribute tick, Flurry provides the **take view** postfix operator: `expr'id` (evolved conceptually from `.` to `'`, eliminating the need for a reserved `type` keyword):

```flurry
const SomeType: Type = some_val'type;
```

The compiler and verification layers define a growing set of standard view kinds, including:

- **Type and structural views:** `type`, `bitvec`, `tuple_enumerate`, `multi_deref`
- **Interior mutability and memory views:** `cell`, `refcell`, `reach`
- **Specification and verification views:** `old`, `call_outcomes`, `drop_outcomes`, `call_view`, `unfold`, `fold`

Because `'` introduces a dedicated view-kind namespace, new views can be added without colliding with user field names, method names, or general identifiers.

### Target Intrinsics (`'intrinsic`)

Target-specific pipeline projection operations use the form `expr'intrinsic(argument*)`. When `.as(T)` immediately follows an `'intrinsic(...)` call, it specifies the intrinsic's **output type directly**; omitting `.as(T)` treats the intrinsic as producing `void`. Crucially, this `.as(T)` is not a post-hoc cast from `void` to `T`—it informs the intrinsic elaboration itself. For complete typing rules and target validation, see [Intrinsics and Output Types](../pipeline-projection/intrinsics.md).

```flurry
-- Directly types the intrinsic result as u32 (not a cast from void)
let lane = target'intrinsic(lane_id).as(u32);
```

---

## Type Expressions: Prefix-Oriented

On the type side, Flurry favors **prefix** combinators. Prefix composition makes nested qualifiers unambiguous to read from outermost layer to innermost payload and aligns cleanly with bidirectional type inference. Because compile-time dependent types can express fixed-size arrays and slices directly as parameterized types, Flurry does not introduce dedicated built-in bracket syntax such as `[T; N]` or `&[T]`.

| Syntax | Meaning | Layer |
|--------|---------|-------|
| `?T` | Optional type | Value may be `T` or `null` (independent layered presence) |
| `!Errors T` | Error modal type | Value is `T` or one of the errors in `Errors` |
| `#Effects T` | Effect modal type | Computation may perform `Effects` and yield `T` |
| `dyn TraitExpr` | Dynamic interface (trait object) type | Type-erased subject satisfying `TraitExpr` |
| `%c T` | Closure modal type | Value carrying closure environment `c` |
| `*T` | Pointer type | Pointer to storage of type `T` |
| `&reachability_set T` | Reachability modal type | Value/reference bounded by `reachability_set` |

### Layering and Modal Prefix Precedence

Modal prefixes compose cleanly from outside in (see [Proposal 0017](../proposal/0017-modal-types.md)). For example, `#Effects !Errors T` preserves two distinct nested layers—an outer effect modal layer (`#Effects`) wrapping an inner error modal result (`!Errors T`)—without parsing `!` as a postfix operator applied to `Effects`. If a modal prefix's own header expression requires an operator that could collide with the next prefix layer, enclose the header expression in parentheses to delimit its scope.

Modal types always respect the outer delimiters of their enclosing grammar constructs:

- The closing `|` of a lambda parameter list is never absorbed into an inner type expression.
- The turnstile `|-` and closing `>` of a contextual code type (`< Ψ |- R >`) are never absorbed into an inner type expression.

### Modal Body Boundaries

A modal prefix's body (`#`, `!`, `&`, `%`) **includes** a function return arrow (`->`), but **stops before** outer relational comparisons (`==`, `!=`), trait bounds (`:-`), and boolean connectives (`and`, `or`). Use parentheses whenever a tighter inner grouping is intended:

| Expression | Parsed Grouping | Explanation |
|------------|-----------------|-------------|
| `#Effects fn() -> T == Other` | `(#Effects fn() -> T) == Other` | Compares the entire effect modal function type against `Other` |
| `#Effects T :- TraitExpr` | `(#Effects T) :- TraitExpr` | Applies the trait bound to the effect modal type `#Effects T` |
| `!IoErr fn(usize) -> usize` | `!IoErr (fn(usize) -> usize)` | Error modality wraps the function type including `-> usize` |
| `(!IoErr T) == Other` | Explicit grouping | Equivalent to `!IoErr T == Other` |
| `#Effects !IoErr T` | `#Effects (!IoErr T)` | Outer effect modal layer wraps inner error modal layer |
| `?(![IoErr, FormatErr] T)` | `?(![IoErr, FormatErr] T)` | Optional wrapping a multi-error row result |

The `!`, `&`, and `%` modal prefixes follow the exact same body boundary rules as `#`.

#### Delimiter Interaction Examples

```flurry
-- Valid: lambda parameter closing '|' terminates the qualified type cleanly
let handler = |res: !IoErr usize| res match {
    n! => n,
    error _ => 0usize,
};

-- Valid: CMTT turnstile '|-' and closing '>' terminate inner qualified types cleanly
typealias StagedRead = < buf: *u8 |- !IoErr usize >;

-- Valid: parenthesizing a qualifier header expression when needed
typealias DynamicRow = #(compute_effects()) !IoErr u64;
```

### Explicit Safety and Encapsulation Surface Syntax

Flurry keeps safety boundaries, negative implementations, global mutability, representation opacity, and staged unsafe requirements syntactically explicit in declarations:

- **Unsafe traits, negative impls, and `final` items:** Traits with soundness invariants are declared `unsafe trait` and implemented via `unsafe impl`; explicit negative implementations use `impl not C for T` (used for protocols such as `Send`/`Sync`, `Allocator`, and `StackPool`; see [Trait Declarations](../traits/declarations.md) and [Coherence](../traits/coherence.md)). Non-overridable specialization items may be marked `final`.
- **Global static storage:** `static id: T = init` declares an immutable global requiring `T :- Sync`. Mutable raw global storage must be written explicitly as `static var id: T (= init)?` and may only be accessed inside `unsafe` blocks (see [Bindings and Assignment](../resource-management/bindings.md)).
- **Newtype representation visibility:** In `newtype Name = Underlying`, the underlying representation is module-private by default. Exposing transparent conversion publicly requires writing `newtype Name = pub Underlying` (see [Newtype and Typealias](../type/user-defined-types/newtype-and-typealias.md)).
- **Staged unsafe code in CMTT:** If a quoted CMTT code fragment contains `unsafe { ... }`, its contextual code type carries the explicit `unsafe` capability prefix `unsafe < Ψ |- R >` and requires an `unsafe` context at the splice site (see [Contexts and Substitution](../cmtt/contexts-and-substitution.md)).

---

## Comments

Flurry uses Haskell/Ada-style comment delimiters rather than `//` or `/* */`, keeping `/` available strictly for division and separated-op suffixes:

- **Line comment:** `-- ...` (runs until the end of the line)
- **Block comment:** `{- ... -}` (supports nested block comments; see [Lexical Structure](../basics/lexical.md))

```flurry
-- Single-line comment explaining the invariant
{- Block comment that may span
   multiple lines {- including nested notes -} -}
```

---

## Separators, Attributes, and Semicolon Elision

### Multi-Element Attribute Chains

Grammar lists parsed under the `multi` rule allow an attribute prefix (`^expr`) to be attached recursively before each element. The attribute decorates that individual element while the list separator continues to be determined by the element's own grammar production. This rule does **not** turn raw token lists or arbitrary inner operand positions into attribute entry points. See [Source Preparation, Parsing, and HIR](../compilation/syntax-and-hir.md) for exact boundaries and examples.

### Properties vs. Configurations vs. Official Attributes

Flurry distinguishes three syntactically distinct metadata/argument forms by their semantic target:

| Form | Syntax | Semantic Role |
|------|--------|---------------|
| **Property** | `id: expr` | Named field or named item inside an object or extension call |
| **Configuration** | `.id expr` | Definition-scoped user-defined metadata attribute (e.g., `.my_tag true`) |
| **Official compiler attribute** | `^attrs.*` | All built-in/official compiler attributes (e.g., `^attrs.packed.byte`, `^attrs.layout.base_type(u8)`) |

Official compiler attributes always use the `^attrs.*` prefix form and never use `.id expr`. See [Attribute System](../comptime/attribute.md) and [Official Attribute Keys Specification](../comptime/official-attribute-keys.md).

### Comma vs. Semicolon Rules

In [`syntax`](./syntax), repetitions written `foo*` omit separators for brevity. In concrete Flurry source code, separators are governed strictly by the **production of the item itself**, never by whether the enclosing delimiters happen to be a `struct` body or a block:

- **General items** (struct fields, function parameters, `match` / `when` arms, tuple elements, argument lists): separated by **commas** `,`.
- **Statements** (expression statements, `let` / `var` bindings, `return`, statement-level definitions): separated by **semicolons** `;`.

For example, inside a `struct` body, field declarations are separated by commas, whereas statement-level items (such as nested declarations that follow statement rules) follow statement separation rules.

### Semicolon Elision After `}`

When the last token of a statement or item is already a closing brace `}`, the trailing semicolon that would otherwise follow it is **omitted** (never write `};`):

```flurry
struct Foo {
    man: Man,
    pub fn foo() {}
}

let kind = age match {
    ..= 18 => "child",
    ..= 60 => "adult",
    _ => "elder",
}
```

In this example:
- `pub fn foo() {}` ends with `}`, so no `;` follows it.
- `let kind = age match { ... }` ends with `}`, so no `;` follows it.
- Statements that do **not** end with `}` (such as `start();` or `let x = 1;`) still require `;` between consecutive statements.

```flurry
-- Valid: semicolons between non-brace statements, omitted after brace-terminated match
let base = compute_base();
let label = base match {
    0 => "zero",
    _ => "nonzero",
}
log(label);

-- Rejected: redundant semicolon after a brace-terminated statement
-- let x = flag match { true => 1, false => 0 };
```

---

## Context and Outer Construct Boundaries

Both expressions and patterns are constrained by the syntactic boundary of their enclosing control construct. Specifically, the opening `{` of a construct body (such as `if cond { ... }` or `while cond { ... }`) is never consumed as a postfix extension application on the condition expression.

This outer-boundary restriction propagates through `matches` into the pattern on its right-hand side so that `if x matches Foo { ... }` parses `{ ... }` as the `if` body rather than a struct-pattern brace on `Foo`. Parentheses explicitly open an unconstrained inner scope whenever a struct pattern or extension application is intended inside a condition:

```flurry
-- Valid: parenthesized struct pattern inside an `if` condition
if (x matches Point { x: 0, y: _ }) {
    handle_y_axis();
}
```

Outer construct boundaries are enforced independently of operator whitespace rules. See [Source Preparation, Parsing, and HIR](../compilation/syntax-and-hir.md) for the complete specification.

---

## Infix Operators and Whitespace

Whether the seven base binary operator characters—`<`, `>`, `+`, `-`, `*`, `/`, `%`—and their suffixed variants are parsed as **whitespace-separated infix operators (`separated op`)** is determined strictly by surrounding whitespace:

- **Parsed as infix (`separated op`):** Both the character immediately before the first operator character and the character immediately after the final suffix character must be whitespace (space, tab, newline, etc.). A separated operator may carry `0` to `4` suffix characters drawn from `<>-+/*%^&!#.|`, yielding forms such as `a - b`, `a < b`, `a +% b`, `a +| b`, `a +. b`, `a ++ b`, `a << 2u32`, and `a >>> 1u32`.
- **Not parsed as infix:** If either side touches a non-whitespace character, the token is not a separated infix operator. This keeps generic type arguments (`Vec<Vec<usize>>`), unary negation (`-23`), and pointer types (`*self`, `*u8`) completely unambiguous.
- **Exceptions:**
  - `--` (line comment) and `->` (function/arm arrow) always take precedence over `separated op`.
  - `<=`, `>=`, standard compound assignments (`+=`, `-=`, `*=`, `/=`, `%=`), and ranges (`..`, `..=`) are parsed by their own dedicated productions. Flurry does **not** provide wrapping compound assignment operators such as `+%=`.

For the full precedence table, associativity rules, and trait protocol mappings, see [Operators and Suffix Protocols](../basics/operators.md).

---

## Predicates and Bitwise Operations

### Boolean Operators

Boolean logic uses English keywords rather than C-style punctuation (`||`, `&&`, `!`):

```flurry
if not ready or (a and b) {
    wait_for_signal();
}
```

- `not`: logical negation on `bool`
- `and`: short-circuiting logical conjunction on `bool`
- `or`: short-circuiting logical disjunction on `bool`

### Bitwise Operations

Flurry deliberately does **not** provide standalone punctuation symbols for bitwise AND, OR, XOR, or NOT—because `&`, `|`, `^`, and `~` are dedicated to reachability types, lambdas and union types, typed attributes, and other core syntax (pattern alternatives use the keyword `or`).

Bit-level operations are provided through three structured mechanisms:

1. **Shift and rotate separated operators:** `<<` and `>>` (standard shifts) and `<<<` and `>>>` (cyclic rotations) are provided via the `<` / `>` suffix operator protocol (see [Operators and Suffix Protocols](../basics/operators.md)).
2. **Bitwise `and`, `or`, `not` on `BitVec`:** On `BitVec` values, `and`, `or`, and `not` perform element-wise bitwise AND, OR, and NOT. Unlike `bool`, binary `and` and `or` on `BitVec` **always evaluate both operands exactly once** and do not short-circuit.
3. **Standard math functions and `BitVec` algebra:**
   - Call functions from the `math` module (exported via `builtin.prelude`), such as `math.bit_and`, `math.bit_or`, and `math.bit_xor`; or
   - Use [BitVec Algebra](../program-synthesis/bitvec-algebra.md) via `'bitvec`, slicing, concatenation (`++`), shifts, and bitwise combinators so the compiler can synthesize and optimize bit-level mappings directly.

---

## Naming Conventions

Consistent naming communicates semantic roles immediately at every call site and declaration:

| Category | Convention | Examples |
|----------|------------|----------|
| Functions, variables, modules, packages, macros, ordinary enum variants, non-type parameters, handlers, effects, custom `case` names, predicates, lemmas, axioms, invariants, outcomes | `snake_case` | `parse_header`, `item_count`, `std.io`, `ok_status`, `emit_item` |
| Compile-time constants and global statics | `SCREAMING_SNAKE_CASE` | `MAX_FRAME_SIZE`, `DEFAULT_PORT` |
| Type names and trait names | `PascalCase` | `StructDefinition`, `Allocator`, `PatternView` |
| Error type names | `PascalCase` ending in `Err` | `IoErr`, `AllocErr`, `ReallocErr`, `FormatErr`, `Utf8Err` |
| Error enum variants | `PascalCase` | `OutOfMemory`, `InvalidLayout`, `WriteZero` |

### Spelling Out Words

When an identifier consists of one or two words, write out the full words rather than abbreviating them. Widely established terms that function as standalone words in systems programming (such as `vec`) may be retained:

- **Preferred:** `StructDefinition`, `buffer_length`, `parse_integer`
- **Avoid:** `StructDef`, `buf_len`, `parse_int`

Note the deliberate distinction between ordinary enum variants (`snake_case`) and error enum variants (`PascalCase`): this visual contrast makes failure values immediately distinguishable in `match` arms and `error ...` expressions:

```flurry
-- Ordinary enum: snake_case variants
enum ConnectionState {
    disconnected,
    handshaking,
    established(u64),
}

-- Error enum: PascalCase type ending in Err, PascalCase variants
enum SocketErr {
    ConnectionRefused,
    TimedOut,
    BrokenPipe,
}
```

---

## Quick Syntax Comparison: Value Side vs. Type Side

The contrast between postfix value operations and prefix type constructors is a defining hallmark of Flurry's readability:

| Concept | Value Expression (Postfix) | Type Expression (Prefix) |
|---------|----------------------------|--------------------------|
| Pointer | `val.ref`, `ptr.*` | `*T` |
| Optional | `opt?` (propagate / match) | `?T` |
| Error result | `res!`, `res! { ... }` | `!Errors T` |
| Effectful computation | `comp.use(handler)` | `#Effects T` |
| Dynamic interface | `val.ref.dyn(Reader)` | `dyn Reader` |
| View / reflection | `val'type`, `val'bitvec` | `Type`, `BitVec<N>` |

Because value chains grow rightward and type layers wrap leftward, complex pipelines such as `file.read_header()!.as(u64)` and complex signatures such as `#Io !ParseErr ?Header` remain visually balanced and free of nested precedence surprises.

---

## Code Style and Engineering Patterns

For detailed guidance on idiomatic Flurry style (`! { ... }` / `.use(handler)`, guard returns and nesting flattening, `?T` / `!E T` combinators, `do { ... }` vs. `{}` blocks, direct dot-calls without redundant `.as(Trait)`), state-of-the-art performance patterns, and API/module architecture, see the dedicated style chapters:

- [Code Style and High-Performance Engineering Overview](../style/index.md)
- [Idiomatic Code Style](../style/idiomatic-code.md)
- [High-Performance and SOTA Optimization Patterns](../style/performance-patterns.md)
- [API Design and Module Organization](../style/api-and-modules.md)
