# API Design and Module Organization

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/style/api-and-modules.md)

Well-structured Flurry APIs and module boundaries reduce cognitive load for callers while directly strengthening type inference, trait implementation coherence, and incremental compilation early cutoff. This guide establishes the design conventions for parameter placement, orthogonal abstractions, inherent vs. trait methods, package layout, `impl use` decoupling, and the three-tier ecosystem architecture.

---

## 1. Parameter Design: Positional for Mandatory Types, Clauses for Inferable or Optional Ones

When designing generic or metaprogramming APIs, partition compile-time parameters according to **whether every call site must write the argument explicitly**:

- **Positional `comptime T: Type` parameters**: If a type parameter cannot—and is not intended to—be inferred from other value arguments, callers will supply it at every single call site. Declare it as an ordinary positional `comptime` parameter rather than burying it inside `<T>` clause brackets.
- **Clause parameters (`where` / `<...>`)**: Reserve clause parameters for types inferred automatically from arguments or expected return types, parameters carrying defaults (such as `.A: Type = DefaultAllocator` and `quote .allocator: lift *A = DefaultAllocator.default`), and optional named policy or configuration overrides.

```flurry
-- Recommended: `meta.Object.get(self, key: Symbol, comptime T: Type) -> ?T`
let skip = obj.get(.serialization_skip, bool).unwrap_or(false);

-- Avoid: forcing a mandatory, non-inferable type into clause angle brackets
let skip = obj.get<bool>(.serialization_skip).unwrap_or(false);
```

Placing mandatory, non-inferable types in positional parameter slots also makes APIs compose uniformly with method chaining and higher-order wrappers: every required input appears inside `(...)`, while `<...>` signals an explicit override of an inferred or defaulted clause parameter.

### Prefer Named Clause Arguments Over Redundant Spread-and-Collect

Whenever an API takes a compile-time parameter list or optional configuration clause, pass an existing list or option directly by name (`.param = value`) instead of unpacking with `...` only to immediately collect the same list again:

```flurry
-- Recommended: direct named assignment for existing lists and optional clauses
typealias Pair = Tuple<.Es = Es>;
let pretty = doc.ref.to_json_string(.pretty = true)!;

-- Avoid: unpacking an existing `meta.List<Type>` just to re-collect it
typealias Pair = Tuple<...Es>;
```

Reserve parameter spreading (`...Es`) for call sites that genuinely concatenate multiple lists or splice individual elements into a larger tuple or argument list (for example, `Tuple<Header, ...PayloadFields, Checksum>`).

| Parameter Situation | Recommended Signature Form | Call-Site Form |
| --- | --- | --- |
| Always explicit, non-inferable type | Positional `comptime T: Type` | `obj.get(.key, bool)` |
| Inferable from value arguments | `where T` | `decode(buf)` |
| Optional with default | `where .pretty: bool = false` | `to_json_string()` or `to_json_string(.pretty = true)` |
| Forwarding an existing `meta.List<Type>` | `pure comptime fn Tuple<...Es: meta.List<Type>> -> Type` | `Tuple<.Es = Es>` |
| Runtime-dependent allocator with default | `where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default` | `Vec<u8>.new()` or `Vec<u8, .A = ArenaAllocator, .allocator = arena.ref>.new()` |

---

## 2. Separate Orthogonal Concepts Instead of Forcing One Unified Interface

When two abstractions differ fundamentally in **indexing model, type-level transformation, ownership, or lifetime shape**, give each a clean, first-class interface. Attempting to merge orthogonal concepts behind a single "universal" name produces bloated trait bounds, opaque error diagnostics, and poor ergonomics for both use cases.

### 2.1 Case Study: Struct SoA vs. Tuple SoA

In Data-Oriented Design (DOD), Struct-of-Arrays (SoA) storage arises in two structurally orthogonal forms:

| Dimension | Struct SoA (Named Records) | Tuple SoA (Positional Tuples) |
| --- | --- | --- |
| Column addressing | Projected by field-name `Symbol` (e.g., `.position`, `.velocity`) | Indexed by compile-time integer position (e.g., `0`, `1`, `2`) |
| Metaprogramming substrate | Named struct field reflection (`struct_field_names` / `struct_field_types`) | `Tuple<...Es>` type-list transformations |
| Ergonomics and metadata | Self-documenting field names; supports per-field attributes (alignment, skip, compression) | Compact anonymous layout; ideal for generic algorithms and multi-column zip combinators |

Cramming both into a single container that tries to accept either `Symbol` or integer indices and reflect either structs or tuples causes constraint explosion and awkward call sites on both sides. Instead, provide two dedicated, idiomatic types—such as `StructSoa<S>` and `TupleSoa<...Es>`—and share only the genuinely common lower-level building blocks (row-capacity bookkeeping, aligned column allocation, and iterator protocols):

```flurry
-- Named record SoA: columns addressed by field Symbol
pub struct Particle {
    position: Vec3,
    velocity: Vec3,
    mass: f32,
}

fn integrate_particles(particles: *StructSoa<Particle>, dt: f32) {
    let positions = particles.column(.position);
    let velocities = particles.column(.velocity);
    ...
}

-- Positional tuple SoA: columns addressed by compile-time integer slot
fn scale_weights(rows: *TupleSoa<u64, f32>, factor: f32) {
    let weights = rows.column(1);
    ...
}
```

### 2.2 Applying the Same Principle to Comptime / Runtime Two-Phase Protocols

Do not force every trait into a single two-phase pattern. Choose the representation based on **whether users invoke the trait's methods directly**:

- **User-facing methods called directly in both stages** (such as `Eq`, `Hash`, `Ord`, `OptionalOps`, and `Display`):
  - Provide a **dual-track** design: a runtime `Trait` paired with a `pure comptime trait ComptimeTrait`.
  - Keep method names identical across both tracks (never invent `comptime_` prefixes). In comptime contexts, member resolution automatically prioritizes the `pure comptime trait` implementation.
  - Because `comptime` has no pointers, `pure comptime trait` methods take `self` by value-reference semantics rather than `*self`.

  ```flurry
  -- Runtime track
  pub trait Eq {
      fn eq(*self, other: *Self) -> bool;
  }

  -- Comptime track: same method name, value-reference `self`
  pub pure comptime trait ComptimeEq {
      comptime fn eq(self, other: Self) -> bool;
  }
  ```

- **Compiler-internal protocols not called directly by users** (such as pattern views `ListView` / `RangeView` or variadic collectors `VariadicCollector`):
  - Prefer a **single-trait two-phase** design: declare comptime-phase members on the same trait using `^attrs.comptime_phase`, fulfilled separately by runtime `impl` and compile-time `comptime impl`. The compiler automatically dispatches to the phase matching the evaluation context.

  ```flurry
  pub trait RangeView {
      assoc Elem: Type;
      fn contains(*self, value: *Elem) -> bool;

      ^attrs.comptime_phase
      comptime fn contains_comptime(self, value: Elem) -> bool;
  }
  ```

See [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md) for the complete resolution and coherence rules of both strategies.

---

## 3. Inherent Methods, Traits, and `newtype` Views

Follow three clear ownership rules when deciding where an operation belongs:

- **Default to inherent `impl` blocks**: Operations intrinsic to a type belong in that type's own inherent `impl`, invoked via `Type.ctor(...)` or `value.method(...)`. Do not accumulate type-prefixed free functions (such as `vec_push(v, x)`), and do not invent single-purpose carrier traits solely to host single-phase inherent methods.
- **Adapt external types with `newtype` + `.as(View)`**: When attaching a local or foreign trait to a foreign type without violating Flurry's orphan rules, define a zero-cost `newtype` wrapper and let callers enter that view explicitly with `.as(View)`:

  ```flurry
  pub newtype HexByte = pub u8;
  derive Copy for HexByte;

  impl Display for HexByte {
      fn fmt(*self, out: *W) -> !W.as(ByteWriter).Err void
      where
          W :- ByteWriter,
      {
          write_hex_u8(self.*.as(u8), out)
      }
  }

  -- Caller enters the zero-cost view explicitly
  let view = raw_byte.as(HexByte);
  ```

- **Do not register global default derives on open `Symbol` protocols**: For open protocols parameterized by a format or algorithm `Symbol` (such as `Serialize<format>` or `Compress<codec>`), the protocol package must **not** register `^attrs.derivation.default`. Multiple independent ecosystem implementations may target the same format symbol with different allocation, speed, or streaming trade-offs. Instead, concrete implementation packages export named derivation strategies so users select behavior explicitly:

  ```flurry
  derive Serialize<.json>.use(json_kit.without_allocation) for User;
  ```

---

## 4. Module Splitting and File Organization

Avoid monolithic multi-thousand-line `.fl` files that mix error enums, core data structures, scanners, readers, writers, and tests together. Organize packages along clean, single-responsibility module boundaries:

```text
my_pkg/
├── package.fl        -- Declarative package manifest (omit implicit builtin packages; declare std and external/sibling deps only)
├── README.md         -- Responsibility boundaries, public API overview, and usage examples
└── src/
    ├── lib.fl        -- Package entry point + curated `pub use` re-exports (no name collisions with submodules)
    ├── errors.fl     -- Domain `*Err` enums, `Debug` impls, and reusable `.use(...)` error adapters
    ├── types.fl      -- Pure value descriptors, core data structures, and layout definitions
    ├── scanner.fl    -- Lexical or low-level byte-scanning kernel
    ├── reader.fl     -- Streaming decode / parsing paths
    ├── writer.fl     -- Streaming encode / formatting paths
    └── tests.fl      -- Dedicated test module (or standalone test files for small packages)
```

### Module Splitting Guidelines

- **Keep `lib.fl` thin**: `lib.fl` owns package-level documentation and curated `pub use` re-exports—not heavy algorithmic kernels. Avoid giving re-exported items names that collide with child submodule names:

  ```flurry
  -- src/lib.fl: thin aggregation layer
  pub use errors.{CodecErr, codec_err_adaptor};
  pub use types.{Document, FieldDescriptor};
  pub use reader.{decode_slice, JsonRawReader};
  pub use writer.{encode_into, JsonRawSink};
  ```

- **Single responsibility per submodule**: Split files along natural semantic planes (types, errors, scanning, reading, writing) rather than creating cyclic dependencies or a catch-all `utils.fl`.
- **Minimal visibility by default**: Items are package-private by default. Mark only the stable external contract as `pub`; keep internal helper routines, lookup tables, and low-level `unsafe` primitives package-private or file-private.

---

## 5. Decoupling Large Implementations with `impl use`

When a central `struct` or `enum` accumulates large inherent methods or multiple heavy trait implementations, keeping every `impl` inline in `types.fl` harms readability and forces unnecessary downstream recompilation. Instead, define package-private named implementations (`impl:name`, `comptime impl:name`, `derive:name`—always **without** `pub`) in dedicated submodules and mount them canonically inside the type body or defining module using `impl use` (see [Package Ownership and Implementation Coherence](../traits/coherence.md#explicit-mounting-of-named-implementations-impl-use)):

```flurry
-- src/codec_impl.fl
impl:json_encode JsonEncode for MyRecord {
    fn encode_json(*self, out: *W) -> ![SerializeErr, W.as(ByteWriter).Err] void
    where
        W :- ByteWriter,
    {
        ...
    }
}

-- src/types.fl
pub struct MyRecord {
    id: u64,
    name: String,

    impl use codec_impl.json_encode;
}
```

### Three Direct Benefits of `impl use`

1. **Concise, readable type definitions**: Opening `types.fl` immediately reveals the data layout alongside the complete manifest of canonically mounted implementations.
2. **Automatic canonical visibility**: Mounted implementations travel transparently with `MyRecord`; downstream packages never need extra imports to find them.
3. **Incremental compilation early cutoff**: Editing the body of `encode_json` inside `codec_impl.fl` does not perturb the Stage 5 header hash of `types.fl`, preventing cascading rebuilds across downstream dependents.

### Common `impl use` Mistakes to Avoid

- **Do not mark named mountable implementations `pub`**: A named `impl:name` intended for `impl use` must remain package-private; canonical visibility is granted exclusively through the `impl use` mount on the owning type or module.
- **Do not mount the same implementation twice**: Mounting duplicate canonical implementations for the same `(Trait, Self)` pair triggers a coherence overlap error.

```flurry
-- Rejected: `pub` on a named implementation intended for `impl use`
-- pub impl:json_encode JsonEncode for MyRecord { ... }

-- Rejected: mounting two canonical implementations of the same trait on `MyRecord`
-- pub struct MyRecord {
--     impl use codec_impl.json_encode;
--     impl use codec_impl.json_encode_alt; -- Coherence overlap error
-- }
```

### API Design Review Checklist

Before stabilizing a public module or package interface, verify five quick checks:

| Check | Question to Ask |
| --- | --- |
| Parameter placement | Are all mandatory, non-inferable types declared as positional `comptime T: Type` parameters instead of `<T>` clauses? |
| Concept orthogonality | Do distinct indexing or reflection models have separate first-class types rather than one overloaded interface? |
| Phase selection | Do user-called dual-stage traits use dual-track `pure comptime trait`, and compiler-internal protocols use `^attrs.comptime_phase`? |
| Coherence and derivation | Are external types adapted via `newtype` + `.as(View)`, and do open `Symbol` protocols avoid global default derives? |
| Incremental build boundary | Are heavy `impl` bodies separated via package-private `impl:name` + `impl use`, and is `lib.fl` limited to re-exports? |

---

## 6. Three-Tier Ecosystem Boundaries (Tier 1 / Tier 2 / Tier 3)

Flurry's package ecosystem is deliberately stratified into three layers with strict dependency and privilege boundaries:

| Tier | Location | Permitted Contents | Prohibited Contents |
| --- | --- | --- | --- |
| **Tier 1 (Six Builtin Packages)** | `library/{builtin, meta, build, attrs, std, verification}` | Compiler-coupled primitives, metaprogramming core, official `^attrs.*` (`__flurry_*`), build interfaces, and the core standard library | Unrelated high-level protocol engines or domain-specific codecs |
| **Tier 2 (Official Thin Protocol Packages)** | `ecosystem/*` | Parameterized traits, two-phase / dual-track comptime contracts, thin `effect` declarations, domain `*Err` enums, pure value descriptors, and domain-prefixed attributes (e.g., `{ serialization_rename: ... }`) | Concrete engines, state machines, lookup-table drivers, implicit global allocation, or occupying reserved `__flurry_*` keys |
| **Tier 3 (Concrete Implementation Packages)** | `packages/*` and community packages | High-throughput engines, named derivation strategies, SIMD kernels, and algebraic effect handlers | Any compiler privilege (strictly zero special-casing; equal footing with user code) |

### Practical Boundary Example: Tier 2 Protocol vs. Tier 3 Engine

- A **Tier 2** package (`ecosystem/serialization`) defines only the `Serialize<format>` and `Deserialize<format>` traits, `SerializeErr` / `DeserializeErr`, pure format descriptors, and domain-prefixed attribute keys such as `.serialization_rename` and `.serialization_skip`.
- A **Tier 3** package (`packages/json_kit`) implements `Serialize<.json>` and `Deserialize<.json>` with SWAR/SIMD scanners, `JsonRawSink`, `JsonRawReader`, and named derivation strategies (`json_kit.without_allocation`), using only public Flurry language features and standard library APIs.

Maintaining this separation ensures that multiple competing Tier 3 implementations—for example, a zero-allocation streaming JSON decoder and a SIMD-accelerated DOM parser—can interoperate cleanly through shared Tier 2 protocol traits without coupling user data structures to a single engine.
