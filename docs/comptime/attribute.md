# Attribute System

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/attribute.md)

## Overview

Flurry's attribute system attaches compile-time metadata—represented as typed `meta.Object` values—to declarations, parameters, statements, match arms, and modules. Rather than inventing a bespoke mini-language of opaque pragma strings or untyped token lists for each compiler feature, Flurry builds attributes directly on its compile-time expression evaluator and normal lexical name resolution.

Two architectural principles keep the attribute system clean and composable:

1. **Uniform metadata carrier (`meta.Object`):** Every prefix attribute `^expr` evaluates `expr` at compile time to a `meta.Object` carrying key-value entries.
2. **Separation of representation from interpretation:** Constructing or attaching a `meta.Object` with a given key never grants layout, ABI, or code-transformation power by itself. Each compiler pass, built-in package, or reflection consumer explicitly defines which keys it reads, where those keys are permitted, what value types they must hold, and what diagnostics fire on violation.

---

## Syntax

Non-terminals `expr`, `definition`, `statement`, `parameter`, `condition_arm`, and `case_arm` reuse the [Global Grammar](../grammar/syntax). The local attribute productions are:

```text
attribute                -> ^expr
multi_element            -> base_element
                          | ^expr multi_element
attributed_definition    -> ^expr definition
attributed_statement     -> ^expr statement
attributed_parameter     -> ^expr parameter
attributed_condition_arm -> ^expr condition_arm
attributed_case_arm      -> ^expr case_arm
property                 -> id: expr
configuration            -> .id expr
```

Syntactic notes:

- **Prefix attribute chains (`^expr`):** Any expression evaluating at compile time to `meta.Object` may follow `^`, including object literals (`^{ some_attr: 1 }`), constants (`^attrs.packed.byte`), or `pure comptime fn` constructors (`^attrs.abi(.c)`). Multiple prefix attributes are stacked sequentially before the target element.
- **Recursive `multi_element` lists:** `multi_element` is a grammar metanotation for comma- or newline-delimited element lists (such as struct fields, enum variants, parameters, and match arms) where each `base_element` accepts an arbitrary-length chain of `^expr` prefixes. Nested lists apply this rule independently with no fixed prefix depth limit; every prefix in the chain attaches to the single immediately following element, not to the enclosing list. This rule does **not** add attribute syntax to arbitrary internal expression operands or raw token streams. Exact parsing boundaries and argument-list examples appear in [Syntax and HIR](../compilation/syntax-and-hir.md).
- **`property` vs. `configuration`:**
  - `property` (`id: expr`) is a named entry inside an object literal or extended call.
  - `configuration` (`.id expr`) appears inside a definition body or module scope to encode **user-defined metadata keys** on that enclosing definition (for example `.codec_version 2`). All **official Flurry compiler attributes** (layout, ABI, purity, effect strategy, pipeline projection, etc.) attach exclusively via `^attrs.*` wrappers—never via `.id expr` configuration or bare-key objects (see [Official Attribute Key Registry](./official-attribute-keys.md)).
- **Delimiters:** Commas between fields, parameters, and list items follow [Grammar Style](../grammar/index.md).

---

## Normative Semantics

### Object Expressions and `meta.Object`

Object literals (`{ key: value, ... }`) are first-class compile-time expressions:

1. **Dedicated HIR node and exact source preservation:** During AST lowering, object expressions become dedicated HIR `Object` nodes and are type-checked and evaluated at `comptime`. Both positional and named entries evaluate **exactly once in source order**. Nested objects and duplicate keys are preserved verbatim—the frontend never groups, merges, deduplicates, or reorders object entries merely for storage convenience.
2. **Immediate control-transfer propagation:** If an entry's expression executes a control transfer (such as `return`), it propagates immediately without evaluating subsequent entries.
3. **Comptime-only interface type:** `meta.Object` is a built-in compile-time type usable in `comptime` function signatures and constants, and **cannot** appear in runtime data interfaces.
4. **Constant materialization and normal-form input freezing:**
   - Module-level and local `const` declarations may store `meta.Object` values composed of materializable entries. Each entry preserves its exact original type and value—avoiding any loss of type identity (including opaque normal-form heads inside `Type` entries) by never reconstructing types backward from payloads.
   - A `meta.Object` composed of freezable entries may serve as a normal-form head input, preserving entry order, keys, original `Type`s, and values. Non-freezable values (such as active `comptime` value references) are rejected from frozen inputs.

Constructing a `meta.Object` does not attach attributes or merge duplicate keys:

```flurry
comptime fn metadata() -> meta.Object {
    let result = {
        enabled: true,
        nested: { checked: false },
        enabled: false,
    };
    result
}

const DEFAULT_METADATA = metadata();

comptime fn reused_metadata() -> meta.Object {
    const local_metadata = DEFAULT_METADATA;
    local_metadata
}
```

In `metadata()`, the returned object preserves **both** `enabled` entries in order. Key overriding happens only during attribute attachment/merging, never prematurely during object construction. In `reused_metadata()`, materializing `DEFAULT_METADATA` preserves every entry's original type, including any normal-form `Type` head without unfolding its body.

#### Object Preservation vs. Attribute Merging Comparison

| Aspect | `meta.Object` Literal Evaluation | Attribute Attachment / Merging |
|---|---|---|
| Duplicate keys (`{ a: 1, a: 2 }`) | **Preserved verbatim** in source order as two entries. | Later entry / outer prefix attribute overwrites earlier value for key `a`. |
| Entry evaluation order | Strictly source order, once per entry; early `return` aborts remaining entries. | Each attribute expression evaluates to a `meta.Object`; objects merge innermost-to-outermost. |
| Nested objects | Preserved verbatim without flattening or key-sorting. | Merged at top-level key granularity (unless a specific consumer defines deep semantics). |
| Type identity of entries | Preserves exact original `Type` (including opaque normal-form heads) and value. | Consumer reads typed entries and validates them against its own key contract. |
| Normal-form input freezing | Supported whenever every entry is freezable; rejects active `comptime` value references. | Not applicable to non-freezable runtime values. |

```flurry
pure comptime fn Tag<T: Type> -> Type {
    T
}

-- `meta.Object` carrying a normal-form `Type` entry preserves `Tag<u32>`
-- as an opaque normal-form head across constant materialization.
const SCHEMA_META: meta.Object = {
    schema_type: Tag<u32>,
    version: 1,
};

-- Freezable `meta.Object` used directly as a normal-form head input.
pure comptime fn AnnotatedType<info: meta.Object> -> Type {
    u32
}

typealias VersionedU32 = AnnotatedType<SCHEMA_META>;
```

### Evaluation, Targets, and Normal Lexical Scoping

1. **Compile-time evaluation requirement:** Every expression following `^` evaluates in the `comptime` stage and must yield `meta.Object`. A runtime value cannot substitute for a required compile-time attribute result.
2. **Target binding:**
   - Prefix attributes (`^expr`) attach to the immediately following definition, statement, parameter, field, enum variant, or match arm.
   - `configuration` entries (`.id expr`) attach to the **enclosing definition or module**, never to a sibling field or member written after them, and never create runtime data fields or child declarations.
3. **Structured frontend recording:** For definitions, function parameters, struct fields, enum variants (including sub-enums), and record variant fields, the frontend records each layered prefix attribute's structured HIR expression, source span, target declaration, and lexical owner in application order. File modules, nested modules, and definition-body `configuration` entries likewise record their key, full value expression, and owner, ordered before prefix attributes on the same target. Member attributes never leak onto their enclosing type, and payload/declaration order is never disrupted by attribute wrappers.
4. **Standard lexical name resolution:** Attribute expressions resolve names through [Scope and Paths](../code-organization/scope-and-paths.md). The built-in `attrs` package provides Flurry's official attribute constructors—referenced either by qualified path (`^attrs.abi(.c)`) or imported via `use attrs.abi;` (`^abi(.c)`). Attribute position performs **no** magic lookup bias toward `attrs`, and the spelling `attrs` is never treated as a special bypass around normal lexical scoping.
5. **Official key governance:** All official compiler/standard-library keys carry the `__flurry_*` prefix and must be constructed through `attrs.*` wrappers rather than raw keys; see [Official Attribute Key Registry](./official-attribute-keys.md).

### One evaluation per attachment

For a fixed semantic request, evaluate each reached attachment once with its target, substitution, lexical bindings and build inputs. Two occurrences constitute two evaluations. Aliases and re-exports preserve values without duplicating attachments. Check even unread or overridden entries. Apply file configuration before prefixes on the corresponding module declaration. Honor ordinary call evaluation order, moves, cleanup and branch selection.

Retain ordered entries and origins for the local target. Only top-level entries attach. Reflection and official checks use this same sequence for different purposes.

- `target'attribute` returns a local snapshot. Retain every positional entry and only the last occurrence of each named entry, in surviving order. Thus `a₁, b, a₂` yields `b, a₂`. Parents and inferred defaults stay out of the snapshot. Reattaching it transfers only the surviving entries.
- Check each official contract once against the complete occurrences and applicable parent facts. Publish the result for verification, layout, calls, optimization and emission. Each downstream reader consumes those facts. For example, a module frame cap of 128 and a local cap of 64 give an effective cap of 64. A local cap of 256 is invalid even before code generation.
- Keep generic obligations until substitution and settle them before publishing the instance. Record dependencies on executed bodies, actual reads, parent policies and capability versions. A prefix that asks for a layout depending on its own result creates a diagnostic cycle. Waiting, cancellation and failure never mean an empty object. Only committed work publishes diagnostics or effects.

### Supported Attachment Targets and `multi_element` Granularity

Because `multi_element` applies uniformly across list-bearing grammar positions without fixed nesting depth, prefix attributes attach cleanly to both declarations and sub-declaration items:

| Target Construct | Prefix `^expr` Supported? | Internal `.id expr` Configuration Supported? | Owner Recorded in HIR |
|---|---|---|---|
| Top-level or nested `fn`, `struct`, `enum`, `union`, `trait`, `impl`, `typealias`, `const` | Yes (arbitrary chain) | Yes (inside body of definition/module) | Target declaration |
| File module / directory `mod.fl` | Via enclosing `mod` declaration | Yes (file-scope `.id expr` attaches to file/directory module) | File or directory module |
| Function parameters (`^attr x: T`) | Yes | No | Specific parameter (never leaks to enclosing `fn`) |
| `struct` fields (`^attr field: T`) | Yes | No (`.id expr` inside `struct` attaches to the `struct`, not the next field) | Specific field (never leaks to enclosing `struct`) |
| `enum` variants, sub-enums, and record variant fields | Yes | Yes (sub-enum body) | Specific variant or record field; declaration and payload order preserved |
| Statements, `when` condition arms, `match` case arms | Yes | No | Specific statement or arm |
| Arbitrary sub-expression operand (e.g., `a + ^attr b`) | **No** | No | Syntax error (`multi_element` does not extend arbitrary internal operands) |

Example showing member-level prefix attributes alongside definition-level configuration without cross-contamination:

```flurry
^attrs.layout.align(16usize)
struct WireFrame {
    -- Attaches to `WireFrame` itself, NOT to `header`.
    .protocol_id 42,

    -- Attaches solely to the `header` field.
    ^{ wire_role: .header }
    header: u32,

    -- Attaches solely to the `payload` field.
    ^{ wire_role: .payload }
    payload: u64,
}
```

Here `WireFrame'attribute` contains `__flurry_align = 16usize` (from `^attrs.layout.align(16usize)`) and `protocol_id = 42` (from `.protocol_id 42`), while `wire_role` attaches exclusively to each respective field and never appears on `WireFrame` itself.

### Application and Override Order

When multiple attributes target the same element, Flurry defines a strict, deterministic merge order:

| Attribute Source | Application Order | Override Behavior |
|---|---|---|
| Internal `configuration` (`.id expr`) | Applied **first** (in source order) | Provides base user-defined metadata keys for the enclosing definition or module. |
| Inner prefix attributes (closest to target / rightmost) | Applied **next**, right-to-left (innermost to outermost) | Overwrites same-named keys from `configuration` or closer prefix attributes; preserves all other keys. |
| Outermost prefix attribute (farthest from target / leftmost) | Applied **last** | Has highest precedence; its value wins for any key it defines. |

For example, when an outer prefix attribute sets `some_attr: 1` and an inner prefix attribute sets `some_attr: 2`, the final attribute value for `some_attr` is `1`. Likewise, if a struct body contains `.some_attr 2` and a prefix attribute sets `^{ some_attr: 1 }`, the final value is `1`.

### Module Configurations and Reflection (`target'attribute`)

1. **Module-level configuration:** File-scope `configuration` statements attach to the file's module; configurations inside a directory's `mod.fl` attach to the directory module. See [Modules and Sources](../code-organization/modules-and-sources.md).
2. **Reading attributes at compile time (`target'attribute`):** Evaluating `target'attribute` at `comptime` returns the merged attribute `meta.Object` of the target declaration.
   - For a normal-form type instance (`Head<args>`), `target'attribute` queries the attributes of `Head`'s declaration while preserving the instance's full type identity.
   - How a retrieved key's value is interpreted belongs entirely to the consuming reflection routine or compiler pass; the generic attribute mechanism does not replace consumer-specific validation.
3. **Phase and dependency compliance:** Any `comptime` code computing or reading attributes alongside data definitions obeys [Normalization and Instantiation](./normalization-and-instantiation.md); attribute evaluation cannot bypass dependency ordering or stage constraints.

```flurry
^{ category: .numeric }
pure comptime fn Vector<T: Type, n: usize> -> Type {
    T
}

typealias Vec4 = Vector<f32, 4usize>;

comptime fn inspect_vector() -> bool {
    -- Queries `Vector`'s declaration attributes while keeping `Vec4` opaque.
    let attrs_obj = Vec4'attribute;
    let cat = attrs_obj.get(.category, Symbol);
    cat == .numeric
}
```

### Step-by-Step Merge Precedence Trace

Suppose a declaration carries both internal configurations and stacked prefix attributes:

```flurry
^{ tier: 1, tag: .outer }
^{ tier: 2, owner: .middle }
struct Layered {
    .tier 3,
    .owner .inner_cfg,
    .base true,
    value: u32,
}
```

Tracing `merge_attributes` step by step:

| Step | Source Applied | Resulting Map State |
|---|---|---|
| 1 | Internal configuration `.tier 3, .owner .inner_cfg, .base true` | `{ tier: 3, owner: .inner_cfg, base: true }` |
| 2 | Innermost prefix `^{ tier: 2, owner: .middle }` | `{ base: true, tier: 2, owner: .middle }` |
| 3 | Outermost prefix `^{ tier: 1, tag: .outer }` | `{ base: true, owner: .middle, tier: 1, tag: .outer }` |

Every key defined solely by an inner layer (`base: true`, `owner: .middle`) survives intact, while conflicting keys (`tier`) take the outermost prefix value (`1`).

---

## Common Examples

### Specifying Function ABI (`^attrs.abi(.c)`)

```flurry
^attrs.abi(.c)
fn identity(value: u32) -> u32 {
    value
}
```

`attrs.abi` constructs an official entry through a normal comptime call. Runtime functions and function types accept target-supported conventions, subject to empty effect rows and FFI representability. Structs and unions accept only `.c` representation. Check aggregate layout separately.

Normative FFI boundary rules for `^attrs.abi(.c)`:

- **External declarations require `unsafe` and are forbidden in `pure` functions**: Invoking a bodyless external `^attrs.abi(.c)` declaration crosses an unverified foreign boundary and therefore requires an explicit `unsafe` context (unless explicitly wrapped in a verified safe primitive) and is forbidden inside `pure fn`.
- **Variadic C ABI restrictions**: `Linear` values and non-C-layout aggregates may not cross C variadic (`...`) boundaries.
- **Caller/callee ABI symmetry**: Target C ABI classification (SysV AMD64 / AAPCS64 aggregate eightbytes, `i128`, and floating-point registers) must be strictly symmetric across callers, exported callees, and callbacks, driven by a single shared ABI classifier across LLVM and native backends.

### Attaching and Reading User-Defined Metadata

The key `some_attr` below is an illustrative user metadata key carrying no built-in runtime behavior:

```flurry
^{ some_attr: true }
fn example() {}

comptime {
    let attributes = example'attribute;
    let value = attributes.get(.some_attr, bool);
}
```

### Overriding Same-Named Keys Across Prefix Attributes

```flurry
^{ some_attr: 1 }
^{ some_attr: 2 }
fn annotated() {}
```

The final value of `some_attr` on `annotated` is `1`: `^{ some_attr: 2 }` applies first (closest to `fn`), and `^{ some_attr: 1 }` applies afterward and overrides `some_attr`.

### Prefix Attribute Overriding an Internal Configuration

```flurry
^{ some_attr: 1 }
struct Configured {
    .some_attr 2,
    value: u32,
}
```

`Configured`'s `some_attr` resolves to `1`: `.some_attr 2` applies first as internal configuration, and `^{ some_attr: 1 }` overrides it.

### Official Layout Attributes (`^attrs.packed.byte` / `^attrs.packed.bit`)

```flurry
^attrs.packed.byte
struct PackedPair {
    first: u8,
    second: u16,
}
```

Official layout attributes always use `^attrs.packed.byte` or `^attrs.packed.bit` (see [Structs](../type/user-defined-types/structs.md)); legacy `.packed true` configuration syntax is forbidden for official attributes. `first` and `second` are the struct's runtime fields.

### User-Defined Metadata via Internal Configuration

```flurry
struct TaggedPair {
    .codec_version 2,
    first: u8,
    second: u16,
}
```

`.codec_version 2` attaches metadata key `codec_version = 2` to `TaggedPair` for reflection or custom derivers to read via `TaggedPair'attribute.get(.codec_version, Integer)`. It adds no runtime field to `TaggedPair`.

### Rejected Attribute Patterns

```flurry
-- Rejected: official keys must go through `^attrs.*`, never bare objects or `.id expr`.
-- struct BadPacked {
--     .packed true,
--     a: u8,
-- }

-- Rejected: attribute expression must evaluate to `meta.Object` at comptime.
-- fn runtime_flag(x: bool) -> bool { x }
-- ^{ enabled: runtime_flag(true) }
-- fn bad_attr() {}

-- Rejected: attribute expression returning a non-Object type (e.g., `bool`).
-- ^true
-- fn bad_non_object() {}

-- Rejected: `^attrs.abi(.c)` requires an empty effect row on a runtime function.
-- effect log(msg: str) -> void;
-- ^attrs.abi(.c)
-- fn bad_c_effect() -> #log void {
--     log("hi")#
-- }

-- Rejected: `meta.Object` cannot cross into a runtime function's data interface.
-- fn bad_runtime_object(info: meta.Object) -> bool {
--     true
-- }

-- Rejected: cyclic attribute query cannot return a fabricated empty `meta.Object`.
-- ^{ self_tag: Cyclic'attribute }
-- struct Cyclic {
--     value: u32,
-- }
```

### Standard Lexical Resolution of `attrs` Constructors

Because `attrs` obeys ordinary lexical scoping rather than magic attribute-position lookup, users can alias official attribute constructors cleanly via `use`—and local shadowing behaves identically to any other identifier:

```flurry
use attrs.abi as calling_conv;
use attrs.packed.byte as byte_packed;

^calling_conv(.c)
fn exported_sum(a: u32, b: u32) -> u32 {
    a + b
}

^byte_packed
struct CompactHeader {
    kind: u8,
    length: u16,
}
```

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | Built-in attributes typically use meta-item syntax whose embedded expressions must macro-expand to prescribed literal forms; Flurry attribute expressions evaluate directly as typed `comptime` expressions yielding `meta.Object`. ([Rust Attributes](https://doc.rust-lang.org/reference/attributes.html#meta-item-attribute-syntax)) |
| Zig | Lacks a general-purpose `Object` attribute attachment mechanism, expressing layout and directives through dedicated type keywords (`packed struct`) and comptime facilities; Flurry carries metadata uniformly in `meta.Object` values consumed by passes and reflection. ([Zig `packed struct`](https://ziglang.org/documentation/master/#packed-struct)) |
| C11 | Lacks standardized general metadata objects, relying on compiler-specific attribute extensions (such as GCC `__attribute__`); Flurry generates structured metadata from first-class compile-time expressions. ([GCC Attributes](https://gcc.gnu.org/onlinedocs/gcc/Attributes.html)) |
| C++ | `[[...]]` attributes define bespoke argument grammars per attribute; Flurry uses a single `meta.Object` key-value result rather than inventing distinct argument syntax per key. ([C++ Attribute Grammar](https://eel.is/c++draft/dcl.attr.grammar)) |

---

## Runtime Implementation Guidelines

All attribute evaluation and merging occur strictly at compile time. The runtime receives only compiled layouts, calling conventions, instructions, or static data produced by consumers that validated those attributes:

1. Identify every consumer that affects target code generation (e.g., struct layout, ABI wrappers, branch hints, section placement, volatile lowering).
2. Read the already-validated consumer results rather than re-evaluating attribute expressions at runtime.
3. Generate target layout, instructions, and data strictly per each consumer's contract; any resulting runtime cost belongs to that feature.
4. Metadata intended solely for compile-time tooling or reflection never silently becomes a runtime struct field or static object.

**Runtime Invariants:** Attribute metadata storage must never be confused with user data fields, and compile-time evaluation of an attribute expression must never be replicated as a per-call runtime side effect.

---

## Compiler Implementation Guidelines

### Attachment, Evaluation, and Validation Pipeline

1. **Structured AST-to-HIR capture:** When parsing `^expr`, record the target element, expression, lexical owner, and span; when parsing `configuration`, record the enclosing definition/module and key-value expression. Keep `configuration` semantically distinct from `property` (definition metadata vs. named object/call entry).
2. **Order preservation:** Preserve the exact lexical nesting order of prefix attributes; never sort attributes by key name during collection.
3. **Evaluation**. Check each prefix as a comptime expression returning `meta.Object`.
4. **Reflection**. Assemble the local snapshot from ordered occurrences.
5. **Contract checks**. Validate each group once and share the result, retaining the target and occurrence spans for diagnostics.

### Module-Level and Directory `mod.fl` Configuration

File-scope `.id expr` configurations attach metadata directly to their enclosing module rather than to the first declaration written in the file:

```flurry
-- In `network/mod.fl`: attaches `subsystem = .transport` to the `network` directory module.
-- Submodules (`network/tcp.fl`, `network/udp.fl`) are discovered automatically from disk.
.subsystem .transport;

pub const DEFAULT_MTU: usize = 1500usize;
```

```flurry
-- In `network/tcp.fl`: attaches `rfc = 9293` to the `network.tcp` file module.
.rfc 9293;

pub struct TcpHeader {
    src_port: u16,
    dst_port: u16,
}
```

Similarly, for an inline nested module `mod tcp { .rfc 9293; ... }` that also carries a prefix attribute `^{ rfc: 793 }` on `mod tcp { ... }`, the standard merge rule applies: internal configuration `.rfc 9293` applies first, and the outer prefix attribute overrides `rfc` to `793`.

### Consumer Validation Checklist

The owner of each official contract validates its occurrences before publishing facts.

1. **Key ownership:** Read only keys belonging to that consumer's contract (official passes read registered `__flurry_*` keys exclusively; user tools read documented domain keys).
2. **Target compatibility**. For example, a comptime function cannot specify a runtime ABI.
3. **Value domain**. Check alignment as a power of two up to `2^29` and check ABI support against the target.
4. **Mutual-exclusion & composition checks:** Reject incompatible combinations on the same target (e.g., `^attrs.packed.byte` combined with `^attrs.layout.align(...)`, or `^attrs.compilation.inline_always` combined with extra `target_feature`).
5. **Dual-span diagnostics:** Emit errors citing both the offending attribute expression and the target declaration.

### Attribute Merging Algorithm

Process configuration in source order, then prefix objects from closest to farthest, preserving order within each object.

```text
merge_attributes(configuration, objects):
    entries = concat(configuration, flatten(reverse(objects)))
    seen = set()
    retained = []
    for entry in reverse(entries):
        if entry.positional or entry.key not in seen:
            retained.append(entry)
            if entry.named:
                seen.add(entry.key)
    return reverse(retained)
```

This specification defines merge precedence only; it does not mandate a single scheduling order for evaluating independent attribute expressions.

- **Postcondition:** Any key present in at least one prefix attribute takes the value from the **outermost** prefix attribute containing that key (and within a single object with duplicate keys, the later entry in source order wins); keys absent from all prefix attributes retain their `configuration` value.
- **Complexity:** For $K$ entries including positional elements, the expected time and space are $O(K)$, excluding expression evaluation.
- **Dependency, cycle, and budget failure handling:** When attribute reading (`target'attribute`) interacts with layout or type queries, the query graph must record exact dependency edges and states. If a cycle or resource-budget exhaustion occurs, diagnostics must point directly to the offending attribute computation—the compiler must **never** return a fabricated empty `meta.Object` to let downstream checks pass spuriously.

### Query Graph Integration Summary

| Query Interaction | Required Compiler Behavior |
|---|---|
| `T'attribute` read during layout or trait derivation | Records explicit dependency edge from layout/derivation query to `T`'s merged-attribute query. |
| Attribute expression references another declaration `U'attribute` | Evaluates `U`'s merged attributes first; detects cycles deterministically if `U` transitively depends on `T`. |
| Attribute on a normal-form instance `Head<args>'attribute` | Queries `Head`'s declaration attributes without unfolding `Head`'s body or discarding `args` from type identity. |
| Prefix attribute evaluation exceeds `ComptimeVm` budget | Aborts attribute query and marks dependent layout/codegen queries failed; never substitutes `{}`. |
