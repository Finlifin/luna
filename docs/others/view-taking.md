# View Taking

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/others/view-taking.md)

Flurry provides a uniform postfix view-taking syntax, `expr'view_kind` (optionally followed by index brackets or call arguments), to project a specific semantic view from an expression, type, or place without introducing new keywords or perturbing core operator precedence. Because the apostrophe binds as a postfix operator at the same structural layer as field access (`.field`), dereferencing (`.*`), and indexing (`[i]`), view expressions compose cleanly inside larger expressions, patterns, places, and contract clauses.

During AST lowering, every source-level view kind is translated into a dedicated HIR node rather than desugared into ad-hoc function calls. Subsequent compilation phases—elaboration, comptime evaluation, propositional type-constraint (PTC) solving, resource/reachability verification, and IR lowering—each validate and lower these nodes according to their exact static contracts.

## Overview of View Kinds

The following table summarizes all source-level and compiler-internal view kinds, their execution phases, operand expectations, and resource/place semantics:

| View Kind | Primary Use | Phase | Evaluates Operand? | Place / Write Support |
| --- | --- | --- | --- | --- |
| `'type` | Static type identity extraction (`Type`) | Comptime / type observation | No | No (yields comptime `Type`) |
| `'tuple_enumerate` | Static heterogeneous tuple unrolling in `inline for` | Comptime unrolling over runtime or comptime values | Consumes / observes tuple fields per unrolled arm | No (iterator view only) |
| `'tuple_indexed` | Static tuple unrolling with 0-based compile-time `Integer` index | Comptime unrolling over runtime or comptime values | Consumes / observes tuple fields per unrolled arm | No (iterator view only) |
| `'tag_name` | Active variant path (`str`) from enum value or `Symbol` | Runtime, comptime, or pattern variants | Yes (reads discriminant / symbol) | No (yields `str`) |
| `'old` | Entry-state parameter snapshot in `ensures` | Verification / contract boundary | Captured at function entry | No (read-only snapshot) |
| `'bitvec` | Bit-vector view projection and bit-slice addressing on `BitVec<N>` | Runtime / comptime | Yes (addresses place or reads value) | Yes, when applied to a writable place |
| `'attribute` | Merged `meta.Object` metadata lookup | Comptime only | No (checked in type / target position) | No (yields comptime `meta.Object`) |
| `'multi_deref` | Multi-level pointer chain dereference (`***...*T -> T`) | Runtime | Yes (loads pointer chain) | Yes (lvalue write-back, field projection, `.ref`, `'bitvec`) |
| `'builtin` / `'intrinsic` | Centralized compiler binding layer (6 builtin packages only) | Compiler binding resolution | N/A | N/A |

Additional verification and memory-effect views—such as `ptr'refcell`, `ptr'refcell(b..e)`, `x'reach`, `f(a)'call_outcomes`, `f(a)'call_view`, `x'drop_outcomes`, and planned `self'unfold` / `self'fold`—reuse the same syntactic `expr'view` mechanism; their formal rules are specified in [Memory Views](../resource-management/memory-views.md), [Memory Effects](../resource-management/memory-effects.md), and [Program Verification and Structural Program Observation Vision](../program-verification/design-vision.md).

---

## Source-Level View Kinds

### `'type`

`expr'type` extracts the static type identity (`Type`) of its operand without evaluating the operand expression.

```flurry
inline for arg in args'tuple_enumerate {
    const T = arg'type;
    inline if T :- Display {
        write_display(arg);
    }
}
```

#### Static Contract and Behavioral Rules

- **Unevaluated observation scope**: The operand of `'type` is type-checked in an unevaluated type-observation scope. It never captures runtime variables into a closure environment, never executes runtime side effects, and never consumes affine (`Once`) resources. Taking `handle'type` leaves `handle` completely live and unmoved.
- **Rigid type identity in generic and refined contexts**: Inside open functions, generic scopes, or branches refined by `Type.predicates.*` or trait bounds, `'type` preserves rigid type identity rather than collapsing to an erased or approximate type. The resulting `Type` value participates directly in PTC predicates and occurrence typing (see [Occurrence Typing](../type/propositional-constraints/occurrence-typing.md)).
- **Comptime result**: Because `'type` yields a compile-time `Type`, its result may be bound with `const`, passed to `pure comptime fn` helpers, or tested with `inline if` / `inline when`.

```flurry
fn inspect_without_moving(resource: FileHandle) -> FileHandle {
    -- `resource` is not evaluated or moved by `'type`.
    const R = resource'type;
    inline if R :- Drop {
        log_comptime_type_name(R);
    }
    -- `resource` remains fully owned and live here.
    resource
}
```

---

### `'tuple_enumerate`

`tuple'tuple_enumerate` provides a static, element-by-element unrolling view exclusively for `inline for` loops:

```flurry
inline for element in tuple'tuple_enumerate {
    handle_element(element);
}
```

#### Ownership, Heterogeneity, and Empty-Tuple Semantics

- **Direct element binding**: Each unrolled iteration binds the current tuple element directly (`element`). It does **not** synthesize an `(index, element)` pair; when an index is needed, use `'tuple_indexed`.
- **Heterogeneous static typing and affine cleanup**: Heterogeneous tuples are never widened or erased into a single runtime element type. Each unrolled iteration retains the exact static type and resource ownership of that tuple slot. If an early `break`, `return`, or error propagation (`!`) exits the loop mid-way, every remaining unvisited tuple field is still cleaned up in deterministic scope order according to its affine ownership obligations.
- **Empty tuple `()`**: Unrolling an empty tuple executes zero runtime iterations. However, the loop's binding pattern, guard (if any), and body still undergo a single static type-checking and stage-checking pass against an abstract element type, ensuring that empty-tuple instantiations do not silently hide ill-typed code.

#### Required Static Tuple Evidence

A legal operand to `'tuple_enumerate` (and `'tuple_indexed`) must carry static proof that its type `T` is a tuple via one of two mechanisms:

1. **Structural tuple proof**: The operand's type is structurally established as a concrete tuple (such as `Tuple<A, B>`, `()`, or a type proven equal to a tuple through `==`).
2. **PTC predicate proof**: The propositional type-constraint solver has established `Type.predicates.is_tuple(T)`—for instance, because the value comes from a deferred producer declaring `where ensures Type.predicates.is_tuple(R)`, from a function signature declaring `requires Type.predicates.is_tuple(T)`, from a `refines` clause, or from an in-scope `assumes Type.predicates.is_tuple(...)`.

The compiler **never** peeks inside the body of a type-producing function to discover that it happens to return a tuple. Without structural evidence or an explicit PTC proof, `'tuple_enumerate` is rejected at definition time.

```flurry
-- Valid: explicit PTC evidence in the generic contract
fn log_all(items: T)
where
    T,
    requires Type.predicates.is_tuple(T),
{
    inline for item in items'tuple_enumerate {
        const ItemT = item'type;
        inline if ItemT :- Display {
            write_display(item);
        }
    }
}

-- Rejected: unconstrained `T` has no structural or PTC evidence that it is a tuple
fn bad_unroll(items: T)
where
    T,
{
    inline for item in items'tuple_enumerate {
        -- Compile error: cannot prove `Type.predicates.is_tuple(T)`
        let _ = item;
    }
}
```

---

### `'tuple_indexed`

`tuple'tuple_indexed` extends `'tuple_enumerate` with a zero-based compile-time `Integer` index on each unrolled iteration:

```flurry
inline for (index, element) in tuple'tuple_indexed {
    const SLOT_OFFSET: usize = index.as(usize) * 8usize;
    inline if index == 0 {
        process_first(element);
    } else {
        process_rest(SLOT_OFFSET, element);
    }
}
```

#### Rules and Restrictions

- **Shared tuple and ownership rules**: `'tuple_indexed` obeys the exact same static tuple evidence requirements, heterogeneous typing rules, empty-tuple checking, and early-exit cleanup guarantees as `'tuple_enumerate`.
- **Binding pattern**: Each iteration exposes a `(index_pat, element_pat)` pair where `index_pat` receives the zero-based compile-time `Integer` constant for the current slot (`0`, `1`, `2`, ...) and `element_pat` receives the slot value. Either side may use the wildcard `_`, and the two sub-patterns must not bind the same identifier name.
- **Comptime-phase index**: `index_pat` is bound at the compile-time constant stage, so it can participate directly in `const` declarations, `inline if` / `inline when` conditions, loop guards, and `comptime` parameter computations.
- **Iterator-position restriction**: Both `'tuple_enumerate` and `'tuple_indexed` are valid **only** in the iterator position of an `inline for` expression; materializing them as standalone runtime values is rejected.

---

### `'tag_name`

`expr'tag_name` returns the active variant's tag name as a `str` from an enum value or a `Symbol`. It serves debugging, diagnostic formatting, serialization fallbacks, and reflection utilities.

#### Dot-Joined Paths for Grouped Enums

For flat enums, `'tag_name` yields the variant identifier (for example, `"ok"` or `"InvalidInput"`). For multi-level grouped enums, `'tag_name` consistently returns the full dot-joined variant path across runtime values, comptime values, and pattern variants, matching Flurry's enum variant path grammar:

```flurry
enum Packet {
    control.{
        handshake.{
            syn(u32),
            ack,
        },
        close,
    },
    data(u64),
}

fn describe_packet(pkt: Packet) -> str {
    -- Returns "control.handshake.syn", "control.handshake.ack",
    -- "control.close", or "data" depending on the active variant.
    pkt'tag_name
}

const SYM_NAME: str = (.serialization_rename)'tag_name; -- "serialization_rename"
```

---

### `'old`

`param'old` captures the entry-state snapshot of a parameter for use inside `ensures` postconditions, letting contracts relate a function's exit state to the value held when the call began.

```flurry
verified fn advance_counter(counter: *u64, delta: u64)
where
    requires counter.* <= 18446744073709551615u64 - delta,
    ensures counter.* == counter'old.* + delta,
{
    counter.* = counter.* + delta;
}
```

#### Boundary Rules

- **Entry snapshot boundary**: The snapshot is taken at the function contract's entry boundary, prior to any body mutations.
- **Postcondition-only restriction**: `'old` is valid only inside `ensures` (and postcondition outcome expressions). Writing `param'old` inside an ordinary executable function body is rejected.

---

### `'bitvec`

`expr'bitvec` projects a bit-vector view and bit-slice address onto a `BitVec<N>` value or place, supporting both bit-range reads and in-place bit-slice writes together with static/verified range checks.

```flurry
fn set_header_flags(header: *BitVec<32>, flags: BitVec<4>) {
    header.*'bitvec[4..8] = flags;
}
```

- When applied to a writable place, the projected bit range supports direct assignment (`place'bitvec[lo..hi] = rhs`), updating the underlying storage in place.
- Reading a bit slice produces a standalone `BitVec<M>` value that does not retain a live alias to the source storage.
- For full bit-indexing, slicing, pattern matching, and bounds-verification rules, see [BitVec Pattern Matching and Bit-Field Views](../control-flow/pattern-matching/bitvec.md).

---

### `'attribute`

`target'attribute` reads the merged `meta.Object` metadata attached to a type, instance, or declaration target. The merged object combines official compiler-recognized `__flurry_*` entries (authored through `^attrs.*`) with user-defined and ecosystem attributes. When the target carries no attributes, `'attribute` returns an empty `meta.Object` (`{}`).

```flurry
comptime fn field_wire_name(comptime T: Type, comptime fallback: Symbol) -> str {
    let attrs = T'attribute;
    attrs.get(.serialization_rename, str).unwrap_or(fallback'tag_name)
}
```

#### Phase and Safety Rules

- **Comptime-only**: `'attribute` may only be evaluated in a `comptime` context. Invoking it in a runtime value expression or inside a quoted runtime body (`'(...)`) is rejected.
- **No runtime evaluation or consumption**: The operand is checked in type/target position; it does not evaluate runtime expressions and does not consume affine resources.
- **Consistency with CLI inspection**: The returned `meta.Object` is identical to the merged attribute representation emitted by `luna --emit merged-attributes` (see [Attributes](../comptime/attribute.md) and [Official Attribute Keys](../comptime/official-attribute-keys.md)).

```flurry
-- Rejected: `'attribute` cannot be evaluated at runtime
fn bad_runtime_attr(x: u32) -> meta.Object {
    -- Compile error: `'attribute` is only permitted in comptime contexts
    x'attribute
}
```

---

### `'multi_deref`

`ptr'multi_deref` traverses an arbitrarily deep chain of nested pointers (`***...*T -> T`) down to the final non-pointer target type `T`. For a single pointer layer, idiomatic Flurry always uses `ptr.*`.

```flurry
struct Entry {
    value: u64,
    flags: BitVec<8>,
}

fn update_nested(pp: *(*Entry), next_value: u64, next_flags: BitVec<4>) -> u64 {
    -- Place write-back through two pointer levels
    pp'multi_deref.value = next_value;
    -- Chaining with `'bitvec` place projection
    pp'multi_deref.flags'bitvec[0..4] = next_flags;
    -- Controlled borrow of the innermost target place
    let entry_ref: *Entry = pp'multi_deref.ref;
    entry_ref.value.*
}
```

#### Static Contract and Place Semantics

- **Pointer depth requirement**: The operand must have at least one pointer layer (`*T`, `*(*T)`, etc.). Applying `'multi_deref` to a non-pointer value is rejected.
- **Intermediate reads vs. final value read**: All intermediate pointer layers are dereferenced automatically as intrinsic pointers. When `'multi_deref` is used in a value-reading position, the final non-pointer target `T` must satisfy `Copy` (or be a built-in readable primitive), ensuring `'multi_deref` never bypasses `Once` move/ownership checking.
- **Place write-back and projections**: When used as an assignment target or projection base—such as `pp'multi_deref = v`, `pp'multi_deref.field`, `pp'multi_deref.ref`, or `pp'multi_deref'bitvec[lo..hi] = rhs`—the compiler traverses the outer pointer layers and resolves directly to the innermost `*T` place, preserving reachability and memory-effect checks.

```flurry
-- Rejected: reading a non-Copy affine value through `'multi_deref`
struct UniqueToken {}

fn bad_copy_out(pp: *(*UniqueToken)) -> UniqueToken {
    -- Compile error: final target `UniqueToken` does not implement `Copy`
    pp'multi_deref
}
```

---

## Compiler-Internal View Kinds

The view kinds `'builtin` and `'intrinsic` (for example, `.Tuple'builtin` or `.u8'builtin`) bridge the compiler's internal definitions to named Flurry bindings.

- **Strict package restriction**: `'builtin` and `'intrinsic` are permitted **exclusively** inside centralized binding definitions within the six builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, and `verification`).
- **Prohibited outside the binding layer**: Ordinary user code, ecosystem packages, and higher-level implementations inside the builtin packages themselves must never write `.symbol'builtin` or `.op'intrinsic` directly. Instead, every consumer references the named `typealias`, `const`, or function exported by the centralized binding layer (for example, `pub typealias u8 = .u8'builtin;` once, followed by `u8` everywhere else).

See [Builtin Packages](../code-organization/builtin-packages.md) and [Idiomatic Flurry](../style/idiomatic-code.md#6-syntax-and-naming-hygiene) for how centralized bindings interact with prelude visibility and package boundaries.
