# 23. Attributes, Structural Reflection, and Custom `derive fn`

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/23-attributes-reflection-and-custom-derivers.md)

In many systems codebases, metadata annotations, compile-time type inspection, and trait derivation are three unrelated subsystems with separate mini-languages. Flurry unifies them on top of `meta.Object` and ordinary `comptime` functions: attributes evaluate to `meta.Object`, reflection reads structure, layout, and attributes across cleanly separated layers, and `derive fn` turns reusable generation logic into standard checked trait implementations.

## The Attribute System: `^attrs.*` and `.key value`

Every prefix attribute `^expr` evaluates `expr` at compile time to a `meta.Object` and attaches it to the immediately following declaration, field, enum variant, parameter, statement, or match arm.

Official compiler attributes live in the built-in `attrs` package (and obey ordinary lexical scoping, so they can be imported or aliased with `use`). User-defined metadata can be attached either with prefix object literals (`^{ key: val }`) or with internal `.key value` configurations inside a definition or module body:

```flurry
use attrs.abi as calling_conv;

^calling_conv(.c)
fn add_c(a: u32, b: u32) -> u32 {
    a + b
}

^attrs.layout.align(16usize)
struct WireFrame {
    -- Internal configuration attaches to `WireFrame`, NOT to `header`,
    -- and adds no runtime field.
    .schema_version 2,

    -- Field-level attributes attach only to their field and never leak to `WireFrame`.
    ^{ wire_role: .header }
    header: u32,

    ^{ wire_role: .payload, redacted: true }
    payload: u64,
}
```

Two strict rules prevent accidental misconfiguration:

1. **Official attributes always use `^attrs.*`.** Writing bare keys or internal configurations such as `.packed true` is rejected; use `^attrs.packed.byte`, `^attrs.packed.bit`, `^attrs.layout.align(16usize)`, `^attrs.abi(.c)`, `^attrs.derivation.default`, or `^attrs.stable_since("1.0.0")`.
2. **Deterministic merge precedence.** When a declaration carries both internal `.key value` entries and stacked prefix `^expr` attributes, they merge in order from innermost to outermost:

| Layer | Application Order | Precedence |
|---|---|---|
| Internal `.key value` entries | Applied first (in source order) | Base user metadata |
| Inner prefix `^expr` (closest to item) | Applied next (innermost to outermost) | Overrides matching keys from earlier layers |
| Outermost prefix `^expr` (topmost) | Applied last | Highest precedence; wins on key conflicts |

```flurry
^{ tier: 1, tag: .outer }
^{ tier: 2, owner: .middle }
struct Layered {
    .tier 3,
    .base true,
    value: u32,
}
-- Merged `Layered'attribute` has: tier = 1, tag = .outer, owner = .middle, base = true.
```

## Querying Attributes and Structural vs. Layout Reflection

Reading a declaration's merged metadata uses the postfix view `Target'attribute`, which returns a `meta.Object` at compile time:

```flurry
comptime fn wire_schema_version(T: Type) -> ?Integer {
    T'attribute.get(.schema_version, Integer)
}

const FRAME_VERSION: ?Integer = wire_schema_version(WireFrame); -- 2
```

For a normal-form instance (`Vec<u32>` or a `typealias` to it), `Target'attribute` reads the merged attributes of the head declaration while preserving the instance's type identity.

### Separating Structural Reflection from Layout Queries

Flurry intentionally separates **structural reflection** (fields, names, variants, attributes) from **layout and ABI reflection** (sizes, alignments, representation kinds, ABI digests). Querying struct field names or types never forces the compiler to compute target byte layout or wait for target ABI configuration:

| Layer | Representative APIs | What It Requires |
|---|---|---|
| **Attributes** | `T'attribute`, `meta.struct_field_attributes(T)` | Declaration metadata |
| **Structure** | `meta.struct_field_names(T)`, `meta.struct_field_types(T)`, `T.fields(.include_private = true)`, `T.variants()` | Applied type definition (no target layout required) |
| **Layout & Repr** | `Type.size_of(T)`, `Type.align_of(T)`, `Type.repr_of(T)` | Concrete runtime-representable type + target ABI |
| **ABI Digest** | `meta.type_id(T) -> u128` | Concrete deliverable type + target layout (cross-session Merkle digest, distinct from compile-time `==`) |

```flurry
^attrs.packed.byte
struct PacketHeader {
    magic: u32,
    version: u16,
    flags: u8,
}

comptime fn inspect_header() -> bool {
    let names = meta.struct_field_names(PacketHeader);
    let types = meta.struct_field_types(PacketHeader);
    let is_packed = Type.repr_of(PacketHeader) match {
        meta.TypeRepr.byte_packed => true,
        _ => false,
    }
    let size_ok = Type.size_of(PacketHeader) == 7usize;
    let has_digest = meta.type_id(PacketHeader) != 0u128;
    names.len() == 3 and types[0] == u32 and is_packed and size_ok and has_digest
}
```

A few important boundaries apply to reflection:

- **Pointer layout independence:** `Type.size_of(*T)` always equals `Type.size_of(usize)` without expanding `T`, so pointer-recursive structs (`next: ?*Node`) have finite layouts while by-value cycles (`next: Node`) are rejected as illegal layouts.
- **No silent empty-list fallbacks:** Calling `meta.struct_field_types(u32)` or `meta.struct_field_types(UnappliedStruct)` is a compile-time error, never `[]`; only a genuine empty struct returns `[]`.
- **Comptime-only types have no runtime layout:** `Type.size_of(Type)` is rejected as a violated precondition (not classified as dynamically sized).
- **`meta.type_id(T)` is an ABI identity, not semantic equality:** `meta.type_id(T)` hashes canonical path, effective version (anchored via `^attrs.stable_since("...")`), target layout, and transitive dependencies into a 128-bit digest for cross-boundary ABI verification. Compile-time type checking still uses nominal `==` from Chapter 22.

## Writing Pluggable `derive fn` Strategies

A `derive fn` is a compile-time generator that produces a checked trait `impl` for a subject type (`Self`). Importantly, `derive fn` is a universal trait-derivation mechanism: it works equally for **standard core traits** (such as `Eq`, `Hash`, `Clone`, `Debug`, or your own domain traits) and **open Tier-2 protocol traits** (such as parameterized serialization or codec traits like `Serialize<.json>`).

### Default Strategies, Explicit `.use(...)`, and Multi-Trait `derive`

```flurry
trait FieldSummary {
    fn field_count(*self) -> usize;
    fn schema_tag(*self) -> str;
}

-- Default strategy registered for `FieldSummary`:
^attrs.derivation.default
derive fn summary_default for FieldSummary
where requires Type.predicates.is_struct(Self)
{
    fn field_count(*self) -> usize {
        const COUNT: usize = meta.struct_field_names(Self).len().as(usize);
        COUNT
    }

    fn schema_tag(*self) -> str {
        "standard"
    }
}

-- Named pluggable strategy accepting compile-time configuration:
derive fn summary_with_tag(tag: str, .include_redacted: bool = true) for FieldSummary
where requires Type.predicates.is_struct(Self)
{
    fn field_count(*self) -> usize {
        const COUNT: usize = comptime {
            let field_attrs = meta.struct_field_attributes(Self);
            var visible: Integer = 0;
            for i in 0..field_attrs.len() {
                let is_redacted = field_attrs[i].get(.redacted, bool) match {
                    flag? => flag,
                    null => false,
                }
                if include_redacted or not is_redacted {
                    visible = visible + 1;
                }
            }
            visible.as(usize)
        }
        COUNT
    }

    fn schema_tag(*self) -> str {
        tag
    }
}

struct Metric {
    ts: u64,
    value: f64,
}

-- Uses the `^attrs.derivation.default` strategy:
derive FieldSummary for Metric;

-- Explicitly selects a named strategy with arguments via `.use(...)`:
derive FieldSummary.use(summary_with_tag("wire-public", .include_redacted = false))
    for WireFrame;

test custom_derives {
    let m = Metric { ts: 1u64, value: 3.5f64 }
    let f = WireFrame { header: 1u32, payload: 99u64 }
    -- `m.field_count()` is 2 ("standard");
    -- `f.field_count()` is 1 ("wire-public") because `payload` is marked `redacted: true`.
    let _ = (m.field_count(), m.schema_tag(), f.field_count(), f.schema_tag());
}
```

### Reflection-Driven Field Traversal in Standard Trait Derivers

Built-in and custom derivers can also traverse a struct's fields directly using proof-carrying field handles (`Self.fields(.include_private = true)`), matching how `library/meta/deriving/runtime/` implements standard traits like `Hash` and `Eq`:

```flurry
trait Checksum {
    fn checksum(*self) -> u64;
}

impl Checksum for u32 {
    fn checksum(*self) -> u64 {
        self.*.as(u64)
    }
}

impl Checksum for u64 {
    fn checksum(*self) -> u64 {
        self.*
    }
}

^attrs.derivation.default
derive fn checksum_by_fields for Checksum
where requires Type.predicates.is_struct(Self)
{
    fn checksum(*self) -> u64 {
        var acc: u64 = 0u64;
        const fields = Self.fields(.include_private = true);
        inline for i in 0..fields.len() {
            const f = fields[i];
            acc = acc +% f.ptr(self).as(Checksum).checksum();
        }
        acc
    }
}

struct Record {
    id: u32,
    seq: u64,
}

derive Checksum for Record;
```

### Derivation Rules and Coherence Boundaries

Every generated `impl` passes the exact same checking pipeline as a hand-written `impl`:

- **Multi-trait anonymous `derive`:** `derive Copy, Eq, Clone, Debug for MyErr;` expands into independent implementations sharing the target type and `where` clauses.
- **Named derivation (`derive:name`):** Accepts a single trait expression and keeps the implementation package-private until selected or mounted via `impl use`.
- **Explicit `.use(...)` does not fall back:** If a named strategy fails its `requires` clause or applicability check, compilation fails immediately instead of retrying a default strategy.
- **Strategy identity is erased:** Applying two different strategies for the same `(Trait, Subject, Phase)` at the same specificity still triggers a coherence overlap error.
- **Safety and stage markers stay explicit:** Deriving an `unsafe trait` requires `unsafe derive`; generating a comptime-phase implementation requires `comptime derive` (covered in Chapter 24).

## Key Takeaways

- Attributes (`^expr` and internal `.key value`) evaluate at compile time to `meta.Object` and merge deterministically from internal configurations to outermost prefix attributes; official compiler keys always go through `^attrs.*`.
- Structural reflection (`meta.struct_field_names`, `meta.struct_field_types`, `Self.fields(...)`) is decoupled from target layout (`Type.size_of`, `Type.align_of`, `Type.repr_of`) and ABI digests (`meta.type_id`).
- `derive fn` defines pluggable, parameterized compile-time strategies usable for both standard traits and open Tier-2 protocol traits, selected either by `^attrs.derivation.default` or explicitly via `Trait.use(strategy)`.
- Every derived implementation undergoes full coherence, orphan, safety, and contract checking—derivation never bypasses type-system rules.

---

**Navigation:** [← 22. Type Identity, Normal-Form Heads, and Branch Refinement](22-type-identity-normal-forms-and-refinement.md) · [Tutorial Index](README.md) · [24. Two-Phase Traits, Comptime Protocols, and Custom Views →](24-two-phase-traits-and-comptime-protocols.md)

**Authoritative References:** [Attribute System](../docs/comptime/attribute.md) · [Type Reflection and Layout](../docs/type/reflection-and-layout.md) · [Type ID](../docs/type/type_id.md) · [Derivation and Strategies](../docs/traits/derivation.md) · [`library/meta/deriving/runtime/hash.fl`](../library/meta/deriving/runtime/hash.fl) · [`library/meta/reflection/structure.fl`](../library/meta/reflection/structure.fl)
