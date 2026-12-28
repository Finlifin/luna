# Constructing Finite Programs at Compile Time

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/cmtt/program-construction.md)

## Introduction

A compile-time generator can first compute the structural data a program needs—such as tables, decision plans, or state-transition graphs—and then assemble the concrete runtime code that executes that structure. Although each individual quotation obeys the **single-hole restriction**, that restriction constrains only the shape of one quotation node; it never limits how many layers, statements, branches, or states a generator can assemble iteratively.

Finite-state automata provide a concrete engineering case study: the finite set of states and transitions is organized at compile time into a compact dispatch expression, while the runtime loop drives arbitrarily long input streams through those states.

## Grammar

```text
quote_expr -> '(expr) | '[ substitution* ] (expr)
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
```

Generators compose programs using ordinary `comptime` functions, loops, fixed-size arrays, and typed contextual code values. There is no need to register each generated branch as a separate open-code rule when the generator already holds the complete finite description in memory.

## Formal Specification

### Single-Hole Chains Construct Multi-Step Programs

A quotation may splice a previously constructed code value into its single hole and add one layer of statements, conditionals, or computations around it. Repeating this wrapping inside a compile-time `for` or `while` loop builds arbitrarily deep sequences or decision chains while keeping every single quotation well within the single-hole limit:

```text
step 0:  code_0 = '(base)
step 1:  code_1 = '(layer_1(~<code_0>))
step 2:  code_2 = '(layer_2(~<code_1>))
...
step k:  code_k = '(layer_k(~<code_{k-1}>))
```

Key invariants of single-hole chaining:

- **Checked witnesses at every step**: Each wrapping step preserves the already-checked witness and contextual interface `< Ψ |- R >` of the previous layer; the assembled value is never untyped AST text.
- **Shared open interface**: Every layer in a chain can share the same open runtime context `Ψ` (for example, `state: u32, byte: u8`), so the caller supplies explicit substitutions only once at the final outer splice rather than repeating them per layer.
- **No multi-hole smuggling**: If a composition genuinely requires two independent code interfaces to participate simultaneously, that combination must be provided by a dedicated combinator or protocol with an explicit input/output contract. Writing two splices inside one quotation and relying on a later optimizer to dead-strip one of them is always rejected.

### Generation Graph vs. Execution Graph

Compile-time code assembly cleanly separates the **generation graph** from the **execution graph**:

| Dimension | Generation Graph (`comptime`) | Execution Graph (`runtime`) |
|---|---|---|
| **Size** | Finite number of states `S` and transitions `E` known at compile time. | Processes runtime input streams of arbitrary length `L`. |
| **Back-edges / Cycles** | Generator does **not** unroll runtime cycles infinitely; it emits a finite transition dispatcher. | An ordinary runtime `while` loop iterates over input bytes and revisits states arbitrarily many times. |
| **Code Size Scaling** | Proportional to the generated structure (e.g., `O(E)` for a branch chain). | Independent of runtime input length `L`. |
| **Dispatch Layout** | Chosen freely by the generator (conditional chain, binary decision tree, jump/lookup table, or other supported construct). | Executes the selected dispatch structure directly with zero compile-time overhead. |

### Captures as Additional Result Interfaces

A plain recognizer returns `bool` and needs only the current state and input cursor. When a matcher must also return **captures** (such as matched byte slices or sub-group offsets), the generator must design an extended result interface covering:

1. **Capture slots**: Where intermediate start/end offsets or matched views are recorded during execution.
2. **Success delivery**: How captured values are bound and delivered when a match succeeds.
3. **Failure and rollback paths**: Ensuring that a failed match attempt never leaks uninitialized capture slots or stale partial state.
4. **Reachability tied to real input**: Any capture view (such as a slice into the input buffer) must have its reachability anchored to the real runtime input; knowing the number or names of capture slots at compile time never makes the runtime capture data exist early.

Quoted patterns and quoted arms can wire successful captures directly into user bindings while keeping failure paths clean (see [Pattern Code and Quoted Arms](patterns-and-arms.md)). Specific regular-expression syntax dialects, repeated-capture priority policies, and capture container types belong to the corresponding library contract rather than being hard-coded by CMTT.

### Comparing Assembly Patterns for Finite Programs

Different compile-time generation tasks map cleanly onto different CMTT composition patterns while respecting the single-hole rule:

| Program Pattern | Compile-Time Generator Structure | Runtime Control Structure | Hole Count per Quote |
|---|---|---|---|
| **Sequential unrolling** (e.g., fixed-count emission) | `for` / `while` loop wrapping `~<previous>` in sequential `do { ... }` blocks | Straight-line instructions with no loop overhead | `1` (base case `0`) |
| **Ordered transition chain** (e.g., DFA `step`) | Reverse loop wrapping `if cond { target } else { ~<previous> }` | Priority-ordered conditional chain | `1` (base case `0`) |
| **Cyclic automaton execution** | Finite dispatcher generated once over `E` transitions | Runtime `while` loop driving `state` and `position` | `1` in generator; `0` in driver loop |
| **Multi-arm open dispatch** | Extensible `template quote fn` + `^attrs.quote_fn_template.for_match_arms` | Single `match` importing `use template_name` | `1` per `use` aggregation site |
| **Capture-bearing matcher** | Finite state-and-slot plan plus capture-slot initialization/commit code | Runtime loop updating bounded slots and returning `?Captures` | `1` per wrapper layer |

### Why Reverse Wrapping Preserves Source Priority

When constructing an `if ... else if ... else` chain with a single-hole loop, iteration order directly determines evaluation priority at runtime:

- **Forward wrapping (`0 .. n`)**: Wrapping `edges[0]` first and `edges[n - 1]` last puts `edges[n - 1]` on the outermost `if`, reversing the declared priority of overlapping transitions.
- **Reverse wrapping (`n - 1` down to `0`)**: Starting from `'(null)` and wrapping `edges[remaining]` as `remaining` counts down places `edges[0]` on the outermost `if`, guaranteeing that earlier transitions in the compile-time table are always checked first.
- **Immutability of `previous`**: Binding `const previous = code;` before re-assigning `code = '(... ~<previous> ...);` captures the exact code value from the prior iteration without mutating previously constructed code witnesses.

### Interaction with Compile-Time Budgets and Purity

Even when a generator is declared `pure comptime fn`:

- Every loop iteration, code-node construction, constant freeze, and post-splice verification step draws from the compiler's compile-time construction budget.
- Purity guarantees deterministic compile-time code assembly (given equal compile-time inputs, the generator produces the same code structure), while still allowing the **generated runtime code** to perform arbitrary runtime effects such as `println`, I/O, or state mutation.
- A compile-time table entry (like `edge.source`, `edge.byte`, `edge.target`) must be a freezable compile-time value; host-side references or unfreezable compile-time handles cannot be embedded into the emitted runtime comparisons.

## Common Examples

### Repeating Three Output Statements via a Single-Hole Loop

A compile-time loop wraps `previous` three times to emit three sequential runtime calls to `println`:

```flurry
pure comptime fn repeated_message(count: usize) -> < |- void > {
    var code: < |- void > = '(());
    for index in 0usize..count {
        const previous = code;
        code = '(do {
            ~<previous>;
            println("tick");
        });
    }
    code
}

fn three_messages() { ~<repeated_message(3usize)>; }

test { three_messages(); }
```

Output: three lines of `tick`. The loop executes entirely at compile time, producing three nested sequential blocks; the runtime artifact contains no loop counter `count`. Each quotation splices `previous` exactly once.

### Assembling a State-Transition Dispatcher from a Finite Table

In this example, automaton states are `u32` and inputs are single `u8` bytes. `build_step` accepts a compile-time `Array<Transition, n>` and returns open expression code whose only runtime interface is `state: u32, byte: u8`:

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

fn step(state: u32, byte: u8) -> ?u32 {
    const edges: Array<Transition, 4> = [
        Transition { source: 0u32, byte: 97u8, target: 1u32 },
        Transition { source: 1u32, byte: 98u8, target: 1u32 },
        Transition { source: 1u32, byte: 99u8, target: 1u32 },
        Transition { source: 1u32, byte: 100u8, target: 2u32 },
    ];
    const dispatch = build_step(edges);
    ~[state = state, byte = byte]<dispatch>
}
```

Walkthrough of why `build_step` iterates backward (`remaining` from `n - 1` down to `0`):

- Wrapping from the end of `edges` toward index `0` places `edges[0]` on the **outermost** `if`, so earlier transitions in the array are tested first at runtime.
- Inside each iteration's quotation, the `then` branch delivers the compile-time-known constant `edge.target` (frozen as a runtime `u32` literal), and only the `else` branch contains a splice (`~<previous>`), strictly obeying the single-hole rule.
- At the call site in `step`, the caller performs one explicit substitution `~[state = state, byte = byte]<dispatch>` for the entire assembled chain—no per-transition remapping is needed.

For the four transitions above (`'a' = 97`, `'b' = 98`, `'c' = 99`, `'d' = 100`), the generated runtime body of `step` is behaviorally equivalent to:

```flurry
fn step_expanded(state: u32, byte: u8) -> ?u32 {
    if state == 0u32 and byte == 97u8 { 1u32 }
    else if state == 1u32 and byte == 98u8 { 1u32 }
    else if state == 1u32 and byte == 99u8 { 1u32 }
    else if state == 1u32 and byte == 100u8 { 2u32 }
    else { null }
}
```

### Driving a Cyclic Automaton with a Runtime Loop

Continuing from `step`, state `1` has self-loops on bytes `'b'` (`98u8`) and `'c'` (`99u8`), and state `2` is the sole accepting state. Together with a runtime loop, this recognizes the ASCII language `a[bc]*d` while requiring the entire input to be consumed:

```flurry
fn matches_input(input: Array<u8, n>) -> bool
where n: usize
{
    var position = 0usize;
    var state = 0u32;
    while position < n {
        let next? = step(state, input[position]) else { return false; };
        state = next;
        position += 1usize;
    }
    state == 2u32
}

test {
    println("{}", matches_input([97u8, 100u8]));
    println("{}", matches_input([97u8, 98u8, 99u8, 100u8]));
    println("{}", matches_input([97u8, 98u8, 99u8]));
    println("{}", matches_input([97u8, 100u8, 100u8]));
}
```

Output: `true`, `true`, `false`, `false`—corresponding to `"ad"`, `"abcd"`, `"abc"`, and `"add"`. At runtime, execution may loop through state `1` arbitrarily many times on inputs of any length, even though the compile-time generator processed only four finite edges.

This case study demonstrates finite program assembly from a transition table rather than defining a full regular-expression parser API. A full regex library builds on the same mechanism: parse and compile the regex into a finite automaton at compile time, choose an appropriate dispatch layout, and emit the corresponding recognizer or capture-bearing matcher.

### Rejected: Attempting to Splice Two Subtrees in One Quotation

A generator cannot assemble a binary decision tree by splicing both `left_branch` and `right_branch` inside a single quotation:

```flurry
pure comptime fn invalid_split(
    pivot: u8,
    left_branch: < byte: u8 |- ?u32 >,
    right_branch: < byte: u8 |- ?u32 >,
) -> < byte: u8 |- ?u32 > {
    '(if byte < pivot { ~<left_branch> } else { ~<right_branch> })
}
```

This is rejected because both `~<left_branch>` and `~<right_branch>` belong to the same quotation body, violating the single-hole rule even though the two runtime branches are mutually exclusive. Multi-way or tree-structured dispatch must either chain single-hole layers or use an explicit multi-branch composition protocol/arm aggregation contract (see [Parameterized Code, Templates, and Rule Splicing](quote-functions-and-templates.md)).

### Rejected: Depending on a Runtime Count to Control Code Generation

```flurry
fn runtime_repeat(count: usize) {
    ~<repeated_message(count)>;
}
```

This is rejected because `count` is a runtime parameter, whereas `repeated_message` requires a compile-time `usize` to bound its generation loop.

### Extending a Generated Recognizer with Bounded Capture Offsets

To illustrate how captures add an explicit result interface without breaking the finite-generation boundary, suppose we want to record the start and end indices of the middle `[bc]*` run inside `a[bc]*d`. The compile-time dispatcher stays finite, while the runtime driver tracks capture slots and returns `?Span` only upon full acceptance:

```flurry
struct Span {
    start: usize,
    end: usize,
}

fn match_middle_span(input: Array<u8, n>) -> ?Span
where n: usize
{
    var position = 0usize;
    var state = 0u32;
    var middle_start = 0usize;
    var middle_end = 0usize;

    while position < n {
        let next? = step(state, input[position]) else { return null; };
        if state == 0u32 and next == 1u32 {
            middle_start = position + 1usize;
            middle_end = position + 1usize;
        } else if state == 1u32 and next == 1u32 {
            middle_end = position + 1usize;
        }
        state = next;
        position += 1usize;
    }

    if state == 2u32 {
        Span { start: middle_start, end: middle_end }
    } else {
        null
    }
}

test {
    let found = match_middle_span([97u8, 98u8, 99u8, 100u8]);
    found match {
        span? => println("{}..{}", span.start, span.end),
        null => println("no match"),
    };
}
```

Output: `1..3`. On any failed match, `match_middle_span` returns `null` rather than exposing partially updated offsets. Larger capture-bearing regex compilers generalize this pattern by generating slot-update actions alongside transition targets at compile time and checking reachability when slices reference the runtime input buffer.

### Rejected: Splicing Code Inside a Runtime Loop Without Static Bounds

A common misconception is trying to invoke a generator repeatedly with a changing runtime loop variable:

```flurry
fn bad_dynamic_dispatch(state: u32, byte: u8, limit: usize) -> ?u32 {
    var i = 0usize;
    while i < limit {
        -- Rejected: `i` is a runtime variable and cannot select a compile-time code structure.
        const layer = repeated_message(i);
        ~<layer>;
        i += 1usize;
    }
    step(state, byte)
}
```

Because `i` is a runtime variable, `repeated_message(i)` cannot run at compile time. All structural generation must complete over compile-time-known finite descriptions; runtime iteration drives the already-generated finite code.

## Key Differences from Rust, Zig, C, and C++

Build-time code generators, macros, templates, and `comptime` functions in C, C++, Rust, and Zig can all generate finite automata. Flurry distinguishes itself here by storing open runtime fragments directly as first-class values typed with explicit runtime contexts (`< state: u32, byte: u8 |- ?u32 >`) and preserving substitution hygiene across every generated layer. In the C ecosystem, `re2c` similarly demonstrates practical automaton code generation and capture handling, without dictating that Flurry adopt the same regular-expression syntax or capture strategy ([re2c Manual](https://re2c.org/manual/manual_c.html)).

## Runtime Implementation Guidance

Complexity and execution guarantees for the generated automaton above:

- **Time complexity**: For each input byte, the linear conditional chain checks at most `E` transitions, giving `O(L × E)` time for an input of length `L` (here `E = 4`).
- **Space complexity**: The state register and byte cursor occupy `O(1)` extra space.
- **Alternative dispatch layouts**: A generator may emit lookup tables, indexed jump tables, or other supported dispatch structures to reduce per-byte lookup cost, provided it preserves the exact priority contract for overlapping transitions.
- **Early rejection and full consumption**: Missing transitions return `false` immediately; acceptance requires both consuming the entire input and finishing in an accepting state.
- **Capture-bearing matchers**: Matchers with captures must maintain their own capture slots and failure rollback discipline. The `O(1)` space bound of a pure boolean recognizer must never be generalized blindly to arbitrary capture algorithms.

## Compiler Implementation Guidance

Lowering a compile-time program assembly loop follows six stages:

1. **Finite Compile-Time Construction**: Execute the compile-time loop over the finite transition table while preserving the concrete contextual interface of every intermediate code value.
2. **Per-Layer Single-Hole and Join Checking**: Independently check each wrapping quotation's single-hole count and branch result join (`?u32`); verify that `previous` refers to the code value obtained in the current iteration.
3. **Constant Materialization**: Freeze and materialize compile-time `edge` fields (`source`, `byte`, `target`) into target constants—never carry host-side compile-time addresses into runtime code.
4. **Uniform Final Substitution**: Maintain the shared `state: u32, byte: u8` interface across all layers and apply the outer substitution consistently across the entire assembled structure.
5. **Post-Splice Verification**: Verify the surrounding runtime loop's state transitions, array bounds, failure exits, resource cleanup, and effect rows.
6. **Incremental Cache Dependencies**: Emit the finite target code and record cache dependencies covering the transition set, edge ordering, generator definition, and contextual interface.

### Algorithmic Scaling and Construction Budget

The generated conditional chain has target code size `O(E)`. When the compiler represents quoted code using immutable persistent/shared nodes, each loop iteration records a link in `O(1)` time, keeping total construction cost `O(E)`. By contrast, deep-copying the entire accumulated `previous` AST on every iteration would degrade compile-time construction to `O(E²)`. Both final expansion and post-splice verification must be accounted for in the compiler's compile-time construction budget—metering only the generator's loop iteration count is insufficient.

### Verification Checklist for Finite Program Generators

When implementing or reviewing a compile-time program generator in Flurry, verify these five structural invariants:

1. **Single-hole per quotation**: Every wrapping step splices `previous` at most once inside its `'(...)` body.
2. **Closed control inside wrapped layers**: Transition expressions return structured values (`?u32`, `bool`, or error/effect-qualified results) rather than attempting unclosed `break` or `return` out of a quotation.
3. **Frozen compile-time constants**: Every table field read from compile-time data structures (`edge.source`, `edge.byte`, `edge.target`) belongs to a freezable data domain.
4. **Stable outer runtime interface**: All wrapped layers agree on a single ordered context `Ψ` (e.g., `state: u32, byte: u8`), allowing one clean outer substitution.
5. **Bounded generation vs. unbounded execution**: Compile-time loops iterate strictly over finite compile-time structures; arbitrary-length runtime input iteration remains in ordinary runtime control flow.

## Related Specifications

- [CMTT Overview](index.md)
- [Quotation and Generation Stages](quotation-and-stages.md)
- [Contexts, Binding Identity, and Substitution](contexts-and-substitution.md)
- [Pattern Code and Quoted Arms](patterns-and-arms.md)
- [Parameterized Code, Templates, and Rule Splicing](quote-functions-and-templates.md)
- [Program Synthesis: Matching Automata](../program-synthesis/matching-automata.md)
