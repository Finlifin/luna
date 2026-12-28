# 25. Typed Staged Code Construction with CMTT

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/25-typed-code-construction-with-cmtt.md)

`inline if` and `inline for` handle static branching and unrolling inside one function body. Sometimes, however, you want to build, store, pass around, and compose open runtime code fragments as first-class compile-time values—for example, compiling a table of protocol rules or state-machine transitions into straight-line runtime code.

Flurry supports this through **Contextual Modal Type Theory (CMTT)**: quoted runtime code is a typed compile-time value `< Γ |- T >` that records both the runtime bindings (`Γ`) it requires and the result type (`T`) it delivers, checking types, hygiene, error rows, effects, and `unsafe` boundaries *before* code is spliced.

## Context-Typed Code Boxes: `< Γ |- T >`

A contextual code type `< Γ |- T >` describes a compile-time value representing a runtime expression:

- `Γ` is an **ordered sequence of runtime bindings** (`x: i32, y: bool`) required at the splice site (empty context `< |- T >` means no local runtime bindings are needed—not that the code is pure).
- `T` is the runtime result type, including any unhandled error row (`!E`) or algebraic effect row (`#Eff`).
- If the quoted body uses `unsafe` operations, the code type carries an explicit `unsafe` prefix: `unsafe < Γ |- T >`.

CMTT in Flurry is strictly **two-stage**: `comptime` constructs `< Γ |- T >` values, and `runtime` executes the spliced result. Code values can never be returned from a runtime function or stored in a runtime struct field.

## Quotation `'(...)`, Splicing `~<...>`, and Substitution

Create a code value with `'(expr)` and splice it into a runtime position with `~<code>`. When a quotation contains multiple statements, wrap them in `'(do { ... })`:

```flurry
pure comptime fn make_logger(prefix: str) -> < value: i32 |- i32 > {
    '(do {
        println("{}: {}", prefix, value);
        value + 1i32
    })
}

fn trace_increment(input: i32) -> i32 {
    const body = make_logger("step");
    -- Explicit substitution connects port `value` to runtime parameter `input`.
    ~[value = input]<body>
}

test trace_increment_test {
    let out = trace_increment(41i32);
    -- Prints "step: 41" at runtime (never at compile time); `out` is 42.
    let _ = out;
}
```

### Hygiene, Port Exposure, and Simultaneous Substitution

Substitution lists `[ port = target ]` map interface ports on the left to plain identifiers on the right (never arbitrary expressions—bind an expression to `let tmp = ...;` first):

- **Lexical hygiene:** A quotation captures the exact binding identities in scope where it was formed; later shadowing at the splice site never hijacks those bindings.
- **Explicit port exposure (`'[port = src](...)`):** Turns one captured lexical binding into a substitutable port while keeping other captures fixed.
- **Simultaneous swapping:** All entries in `~[left = right, right = left]<code>` take effect at once without overwriting each other.

```flurry
fn hygiene_and_swap(a: i32, b: i32) -> Tuple<i32, i32> {
    -- `captured` fixes `a` to the parameter `a`.
    const captured = '(a + 1i32);
    let a = 999i32;
    let hygienic = ~<captured>; -- Uses original parameter `a`, NOT 999.

    -- Explicit substitution swaps `left` and `right` simultaneously.
    const diff: < left: i32, right: i32 |- i32 > = '(left - right);
    let swapped = ~[left = b, right = a]<diff>;
    (hygienic, swapped)
}
```

### Closed Control Boundaries, Errors, and `unsafe`

Ordinary quotations `'(...)` enforce a **closed control boundary**:

- An unclosed `return`, `break`, `continue`, or `resume` that tries to escape the quotation is rejected at quote construction (loops and closures declared *inside* the quote keep their own local targets).
- Unhandled errors and effects stay visible in the code type (for example `< len: usize |- !ParseErr usize >`) and must be handled or declared at the splice site.
- Splicing an `unsafe < Γ |- T >` code value requires an `unsafe` function or `unsafe { ... }` block at the splice site.

```flurry
-- Compile-time error: unclosed `return` cannot escape a quotation.
-- fn bad_escape(flag: bool) -> i32 {
--     const bad = '(if flag { return 1i32; } else { 0i32 });
--     ~<bad>
-- }

-- Compile-time error: splicing `unsafe < p: *i32 |- i32 >` inside safe code.
-- fn bad_unsafe_splice(ptr: *i32) -> i32 {
--     const load: unsafe < p: *i32 |- i32 > = '(unsafe { p.* });
--     ~[p = ptr]<load>
-- }
```

## Single-Hole Composition

Every individual quotation body `'(...)` may contain **at most one** code splice hole (`~<...>` or implicit `quote fn` call). Even placing two splices in opposite branches of an `if`—or splicing the same variable twice—is rejected:

```flurry
-- Compile-time error: two splice holes in one quotation (`~<left>` and `~<right>`).
-- pure comptime fn bad_add(left: < |- i32 >, right: < |- i32 >) -> < |- i32 > {
--     '(~<left> + ~<right>)
-- }
```

The single-hole discipline keeps per-quote checking linear and local without limiting what you can generate: a compile-time loop builds arbitrarily large multi-statement or multi-branch programs by **chaining** one single-hole layer around the previous layer at each step:

```flurry
pure comptime fn repeat_tick(count: usize) -> < |- void > {
    var code: < |- void > = '(());
    for _ in 0usize..count {
        const previous = code;
        code = '(do {
            ~<previous>;
            println("tick");
        });
    }
    code
}

fn emit_three_ticks() {
    ~<repeat_tick(3usize)>;
}
```

## `quote fn` vs. `inline fn`

Alongside first-class `< Γ |- T >` values, Flurry provides `quote fn` for zero-frame parameterized splicing:

| Form | Body Stage | Call-Site Contract | Runtime Call Frame? |
|---|---|---|---|
| `fn` | `runtime` | Ordinary call | Yes |
| `inline fn` | `runtime` | Optimizer-eligible runtime call | Optional (semantic boundary) |
| `quote fn` | `runtime` | Mandatory deterministic compile-time splice | Never (cannot escape as `fn(...)` pointer) |
| `comptime fn -> < Γ \|- T >` | Generator `comptime`; quote `runtime` | Run generator at `comptime`, splice via `~<...>` | Generator has none; spliced body runs in caller |

Two rules make `quote fn` much safer than textual macros:

1. **Single argument evaluation:** Every ordinary runtime argument evaluates **exactly once** in left-to-right source order before the spliced body runs, even if the parameter is referenced twice or ignored.
2. **Logical completion boundary:** An early `return` inside a `quote fn` completes only that `quote fn` application (returning its value to the caller expression and dropping the `quote fn`'s own locals)—never returning from the enclosing caller function.

```flurry
quote fn clamp_u32(value: u32, max_val: u32) -> u32 {
    if value > max_val {
        return max_val;
    }
    value
}

quote fn add_bias(value: u32, implicit quote bias: u32) -> u32 {
    value + bias
}

fn bounded_next(raw: u32) -> u32 {
    let clamped = clamp_u32(raw, 100u32);
    clamped + 1u32
}
```

`quote fn` also supports `implicit quote` contextual parameters (connecting directly to caller bindings without copying) and `template fn` / `template quote fn` body and match-arm splicing.

## Case Study: Compiling a Finite State Machine into Zero-Overhead Code

Putting single-hole chaining and shared contexts together, we can compile a declarative transition table (`Array<Transition, n>`) at compile time into a flat runtime dispatcher `< state: u32, byte: u8 |- ?u32 >`, then drive arbitrary-length runtime input through it with a regular `while` loop.

Iterating **backward** from `n - 1` down to `0` places `edges[0]` on the outermost `if`, preserving the table's declared priority order while using exactly one splice hole (`~<previous>`) per iteration:

```flurry
struct Transition {
    source: u32,
    byte: u8,
    target: u32,
}

pure comptime fn build_step(edges: Array<Transition, n>)
    -> < state: u32, byte: u8 |- ?u32 >
where n: usize
{
    var code: < state: u32, byte: u8 |- ?u32 > = '(null);
    var remaining = n;
    while remaining > 0usize {
        remaining -= 1usize;
        const edge = edges[remaining];
        const previous = code;
        code = '(if state == edge.source and byte == edge.byte {
            edge.target
        } else {
            ~<previous>
        });
    }
    code
}

-- Recognizes ASCII `a[bc]*d`: 'a'=97, 'b'=98, 'c'=99, 'd'=100.
fn step(state: u32, byte: u8) -> ?u32 {
    const EDGES: Array<Transition, 4> = [
        Transition { source: 0u32, byte: 97u8, target: 1u32 },
        Transition { source: 1u32, byte: 98u8, target: 1u32 },
        Transition { source: 1u32, byte: 99u8, target: 1u32 },
        Transition { source: 1u32, byte: 100u8, target: 2u32 },
    ];
    const DISPATCH = build_step(EDGES);
    ~[state = state, byte = byte]<DISPATCH>
}

fn matches_pattern(input: Slice<u8>) -> bool {
    var pos: usize = 0usize;
    var state: u32 = 0u32;
    while pos < input.len() {
        let next? = step(state, input[pos].*) else {
            return false;
        }
        state = next;
        pos += 1usize;
    }
    state == 2u32
}
```

Notice the clean separation between the two stages:

- The **generation graph** (`comptime`) processes 4 finite transitions once and freezes `edge.source`, `edge.byte`, and `edge.target` into direct runtime constants.
- The **execution graph** (`runtime`) loops over arbitrarily long byte slices in `O(1)` extra space with zero table-interpreter indirection, revisiting state `1` on `'b'` and `'c'` as many times as the input requires.

## Key Takeaways

- Contextual code boxes `< Γ |- T >` represent typed runtime code at compile time, carrying explicit ordered runtime contexts, error rows, effect rows, and `unsafe` marks.
- Use `'(expr)` (or `'(do { ... })` for multi-statement sequences) to quote, `~<code>` or `~[port = id]<code>` to splice, and `'[port = src](...)` to expose a substitutable port while preserving lexical hygiene.
- Every quotation obeys the **single-hole restriction**; chain single-hole quotations inside compile-time loops to construct multi-step or multi-branch programs.
- Use `quote fn` for guaranteed zero-frame splicing with single argument evaluation and local `return` boundaries, reserving `inline fn` for ordinary runtime functions eligible for optimizer inlining.

---

**Navigation:** [← 24. Two-Phase Traits, Comptime Protocols, and Custom Views](24-two-phase-traits-and-comptime-protocols.md) · [Tutorial Index](README.md) · [26. Frontend Macros and Choosing the Right Metaprogramming Tool →](26-frontend-macros-and-metaprogramming-map.md)

**Authoritative References:** [CMTT Overview](../docs/cmtt/index.md) · [Quotation and Generation Stages](../docs/cmtt/quotation-and-stages.md) · [Contexts, Binding Identity, and Substitution](../docs/cmtt/contexts-and-substitution.md) · [Parameterized Code, Templates, and Rule Splicing](../docs/cmtt/quote-functions-and-templates.md) · [Constructing Finite Programs at Compile Time](../docs/cmtt/program-construction.md)
