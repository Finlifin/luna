# Quoting Code and Controlling Generation Stages

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/cmtt/quotation-and-stages.md)

## Introduction

Quoting an expression captures its typed program structure as a compile-time value instead of executing it immediately. A compile-time generator can inspect configuration, select among quoted fragments, compose layers of logic, and splice the finished code into a runtime function—where its operations finally execute against real runtime inputs.

This separation lets program structure be decided statically at compile time while preserving the exact boundary where runtime values, effects, and resource lifecycles take place.

## Grammar

```text
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
quote_expr -> '(expr) | '[ substitution* ] (expr)
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
```

In `contextual_expr_type`, the optional `unsafe` prefix marks code whose body contains `unsafe` operations, and `< runtime_binding* |- expr >` specifies the runtime context `Ψ` required by the body and the runtime result type `T` it delivers.

## Formal Specification

### What a Quotation Preserves

A contextual expression type `< Ψ |- T >` denotes a compile-time code value representing an expression that, whenever every runtime binding in `Ψ` is validly supplied, evaluates at runtime to deliver a result of type `T`:

- **Empty context `<>` does not mean pure**: An empty context `< |- T >` means only that the quoted expression requires no local runtime bindings from `Ψ`. It does **not** imply that the expression is pure, free of global state access, free of I/O, or free of algebraic effects.
- **Lexical provenance and fixed bindings**: Quoting records the already-resolved declaration provenance and lexical binding identities of every referenced symbol. Later shadowing at the splice site never hijacks those bindings.
- **Pending parametric obligations**: A quotation may retain legitimate uninstantiated compile-time parameters and obligations (such as generic type parameters or trait bounds), provided every obligation required by a concrete splice is discharged before runtime code delivery.

#### Closed Control Boundaries and `unsafe` Propagation (DR-0019)

Ordinary expression quotations `'(...)` enforce a **closed control boundary** (DR-0019 Option 1):

- **Forbidden escaping control transfers**: A quotation body must not contain a `return`, `break`, `continue`, or `resume` that targets an enclosing function, loop, or effect handler outside the quotation, nor an error (`!`) or optional (`?`) propagation targeting an enclosing function outside the quotation.
- **Local control targets inside the quotation**: Functions, closures, loops, and handlers declared *inside* the quotation body retain their own internal control targets normally.
- **Errors and algebraic effects in the result type**: Unhandled error rows `!E` and algebraic effect rows `#Eff` are not silently swallowed; they remain explicitly recorded in the code result type `T`—for example, `< Ψ |- !E #Eff T >`—and are checked normally against the splice site's error and effect environment.
- **`unsafe` capability propagation**: If a quotation body contains `unsafe { ... }` or any other operation requiring an unsafe context, its contextual code type automatically carries the `unsafe` prefix (`unsafe < Ψ |- T >`). Every splice site `~<code_expr>` consuming that code value must itself reside inside an `unsafe` function or `unsafe { ... }` block. A safe `comptime fn` cannot smuggle `unsafe` operations silently into a safe runtime function.

| Aspect Inside `'(...)` | Treatment in `< Ψ \|- T >` | Splice-Site Requirement |
|---|---|---|
| Local loop `break` / `continue` inside quote | Allowed; targets the inner loop | Standard runtime control flow |
| Unclosed `return` / `break` / `continue` / `resume` | Rejected at quote construction | N/A (closed control boundary) |
| Unhandled errors `!E` | Recorded in result type `< Ψ \|- !E T >` | Target site must permit or handle `!E` |
| Unhandled effects `#Eff` | Recorded in result type `< Ψ \|- #Eff T >` | Target site must permit or handle `#Eff` |
| `unsafe { ... }` operations | Propagated to `unsafe < Ψ \|- T >` | Target site must be `unsafe` |

### Two-Stage Architecture

Flurry's CMTT model is strictly **two-stage**:

1. **Compile time (`comptime`)**: Generators, contextual code values (`< Ψ |- T >`, `< T -| Ψ >`), types (`Type`), and code-composition metadata live exclusively at compile time.
2. **Runtime (`runtime`)**: Spliced code bodies execute at runtime against concrete runtime inputs and resources.

When a splice `~<operand>` appears inside a runtime position (or inside a runtime quotation body), its `operand` steps back to `comptime` to compute a code value, and the resulting body is spliced into the surrounding `runtime` position. Even if `operand` invokes a generator that constructs another quotation internally, the system still has only **two** execution stages (`comptime` constructing `runtime`), never a third runtime-generation stage.

| Value or Construct | Stage Where Value Exists | Allowed in `Ψ` (Runtime Context)? | Allowed in Runtime Struct Field? | Cross-Stage Mechanism |
|---|---|---|---|---|
| Ordinary scalar / aggregate (`u32`, `bool`, `struct`) | `comptime` or `runtime` | Yes (at `runtime`) | Yes | Value lifting via `Splice` protocol |
| `Type` value | `comptime` only | **No** | **No** | Compile-time parameter / `where` clause only |
| Expression code `< Ψ \|- T >` | `comptime` only | **No** | **No** | Code splice `~<...>` into runtime position |
| Pattern code `< T -\| Ψ >` | `comptime` only | **No** | **No** | Pattern splice `~<...>` into pattern position |
| `Any` holding `< Ψ \|- T >` | `comptime` only (witness preserved) | **No** | **No** | Code splice after recovering concrete witness |

Consequently:

- There is no universal runtime quote value and no runtime JIT/eval object for CMTT code.
- Widening a quoted code value or a `Type` to `Any` does not make it deliverable as a runtime struct field or runtime local value. Using `Type` or quoted code as a compile-time parameter is fundamentally distinct from delivering a runtime field.
- **Data `Splice` vs. code splicing**: Ordinary compile-time data crosses from compile time to runtime via the `Splice` value-lifting protocol (see [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md)), whereas CMTT code splicing integrates a program body together with its contextual bindings and control interface. Implementing `Splice` for a data type never grants code-kind validity, contextual binding interfaces, or control-boundary evidence.

### Stage Boundaries for Generator Inputs and Quotations

Because compile-time generators construct runtime code without executing it, every expression inside a generator belongs unambiguously to one of two stages:

1. **Generator body (`comptime`)**: Evaluates ordinary compile-time control flow (`if`, `when`, `match`, `while`, `inline for`), computes configuration data, checks `requires` / `ensures` contracts on compile-time data, and selects or wraps code values. It cannot read any runtime binding listed in `Ψ` or call runtime-only functions.
2. **Quotation interior (`runtime`)**: Checked against the virtual runtime bindings in `Ψ` and lexical runtime captures. It may call ordinary runtime functions, manipulate pointers, perform I/O or algebraic effects (`#Eff`), and propagate errors (`!E`), but none of those runtime actions execute while the generator runs.
3. **Nested splice operand (`~<operand>` inside a quotation)**: Steps back to `comptime` to compute a code value whose body is spliced into the enclosing quotation's single hole. The operand has access to the generator's compile-time bindings, not to the quotation's runtime bindings in `Ψ`.

A generator may store a runtime function's declaration identity (`fn(bool) -> bool`) as compile-time data and emit a call to it inside `'(...)`, without invoking that runtime function during generation. Conversely, a `comptime fn` cannot be invoked inside the runtime body of `'(...)` unless it is evaluated in a compile-time context or splice operand.

### Rank-1 Context Polymorphism

Context polymorphism in Flurry is restricted to **rank-1**: context parameters may be quantified only at the outermost level of a generator or template, and each call site instantiates that context interface once for the call. Using internal specification notation:

```text
Allowed:     forall Ψ, T. Expr(Ψ, T) -> Expr(Ψ, T)
Not offered: passing (forall Ψ. Expr(Ψ, T)) as an ordinary parameter to be instantiated
             at arbitrary contexts inside the callee
```

What rank-1 permits and forbids:

- **Permitted**: A single polymorphic generator can be called at one site with `< x: i32 |- i32 >` and at another site with `< a: bool, b: u64 |- u64 >`, instantiating `Ψ` independently per call.
- **Forbidden**: Accepting a higher-rank polymorphic code scheme as an argument and instantiating its `Ψ` with multiple unrelated contexts inside one invocation.
- **No identity fabrication**: Rank-1 polymorphism never allows a callee to alter or invent fixed outer runtime object identities during a call.
- **`any` is not a context quantifier**: Using `any` or `Any` does not introduce a hidden higher-rank context quantifier variable.

### The Single-Hole Restriction

Every runtime quotation body (`'(...)` or `'<...>`) may contain **at most one** code splice point ("single-hole" discipline):

| Construct Inside a Quote Body | Counts Toward the Quote's Single-Hole Budget? | Rule |
|---|---|---|
| Explicit expression splice `~<e>` or `~[...]<e>` | Yes (`+1`) | Counts wherever it appears in the runtime body. |
| Explicit pattern splice `~<p>` or `~[...]<p>` | Yes (`+1`) | Shares the same single-hole budget as expression splices. |
| Direct application of a `quote fn` inside a quote body | Yes (`+1`, implicit splice) | The `quote fn`'s own body is checked independently against its own single-hole limit. |
| Arm aggregation via `use` (arm-splicing protocol) | Yes (`+1`, as one aggregation site) | Counts as one hole regardless of how many arms the protocol expands to. |
| Mutually exclusive runtime branches (`if c { ~<a> } else { ~<b> }`) | Yes (`+2` total — **rejected**) | Both branches belong to the same quote's runtime body; mutual exclusion does not merge them into one hole. |
| Splicing the same code variable twice (`~<a> + ~<a>`) | Yes (`+2` total — **rejected**) | Reusing the same code value does not reduce the hole count. |
| Splices inside a nested block or runtime lambda inside the quote | Yes (`+1` each) | Blocks and runtime lambdas inside the quote belong to that quote's runtime body. |
| Compile-time computation inside a splice operand (`~<compose(a, b)>`) | No (belongs to `comptime` operand) | Only the outer `~<...>` counts as the quote's hole; `compose` runs at compile time. |
| Multiple splices in an ordinary runtime `fn` body | N/A (not a quote) | Ordinary runtime functions are not quotations and may contain arbitrarily many independent splices. |

Post-expansion optimization (such as dead-branch elimination or constant folding that later removes a splice node) **never** rescues a quotation that originally contained two holes. The single-hole rule is a static well-formedness property of each source quotation, ensuring linear, local checking without requiring full expansion of generated trees first.

Despite the single-hole limit per individual quotation, generators can build arbitrarily large multi-statement, multi-branch, or multi-state programs by **chaining** quotations iteratively (each step wraps the previously constructed code inside one hole; see [Constructing Finite Programs at Compile Time](program-construction.md)).

## Common Examples

### Quoting an Action Does Not Execute It Early

Quoting delays runtime actions until the spliced body executes at runtime:

```flurry
pure comptime fn greeting_code() -> < |- void > {
    '(println("hello"))
}

fn greet() { ~<greeting_code()>; }

test {
    println("before");
    greet();
    println("after");
}
```

Runtime output: `before`, `hello`, `after`. Evaluating `greeting_code()` at compile time constructs only the code value and does not call `println`. Therefore, marking the generator `pure comptime fn` does not conflict with the runtime side effect inside the quoted body.

### Adding a Layer of Computation Through a Single Hole

Each quotation uses one hole to wrap an existing open code value while preserving its context interface `x: i32`:

```flurry
pure comptime fn add_one(code: < x: i32 |- i32 >)
    -> < x: i32 |- i32 >
{
    '(~<code> + 1i32)
}

fn add_two(value: i32) -> i32 {
    const original: < x: i32 |- i32 > = '(x + 1i32);
    const combined = add_one(original);
    ~[x = value]<combined>
}

test { println("{}", add_two(40i32)); }
```

Output: `42`. Both `original` (zero holes) and the quote inside `add_one` (one hole) obey the single-hole rule, while the final generated runtime expression performs two additions (`(value + 1i32) + 1i32`).

### Selecting Code at Compile Time

When a branch condition is a compile-time parameter, the generator selects one quotation at compile time and splices only the chosen branch into the runtime function:

```flurry
pure comptime fn chosen_code(first: bool) -> < |- u32 > {
    if first { '(11u32) } else { '(22u32) }
}

fn selected(comptime first: bool) -> u32 {
    ~<chosen_code(first)>
}

test { println("{} {}", selected(true), selected(false)); }
```

Output: `11 22`. If `first` were an ordinary runtime parameter, the generator could not inspect it at compile time; instead, the generator would return a quotation containing a runtime `if` expression referencing `first`.

### Preserving Error Rows and `unsafe` Across Stages

Unhandled errors and `unsafe` capabilities are tracked in the contextual code type and enforced at the splice site:

```flurry
enum ParseErr {
    Empty,
}

pure comptime fn check_non_empty() -> < len: usize |- !ParseErr usize > {
    '(if len == 0usize { error ParseErr.Empty } else { len })
}

fn require_len(len: usize) -> !ParseErr usize {
    const body = check_non_empty();
    ~[len = len]<body>
}

unsafe fn deref_generated(ptr: *u32) -> u32 {
    const load: unsafe < p: *u32 |- u32 > = '(unsafe { p.* });
    ~[p = ptr]<load>
}
```

In `require_len`, the `!ParseErr` row recorded in `< len: usize |- !ParseErr usize >` matches the enclosing function's error return type. In `deref_generated`, splicing `load` is permitted because `deref_generated` is `unsafe`.

### Rejected: Two Holes in One Quotation

The following standalone example is rejected:

```flurry
pure comptime fn invalid_sum(left: < |- i32 >, right: < |- i32 >)
    -> < |- i32 >
{
    '(~<left> + ~<right>)
}
```

Placing `~<left>` and `~<right>` in opposite branches of a runtime `if`, splicing `~<left>` twice, or passing either code value through `Any` does not change the hole count—all such forms are rejected. When two independent interfaces genuinely must be combined, the composition must go through a protocol or template with an explicit input/output contract rather than relying on post-hoc optimization to eliminate a second splice.

### Rejected: Unclosed Control Transfer Escaping a Quotation

The following standalone example is rejected:

```flurry
fn escaping_return(flag: bool) -> i32 {
    const bad = '(if flag { return 1i32; } else { 0i32 });
    ~<bad>
}
```

Per DR-0019, `return 1i32` is not enclosed by a function or closure inside the quotation `'(...)` and would hijack the outer function's control flow. Ordinary quotations enforce a closed control boundary and reject escaping `return`, `break`, `continue`, and `resume`.

### Rejected: Third-Stage Runtime Quotation

The following standalone example is rejected:

```flurry
fn runtime_quote(value: i32) -> < |- i32 > {
    '(value)
}
```

A runtime function cannot return a contextual code value `< |- i32 >` as a runtime result. Code values exist strictly in the compile-time stage and must be spliced before runtime code delivery.

### Rejected: Two Holes in Mutually Exclusive Branches

Even when only one branch can run at runtime, placing a splice in each branch violates the single-hole rule:

```flurry
pure comptime fn invalid_branch(
    left: < flag: bool |- i32 >,
    right: < flag: bool |- i32 >,
) -> < flag: bool |- i32 > {
    '(if flag { ~<left> } else { ~<right> })
}
```

Both `~<left>` and `~<right>` belong to the runtime body of the same quotation, so the hole count is `2`. Similarly, splicing the same parameter twice (`'(~<left> + ~<left>)`) also yields a hole count of `2` and is rejected.

### Diagnostic Boundary Summary

| Violation | Stage Detected | Expected Diagnostic Target |
|---|---|---|
| Second splice in one quotation | Quote elaboration (linear per-quote check) | Second splice site and its enclosing quotation |
| Unclosed `return` / `break` / `continue` / `resume` inside `'(...)` | Quote elaboration | Escaping control-transfer statement |
| Splicing `unsafe < Ψ \|- T >` inside safe runtime code | Splice elaboration | Splice site missing `unsafe` context |
| Returning `< Ψ \|- T >` from runtime `fn` or storing in runtime struct | Signature / type elaboration | Invalid runtime stage for code type |
| Reading runtime binding in `Ψ` from compile-time `if` inside generator | Generator elaboration | Cross-stage read of runtime binding |

## Key Differences from Rust, Zig, C, and C++

- **Zig and C++**: Zig `comptime` and C++ templates allow compile-time inputs to select or specialize generated code structure, using each language's monomorphization and evaluation rules ([Zig comptime](https://ziglang.org/documentation/master/#comptime)).
- **C and Rust**: C preprocessor macros and Rust declarative macros expand syntactic tokens or AST fragments before or during compilation ([Rust Declarative Macros](https://doc.rust-lang.org/reference/macros-by-example.html)).
- **Flurry CMTT**: Flurry explicitly types code values by execution stage (`comptime` value producing a `runtime` body), explicit ordered runtime context `Ψ`, closed control and `unsafe` boundaries, rank-1 context polymorphism, and the single-hole rule per quotation. Textual macros or template bodies from those languages do not directly correspond to Flurry's typed contextual code values.

## Runtime Implementation Guidance

At runtime, there is no step that evaluates a quotation operand or interprets code descriptors:

- Once spliced, the runtime program executes ordinary compiled instructions for the selected body.
- Branches excluded by compile-time selection are absent from the runtime artifact and incur no runtime cost or execution.
- Compile-time purity of a generator (`pure comptime fn`) applies strictly to the code-construction step and must **never** be used to optimize away observable side effects inside the selected runtime body.

## Compiler Implementation Guidance

Checking and lowering a quotation follows six ordered stages:

1. **Stage Partitioning**: Separate the quotation's runtime body from the compile-time subtrees inside any splice operand `~<...>`.
2. **Virtual Binding Setup**: Populate the local runtime checking scope with virtual runtime bindings derived from the expected contextual interface `Ψ` (or inferred from lexical captures) and check ordinary uses inside the body, enforcing the closed control boundary and recording any `unsafe` capability mark.
3. **Hole Counting**: Once code interfaces are classified, count all explicit splices and implicit `quote fn` / arm-protocol splices belonging to the quotation's runtime body. Pending polymorphic applications retain a hole-counting obligation until resolved.
4. **Stage and Rank Checking**: Enforce that `Ψ` contains only runtime-valid bindings and that context polymorphism is instantiated at rank-1. Never silently treat an unknown context as an empty context.
5. **Witness Recording**: Store declaration provenance, checked body, binding identities, fixed dependencies, safety mark, result contract (including `!E` and `#Eff`), and any pending obligations in the code witness.
6. **Pre-Lowering Discharge**: Before lowering to runtime IR, discharge every pending obligation and verify that no impossible third-stage operation remains.

Hole counting runs in **linear time** over the nodes of each source quotation, without expanding nested generated code first, because every spliced code value carries its own already-checked witness. Diagnostics for single-hole violations should point directly to the second splice site and its enclosing quotation, rather than surfacing only as a downstream type mismatch.

## Related Specifications

- [CMTT Overview](index.md)
- [Contexts, Binding Identity, and Substitution](contexts-and-substitution.md)
- [Pattern Code and Quoted Arms](patterns-and-arms.md)
- [`Any`, `any`, and Evidence for Code Splicing](any-and-code-evidence.md)
- [Parameterized Code, Templates, and Rule Splicing](quote-functions-and-templates.md)
- [Constructing Finite Programs at Compile Time](program-construction.md)
- [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md)
- [Purity and Normal Form](../comptime/purity-and-normal-form.md)
