# 21. Compile-Time Computation and Stage Separation

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/21-compile-time-computation-and-staging.md)

Systems programs routinely need work finished before the binary ever starts: computing lookup tables, selecting target-specific code paths, validating configuration invariants, or transforming structural metadata. In Flurry, compile-time computation (`comptime`) is a first-class execution stage that shares the same syntax, lexical scoping, and type system as runtime code while keeping a strict boundary between what runs in the compiler and what runs in the compiled program.

This chapter establishes the stage model behind Part 4: how `comptime fn`, `const`, and `inline` control flow separate compile-time structure from runtime execution, why `comptime` is pointer-free with value-reference `self` semantics, and how to work with `build` inputs, `meta.List<T>`, and `meta.Object`.

## Execution Stages: `comptime` vs. `runtime`

Every expression in Flurry belongs to one of two execution stages:

- **`comptime`:** Executes inside the compiler during compilation. Its results can drive types, layouts, attributes, specialized branches, and code generation.
- **`runtime`:** Executes in the compiled target binary against data supplied when the program runs.

Two boundary rules keep this separation predictable:

1. **Constant arguments do not shift a runtime function's stage.** Calling an ordinary runtime `fn` with literal arguments never turns it into a `comptime fn` or allows calling it from a `comptime` context.
2. **A `comptime` parameter does not turn a runtime function into a `comptime fn`.** Marking an individual parameter `comptime` on a runtime function specializes each call site at compile time and erases that parameter from the runtime calling convention, while the rest of the function still runs at runtime.

```flurry
pure comptime fn power_of_two(exp: u32) -> usize {
    var result: usize = 1;
    var i: u32 = 0;
    while i < exp {
        result = result * 2;
        i += 1;
    }
    result
}

const PAGE_SIZE: usize = power_of_two(12);

fn align_up(value: usize, comptime alignment: usize) -> usize {
    const mask: usize = alignment - 1;
    ((value + mask) / alignment) * alignment
}

test page_alignment {
    let aligned = align_up(5000, PAGE_SIZE);
    -- `PAGE_SIZE` is 4096; `align_up` specializes with `mask = 4095`
    -- and receives only `value` at runtime.
    let _ = aligned;
}
```

### `pure comptime fn` and `const` Bindings

Prefixing a compile-time function with `pure` (`pure comptime fn`) is an author commitment that the function's output depends solely on its declared inputs, allowing the compiler to memoize results across equal calls. Unlike runtime purity tiers (`P0`–`P5`), `pure` on a `comptime fn` is neither a termination proof nor required on every compile-time function: general recursion and loops are permitted within compiler execution budgets.

Compile-time bindings use `const`—never `comptime let`:

- **Module-level `const`** defines a compile-time constant visible in its scope.
- **Local `const` inside a runtime `fn`** evaluates completely at compile time and materializes its result with no runtime initializer. Its initializer cannot read runtime parameters or locals, nor invoke runtime functions.
- **Local `comptime { ... }` blocks** run compile-time logic inside an enclosing scope while preserving the same strict barrier against reading runtime variables.

```flurry
fn runtime_double(x: u32) -> u32 {
    x * 2
}

fn staging_rules(runtime_x: u32) -> u32 {
    const SCALE: u32 = comptime {
        let base: u32 = 3;
        base + 1
    }

    -- Compile-time error: cannot read runtime parameter `runtime_x` inside `const`.
    -- const BAD_LOCAL: u32 = runtime_x + 1;

    -- Compile-time error: calling a runtime `fn` with a constant literal does not make it `comptime`.
    -- const BAD_CALL: u32 = runtime_double(4);

    runtime_double(runtime_x) * SCALE
}
```

## Compile-Time Control Flow and `build` Inputs

Ordinary `if`, `when`, and `for` stay runtime control flow even if their inputs happen to be constants. When you want the compiler to resolve branches or unroll loops statically—emitting only the selected runtime code—use `inline if`, `inline when`, and `inline for`.

### `inline if` and `inline when` with `build.mode` and `build.target`

The `build` built-in package exposes contextual compile-time snapshots of the current compilation configuration:

- `build.mode: Symbol` reports the active build profile (for example `.debug` or `.release`).
- `build.target: build.Target` describes the **compilation target** (not the compiler host machine), providing pure `comptime` queries such as `is_64_bit()`, `is_32_bit()`, `pointer_bytes()`, `is_linux()`, `is_macos()`, `is_windows()`, `is_wasm()`, `is_little_endian()`, `is_big_endian()`, `has_feature(.simd)`, and `triple()`.

```flurry
use build.{mode, target}

fn choose_hash_seed() -> u64 {
    inline when {
        mode == .debug => 0x0000_0000_DEAD_BEEFu64,
        target.is_64_bit() and target.is_little_endian() => 0x9E37_79B9_7F4A_7C15u64,
        else => 0x517C_C1B7_2722_0A95u64,
    }
}

fn dispatch_scale(comptime level: Integer, value: i32) -> i32 {
    inline if level == 0 {
        value
    } else {
        inline if level == 1 {
            value * 2
        } else {
            value * 4
        }
    }
}
```

`inline when` evaluates conditions strictly in source order and stops at the first matching arm without evaluating later conditions. Crucially, Flurry still type-checks and stage-checks **unselected** branches at definition time: an untaken `inline if` arm cannot hide a type error or call a comptime-only API in a runtime position.

### `inline for` Over Ranges and Heterogeneous Tuples

`inline for` unrolls bounded compile-time `Integer` ranges (`..` and `..=`) and heterogeneous tuples (`'tuple_enumerate` and `'tuple_indexed`):

```flurry
fn mix_bytes(seed: u32) -> u32 {
    var acc = seed;
    inline for step in 0..4 {
        -- `step` is a compile-time `Integer` constant on each unrolled iteration.
        inline if step % 2 == 0 {
            acc = acc +% 0x9E37u32;
        } else {
            acc = acc *% 3u32;
        }
    }
    acc
}

fn pick_second_flag(values: Tuple<u32, bool, i64>) -> bool {
    var found = false;
    inline for (idx, elem) in values'tuple_indexed {
        inline if idx == 1 {
            -- On iteration 1, `elem` retains its exact static type `bool`.
            found = elem;
        }
    }
    found
}
```

In `pick_second_flag`, `elem` is `u32` on iteration `0`, `bool` on iteration `1`, and `i64` on iteration `2`. Elements are never coerced into a common type, and each unrolled iteration keeps its own deterministic resource cleanup scope on normal exit, `continue`, `break`, or `return`.

## Pointer-Free `comptime` and Value-Reference `self`

**`comptime` has no pointers.** Pointer types (`*T`, `*self`) and pointer operators (`.ref`, `.*`) are unconditionally forbidden in the `comptime` stage. Compile-time code runs inside the compiler's virtual machine rather than the target machine's address space, so excluding raw pointers prevents host addresses from leaking into target artifacts or breaking cross-compilation determinism.

Instead of `*self`, `comptime` methods take `self` with **value-reference semantics**:

- During a `comptime` method call, `self` shares the caller's slot directly. Updating `self.field = next;` mutates the caller's field in place.
- Reading a value out (`let saved = x;`) produces an independent value snapshot without requiring runtime `Copy` or `Clone`.
- A `let` binding forbids wholesale rebinding (`self = other;`), while still allowing field updates; a `var` binding allows both.
- Active value references exist only for the call's dynamic extent and can never escape into closures, return values, or frozen constants.

```flurry
struct Counter {
    steps: Integer,
    ready: bool,
}

impl Counter {
    comptime fn advance(self, delta: Integer) {
        self.steps = self.steps + delta;
        self.ready = true;
    }

    comptime fn reset(self) {
        self = Counter { steps: 0, ready: false }
    }
}

comptime fn run_counter() -> bool {
    var c = Counter { steps: 10, ready: false }
    let before = c;          -- Independent snapshot (no runtime Copy needed).
    c.advance(5);            -- Mutates `c` in place through value-reference `self`.
    let after_step = c.steps;
    c.reset();               -- Valid because `c` is a `var` binding.
    before.steps == 10 and after_step == 15 and c.steps == 0
}
```

| Caller Binding | Operation on `self` in `comptime fn` | Permitted? | Behavior |
|---|---|---|---|
| `let c = ...;` | Read `self.field` | Yes | Reads directly from caller's slot |
| `let c = ...;` | Update `self.field = v;` | Yes | Evaluates RHS, then writes back to caller's slot |
| `let c = ...;` | Rebind `self = other;` | Rejected | `let` forbids wholesale rebinding of the receiver slot |
| `var c = ...;` | Rebind `self = other;` | Yes | Replaces caller's entire slot after RHS succeeds |
| `let` or `var` | `*self`, `*T`, `.ref`, `.*` | Rejected | `comptime` has no pointer types or pointer operators |

```flurry
-- Compile-time error: `*self`, `.ref`, and `.*` are forbidden in `comptime fn`.
-- impl Counter {
--     comptime fn bad_advance(*self) {
--         self.steps.* = self.steps.* + 1;
--     }
-- }

-- Compile-time error: `c` is `let`, so `reset` cannot rebind `self = ...`.
-- comptime fn bad_reset() -> Integer {
--     let c = Counter { steps: 1, ready: false }
--     c.reset();
--     c.steps
-- }
```

## Compile-Time Collections: `meta.List<T>` and `meta.Object`

Two built-in compile-time containers in `meta` (exported by `meta.prelude`, which is imported by default) power most compile-time algorithms, reflection pipelines, and attribute definitions.

### `meta.List<T>`

`meta.List<T>` is a homogeneous compile-time list usable for values, symbols, or types (`meta.List<Type>`). It provides both pure snapshot methods (`empty`, `len`, `get`, `first`, `last`, `concat`, `appended`, `prepended`, `sliced`, `reversed`) and value-reference mutators (`push`, `extend_with`, `prepend`, `set`, `insert`, `remove`) that require a `var` receiver:

```flurry
comptime fn build_field_list() -> meta.List<Symbol> {
    var names: meta.List<Symbol> = [.id, .kind];
    let snapshot = names;
    names.push(.payload);
    -- `snapshot` remains `[.id, .kind]`; `names` is `[.id, .kind, .payload]`.
    if snapshot.len() == 2 and names.len() == 3 {
        names
    } else {
        []
    }
}
```

### `meta.Object`

`meta.Object` is a heterogeneous, ordered compile-time key-value container built with `{ key: value, ... }` literals. Unlike a runtime hash map, an `Object` literal preserves entry order, positional entries, nested objects, and duplicate keys verbatim (key merging happens explicitly via `.merged(...)` or during attribute attachment in Chapter 23). Because entries have heterogeneous types, typed lookups pass the expected `Type` explicitly and return `?T`:

```flurry
comptime fn build_config() -> meta.Object {
    let base: meta.Object = {
        version: 1,
        strict: true,
        label: "wire",
    }
    let override_cfg: meta.Object = {
        strict: false,
    }
    base.merged(override_cfg)
}

comptime fn read_strict() -> bool {
    let cfg = build_config();
    cfg.get(.strict, bool) match {
        flag? => flag,
        null => true,
    }
}
```

Both `meta.List<T>` and `meta.Object` belong strictly to the `comptime` stage: neither can appear in a runtime function parameter, runtime struct field, or runtime return type. Scalar values or runtime-valid aggregates computed from them cross into runtime through `const` bindings and the `Splice` protocol.

## Key Takeaways

- `comptime` and `runtime` are distinct execution stages checked under one unified type system; constant literals never turn a runtime `fn` into a `comptime fn`.
- Use `const` for compile-time bindings, `comptime` parameters to specialize runtime functions with zero ABI overhead, and `inline if` / `inline when` / `inline for` for static branch selection and loop/tuple unrolling.
- `build.mode` and `build.target` expose compilation-profile and target-platform snapshots at compile time.
- `comptime` has no pointers (`*T`, `*self`, `.ref`, `.*`); `comptime` methods mutate caller slots through value-reference `self` while value reads stay snapshot-independent.
- `meta.List<T>` and `meta.Object` provide homogeneous and heterogeneous compile-time data structures that stay strictly inside the `comptime` stage.

---

**Navigation:** [← 20. Practice: Building an Allocator-Aware Container](20-building-an-allocator-aware-container.md) · [Tutorial Index](README.md) · [22. Type Identity, Normal-Form Heads, and Branch Refinement →](22-type-identity-normal-forms-and-refinement.md)

**Authoritative References:** [Compile-Time Computation](../docs/comptime/index.md) · [Comptime Blocks and Inline Control Flow](../docs/comptime/inlining-comptime-code.md) · [Purity and Normal Form](../docs/comptime/purity-and-normal-form.md) · [`library/meta/data/list.fl`](../library/meta/data/list.fl) · [`library/meta/data/object.fl`](../library/meta/data/object.fl) · [`library/build/info/target.fl`](../library/build/info/target.fl)
