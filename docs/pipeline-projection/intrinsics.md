# Intrinsics and Output Types

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/pipeline-projection/intrinsics.md)

## Overview

Low-level and target-specific operations—such as hardware fused multiply-add instructions, vector memory loads and stores, warp shuffles, or thread-group barriers—must be interpreted directly by a target compilation pipeline. Flurry's **intrinsic** mechanism preserves these operations inside ordinary Flurry expressions while giving surrounding code a crisp, statically known answer to one essential question: *does this operation yield a typed value, or does it produce `void`?*

- When an intrinsic produces a value, an `.as(T)` type specifier attached **directly** to the intrinsic application declares its output type `T`.
- When no direct `.as(T)` is attached, the intrinsic application has type `void`.

---

## Syntax

```text
intrinsic_application       -> expr'intrinsic(argument*)
typed_intrinsic_application -> intrinsic_application.as(expr)
```

Operation tags are declared as variants of an `enum` annotated with `^intrinsic_enum`. Enum declarations, the take-view operator (`'`), function-style call lists, and `.as(...)` all reuse Flurry's [Global Grammar](../grammar/syntax). No dedicated inline-assembly string syntax is introduced.

---

## Formal Specification

### Operation Tags and Open Input Interfaces

An `^intrinsic_enum` variant identifies an extended IIR operation kind:

1. **Identity without built-in implementation:** Declaring an `^intrinsic_enum` defines only the nominal identity of its operation tags; it does not implement their execution behavior. The target pipeline determines which tags it recognizes, what operands and output representations each tag requires, what hardware features must be enabled, and what runtime behavior the operation performs.
2. **Nominal tag identity:** Two variants that happen to share the same identifier in two different `^intrinsic_enum` declarations have distinct nominal identities and are **never** treated as the same instruction based on spelling alone.
3. **Open operand interface and mandatory `unsafe`:** The compiler's generic front end does not attempt to validate operand arity, register/immediate constraints, or memory and reachability side effects for arbitrary pipeline intrinsics. Consequently, every `'intrinsic(...)` application requires an `unsafe` context.
4. **Ordinary argument elaboration still applies:** Openness of the target operand list never relaxes front-end expression rules on the argument expressions themselves:
   - Every referenced identifier must resolve in scope.
   - Compile-time subexpressions must finish evaluating normally.
   - Runtime argument expressions preserve their exact source-order evaluation steps, ownership moves, and side effects.
   - An open intrinsic interface cannot conjure values out of undeclared names or unintegrated code fragments.

### Explicit Output Type Contract

| Syntactic Form | Output Requirement Delivered to Pipeline | Static Type Seen by Enclosing Code |
|---|---|---|
| `Tag'intrinsic(args...).as(T)` | Deliver a value of type `T` | `T` |
| `Tag'intrinsic(args...)` (no immediate `.as`) | Produce no value | `void` |

Crucial rules governing `.as(T)` on intrinsics:

1. **Direct output interface, not a `void`-to-`T` cast:** An `.as(T)` immediately following an intrinsic call specifies the intrinsic's own result type directly. It does **not** construct a `void` value and then cast `void` into `T`.
2. **No bidirectional inference from enclosing context:** Left-hand variable annotations (`let x: f32 = ...`), enclosing function return types (`-> f32`), or downstream operand expectations **never** substitute for an explicit `.as(T)`. In a chain of vector operations, every value-producing intrinsic must declare its output type at its own call site.
3. **Stage and representation validation:** The requested type `T` must be well-formed for its syntactic position and stage. The target pipeline subsequently verifies whether the named operation can legitimately produce a value of type `T` and its concrete representation; writing `.as(T)` never forces a backend to fabricate an unsupported representation.
4. **Multi-result operations via aggregates:** If a target instruction delivers multiple outputs (such as splitting a 64-bit word or returning a value alongside a carry flag), the operation's protocol may specify an existing aggregate type (such as `Tuple<u32, u32>`). The aggregate shape and component ordering belong to the operation's protocol and cannot be arbitrarily invented by the generic front end.

#### Precedence, Parenthesization, and Chained `.as(...)`

Because `.as(...)` is reused both as the intrinsic output-type specifier and as Flurry's ordinary explicit conversion operator, syntactic adjacency determines which role each `.as(...)` plays:

| Expression | Output Requested from Intrinsic | Subsequent Ordinary Cast | Static Result Type |
|---|---|---|---|
| `Inst.fma'intrinsic(a, b, c).as(f32)` | `f32` | None | `f32` |
| `(Inst.fma'intrinsic(a, b, c)).as(f32)` | `f32` (grouping parentheses preserve direct attachment) | None | `f32` |
| `Inst.fma'intrinsic(a, b, c)` | None (`void`) | None | `void` |
| `Inst.fma'intrinsic(a, b, c).as(f32).as(u32)` | `f32` (from the immediately attached `.as(f32)`) | Ordinary `f32 -> u32` cast on the result | `u32` |
| `let x: f32 = Inst.fma'intrinsic(a, b, c)` | None (`void`) | None (compile error: `void` != `f32`) | Invalid |

#### Nominal Tag Identity Across Distinct `^intrinsic_enum` Declarations

Two `^intrinsic_enum` declarations never collide or alias merely because they contain identically named variants:

```flurry
^intrinsic_enum
enum CpuInst {
    fma,
}

^intrinsic_enum
enum GpuInst {
    fma,
}
```

`CpuInst.fma` and `GpuInst.fma` carry completely distinct nominal identities in IIR. A host x86_64 backend that recognizes `CpuInst.fma` will cleanly reject `GpuInst.fma` as an unknown/unsupported operation tag rather than guessing based on the spelling `"fma"`.

#### Stage and Evaluation Rules for Open Intrinsic Arguments

Even though the generic front end leaves operand arity and target register rules to the pipeline, every argument expression obeys Flurry's strict staging and evaluation semantics:

| Argument Kind | Front-End Checking Responsibility | Runtime / Target Behavior |
|---|---|---|
| **Runtime value expression** | Names resolve, expression is well-typed, affine `Once` moves and `Drop` tracking apply normally. | Evaluated strictly left-to-right, once each, before the intrinsic executes. |
| **Compile-time constant / immediate** | Evaluated to a concrete compile-time value before backend lowering. | Target pipeline verifies immediate bit-width, signedness, and ISA range limits. |
| **Side-effecting expression** | Ordinary effect, error, and safety checks apply to the argument expression itself. | Observable side effects occur in exact source order prior to entering the intrinsic. |
| **Undefined name or ill-typed subexpression** | Rejected immediately during front-end elaboration. | Never reaches target validation. |

### Output Type Does Not Describe Side Effects

The static result type of an intrinsic communicates **only** the value type exposed to surrounding expressions—it makes **zero** claims about behavioral purity or memory effects:

- A `void`-returning intrinsic may write memory, synchronize threads, issue fences, perform I/O, or alter hardware control state.
- A value-producing intrinsic whose result is discarded may still have observable side effects.
- Generic optimization passes must **never** delete, duplicate, or reorder an unrecognized intrinsic simply because its result is `void`, its result is unused, or it appears inside an `unsafe` block.
- Likewise, specifying `.as(T)` does not discharge pointer validity, alignment, initialized-bit invariants, value-domain requirements, or other target preconditions. Those obligations remain part of the operation's `unsafe` contract.

#### Behavioral Opacity Matrix (Pre-Validation vs. Target-Verified)

| Optimization Transform | Unrecognized / Pre-Validation Intrinsic | Target-Verified Intrinsic with Explicit Contract |
|---|---|---|
| **Dead-code elimination (DCE)** | **Forbidden** (even for `void` or unused `.as(T)` result). | Permitted **only** if contract explicitly proves pure, non-trapping, and side-effect-free. |
| **Common subexpression elimination (CSE)** | **Forbidden** (may read volatile state or mutate hardware flags/memory). | Permitted **only** if contract proves deterministic and immune to intervening effects. |
| **Loop-invariant code motion (LICM)** | **Forbidden** (may trap, synchronize, or depend on loop-varying memory). | Permitted **only** if contract proves total (`P5`) and invariant across loop iterations. |
| **Reordering across memory accesses / barriers** | **Forbidden** (acts as a full optimization barrier). | Permitted **only** along axes explicitly allowed by the operation's memory/sync contract. |

### Static Rejection vs. Runtime Responsibility

| Error Category | Enforcement Stage | Rule |
|---|---|---|
| Unsupported operation tag on active pipeline | Compile time (target pipeline) | Hard compile error; `unsafe` never permits fabricating code for unknown tags. |
| Output type incompatible with operation protocol | Compile time (target pipeline) | Hard compile error. |
| Static target constraint violation (wrong operand count, invalid immediate, missing CPU feature) | Compile time (target pipeline) | Hard compile error. |
| Missing `.as(T)` when enclosing expression expects non-`void` | Compile time (front end) | Type mismatch (`void` vs. expected type). |
| Runtime-only preconditions (valid pointer target, alignment, non-overlapping memory, live device context) | Runtime (caller obligation) | Discharged by caller under `unsafe`; static acceptance never grants unconditional runtime safety. |

---

## Common Examples

### Value-Producing vs. `void` Side-Effecting Intrinsics

In this section, `Inst` is a pedagogical instruction family assuming a target backend that supports three-operand `f32` fused multiply-add and numbered synchronization barriers:

```flurry
use std.prelude.*;

^intrinsic_enum
enum Inst {
    fma,
    barrier,
}

unsafe fn fused_multiply_add(a: f32, b: f32, c: f32) -> f32 {
    Inst.fma'intrinsic(a, b, c).as(f32)
}

unsafe fn wait_group() {
    Inst.barrier'intrinsic(0u16);
}
```

- `fused_multiply_add` explicitly requests an `f32` output via `.as(f32)`.
- `wait_group` omits `.as(...)`, producing `void`. Despite returning `void`, the optimizer cannot discard `Inst.barrier` because `void` does not imply absence of synchronization effects.

On a target supporting `Inst.fma`, the wrapper can be called and its result observed directly:

```flurry
test {
    let result = unsafe {
        fused_multiply_add(3.0, 4.0, 5.0)
    };
    println("{}", result);
}
```

For inputs `(3.0, 4.0, 5.0)`, the printed numerical result is `17`. Note that this test validates the numerical outcome for those inputs; exact IEEE-754 rounding behavior (single rounding vs. intermediate rounding) is defined by the `Inst.fma` operation contract itself.

### Surrounding Context Cannot Supply Missing `.as(T)`

The following function is **rejected at compile time**:

```flurry
unsafe fn missing_result_type(a: f32, b: f32, c: f32) -> f32 {
    -- Compile error: `Inst.fma'intrinsic(a, b, c)` has type `void`, not `f32`
    let result: f32 = Inst.fma'intrinsic(a, b, c);
    result
}
```

Because no `.as(...)` is attached directly to the intrinsic call, the call's type is `void`, which cannot initialize `result: f32`. The valid form specifies the output type directly on the intrinsic application:

```flurry
unsafe fn explicit_result_type(a: f32, b: f32, c: f32) -> f32 {
    let result = Inst.fma'intrinsic(a, b, c).as(f32);
    result
}
```

### Chaining Intrinsic Outputs Across Multiple Steps

```flurry
unsafe fn two_steps(a: f32, b: f32, c: f32, d: f32) -> f32 {
    let first = Inst.fma'intrinsic(a, b, c).as(f32);
    Inst.fma'intrinsic(first, d, c).as(f32)
}
```

Each intrinsic fixes its output type locally at its call site. The front end immediately knows `first: f32` without waiting for backend lowering, while the target backend still validates both instructions and their data-flow dependency.

### Open Inputs Still Undergo Strict Target Rejection

Under this section's contract, `Inst.fma` requires exactly three `f32` operands and produces an `f32`. Both independent examples below must be **rejected by target validation**:

```flurry
-- Rejected 1: Missing third operand for `Inst.fma`
unsafe fn missing_operand(a: f32, b: f32) -> f32 {
    Inst.fma'intrinsic(a, b).as(f32)
}
```

```flurry
-- Rejected 2: Unsupported output representation `u32` requested for `Inst.fma`
unsafe fn wrong_output(a: f32, b: f32, c: f32) -> u32 {
    Inst.fma'intrinsic(a, b, c).as(u32)
}
```

In `wrong_output`, `.as(u32)` asks `Inst.fma` itself to deliver a `u32` output—it does **not** retrieve an `f32` and then convert it to `u32`. If a conversion is actually intended, request the operation's supported output type first and apply an ordinary explicit conversion to the resulting value afterward:

```flurry
unsafe fn fma_then_convert(a: f32, b: f32, c: f32) -> u32 {
    let raw = Inst.fma'intrinsic(a, b, c).as(f32);
    -- Apply an explicit, well-typed float-to-integer conversion on `raw`
    raw.as(u32)
}
```

Equivalently, chaining `.as(f32).as(u32)` attaches `.as(f32)` as the intrinsic's output interface and then applies `.as(u32)` as an ordinary conversion on the resulting `f32`:

```flurry
unsafe fn fma_chained_convert(a: f32, b: f32, c: f32) -> u32 {
    -- First `.as(f32)` binds to `Inst.fma'intrinsic(...)`;
    -- second `.as(u32)` is an ordinary value conversion on the `f32` result.
    Inst.fma'intrinsic(a, b, c).as(f32).as(u32)
}
```

#### Summary: Output-Type `.as(T)` vs. Subsequent Conversion `.as(U)`

1. **Immediate `.as(T)` directly on `'intrinsic(...)`:** Declares the target instruction's own output type `T`; verified directly against the target operation's supported output representation(s).
2. **Any subsequent `.as(U)` after the first `.as(T)`:** An ordinary Flurry value conversion operating on the value of type `T`; governed by normal conversion rules rather than the intrinsic protocol.
3. **Omitted `.as(...)`:** Fixes the intrinsic's output type to `void`; downstream expressions see `void` and cannot recover a typed value retroactively.

### Combining Target Intrinsics with Portable Compile-Time Fallbacks

Because intrinsic output types are explicit and local to each call site, both arms of an `inline if` share a single clean result type:

```flurry
use std.prelude.*;

unsafe fn fma_or_fallback(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch == .x86_64 and (build.target.features.get(.fma) matches true?) {
        Inst.fma'intrinsic(a, b, c).as(f32)
    } else {
        a * b + c
    }
}
```

On targets with FMA support, the `inline if` lowers directly to the intrinsic node with output `f32`; on other targets, the intrinsic branch is eliminated at compile time and never reaches target validation.

### Multi-Result Operations Using Aggregate Types

The following pedagogical operation splits a `u64` into its low and high `u32` halves, with its protocol defining the result as `Tuple<u32, u32>` in `(low, high)` order:

```flurry
^intrinsic_enum
enum WordInst {
    split_word,
}

unsafe fn split_word(value: u64) -> Tuple<u32, u32> {
    WordInst.split_word'intrinsic(value).as(Tuple<u32, u32>)
}
```

This illustrates that multi-output instructions reuse existing aggregate types without adding special multi-return syntax. It does not mandate that every backend implement `WordInst.split_word`.

Callers consume the aggregate return value with ordinary Flurry destructuring:

```flurry
unsafe fn low_and_high_sum(value: u64) -> u64 {
    let (low, high) = split_word(value);
    low.as(u64) + high.as(u64)
}
```

Requesting an aggregate shape whose arity or element types violate `WordInst.split_word`'s protocol is rejected by target validation:

```flurry
-- Rejected: `WordInst.split_word` specifies `Tuple<u32, u32>`, not a 3-tuple
unsafe fn bad_split_aggregate(value: u64) -> Tuple<u32, u32, u32> {
    WordInst.split_word'intrinsic(value).as(Tuple<u32, u32, u32>)
}
```

### Ordering Side-Effecting `void` Intrinsics Between Pure Expressions

```flurry
unsafe fn staged_barrier_example(a: f32, b: f32, c: f32, dst: *f32) -> f32 {
    let first = Inst.fma'intrinsic(a, b, c).as(f32);
    dst.* = first;
    -- Synchronizes all participating threads before observing shared state
    Inst.barrier'intrinsic(0u16);
    Inst.fma'intrinsic(dst.*, b, c).as(f32)
}
```

Because `Inst.barrier'intrinsic(0u16)` returns `void`, the front end types it as `void` while keeping its exact sequential position between the store to `dst.*` and the subsequent read of `dst.*`. No generic pass may sink `dst.* = first` below the barrier or hoist the second load of `dst.*` above it.

#### Interaction with Error Propagation and Resource Cleanup

Because ordinary argument expressions inside `'intrinsic(...)` are elaborated under standard Flurry rules, error propagation (`!`), option propagation (`?`), and `Drop` cleanups work uniformly on argument subexpressions before the intrinsic runs:

```flurry
unsafe fn checked_fma_from_loader(
    load: fn() -> !IoErr f32,
    b: f32,
    c: f32,
) -> !IoErr f32 {
    -- `load()!` propagates `IoErr` before `Inst.fma` is ever entered
    Inst.fma'intrinsic(load()!, b, c).as(f32)
}
```

If `load()` returns an error, execution exits early through `!` without executing `Inst.fma`.

### Rejected Example: Invoking an Intrinsic Outside `unsafe`

```flurry
fn safe_caller_rejected(a: f32, b: f32, c: f32) -> f32 {
    -- Compile error: intrinsic applications require an `unsafe` function or `unsafe { ... }` block
    Inst.fma'intrinsic(a, b, c).as(f32)
}
```

Even when the tag, operand count, and output type are all valid for the active target, omitting the `unsafe` boundary is rejected statically during front-end elaboration.

---

## Key Differences from Rust, Zig, C, and C++

- **Rust `asm!` and Zig `asm`:** Rust's inline assembly describes results via explicit output operands (`out(reg) x`) and architecture register constraints; Zig's inline assembly similarly declares outputs and constraints inside the `asm` expression. Flurry instead uses nominally typed `^intrinsic_enum` tags with open operand lists and an explicit `.as(T)` output type contract. See [Rust Inline Assembly Operand Types](https://doc.rust-lang.org/reference/inline-assembly.html#operand-type) and [Zig Assembly](https://ziglang.org/documentation/master/#Assembly).
- **C/C++ GNU extended `asm` and target intrinsics:** GNU extended `asm` communicates inputs, outputs, and destroyed registers/memory through output, input, and clobber lists, while vendor C/C++ intrinsic headers typically declare fixed-signature compiler builtins. Flurry's `'intrinsic(...)` intentionally leaves operand validation to the selected target pipeline rather than enforcing a single uniform front-end function signature table. See [GNU Extended Asm](https://gcc.gnu.org/onlinedocs/gcc/Extended-Asm.html).

---

## Runtime Implementation Design Guidance

1. **Argument evaluation before operation execution:** All operand expressions are evaluated in source order before entering the target operation, preserving side effects, moves, and evaluation counts.
2. **Backend representation lowering:** The backend maps evaluated operands into target registers, immediates, or temporary storage according to the operation's ABI/ISA contract, and delivers the result in the concrete representation of the requested output type `T` (or no value for `void`). Whether intermediate values live in SSA virtual registers, physical registers, or stack slots is a backend choice, provided source evaluation counts, data dependencies, and resource ownership are preserved.
3. **Preserving `void` operational semantics:** A `void` intrinsic must still emit its full hardware effect. For a barrier, lowering to an empty "returns void" placeholder fails to synchronize threads; for a memory store intrinsic, discarding the `void` result must never discard the memory write.

---

## Compiler Implementation Guidance

### Output-Type Elaboration

The front end recognizes `intrinsic_application.as(T)` as a single combined elaboration form before defaulting standalone calls to `void`:

```text
elaborate_intrinsic(expression):
    if expression directly supplies .as(T) to an intrinsic call:
        output = check_type_expression(T)
        call = that intrinsic call
    else:
        output = void
        call = expression

    tag = resolve_intrinsic_variant(call)
    inputs = prepare_input_expressions_in_source_order(call)
    require_unsafe_permission(call)
    return Intrinsic(tag, inputs, output, source_origin)
```

Key front-end implementation rules:

- **Grouping preservation:** Ordinary parenthesized grouping preserves expression boundaries; only an `.as(T)` attached directly to the intrinsic call supplies its `output` type. Downstream variable annotations, return types, or argument expectations never retroactively rewrite `output`.
- **Dedicated IR node:** The internal `Intrinsic` node records at minimum the resolved nominal `tag` identity, the elaborated `inputs` in source order, the explicit `output` type (`T` or `void`), and the `source_origin` span (covering both the call and any attached `.as`). It must not masquerade as an ordinary call to a fixed-parameter function.

### Five-Stage Target Validation

For every reachable `Intrinsic` node in a target instance, the pipeline performs five mandatory checks:

1. **Tag lookup:** Locate the target operation specification by nominal enum/variant identity; emit a compile error if unsupported.
2. **Operand validation:** Verify operand count, value vs. compile-time immediate categories, immediate bounds, concrete representations, and required target CPU/GPU features.
3. **Output validation:** Verify that the requested `output` type matches the operation's protocol—including whether `void` is permitted, and for aggregate outputs, that all component types and ordering match.
4. **Control, memory, and target constraints:** Validate synchronization scopes, address-space qualifiers, alignment constraints, and control-flow restrictions.
5. **Lowering:** Replace the validated node with target IR or machine instructions carrying explicit behavioral semantics.

Before a node passes target validation, generic optimization passes must treat its behavior as completely opaque. If validation fails, the compiler must report an error and abort delivery—never silently lower an invalid intrinsic to a dummy constant or `nop`.

#### Backend Author Validation Checklist

When implementing target validation for a new `^intrinsic_enum` family inside a backend pipeline, verify every item in this checklist:

1. **Nominal identity check:** Match against the canonical enum definition ID and variant ID—never compare raw variant names as strings.
2. **Arity and category check:** Confirm exact operand count and distinguish runtime value operands from required compile-time immediate operands (rejecting runtime variables where an ISA instruction demands a constant immediate).
3. **Immediate bounds check:** Validate signedness, alignment, and bit-width limits of every compile-time immediate before emitting target IR.
4. **Output representation check:** Confirm the exact `.as(T)` type (or `void`), including tuple component types, ordering, and ABI layout for multi-result aggregates.
5. **Target feature and scope check:** Confirm that every required ISA extension (e.g., `avx2`, `fma`, `sm_80`) is active in the target configuration and that synchronization scopes are valid in the current execution model.
6. **Behavioral summary attachment:** Attach precise memory, control, synchronization, and numerical-purity metadata before exposing the lowered operation to downstream target optimizers.

### Complexity and Diagnostics

- For a fixed set of intrinsic nodes, front-end elaboration cost scales with operand expression size, and tag resolution can be table-indexed. Per-operation target validation cost depends on the specific instruction rules; type evaluation and backend constraint solving should not be assumed constant time.
- Diagnostics must clearly distinguish at least four failure modes:
  1. Type mismatch caused by an omitted `.as(T)` (defaulting to `void`);
  2. Unknown or unsupported operation tag on the selected target pipeline;
  3. Invalid operand count, category, or representation;
  4. Unsupported requested output type or representation.
- Every diagnostic must point directly to the source span of the `'intrinsic(...)` call and its `.as(T)` specifier—never expose raw internal IR node indices alone.

#### Diagnostic Ownership and Provenance Table

| Failure Mode | Owning Compiler Phase | Required Primary Span | Required Secondary Context |
|---|---|---|---|
| **Missing `unsafe` context** | Front-end elaboration | `'intrinsic(...)` application | Enclosing safe function or block header |
| **Omitted `.as(T)` in value context** | Front-end type checking | `'intrinsic(...)` application | Expected type site (variable annotation, return type, or callee parameter) |
| **Unknown `^intrinsic_enum` tag** | Target pipeline validation | Operation tag expression (`Inst.foo`) | Active pipeline / target identifier |
| **Wrong operand count or non-immediate** | Target pipeline validation | Argument list or offending argument span | Operation's documented operand signature |
| **Unsupported `.as(T)` representation** | Target pipeline validation | Attached `.as(T)` type expression | Operation's supported output type(s) on the active target |
| **Missing hardware feature flag** | Target pipeline validation | `'intrinsic(...)` application | Required target feature (e.g., `avx2`, `fma`) and active target config |

Example diagnostic rendering for a missing `.as(T)` versus an unsupported target output type:

```text
-- Case 1: Front-end type mismatch from omitted `.as(f32)`
error[type-mismatch]: expected `f32`, found `void`
  --> src/math.fl:12:22
   |
12 |     let result: f32 = Inst.fma'intrinsic(a, b, c);
   |                       ^^^^^^^^^^^^^^^^^^^^^^^^^^^ intrinsic call without `.as(T)` has type `void`
   help: attach `.as(f32)` directly to the intrinsic call to request an `f32` output

-- Case 2: Target validation failure from unsupported `.as(u32)`
error[target-intrinsic]: operation `Inst.fma` cannot deliver output representation `u32`
  --> src/math.fl:18:35
   |
18 |     Inst.fma'intrinsic(a, b, c).as(u32)
   |     ---------------------------    ^^^ unsupported output type on target `x86_64`
   note: `Inst.fma` supports scalar `f32` or `f64` outputs; use `.as(f32).as(u32)` for a post-op cast
```
