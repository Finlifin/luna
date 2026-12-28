# Cross-Stage Value Passing

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/quoting-and-splicing.md)

## Overview

Compile-time (`comptime`) and runtime (`runtime`) are two distinct execution environments with separate value representations, memory models, and address spaces. A value computed inside the compiler's virtual machine (`ComptimeVm`)—such as an arbitrary-precision `Integer`, a compile-time `meta.List<T>`, or an aggregate built from compile-time strings—cannot simply have its host memory bytes copied into a compiled target binary.

Flurry therefore governs every value crossing from `comptime` into `runtime` through an explicit, type-checked conversion protocol: **`Splice`**.

- Some compile-time values can be materialized directly as target constants with zero runtime work.
- Other compile-time values require constructing a runtime target object (for example, initializing a runtime buffer, computing a layout-specific representation, or invoking a constructor).
- Knowing that an input originated at `comptime` does **not** by itself tell you whether crossing into `runtime` is free—the concrete `Splice` implementation determines both the target runtime type and the exact runtime construction semantics.

---

## Syntax

Ordinary cross-stage value conversion does not require a uniform user-written splice operator at every use site; when a compile-time value flows into a runtime context, the compiler invokes the `Splice` trait contract. Declaration, associated-type, and parameter syntax reuse the [Global Grammar](../grammar/syntax).

```flurry
trait Splice {
    assoc RuntimeTarget: Type;
    fn splice(comptime data: Self) -> RuntimeTarget;
}
```

Related local stage forms:

```text
comptime_parameter -> comptime parameter
lift_type          -> lift expr
```

Typed code quotation (`'(...)`) and contextual code splicing (`~<...>`) belong to Flurry's [Contextual Modal Type Theory (CMTT)](../cmtt/index.md) layer; ordinary data conversion via `Splice` is specified independently of CMTT's code-quotation surface syntax.

---

## Normative Semantics

### Relationship Between Types and Execution Stages

Every Flurry type falls into one of three cross-stage categories:

| Category | Examples | Behavior Across `comptime` / `runtime` Boundary |
|---|---|---|
| **Comptime-only types** | `Integer`, `Float`, `Type`, `meta.Object` | Exist solely at compile time. Crossing into runtime requires a valid `Splice` implementation specifying a distinct `RuntimeTarget` type (or numeric literal coercion where specified); otherwise crossing is rejected. |
| **Two-stage types (with runtime proxy)** | `str`, `Symbol`, machine integers (`i32`, `u64`, ...), `bool`, eligible structs/enums | Exist in both stages. The runtime side acts as the target proxy and constructs its runtime representation according to the type's cross-stage protocol. |
| **Purely compile-time inputs** | `Type` parameters, `comptime bool` flags, static shape lists | Used solely for type formation, specialization, or `inline` control flow; never required to possess a runtime representation or `Splice` implementation. |

For exact numeric and string literal conversion rules, see [Literals](../basics/literals.md).

### `Splice.splice` Is an Ordinary Runtime Method

A critical semantic point is that `Splice` belongs to the default **runtime phase** of traits, and `Splice.splice` is an **ordinary runtime method** taking a `comptime` parameter:

1. **Instantiation vs. execution:** When a compile-time value `v: S` crosses into runtime, the compiler instantiates `S.as(Splice).splice(v)` with the concrete `comptime` value `v`, producing a specialized runtime function `() -> RuntimeTarget`, and emits a runtime call to that instance.
2. **Do not conflate instantiation with full compile-time evaluation:** Finishing instantiation of `splice` does **not** mean the compiler already executed `splice`'s entire runtime body at compile time.
3. **Permitted constant materialization:** If the specialized runtime body reduces cleanly to pure constant data with no observable runtime side effects, the compiler may materialize it directly as static constant data or inline constant construction. Otherwise, the residual runtime call and construction steps **must** be preserved.
4. **Target representation validity:** The returned `RuntimeTarget` value must satisfy all target ABI, layout, alignment, and initialization invariants. The fact that `ComptimeVm` holds a valid compile-time value never permits treating a compiler-host pointer or internal VM object graph as a valid target-program value.

### Limited Automatic Derivation of `Splice`

`Splice` is an explicit trait—arbitrary types do **not** automatically acquire cross-stage transfer ability. To reduce boilerplate for plain data, the compiler supports **limited automatic derivation** for designated aggregate kinds—`struct`, `enum`, `union`, and `closure`—only when strict conservative conditions hold:

1. **Member eligibility:** Every field, variant payload, or captured environment item must itself support cross-stage conversion (`Splice`) into a valid runtime target representation.
2. **Valid target aggregate layout:** The resulting runtime target aggregate must have a well-formed runtime representation and legal construction sequence.
3. **Explicit rejection conditions for auto-derivation:** Automatic derivation is **rejected** whenever the type or value graph involves any of the following:
   - **Shared references** (aliasing pointers or shared internal storage references);
   - **Cyclic structures** (self-referential or mutually cyclic object graphs);
   - **Uninitialized fields**;
   - **`Drop` fields** (types carrying runtime destructor/resource-cleanup obligations).
4. **Explicit `impl Splice` escape hatch:** Failure of automatic derivation never forbids writing a manual `impl Splice for MyType`. A manual implementation can define exact, safe runtime construction semantics (such as allocating a runtime buffer or rebuilding a hash table) while remaining subject to ordinary trait and type checking.

```flurry
-- Example: explicit `Splice` converting a compile-time configuration
-- descriptor into a fixed runtime struct.
struct StaticHeader {
    magic: u32,
    flags: u16,
}

impl Splice for StaticHeader {
    assoc RuntimeTarget: Type = StaticHeader;

    fn splice(comptime data: StaticHeader) -> StaticHeader {
        StaticHeader {
            magic: data.magic,
            flags: data.flags,
        }
    }
}
```

#### Automatic `Splice` Derivation Eligibility Matrix

| Aggregate / Structure Feature | Auto-Derive `Splice`? | Rationale & Alternative |
|---|---|---|
| Plain `struct` / `enum` / `union` with spliceable fields and no `Drop` | **Eligible** | Target layout and member-by-member runtime construction are statically sound. |
| Non-cyclic `closure` capturing only spliceable by-value fields | **Eligible** | Captured environment can be reconstructed safely as a runtime value. |
| Contains shared references / aliasing internal storage | **Rejected** | Preserving host sharing identity across `ComptimeVm` and target memory is unsound; write explicit `impl Splice`. |
| Cyclic object graph (self-referential or mutually cyclic) | **Rejected** | Finite structural traversal cannot materialize arbitrary host cycles automatically. |
| Contains uninitialized fields | **Rejected** | Runtime target initialization invariants forbid transferring uninitialized storage. |
| Contains any field implementing `Drop` | **Rejected** | Runtime resource acquisition/cleanup semantics must be authored explicitly in `impl Splice`. |
| Contains comptime-only field without `Splice` (e.g., `Type`, `meta.Object`) | **Rejected** | No target runtime representation exists unless an explicit `impl Splice` transforms or discards it. |

#### Example: Explicit `Splice` Converting a Comptime-Only Descriptor to a Runtime Target

Even when automatic derivation is rejected because a type carries comptime-only fields (`Integer`) or transforms into a distinct runtime target type, an explicit `impl Splice` can perform exact, validated conversion:

```flurry
struct ComptimeTableSpec {
    capacity: Integer,
    seed: u64,
}

struct RuntimeTableConfig {
    capacity: usize,
    seed: u64,
}

impl Splice for ComptimeTableSpec {
    assoc RuntimeTarget: Type = RuntimeTableConfig;

    fn splice(comptime data: ComptimeTableSpec) -> RuntimeTableConfig {
        -- `data.capacity` converts at specialization time; the specialized runtime
        -- instance constructs `RuntimeTableConfig` with no comptime-only fields left.
        RuntimeTableConfig {
            capacity: data.capacity.as(usize),
            seed: data.seed,
        }
    }
}
```

### Boundaries of `quote`, `lift`, and CMTT Code Values

Flurry enforces a strict one-way data boundary from `comptime` to `runtime`: **runtime memory values can never be read during compilation**.

Several mechanisms appear adjacent to runtime values while strictly respecting this boundary:

1. **`quote` parameters and runtime-dependent types:** A `quote` binding (such as a runtime-dependent allocator handle `quote .allocator: lift *A`) does **not** read the runtime object's bytes at compile time. It manipulates a compile-time *symbolic identity* or code representation that tracks which runtime variable will supply the value when the program runs.
2. **`lift`:** `lift expr` brings a runtime type representation into compile-time type-level operations (such as binding a runtime-dependent value's type inside a `quote` clause) without executing runtime code.
3. **CMTT typed code values:** Code quotations `'(expr)` and splices `~<code>` are governed by [Contextual Modal Type Theory (CMTT)](../cmtt/index.md). A code value is itself a `comptime` value, yet splicing a code value inserts typed syntax/IR into a target runtime context rather than converting passive compile-time data through `Splice`.
4. **`quote fn` and `template`:** Parameterized code constructors ([Inline and Quote Functions](../functions/inline-and-quote.md)) guarantee well-typed context splicing using `implicit quote` contextual inputs, and [Templates](../functions/templates.md) reuse signatures or splice bodies under explicit contexts. A `quote fn` does **not** become a `comptime fn` merely because its code descriptor lives at compile time.

Holding a compile-time representation of runtime code never means that code has already executed.

#### Comparing Cross-Stage Mechanisms Side by Side

| Mechanism | Input Stage | Output Stage | What Crosses the Boundary |
|---|---|---|---|
| `comptime` parameter (`comptime flag: bool`) | `comptime` | Erased from runtime ABI | Drives instantiation only; zero runtime parameter passed. |
| `Splice.splice(comptime data: Self)` | `comptime` value | `runtime` `RuntimeTarget` | Converts compile-time data into a runtime value (constant or constructor call). |
| `quote` parameter (`quote .alloc: lift *A`) | Symbolic runtime identity | Runtime environment delivery plan | Tracks identity at compile time without reading runtime bytes. |
| `lift expr` | Runtime type representation | Compile-time type operation | Lifts a runtime type into compile-time type-level signatures (`quote`). |
| CMTT `'(expr)` / `~<code>` | Contextual code value (`<Γ \|- T>`) | Spliced typed runtime IR | Inserts typed code fragments into matching runtime contexts (not passive data). |

---

## Common Examples

### Compile-Time Constant Flowing Into Runtime Execution

```flurry
fn print_total() {
    println("{}", 1 + 23);
}
```

`1 + 23` evaluates at compile time to the `Integer` value `24`. Crossing into the runtime `println` call converts `24` according to its target runtime type rules; the `println` operation itself executes at runtime.

### `comptime` Parameters That Never Cross Into Runtime

```flurry
fn choose_value(comptime first: bool, left: i32, right: i32) -> i32 {
    inline if first {
        left
    } else {
        right
    }
}
```

Here `first` drives compile-time branch selection and is completely erased from the runtime signature. Erasing a `comptime` parameter during specialization is distinct from returning or embedding a value that must cross into runtime data via `Splice`.

### Rejected Cross-Stage Escapes

```flurry
-- Rejected: `Type` is comptime-only and has no runtime representation.
-- fn leak_type() -> Type {
--     i32
-- }

-- Rejected: compile-time `Integer` cannot escape directly as an ordinary
-- runtime return type without crossing into a fixed-width runtime type.
-- fn leak_exact_int() -> Integer {
--     1000000000000000000000000000000
-- }

-- Rejected: runtime parameter `x` cannot be read inside a `comptime` expression,
-- even via a local `const` or `comptime` block.
-- fn read_runtime_at_comptime(x: i32) -> i32 {
--     const BAD = x + 1;
--     BAD
-- }
```

### Runtime Side Effects Inside a Custom `Splice` Implementation Are Preserved

Because `Splice.splice` is an ordinary runtime method, an optimizer may replace a call to `splice` with static constant data **only** if doing so preserves observable behavior:

```flurry
struct AuditedConst {
    tag: u32,
}

impl Splice for AuditedConst {
    assoc RuntimeTarget: Type = u32;

    fn splice(comptime data: AuditedConst) -> u32 {
        -- Observable runtime side effect: cannot be deleted merely because `data`
        -- was known at compile time.
        println("materializing tag {}", data.tag);
        data.tag
    }
}
```

When an `AuditedConst` computed at compile time enters a runtime function, the specialized runtime instance `AuditedConst.as(Splice).splice(data)` executes its `println` at runtime and returns `data.tag`.

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | Constant evaluation yields values permitted in constant contexts directly; Flurry additionally models arbitrary compile-time-to-runtime data conversion via an explicit runtime `Splice` trait parameterized by `comptime` input. ([Rust Constant Expressions](https://doc.rust-lang.org/reference/const_eval.html#constant-expressions)) |
| Zig | Compile-time values and types directly generate runtime code and constants; Flurry exposes an explicit `Splice` trait contract separating comptime-only representations from runtime target representations. ([Zig `comptime`](https://ziglang.org/documentation/master/#comptime)) |
| C11 | Lacks a cross-stage conversion trait; programs combine static initializers with ordinary runtime constructors manually. ([C11 Draft §6.7.9](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| C++ | Constant expressions combine with ordinary constructors; Flurry explicitly types the conversion input as `comptime` while executing the instantiated `Splice` method in the `runtime` stage. ([C++ Constant Expressions](https://eel.is/c++draft/expr.const)) |

---

## Runtime Implementation Guidelines

### Executing a Specialized `Splice` Instance

1. Obtain the fully instantiated `Splice.splice` runtime method specialized for the concrete `comptime` source value.
2. Execute the residual runtime operations in that instance to construct the `RuntimeTarget` value.
3. Deliver the constructed value to its runtime consumer while honoring target initialization, alignment, and resource-ownership (`Once`/`Drop`) contracts.

If an optimizer replaces the `Splice` call with static read-only data or direct register construction, it must preserve all observable behavior—side effects inside a manual `Splice` implementation may never be silently dropped merely because its input was known at compile time.

### Runtime Invariants

- Target executables never treat host addresses from `ComptimeVm` as valid target object pointers.
- Conversion cost is governed by the concrete `Splice` implementation; Flurry makes no blanket guarantee that every cross-stage conversion is $O(1)$ or allocation-free.

---

## Compiler Implementation Guidelines

### Cross-Stage Lowering Pipeline

1. **Detect genuine runtime flow:** Determine whether a compile-time value actually enters runtime data flow. Values consumed solely by type checking, normal-form applications, or `comptime` parameters bypass `Splice`.
2. **Resolve `Splice`:** Look up the applicable `Splice` implementation for the source type and check compatibility between its `RuntimeTarget` associated type and the expected runtime context.
3. **Instantiate runtime method:** Specialize `Splice.splice` with the concrete `comptime` value, verifying both the resulting instance body and the target type representation.
4. **Integrate and materialize:** Splice the specialized call into runtime IIR; when the body is pure constant construction, lower it into static constant data or direct construction without altering semantics.
5. **Diagnose cleanly:** If no valid `Splice` implementation exists, the target representation cannot be constructed, or instantiation fails, report a compile error pointing to both the cross-stage boundary and the source type.

### Conservative Auto-Derivation Decision Procedure

For an eligible aggregate (`struct`, `enum`, `union`, `closure`) requesting automatic `Splice` derivation:

1. Enumerate all fields, variant payloads, or captured environment entries.
2. Verify each member's `Splice` capability and target representation. Missing structural information must never be bypassed with raw byte copying.
3. Reject immediately if any member or graph structure introduces shared references, cycles, uninitialized fields, or `Drop` obligations.
4. Verify that the synthesized target aggregate satisfies runtime layout and construction rules.
5. Synthesize the `Splice` implementation and validate it against the enclosing environment's coherence rules.

Traversing a finite known aggregate structure takes linear time in the number of direct members, excluding recursive instantiation, user-defined member conversions, and layout computation. Encountering a cycle or exhausting derivation budget must terminate the derivation attempt with an error rather than recursing indefinitely or fabricating success.
