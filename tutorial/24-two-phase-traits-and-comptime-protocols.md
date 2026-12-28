# 24. Two-Phase Traits, Comptime Protocols, and Custom Views

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/24-two-phase-traits-and-comptime-protocols.md)

Many types—such as `str`, `?T`, `!E T`, integers, and custom domain structs—live in both `runtime` and `comptime` code. Yet the two stages have different operational rules: runtime methods take `*self` pointers and may use runtime memory or effects, whereas compile-time methods are pointer-free and take value-reference `self`.

Flurry handles cross-stage traits through two complementary patterns—**single-trait two-phase protocols** (`^attrs.comptime_phase` + `comptime impl`) and **dual-track `pure comptime trait`s** (`Eq` / `ComptimeEq`)—alongside custom `case` pattern views and two-phase variadic/property collection protocols.

## Trait Phase Membership vs. Function Execution Stage

Flurry keeps two properties strictly separate:

1. **Trait phase membership (`runtime phase` vs. `comptime phase`):** Determines whether a member is fulfilled by `impl` / `derive` or by `comptime impl` / `comptime derive`.
2. **Function execution stage (`fn` vs. `comptime fn`):** Determines whether a method's body executes at runtime or at compile time.

| Trait Declaration | Member Annotation | Trait Phase | Fulfilled By |
|---|---|---|---|
| `trait Tr` | *(none)* | Runtime phase | `impl Tr for T` / `derive Tr for T` |
| `trait Tr` | `^attrs.comptime_phase` | Comptime phase | `comptime impl Tr for T` / `comptime derive Tr for T` |
| `pure comptime trait CTr` | *(all members implicitly comptime phase)* | Comptime phase only | `comptime impl CTr for T` / `comptime derive CTr for T` |

Inside a `comptime impl` (whether for a `^attrs.comptime_phase` member or for a `pure comptime trait`), every compile-time method **must explicitly declare `comptime fn`** and use pointer-free `self` (never `*self`). Writing `comptime impl` never silently rewrites an ordinary `fn` into `comptime fn`.

## Single-Trait Two-Phase Protocols (`^attrs.comptime_phase`)

When a protocol belongs logically to one trait—especially compiler-driven protocols where the compiler dispatches to the runtime or comptime phase automatically—annotate the compile-time members with `^attrs.comptime_phase` (exported by `attrs.prelude`):

```flurry
use attrs.comptime_phase;

trait CodecInfo {
    -- Read-only signature-level associated item shared across both phases.
    assoc WireWidth: usize;

    fn encode_len(*self) -> usize;

    ^comptime_phase
    comptime fn static_width(self) -> usize;
}

struct FrameHeader {
    tag: u16,
}

impl CodecInfo for FrameHeader {
    assoc WireWidth: usize = 2usize;

    fn encode_len(*self) -> usize {
        FrameHeader.as(CodecInfo).WireWidth
    }
}

comptime impl CodecInfo for FrameHeader {
    assoc WireWidth: usize = 2usize;

    ^comptime_phase
    comptime fn static_width(self) -> usize {
        FrameHeader.as(CodecInfo).WireWidth
    }
}

test two_phase_codec {
    let runtime_hdr = FrameHeader { tag: 7u16 }
    const STATIC_W: usize = comptime {
        let hdr = FrameHeader { tag: 7u16 }
        hdr.static_width()
    }
    let _ = (runtime_hdr.encode_len(), STATIC_W);
}
```

### Shared Coherence and No Cross-Specificity Fallback

For an ordinary trait, `impl` and `comptime impl` live in **one shared implementation world**:

- Complementary `impl` and `comptime impl` blocks for the same head must agree on any shared signature-level `assoc` item (writing `assoc WireWidth: usize = 4usize;` in `comptime impl` above is a compile-time error).
- Implementation resolution picks the **most specific relation first**, and only then checks whether that winning relation supplies the requested phase. If a specialized runtime `impl Inspect for Special` exists without a matching `comptime impl Inspect for Special`, calling a comptime-phase method on `Special` fails with a missing-phase error—it **never** falls back to a blanket `comptime impl Inspect for T`.

## Dual-Track `pure comptime trait` (`Eq` / `ComptimeEq`)

When a type exists in both stages and **users directly call identically named methods** (such as `eq`, `ne`, `hash`, `is_some`), putting two same-named methods inside one trait would collide. Flurry solves this with **dual-track traits**: an ordinary runtime trait paired with a `pure comptime trait`:

- `builtin.Eq` / `meta.ComptimeEq`
- `builtin.Hash` / `meta.ComptimeHash`
- `OptionalOps` / `meta.ComptimeOptionalOps`

In `pure comptime trait`, the keyword `pure` means **comptime-phase-only** (not functional purity—methods still write `comptime fn` or `pure comptime fn` explicitly). Flurry has no standalone `comptime trait` syntax.

```flurry
struct TagId {
    raw: u32,
}

impl Eq for TagId {
    fn eq(*self, other: *Self) -> bool {
        self.raw.* == other.raw.*
    }
}

comptime impl ComptimeEq for TagId {
    comptime fn eq(self, other: Self) -> bool {
        self.raw == other.raw
    }
}

fn runtime_same(a: TagId, b: TagId) -> bool {
    a.eq(b.ref)
}

comptime fn comptime_same(a: TagId, b: TagId) -> bool {
    -- In comptime context, unqualified lookup prioritizes `pure comptime trait`
    -- (Tier 1), selecting `ComptimeEq.eq` without any `comptime_` prefix.
    a.eq(b)
}
```

Unqualified method lookup in a comptime expression checks visible `pure comptime trait` candidates first (Priority Tier 1) before ordinary traits (Tier 2):

- If exactly one `pure comptime trait` applies, it locks in; if it later fails signature or contract checking, lookup diagnoses that error directly rather than falling back to a runtime trait.
- If two `pure comptime trait`s compete, lookup reports ambiguity (disambiguate with `value.as(ComptimeEq).eq(other)`).
- Runtime expressions never consult `pure comptime trait` implementations.

### Choosing Between Dual-Track and Single-Trait Two-Phase

| Criterion | Dual-Track (`Trait` + `pure comptime trait`) | Single-Trait Two-Phase (`^attrs.comptime_phase`) |
|---|---|---|
| Primary caller | Users calling `x.method(...)` directly in both stages | Compiler-driven protocols dispatched by stage |
| Method names | Identical user-facing names (`eq`, `hash`, `is_some`) with no `comptime_` prefix | Separate runtime and comptime protocol entries inside one trait |
| Comptime lookup tier | Priority Tier 1 (`pure comptime trait`) | Ordinary trait tier (Tier 2) |
| Shared coherence | Independent trait worlds | One shared implementation world (complementary halves) |
| Built-in examples | `Eq`/`ComptimeEq`, `Hash`/`ComptimeHash`, `OptionalOps`/`ComptimeOptionalOps` | `ConcatPatternView`, `VariantPatternView`, `VariadicCollector`, `ExtendedVariadicCollector` |

## Custom Pattern Views (`case`) and Two-Phase Pattern Protocols

Flurry provides two complementary ways to customize pattern matching: lightweight **`case` views** on your own types, and **compiler-driven two-phase pattern view protocols** for syntax like `++`, `[a, ...rest]`, ranges, and virtual tagged handles.

### Custom `case` Views

A `case` view is declared inside a `struct` or `impl` block and returns an optional payload (conventionally `?Tuple<...>`): `null` signals non-match, while a present tuple supplies extracted values to `.name(p0, p1)` patterns. Annotating a read-only `*self` view with `^attrs.purity.p3` lets the pattern compiler cache one call across multiple arms and skip materializing wildcard (`_`) fields:

```flurry
struct HttpRequest {
    method: str,
    path: str,
    content_length: usize,

    ^attrs.purity.p3
    pub case post_json(*self) -> ?Tuple<str, usize> {
        if self.method.* == "POST" and self.content_length.* > 0usize {
            (self.path.*, self.content_length.*)
        } else {
            null
        }
    }
}

fn route(req: HttpRequest) -> str {
    req match {
        .post_json("/api/items", len) if len <= 4096usize => "create_item",
        .post_json("/api/items", _) => "payload_too_large",
        .post_json(path, _) => path,
        _ => "fallback",
    }
}
```

### Two-Phase Compiler Pattern Protocols

Built-in pattern syntax connects to single-trait two-phase protocols in `builtin` (see [`library/builtin/protocols/patterns.fl`](../library/builtin/protocols/patterns.fl)):

- **`ConcatPatternView`** (`"prefix" ++ rest` / `head ++ ".fl"`): `impl ConcatPatternView for str` powers runtime matching using `*self`, while `comptime impl ConcatPatternView for str` powers compile-time string splitting using value-reference `self`.
- **`ListPatternView`** (`[first, second, ...rest]`): provides runtime `*self` and `^attrs.comptime_phase` `self` hooks.
- **`RangePatternView`** (`lo..hi`, `lo..=hi`): checks `RangeEnd<Bound>` in runtime and `RangeEnd<BoundComptime>` in comptime.
- **`VariantPatternView`** (and marker `unsafe trait StableVariantPatternView`): lets compact data-oriented handles (such as an arena `NodeIndex`) match `.tag(p0, p1)` or `.tag { field: pat }` without an AoS `enum` layout, with `assoc View: pure comptime fn(Symbol) -> Type` computing each tag's payload view type.

Each protocol has a corresponding `unsafe trait Stable*` subtrait certifying referential stability so the compiler can deduplicate observations into a single decision DAG and prove exhaustiveness on closed tag sets.

## Variadic and Property Collection Protocols

Variadic calls (`f(a, b, c)`) and extended property calls (`f { host: "localhost", port: 8080 }`) likewise use single-trait two-phase protocols in `builtin`:

```flurry
-- Excerpt from `library/builtin/protocols/ops.fl`:
-- pub trait VariadicCollector {
--     assoc Tmp: pure comptime fn(Type) -> Type = |_s: Type| -> Type { void }
--     fn variadic_init() -> Tmp(S) where S;
--     fn variadic_collect(tmp: *Tmp(S), args: S) -> ... Self where S;
--
--     ^attrs.comptime_phase
--     comptime fn comptime_variadic_collect(args: S) -> Self where S;
-- }
--
-- pub trait ExtendedVariadicCollector {
--     assoc Tmp: for<Ps: Type> Type = |_ps: Type| -> Type { void }
--     fn extended_variadic_init() -> Tmp<Ps> where Ps;
--     fn extended_variadic_collect(tmp: *Tmp<Ps>, properties: Ps) -> &properties Self where Ps;
--
--     ^attrs.comptime_phase
--     comptime fn comptime_extended_variadic_collect(properties: Ps) -> Self where Ps;
-- }
```

In a runtime variadic call, the compiler initializes caller-side temporary storage with `variadic_init()` and passes the evaluated argument tuple `args: S` into `variadic_collect`. In a compile-time call—such as a `comptime fn` taking `...items: meta.List<Type>` or a `meta.Object` property collector—the compiler routes automatically to the `^attrs.comptime_phase` hook (`comptime_variadic_collect` / `comptime_extended_variadic_collect`) with zero runtime staging overhead.

## Key Takeaways

- Trait phase (`impl` vs. `comptime impl`) and function execution stage (`fn` vs. `comptime fn`) are orthogonal; methods inside `comptime impl` must explicitly write `comptime fn` and use pointer-free `self`.
- Use **dual-track** (`Trait` + `pure comptime trait`) when users directly call identically named methods in both stages (`Eq`/`ComptimeEq`, `Hash`/`ComptimeHash`); comptime lookup prioritizes `pure comptime trait` without `comptime_` prefixes.
- Use **single-trait two-phase** (`^attrs.comptime_phase` + `comptime impl`) for compiler-driven protocols (`ConcatPatternView`, `VariantPatternView`, `VariadicCollector`, `ExtendedVariadicCollector`), sharing one coherence world across both phases.
- Declare custom `case` views (annotated with `^attrs.purity.p3` when read-only and stable) for reusable destructuring patterns with cached observations and skipped wildcard fields.

---

**Navigation:** [← 23. Attributes, Structural Reflection, and Custom derive fn](23-attributes-reflection-and-custom-derivers.md) · [Tutorial Index](README.md) · [25. Typed Staged Code Construction with CMTT →](25-typed-code-construction-with-cmtt.md)

**Authoritative References:** [Comptime and Runtime Phases of Traits](../docs/comptime/the-comptime-phases-of-traits.md) · [Syntax Protocols and Capability Entry Points](../docs/traits/protocols.md) · [Pattern Matching](../docs/control-flow/pattern-matching/index.md) · [`library/builtin/protocols/patterns.fl`](../library/builtin/protocols/patterns.fl) · [`library/builtin/protocols/ops.fl`](../library/builtin/protocols/ops.fl)
