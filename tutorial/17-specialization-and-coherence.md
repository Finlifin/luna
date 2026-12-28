# 17. Partial Specialization, Structural Specificity, and Coherence

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/17-specialization-and-coherence.md)

Generic libraries often want a single uniform interface — such as a serializer, wire codec, or cloning bridge — that works for every type while providing faster or tighter implementations for concrete structures like byte slices or fixed-width integers. At the same time, an open package ecosystem must prevent two independent packages from registering conflicting implementations for the same type.

Flurry addresses both needs together through **structural specificity** (which deterministically ranks overlapping specializations), **package ownership and coherence** (which guarantee a single unambiguous implementation across packages), and **sound negative constraints** (which let APIs exclude traits without relying on fragile open-world assumptions).

## Partial Specialization by Structural Specificity

Consider a wire codec `Encode` that handles any `Buffer<T>` element-by-element, while specializing `Buffer<u8>` to copy raw bytes in one pass:

```flurry
trait Encode {
    fn encode_tag(*self) -> str;
}

struct Buffer
where
    T,
{
    len: usize,
}

-- General fallback for any type `T` (specificity 0).
impl Encode for T
where
    T,
{
    fn encode_tag(*self) -> str { "generic" }
}

-- Structural specialization for any `Buffer<T>` (specificity 1).
impl Encode for Buffer<T>
where
    T,
{
    fn encode_tag(*self) -> str { "buffer_loop" }
}

-- Concrete fast path for `Buffer<u8>` (specificity 2).
impl Encode for Buffer<u8> {
    fn encode_tag(*self) -> str { "raw_bytes_fast_path" }
}

test encode_specialization {
    let raw = Buffer<u8> { len: 64 }
    let ints = Buffer<u32> { len: 16 }
    let scalar: u32 = 7;

    println("{}", raw.encode_tag());    -- "raw_bytes_fast_path"
    println("{}", ints.encode_tag());   -- "buffer_loop"
    println("{}", scalar.encode_tag()); -- "generic"
}
```

Flurry does not use source declaration order, import order, or manual priority numbers to pick a winner. Instead, it computes **structural specificity** by unfolding the normalized implementation head uniformly, one level at a time, stopping as soon as any sibling position at the current frontier is an open type parameter (written `◇` below):

| Implementation Head | Structural Key | Specificity | Why |
|---|---|---:|---|
| `T` | `◇` | 0 | Open parameter immediately at depth 0 |
| `Buffer<T>` | `Buffer<◇>` | 1 | Concrete constructor `Buffer`, open child `T` |
| `Buffer<u8>` | `Buffer<u8>` | 2 | Concrete constructor `Buffer` plus concrete leaf `u8` |
| `Pair<Buffer<T>, U>` | `Pair<◇, ◇>` | 1 | Sibling `U` is open at depth 1, capping the frontier |
| `Pair<Buffer<T>, u32>` | `Pair<Buffer<◇>, u32>` | 2 | Concrete leaf `u32` lets depth 2 unfold `Buffer<◇>` |

### Structural Specificity vs. `requires` Applicability

Two rules keep specialization predictable:

1. **Structural specificity ranks; `requires` only filters applicability.** Adding extra bounds (such as `where T :- Copy + Eq`) or repeating a type variable (`Pair<T, T>`) never raises an implementation's structural specificity.
2. **Same-specificity overlap is a conflict; disjoint heads coexist.** Two implementations at the same specificity may coexist only if their full heads or constraints have an empty intersection.

```flurry
trait Classify {
    fn kind(*self) -> u32;
}

struct Pair
where
    A, B,
{
    first: A,
    second: B,
}

-- Compile-time error (coherence conflict):
-- Both `Pair<T, T>` and `Pair<A, B>` have structural key `Pair<◇, ◇>` (specificity 1),
-- and both apply to `Pair<i32, i32>`. Repeating `T` adds an equality constraint, not depth.
-- impl Classify for Pair<T, T> where T { fn kind(*self) -> u32 { 1 } }
-- impl Classify for Pair<A, B> where A, B { fn kind(*self) -> u32 { 2 } }
```

By contrast, `impl Classify for Pair<Buffer<u8>, U> where U` and `impl Classify for Pair<Buffer<bool>, U> where U` both stop at key `Pair<◇, ◇>` (specificity 1), yet their full heads are provably disjoint (`u8 != bool`), so both coexist cleanly.

### Pending Candidates and `final` Associated Types

Inside a generic function `fn inspect(buf: *Buffer<U>) where U`, the compiler sees that `Buffer<U>` matches `Buffer<T>` (specificity 1), but `Buffer<u8>` (specificity 2) is **Pending** because `U` could still instantiate to `u8`. Flurry never eagerly commits a lower-specificity candidate while a higher-specificity candidate remains pending; final dispatch resolves once `U` is instantiated.

This also protects associated types from specialization unsoundness:

```flurry
trait WireRepr {
    assoc Word: Type;
}

impl WireRepr for Buffer<T>
where
    T,
{
    -- Overridable: in generic code over `Buffer<U>`, `Buffer<U>.as(WireRepr).Word`
    -- stays abstract rather than eagerly collapsing to `u64`.
    assoc Word: Type = u64;
}

impl WireRepr for Buffer<u8> {
    assoc Word: Type = u8;
}
```

Because `Buffer<u8>` overrides `Word` to `u8`, generic code parameterized over `U` cannot assume `Buffer<U>.as(WireRepr).Word == u64` unless the general implementation explicitly seals it with `final assoc Word: Type = u64;` (which then forbids specializations from changing `Word`). Likewise, polymorphic callers rely strictly on the contract declared on the `trait` itself, never on incidental purity or memory summaries inferred from an overridable fallback body.

## Package Ownership (Orphan Rules) and Coherence

Every `struct`, `enum`, `union`, `newtype`, and `trait` belongs to a single **defining package**:

- Inherent `impl Subject` blocks belong exclusively to `Subject`'s defining package.
- `impl Trait for Subject` is always allowed in `Trait`'s defining package.
- When `Trait` is **foreign** (defined in another package), Flurry applies the **ordered local identity rule**: traverse the normalized **subject first**, then the **trait arguments left-to-right** (outside-in). The traversal must reach a nominal type owned by the current package **before** encountering any freely substitutable type parameter.

Assume `Label`, `Convert<Target>`, and `Pair<A, B>` are foreign, while `Local` is defined in the current package:

| Implementation Head | Left-to-Right Traversal | Result | Reason |
|---|---|---|---|
| `impl Label for Local<T> where T` | `Local` (local) | Accepted | Reaches local head immediately; inner `T` is allowed |
| `impl Label for Pair<Local, T> where T` | `Pair` -> `Local` (local) -> `T` | Accepted | Reaches `Local` before open `T` |
| `impl Label for Pair<T, Local> where T` | `Pair` -> `T` (open) | Rejected | Open `T` appears before `Local` |
| `impl Convert<Local> for u32` | `u32` -> Arg 1: `Local` (local) | Accepted | Concrete subject has no open param; arg hits `Local` |
| `impl Convert<Local> for T where T` | `T` (open) | Rejected | Subject is checked before trait args |
| `impl Label for T where T, requires T == Local` | `T` (open) | Rejected | `requires` equality cannot repair an open head |

Remember two practical boundaries:

- **`typealias` vs. `newtype`**: A `typealias` preserves the underlying foreign identity and grants no ownership. To adapt a foreign type to a foreign trait, define a local `newtype LocalWord = u32;`, implement the trait for `LocalWord`, and adapt values explicitly with `word.as(LocalWord)`.
- **Modular mounting with `impl use`**: Within one package, you can place a package-private named implementation (`impl:gauge_reading Reading for Gauge` without `pub`) in a submodule and promote it to a canonical implementation using `impl use detail.gauge_reading;` at module scope or inside `Gauge`'s body. Once mounted, it participates in full coherence checking and cannot be mounted twice or called via `.as(gauge_reading)`.

## Negative Constraints and `impl not`

Positive trait bounds use `:-` (`where T :- Eq`). Negative constraints are written as boolean type propositions inside `requires`:

```flurry
where
    T,
    requires not (T :- Restricted),
```

Flurry **forbids open-world negation-as-failure**: merely failing to find an `impl Restricted for T` does not prove `not (T :- Restricted)`, because another package might legally add that implementation later. Negative evidence comes strictly from three open-world-stable sources:

1. **Explicit negative implementations (`impl not`)**: `impl not Send for LocalCell<T> where T {}` follows the exact same orphan ownership rules as a positive `impl` and is strictly forbidden from overlapping with **any** positive `impl` at **any** structural specificity. A downstream package cannot forge `unsafe impl Send for LocalCell<MyData> {}` even though `LocalCell<MyData>` is more specific.
2. **Closed local orphan pairs**: When the current package owns the defining package of **both** `T` and `C`, no downstream package can add `impl C for T`; if the current package defines no positive `impl C for T`, `not (T :- C)` holds soundly.
3. **Built-in exclusions**: Language-level exclusions such as `Linear` vs. `Copy`, closure types (prohibited as user `impl` subjects), and standard-library `impl not Send` / `impl not Sync` declarations on `*T`, `Rc<T>`, `MutexGuard<T>`, `Continuation`, and `Slice<T>`.

```flurry
-- In the owning package:
pub unsafe trait Send {}

pub struct RawHandle
where
    T,
{
    addr: usize,
}

-- Permanently excludes `Send` for every instantiation of `RawHandle<T>`,
-- blocking any more-specific downstream positive `impl`.
impl not Send for RawHandle<T>
where
    T,
{}
```

## Summary

- **Structural specificity** ranks overlapping implementations by uniform-depth normalized head structure; `requires` clauses and repeated variables constrain applicability only.
- **Overridable specializations** keep non-`final` associated types abstract and isolate bodies from generic callers until final concrete selection.
- **Orphan rules** check the normalized subject first, then trait arguments left-to-right, requiring a local nominal identity before any open type parameter (`newtype` creates identity; `typealias` does not).
- **Negative constraints (`requires not (T :- Tr)`)** require open-world-stable evidence: an explicit `impl not`, a closed local orphan pair, or a built-in exclusion.

---

- **Previous:** [16. Traits, Implementations, and derive](16-traits-impls-and-derivation.md)
- **Index:** [Tutorial Index](README.md)
- **Next:** [18. Closures, Higher-Order Functions, and dyn Trait](18-closures-higher-order-functions-and-dyn.md)
- **Authoritative Docs:** [Implementation Resolution and Structural Indexing](../docs/traits/implementation-resolution.md) · [Package Ownership and Implementation Coherence](../docs/traits/coherence.md)
