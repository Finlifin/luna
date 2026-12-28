# `Any`, `any`, and Evidence for Code Splicing

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/cmtt/any-and-code-evidence.md)

## Introduction

Compile-time code generators frequently need to store, route, or transform quoted code values whose exact interfaces differ—for example, collecting expression fragments of several return types in a single heterogeneous compile-time container, or passing code through a generic compile-time helper that does not commit to one fixed contextual type. Widening the static description to `Any` makes such storage and routing possible, while preserving the concrete code value's actual kind, bindings, and dependencies underneath.

When a generator later extracts a code value and prepares to splice it into a runtime program, the use site requires **concrete evidence** of the interface that the value actually provides. Static compatibility with `Any` is never enough to authorize an arbitrary splice, type conversion, context omission, or stage crossing.

## Grammar

```text
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
contextual_pattern_type -> < expr -| runtime_binding* >
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
splice_pattern -> ~<expr> | ~[ substitution* ] <expr>
```

`Any` and `any` reuse Flurry's existing compile-time wildcard description rules (see [Compile-Time Gradual Dependent Types](../type/comptime-gradual-dependent-type.md)). Quoted code does not introduce a separate pair of wildcard types or values with ad hoc coercion rules.

## Formal Specification

### Four Distinct Information States

Splicing and type checking distinguish sharply among four different levels of static and actual knowledge about a value:

| Case | What Is Statically Known | What Splicing Still Requires |
|---|---|---|
| `q: Any` | The static description does not fix the actual kind or interface of `q`. | Recover the actual code kind (`expr`, `pattern`, or `arm`) and concrete contextual interface from the actual value or a valid compile-time observation. |
| `q: < Ψ \|- Any >` | `q` is known to be expression code with runtime context interface `Ψ`. | Obtain the actual result type relationship required to deliver a value at the splice site. |
| Interface partially uses `Any` or `any` | Specific positions permit unknown or structurally matched metadata. | Preserve all real parameter correlations, runtime-identity dependencies, and contextual requirements. |
| Directly splicing `any` | Only the wildcard value is present; no concrete program body has been supplied. | Rejected: there is no code-splicing witness and no program body to instantiate. |

`Any` is a wildcard over type descriptions, and `any` is a wildcard over arbitrary compile-time values. Neither behaves as a fresh unification variable whose solution the type checker may invent to satisfy a surrounding expectation. Compatibility with `Any` is **not** type equality, and there is no transitive closure through `Any`: knowing that `bool` is compatible with `Any` and `i32` is compatible with `Any` never relates `bool` to `i32`.

### Static Descriptions vs. Actual Witnesses

Every actual quoted code value carries its complete compile-time witness:

1. **Code kind**: whether the value represents expression code (`expr`), pattern code (`pattern`), or a quoted rule (`arm`).
2. **Original contextual interface**: input context `Ψ` (or pattern subject `T` and success output context `Ψ`), plus any `unsafe` capability mark (`unsafe < Ψ |- R >`).
3. **Program body**: the checked body structure with resolved declaration provenance.
4. **Binding provenance and fixed dependencies**: which identifiers refer to substitutable open ports and which remain bound to fixed outer runtime declarations or lexical bindings.
5. **Pending obligations**: any still-parametric type, value, trait, or verification obligations carried by the code fragment.

Annotating a binding or helper signature with `Any` widens only the static view seen by callers; it never erases any part of the witness, nor does it generalize the code value's interface so that it becomes valid in arbitrary contexts or at arbitrary result types.

Splicing may consume an interface that still contains legitimate compile-time parameters—not every input must be monomorphized before the splice site is reached. However, before runtime code delivery (lowering to runtime IR), every required stage constraint, context substitution, representation proof, and obligation must be discharged. The compiler does not defer unresolved `Any` checks to runtime.

Concretely:

- If `q` actually produces `bool`, placing `~<q>` in a position expecting `i32` cannot reinterpret or coerce `q` into `i32` code.
- If `q` is actually pattern code `< u32 -| number: u32 >`, widening `q` to `Any` does not allow `~<q>` to be spliced into an expression position.
- If `q` is actually an ordinary compile-time data value (such as `42u32` or a `Type`) stored under `Any`, `~<q>` cannot fabricate a quoted code witness out of it (ordinary data cross-stage lifting uses the `Splice` protocol, not code-interface forgery; see [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md)).

### Contexts, Stages, and Rank Cannot Be Widened Away

Passing an open code value through `Any` or `any` never weakens its contextual, stage, or rank invariants:

| Invariant | What `Any` / `any` Does NOT Do | Normative Consequence |
|---|---|---|
| **Open runtime context `Ψ`** | Does not turn open code into closed code; an unknown `Ψ` is never equivalent to an empty context `<>`. | Splicing still requires every open port in `Ψ` to be supplied by a valid default correspondence or explicit substitution `~[port = var]<q>`. |
| **Fixed runtime identity** | Does not strip fixed storage or external object provenance. | Two objects of identical type (or even identical source name) are not interchangeable when a fixed runtime identity is recorded in the witness. |
| **Execution stage** | Does not demote `Type` or quoted code values into runtime-only values. | A `Type` or quoted code value wrapped in `Any` remains a compile-time value and cannot enter a runtime-only context `Ψ` or a runtime struct field. |
| **Context polymorphism rank** | Does not lower a higher-rank polymorphic scheme into a rank-1 code parameter. | Context rank is preserved on the witness; hiding a higher-rank scheme behind `Any` does not make it a valid rank-1 code argument. |
| **Safety boundary (`unsafe`)** | Does not erase an `unsafe < Ψ \|- R >` capability requirement. | Splicing a code value whose witness requires `unsafe` still demands an `unsafe` function or `unsafe { ... }` block at the splice site. |

### Evidence Must Bind to the Same Value Identity

When a generator extracts an element from a heterogeneous compile-time container, the splice check recovers the code kind and interface from **that specific extracted value**. If the container is subsequently mutated (for example, an element at index `i` is overwritten inside a `comptime fn` via `var` or value-reference `self`), a later read from the same index may yield a different code value with a different kind, context, or result type. An earlier check never authorizes a later read.

Similarly, sharing or copying a quoted code value at compile time duplicates only the **compile-time description**, never the runtime resources referenced by its body. If the generated program splices the same code value twice—or binds two ports to the same affine runtime owner—post-splice resource checking inspects the resulting control flow and rejects any illegal double consumption (see [Once, Clone, and Copy](../resource-management/once-clone-copy.md) and [Moves and Initialization](../resource-management/moves-and-initialization.md)).

### Step-by-Step Splice Evidence Verification

When the compiler checks a splice `~<expr>` or `~[sub*]<expr>` whose operand has static type `Any`, `< Ψ |- Any >`, or a partially wildcarded contextual type, it performs the following ordered verification steps:

1. **Concrete Value Recovery**: Evaluate or resolve the compile-time operand to its actual code witness (or a statically valid parametric code interface). If the operand is the bare wildcard `any`, reject immediately because no program body exists.
2. **Code-Kind Matching**: Confirm that the witness kind matches the syntactic splice site (`expr` at an expression splice, `pattern` at a pattern splice). Reject cross-kind mismatches without conversion.
3. **Stage and Rank Verification**: Verify that the splice occurs in a runtime code position (or inside a runtime quote body obeying the single-hole rule), that no compile-time-only value leaks into `Ψ`, and that rank-1 context instantiation holds.
4. **Safety Capability Check**: If the witness carries `unsafe`, verify that the splice site is within an `unsafe` context.
5. **Context Substitution and Dependency Checking**: Bind every open port in `Ψ` through simultaneous substitution and valid default correspondence, preserving fixed external dependencies and runtime-identity constraints.
6. **Result Delivery Check**: Verify that the witness's actual result type (including error rows `!E` and effect rows `#Eff`) satisfies the target site's expected type without coercing incompatible types.
7. **Post-Splice Resource and Control Verification**: Re-verify affine moves, drop obligations, aliasing, reachability, and control boundaries on the resulting runtime program.

## Common Examples

### Preserving Concrete Code Through `Any`

Passing a quoted expression through an `Any`-typed compile-time helper preserves its concrete witness, so splicing still succeeds when the actual code matches the target site:

```flurry
pure comptime fn keep(value: Any) -> Any { value }

fn through_any(value: i32) -> i32 {
    const code: Any = keep('(value + 1i32));
    ~<code>
}

test { println("{}", through_any(41i32)); }
```

Output: `42`. For this compile-time instantiation, the compiler recovers the `expr` kind, the preserved binding to `value`, and the `i32` result type. `keep` does not convert arbitrary values into code; it merely forwards an existing code witness unchanged.

### Storing Expression Code Under `< Ψ |- Any >`

When the context interface is statically fixed and only the result type is widened to `Any`, the splice site still checks the actual result type produced by the underlying witness:

```flurry
pure comptime fn wrap_result(flag: bool) -> < x: i32 |- Any > {
    if flag {
        '(x + 10i32)
    } else {
        '(x > 0i32)
    }
}

fn add_ten(value: i32) -> i32 {
    const code: < x: i32 |- Any > = wrap_result(true);
    ~[x = value]<code>
}

fn is_positive(value: i32) -> bool {
    const code: < x: i32 |- Any > = wrap_result(false);
    ~[x = value]<code>
}

test {
    println("{} {}", add_ten(32i32), is_positive(5i32));
}
```

Output: `42 true`. In `add_ten`, the recovered witness produces `i32`; in `is_positive`, the recovered witness produces `bool`. Calling `wrap_result(false)` inside `add_ten` would be rejected because the actual witness produces `bool`, not `i32`.

### Rejected: Target Type Cannot Rewrite the Actual Body

The following standalone example is rejected:

```flurry
fn wrong_result() -> i32 {
    const code: Any = '(true);
    ~<code>
}
```

Although `code` is annotated as `Any`, its actual witness produces `bool`. Expecting `i32` at `~<code>` cannot reinterpret or coerce `true` into an `i32`.

### Rejected: Widening Kind Does Not Convert Patterns to Expressions

The following standalone example is rejected:

```flurry
fn wrong_kind() -> u32 {
    const pattern: < u32 -| number: u32 > = '<number>;
    const code: Any = pattern;
    ~<code>
}
```

The actual witness is pattern code, whereas `~<code>` appears in an expression position. Widening `pattern` through `Any` does not transform a pattern into an expression. To use `pattern`, splice it into a pattern position (such as `let ~<pattern> = ...;` or a `match` arm) and read `number` on the success path.

### Rejected: `any` Is Not a Program Waiting to Be Synthesized

The following standalone example is rejected:

```flurry
fn missing_program() -> u32 {
    ~<any>
}
```

Having a concrete target type `u32` does not authorize the compiler to synthesize an arbitrary program body, nor does it turn `any` into a default value such as `0u32` or an arbitrary local variable in scope.

### Rejected: Missing Context Cannot Be Hidden Behind `Any`

The following standalone example is rejected:

```flurry
fn hidden_context() -> i32 {
    const open_code: < missing: i32 |- i32 > = '(missing + 1i32);
    const erased: Any = open_code;
    ~<erased>
}
```

Widening `open_code` to `Any` does not make it closed code. At `~<erased>`, the recovered witness still requires the runtime port `missing: i32`, which has neither a default correspondence nor an explicit substitution `~[missing = ...]`.

### Rejected: Container Mutation Invalidates Prior Witness Assumptions

The following standalone example is rejected:

```flurry
comptime fn stale_slot() -> < |- i32 > {
    var slot: Any = '(41i32);
    slot = '(true);
    '(~<slot> + 1i32)
}
```

Even though `slot` initially held an `i32` expression witness, the subsequent assignment replaces it with a `bool` expression witness. Splicing `slot` checks the witness currently stored in `slot` at the splice point and rejects the `bool` witness where `i32` is required.

### Rejected: A Runtime Condition Cannot Choose a Compile-Time Code Value

The following standalone example is rejected:

```flurry
fn late_choice(flag: bool) -> u32 {
    const code = if flag { '(1u32) } else { '(2u32) };
    ~<code>
}
```

`flag` has a value only at runtime. Annotating `code: Any` does not move `flag` into compile time or permit runtime code-value dispatch. The valid pattern is to quote a runtime conditional that references `flag`:

```flurry
fn runtime_choice(flag: bool) -> u32 {
    const code = '(if flag { 1u32 } else { 2u32 });
    ~<code>
}

test { println("{} {}", runtime_choice(true), runtime_choice(false)); }
```

Output: `1 2`. The program structure is fixed at compile time, while branch selection occurs at runtime.

### Rejected: `Any` Cannot Strip `unsafe` Capability Requirements

The following standalone example is rejected:

```flurry
fn safe_caller(ptr: *u32) -> u32 {
    const raw_read: Any = '(unsafe { ptr.* });
    ~<raw_read>
}
```

Because the quoted body contains `unsafe { ... }`, its witness carries the `unsafe` capability mark (`unsafe < ... |- u32 >`). Passing it through `Any` does not erase that requirement; splicing `~<raw_read>` inside a safe function without an enclosing `unsafe` context is rejected.

## Key Differences from Rust, Zig, C, and C++

None of Rust, Zig, C, or C++ combines a compile-time `Any`/`any` wildcard layer with typed contextual code interfaces in the same manner:

- **C and C++**: C `void*` pointers and C++ type-erased wrappers (such as `std::any`) hide runtime representations behind runtime type tags or untyped addresses, rather than preserving and statically verifying compile-time contextual code witnesses before lowering.
- **Rust**: Declarative and procedural macros operate over syntactic token streams and fragment specifiers with their own hygiene rules rather than first-class compile-time contextual code values checked against `< Ψ |- T >` witnesses ([Rust Macros by Example](https://doc.rust-lang.org/reference/macros-by-example.html)).
- **Zig**: `comptime` functions and `anytype` parameters support compile-time specialization over values and types, using Zig's own compile-time evaluation and monomorphization model rather than explicit contextual code witnesses ([Zig comptime](https://ziglang.org/documentation/master/#comptime)).

## Runtime Implementation Guidance

The compiled runtime program never acquires a universal runtime `Any` code object merely because a generator stored or forwarded quoted code through `Any`:

- Every concrete representation, type layout, and operation is determined **before** lowering past the splice boundary.
- At runtime, the program executes only the instantiated generated body, with zero dynamic dispatch or runtime tag checks attributable to compile-time `Any`.
- References to runtime inputs captured by or substituted into the spliced body retain their exact object identity, lifetime/validity constraints, and affine cleanup obligations. Erasing the compile-time `Any` wrapper during lowering must never discard those runtime dependencies.

## Compiler Implementation Guidance

### Ordered Verification Pipeline

Splice checking executes, in order, verification of:

1. **Code kind** (`expr` vs. `pattern` vs. `arm`),
2. **Execution stage** (compile-time witness spliced into runtime target),
3. **Context rank** (rank-1 instantiation without higher-rank smuggling),
4. **Safety capability** (`unsafe` propagation),
5. **Runtime context `Ψ`** (substitutions, default bindings, and fixed dependencies),
6. **Result type** (including error rows `!E` and effect rows `#Eff`), and
7. **Post-splice resources** (affine moves, aliasing, reachability, and drop schedules).

Every step must be grounded in an actual code witness or a preserved parametric interface. The checker must never fabricate a program body or synthesize bindings backward from a target type expectation.

### Evidence Identity and Incremental Cache Keys

Internal verification results must be keyed to the **identity of the actual code value and its concrete witness**, not to its widened static annotation:

- Incremental cache keys must cover at minimum: the quoted body, its concrete contextual interface, declaration provenance, fixed dependencies, active substitution map, safety mark, and relevant stage facts.
- Cache keys must **never** collapse distinct witnesses under `Any` or key solely on surface source text.

### Obligation Tracking and Lowering Boundary

When a code construction retains pending instantiation obligations (for example, parametric types or deferred trait bounds), the compiler records both the obligation origin and its discharge boundary. Before delivering runtime IR (IIR), the compiler enforces a strict completeness invariant:

- No unknown code kind,
- No missing or unverified runtime context `Ψ`,
- No undetermined runtime representation, and
- No unresolved splice node may remain in runtime IR.

### Separation Between PTC and Program Verification

Propositional Type Constraints (PTC) handle type-level propositions only, whereas the program verification layer handles post-generation program states, memory validity, and resource obligations (see [Propositional Type Constraints](../type/propositional-constraints/index.md) and [Contracts and Verification](../resource-management/contracts-and-verification.md)). A compatibility result involving `Any` must never cross the boundary between these two layers to authorize arbitrary code splicing or unchecked memory operations.

## Related Specifications

- [CMTT Overview](index.md)
- [Quotation and Generation Stages](quotation-and-stages.md)
- [Contexts, Binding Identity, and Substitution](contexts-and-substitution.md)
- [Pattern Code and Quoted Arms](patterns-and-arms.md)
- [Compile-Time Gradual Dependent Types](../type/comptime-gradual-dependent-type.md)
- [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md)
