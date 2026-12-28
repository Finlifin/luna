# 22. Type Identity, Normal-Form Heads, and Branch Refinement

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/22-type-identity-normal-forms-and-refinement.md)

Once compile-time functions can compute and return `Type` values, the type checker needs a crisp answer to two questions: when are two computed types equal, and how can a function refine what it knows about a type or value across branches and contracts?

Flurry answers both without turning type checking into guesswork. It separates opaque **normal-form heads** (`Head<...>`) from transparent **type-computing functions** (`compute(...)`), narrows types cleanly through `inline` branches and `defer` signatures, expresses contracts with `refines { ... }`, and inspects preserved type shapes with **type patterns**.

## Normal-Form Heads vs. Transparent Type-Computing Functions

In Flurry, angle brackets `<...>` on a function declaration belong exclusively to **normal-form heads** (`pure comptime fn Name<...> -> Type`). Ordinary compile-time functions that compute a type use parentheses (`pure comptime fn Name(...) -> Type`). The two forms serve opposite purposes:

- **Transparent type-computing function (`Name(...)`):** Calling `Name(args)` executes the body at compile time (memoized when `pure`) and returns the resulting `Type`. Equality compares the **evaluated result**.
- **Normal-form head (`Name<...>`):** Applying `Name<args>` preserves the head identity `Name` together with its evaluated arguments. The compiler **never unfolds** the body of `Name` to equate `Name<args>` with whatever its body returns—even through a `typealias`.

```flurry
-- 1. Preserved normal-form head: retains `Identity<u32>` as its own type identity.
pure comptime fn Identity<T: Type> -> Type {
    T
}

-- 2. Transparent type-computing function: evaluates to `u64` or `u32`.
pure comptime fn WordType(wide: bool) -> Type {
    if wide { u64 } else { u32 }
}

typealias OpaqueWord = Identity<u32>;
typealias PlainWord = WordType(false);

fn accept_plain(x: u32) -> PlainWord {
    -- Valid: `WordType(false)` evaluated to `u32`.
    x
}

-- Compile-time error: `Identity<u32>` preserves its head and does NOT unfold to `u32`.
-- fn reject_opaque(x: u32) -> OpaqueWord {
--     x
-- }
```

| Property | Transparent Function `F(args)` | Normal-Form Head `H<args>` |
|---|---|---|
| Declaration syntax | `pure? comptime fn F(params) -> Type` | `pure comptime fn H<params> -> Type` |
| Evaluation at use site | Runs body and returns the resulting `Type` | Preserves `(H, evaluated_args)` without unfolding body |
| Type equality | Compares evaluated results (`F(A) == F(B)` does not imply `A == B`) | Compares head identity `H` and semantic equality of `args` |
| Through `typealias A = ...` | Resolves to the evaluated result type | Resolves to `H<args>`, keeping head `H` intact |
| Type pattern matching | Matches the evaluated result's shape | Matches head `H` directly and extracts `args` |

Because ordinary type functions are compared by result, a function like `pure comptime fn StorageFor(T: Type) -> Type { u32 }` evaluates to `u32` for both `StorageFor(i32)` and `StorageFor(f32)`. The compiler never tries to invert `F(A) == F(B)` back into `A == B`.

### `Tuple` Is an Ordinary Normal-Form Head

Built-in `Tuple` has no special-case language rules for parsing, parameter binding, or type identity. It is bound in `builtin` as a standard normal-form head accepting a variadic `meta.List<Type>`:

```flurry
-- Declaration in `builtin`:
-- pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;

typealias PacketFields = Tuple<u32, bool>;

-- Parentheses construct tuple VALUES, never tuple TYPES.
const FIELD_TYPES: Tuple<Type, Type> = (u32, bool);

-- When a `meta.List<Type>` is already in hand, pass it via named assignment `.Es = ...`
-- rather than spreading and re-collecting with `...`.
pure comptime fn RowFromList(cols: meta.List<Type>) -> Type {
    Tuple<.Es = cols>
}

-- Compile-time error: `(u32, bool)` is a value of type `Tuple<Type, Type>`, not a `Type`.
-- fn bad_sig(x: (u32, bool)) {}
```

`meta.List<Type>` itself follows the exact same parameter binding and value rules as `meta.List<bool>` or `meta.List<Symbol>`—no special parameter category is carved out for type lists.

## Branch-Based Type Narrowing and Gradual Dependent Types

Many real interfaces compute a parameter or return type directly from a compile-time input—such as a format specifier deciding what argument type a logging helper expects. Flurry expresses this with transparent type functions and `defer` parameter/return domains, paired with `inline if` / `inline when` branch narrowing:

```flurry
pure comptime fn SpecArgType(spec: Symbol) -> Type {
    spec match {
        .int => i64,
        .flag => bool,
        _ => str,
    }
}

fn format_field(
    label: str,
    comptime spec: Symbol,
    value: defer SpecArgType(spec),
) -> str {
    inline when {
        spec == .int => do {
            -- In this branch, `spec == .int`, so `value` is checked as `i64`.
            let _scaled: i64 = value * 2;
            label
        },
        spec == .flag => do {
            -- In this branch, `spec == .flag`, so `value` is checked as `bool`.
            if value { label } else { "off" }
        },
        else => value,
    }
}

test typed_format_fields {
    let a = format_field("count", .int, 21i64);
    let b = format_field("enabled", .flag, true);
    let c = format_field("note", .text, "ready");
    let _ = (a, b, c);

    -- Compile-time error: `.int` forms `value: i64`, rejecting `"oops"`.
    -- let bad = format_field("count", .int, "oops");
}
```

Here `defer SpecArgType(spec)` delays forming `value`'s type until the call site supplies `comptime spec`. Evaluation proceeds strictly left to right:

1. `spec` is bound and evaluated at compile time (`.int`, `.flag`, or `.text`).
2. `SpecArgType(spec)` runs to form `value`'s concrete domain (`i64`, `bool`, or `str`).
3. Inside the body, `inline when` narrows `spec` branch by branch, unlocking the exact operations valid on that branch's type and emitting only the chosen runtime path.

### Gradual Precision with `Any` and `any`

Flurry also supports gradual type descriptions—`Any` for an arbitrary type and `any` for an arbitrary compile-time value—without inserting runtime boxing or vtables. Relaxing a parameter to `Any` means the function is instantiated with the caller's concrete type at each call site, while the body may perform only operations backed by explicit evidence (such as a `refines` predicate or an `inline if` type test):

```flurry
fn flip_bool_or_keep(value: T) -> T where T {
    inline if T == bool {
        not value
    } else {
        value
    }
}
```

When an `inline if` condition expresses a well-formed type proposition (such as `T == bool` or `Type.predicates.is_tuple(T)`), the positive fact enters the `then` branch and its negation enters the `else` branch. If a condition has no extractable type proposition, both branches are checked conservatively without inventing synthetic assumptions.

## Refinement Types (`refines { ... }`) and `requires` / `ensures`

A **refinement type** `refines { P } Base` attaches a compile-time predicate `P` to a base type description `Base`. It adds zero runtime wrapper bytes and creates no new nominal type; it simply states what must be proved at the boundary.

Inside `refines { ... }`, `Itself` refers to the locally scrutinized type and `itself` refers to the locally scrutinized value, leaving `Self` free to refer to an enclosing `impl` type:

```flurry
fn is_non_empty_tuple(
    value: refines { Type.predicates.is_tuple(Itself) } Any
) -> bool {
    inline for _ in value'tuple_enumerate {
        return true;
    }
    false
}

test tuple_refinement {
    let ok_pair = is_non_empty_tuple((1u32, true));
    let ok_empty = is_non_empty_tuple(());
    let _ = (ok_pair, ok_empty);

    -- Compile-time error: `u32` does not satisfy `Type.predicates.is_tuple(Itself)`.
    -- let bad = is_non_empty_tuple(42u32);
}
```

Notice what `is_tuple(Itself)` grants—and what it withholds: it authorizes `value'tuple_enumerate`, but it does **not** let the body index `value.0`, because tuple length is not established by `is_tuple`.

For compile-time integer relationships, `requires` (precondition proved by caller) and `ensures` (postcondition established by callee) chain cleanly across `pure comptime fn` calls:

```flurry
pure comptime fn next_slot(index: Integer) -> result: Integer
where ensures result == index + 1
{
    index + 1
}

pure comptime fn checked_slot(index: Integer, len: Integer) -> Integer
where requires 0 <= index and index < len
{
    index
}

pure comptime fn advance_checked(index: Integer, len: Integer) -> Integer
where requires 0 <= index and index + 1 < len
{
    let next = next_slot(index);
    checked_slot(next, len)
}

const VALID_SLOT: usize = advance_checked(2, 5).as(usize);

-- Compile-time error: `4 + 1 < 5` is false; precondition fails at compile time.
-- const BAD_SLOT: usize = advance_checked(4, 5).as(usize);
```

Refinement checks never silently downgrade to runtime assertions: if a required predicate is false or cannot be proved, compilation stops with a diagnostic.

## Type Patterns (`T match { ... }`)

Any `Type` value can be matched at compile time with `T match { ... }` or `inline if T is do { ... }`. Type patterns inspect **observable normal-form heads** and extract their type or value arguments.

Pay close attention to the single quote `'` inside a normal-form pattern:

- A bare identifier (`len`, `Elem`) introduces a **fresh pattern binding**.
- A single-quoted identifier (`'u32`, `'Expected`) compares against an **existing binding** from the enclosing scope.

```flurry
pure comptime fn array_len_of(T: Type, Expected: Type) -> ?usize {
    T match {
        Array<'Expected, len> => len,
        _ => null,
    }
}

pure comptime fn same_pair_args(T: Type) -> bool {
    T match {
        Tuple<A, (B if A == B)> => true,
        _ => false,
    }
}

const SAMPLES_LEN: ?usize = array_len_of(Array<f32, 8>, f32);  -- 8usize
const MISMATCH_LEN: ?usize = array_len_of(Array<u32, 8>, f32); -- null
const IS_HOMOGENEOUS: bool = same_pair_args(Tuple<u32, u32>);  -- true
```

### Dependent Domains and Opacity Boundaries

When a normal-form head has a later parameter whose type depends on an earlier parameter, an earlier constant or `'T` sub-pattern establishes the domain for the later pattern binding within that arm:

```flurry
pure comptime fn Box<T: Type, value: T> -> Type {
    T
}

comptime fn extract_bool_box(T: Type) -> bool {
    T match {
        -- `'bool` fixes `T = bool`, so `contents` is checked as `bool`.
        Box<('bool as Kind), contents> => Kind == bool and contents,
        _ => false,
    }
}

comptime fn opaque_does_not_unfold() -> bool {
    -- `Identity<Box<bool, true>>` keeps `Identity` as its head;
    -- matching `Box<...>` does NOT unfold `Identity`, so this returns `false`.
    Identity<Box<bool, true>> match {
        Box<_, _> => true,
        _ => false,
    }
}
```

Two rules keep type patterns sound:

1. **No unfolding of opaque heads:** `Identity<Box<bool, true>>` has head `Identity`, never `Box`.
2. **No factory inversion:** Matching `WordType(true)` sees `u64` (the evaluated result), never the `true` argument that produced it.

## Key Takeaways

- Use `pure comptime fn Head<...> -> Type` when callers should preserve and pattern-match nominal type-constructor identity; use `pure comptime fn compute(...) -> Type` when callers want transparent result-based type computation.
- `Tuple` is an ordinary normal-form head taking `meta.List<Type>` with no special-case rules; pass existing lists directly as `Tuple<.Es = cols>`.
- Combine `defer` type annotations with `inline if` / `inline when` to narrow types cleanly across compile-time inputs without runtime boxing.
- `refines { P } Base` (with `Itself`/`itself`) and `requires`/`ensures` express zero-overhead compile-time contracts checked before instantiation.
- Type patterns (`T match { ... }`) match preserved normal-form heads using bare identifiers for fresh bindings and `'id` to compare against existing outer bindings.

---

**Navigation:** [← 21. Compile-Time Computation and Stage Separation](21-compile-time-computation-and-staging.md) · [Tutorial Index](README.md) · [23. Attributes, Structural Reflection, and Custom derive fn →](23-attributes-reflection-and-custom-derivers.md)

**Authoritative References:** [Type Identity and Type Relations](../docs/type/type-identity.md) · [Purity and Normal Form](../docs/comptime/purity-and-normal-form.md) · [Parameterization, `Any`, and Contextual Checking](../docs/type/comptime-gradual-dependent-type.md) · [Refinement Requirements](../docs/type/refined-type.md) · [Type Patterns](../docs/type/type-patterns.md)
