# Compile-Time Computation

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/index.md)

## Overview

Compile-time computation (`comptime`) is a first-class execution stage in Flurry, governed by the same surface syntax, lexical scoping, and type system as runtime code, while maintaining a strict phase boundary between what the compiler executes and what the generated program executes.

Traditional compile-time mechanisms often force a trade-off between expressive power and static type safety: textual preprocessor macros operate without type information, while restricted constant-expression subsets cannot manipulate types, structured metadata, or arbitrary compile-time collections. Flurry resolves this tension by separating **execution stages** (`comptime` vs. `runtime`) from **compilation processes** (`normalization` vs. `instantiation`) within a unified Two-Level Type Theory (2LTT) foundation:

- **Compiler-executed work (`comptime`):** Computations whose inputs are statically available run during compilation. Their results can determine types, layouts, static dispatch targets, attributes, specialized control flow, and typed code quotations.
- **Program-executed work (`runtime`):** Computations that depend on data supplied only when the compiled binary runs remain in the generated program.
- **Contract-driven checking before evaluation completes:** Even when a compile-time input is not yet concrete—such as inside a generic function or an open definition—the compiler checks downstream operations using the **contracts** (preconditions and result guarantees) of each operation. Knowing what properties a value or type satisfies is frequently sufficient to validate subsequent code without waiting for full evaluation.

---

## Core Stage Model: Execution Stages vs. Compilation Processes

A central architectural invariant in Flurry is that **execution stage** and **compilation phase** are orthogonal classifications. Conflating them leads to unsound assumptions about when code executes and what checks must succeed.

| Concept | Classification | Meaning for a Flurry Program |
|---|---|---|
| `comptime` | Execution stage | Computation executes during compilation; its results may participate in type formation, attribute construction, and code generation. |
| `runtime` | Execution stage | Computation executes in the compiled target program. |
| `normalization` | Compilation process | Checks a definition at its declaration site and executes required compile-time computations whose inputs are already known. |
| `instantiation` | Compilation process | Substitutes concrete inputs into a checked definition, continues compile-time evaluation and remaining checks, and produces a concrete instance or compile-time result. |

Both `normalization` and `instantiation` occur inside the compiler:

- **Runtime functions** undergo normalization when defined and instantiation when called with concrete type, clause, or `comptime` arguments.
- **`comptime` functions** likewise undergo normalization when defined and instantiation/invocation when called with concrete inputs.
- Do **not** equate `normalization` with `comptime`, nor `instantiation` with `runtime`.

Two boundary rules follow directly from this separation:

1. **Pending evaluation does not shift stage:** An expression that cannot yet be evaluated during normalization may simply be waiting for a `comptime` parameter or type argument. Waiting for compile-time input does **not** turn that expression into a runtime expression.
2. **Constant arguments do not shift stage:** Calling an ordinary `runtime` function with literal or constant arguments does **not** automatically turn that function into a `comptime` function or permit it inside a `comptime` context.

---

## Pointer-Free `comptime` Value-Reference Semantics

**`comptime` has no pointers.** Source-language pointer types and pointer operations—specifically `*T`, `*self`, `.ref`, and `.*`—are universally forbidden in the `comptime` stage.

### Rationale and Internal Storage Model

Compile-time evaluation executes inside the compiler's virtual machine (`ComptimeVm`) rather than the target machine's address space. Exposing host memory addresses, raw pointer arithmetic, or aliasing pointer values in `comptime` code would break build determinism, violate cross-compilation isolation, and allow transient host storage identities to leak into runtime constants.

Instead, the interpreter maintains local bindings and receiver storage internally through `ComptimeSlots`, without ever exposing raw addresses or source-level pointer types. Rather than forcing library authors to simulate mutation with pointers or requiring compile-time types to implement runtime `Copy` or `Clone` protocols, `comptime` methods use **value-reference semantics** for `self`.

### Rules for `self` Value References in `comptime` Methods

1. **Receiver declaration:** A `comptime` method declares its receiver simply as `self` (never `*self`). Any `comptime fn` declaration whose signature includes `*self` or a pointer parameter `*T`, or whose body performs `.ref` or `.*`, is rejected directly during compile-time checking and inside `ComptimeVm`. Runtime methods continue to support `*self` under ordinary runtime pointer rules.
2. **Shared caller storage identity:** During a `comptime` method invocation, `self` shares the caller's slot identity. Reading fields observes the caller's current state; field assignment evaluates the right-hand side first and then writes back to the caller's slot after budget and path validation.
3. **`let` vs. `var` receivers:**
   - A `let` receiver may be read and may have its fields updated in place through `comptime` methods, because `let` prevents rebinding the variable name rather than prohibiting field mutation. However, a `let` receiver cannot be wholesale-rebound (`self = new_value`) inside the method.
   - A `var` receiver allows both field updates and whole-value replacement.
4. **No runtime `Copy`/`Clone` requirement:** Reading and updating values in `comptime` local storage and through `self` value references does **not** require the type to implement runtime `Copy` or `Clone`.
5. **Strict non-escape boundary:** Active value references exist only for the dynamic extent of the `comptime` method call. They cannot be frozen as compile-time constants, captured inside closure snapshots, returned as persistent handles, or passed into runtime paths.

```flurry
struct Builder {
    ready: bool,
}

impl Builder {
    comptime fn build(self) -> < |- bool> {
        self.ready = true;
        let ready = self.ready;
        '(ready)
    }
}

comptime fn generate() -> < |- bool> {
    let builder = Builder { ready: false };
    let code = builder.build();
    if builder.ready { code } else { '(false) }
}

fn generated() -> bool {
    ~<generate()>
}
```

In this example, `builder.build()` mutates `builder.ready` through value-reference `self` even though `builder` is bound with `let`. When `build` returns, `builder.ready` is `true`, and the quoted expression `'(ready)` splices into `generated()` without leaking any active storage reference.

In-place mutation on ordinary structs works identically with `var` bindings:

```flurry
struct Cell {
    value: bool,
}

impl Cell {
    comptime fn set(self, next: bool) {
        self.value = next;
    }
}

comptime fn compute() -> bool {
    var cell = Cell { value: false };
    cell.set(true);
    cell.value
}
```

### Rejected `comptime` Pointer Patterns

```flurry
-- Rejected: `*self` is forbidden in `comptime fn` signatures.
-- impl Cell {
--     comptime fn bad_set(*self, next: bool) {
--         self.value.* = next;
--     }
-- }

-- Rejected: `.ref` and `.*` are forbidden in `comptime` bodies.
-- comptime fn bad_alias() -> bool {
--     var flag = false;
--     let ptr = flag.ref;
--     ptr.* = true;
--     flag
-- }

-- Rejected: pointer parameter `*T` is forbidden in `comptime fn`,
-- even when routed indirectly through a generic type parameter.
-- comptime fn bad_generic(x: T) -> bool where T {
--     true
-- }
-- const BAD = bad_generic<*bool>(...);

-- Rejected: whole-value rebinding of `self` on a `let` receiver.
-- impl Cell {
--     comptime fn bad_rebind(self) {
--         self = Cell { value: true };
--     }
-- }
-- comptime fn bad_caller() -> bool {
--     let cell = Cell { value: false };
--     cell.bad_rebind();
--     cell.value
-- }
```

### Value-Reference Lifecycle and Mutability Matrix

The table below summarizes exactly which operations are permitted on a `comptime` receiver and local slot:

| Caller Binding | Method Operation on `self` | Permitted? | Semantic Behavior |
|---|---|---|---|
| `let cell = Cell { value: false };` | Read `self.value` | Yes | Reads directly from caller's `ComptimeSlots` entry. |
| `let cell = Cell { value: false };` | Mutate field `self.value = true;` | Yes | Evaluates RHS first, validates budget/path, writes back to caller's slot. |
| `let cell = Cell { value: false };` | Rebind `self = Cell { value: true };` | **Rejected** | `let` forbids wholesale rebinding of the receiver slot. |
| `var cell = Cell { value: false };` | Rebind `self = Cell { value: true };` | Yes | Replaces the caller's entire slot atomically after RHS succeeds. |
| Either `let` or `var` | Capture `self` reference in closure / return handle / freeze as `const` | **Rejected** | Active value references cannot escape the dynamic call extent. |
| Either `let` or `var` | Take `self.ref` or dereference `self.*` | **Rejected** | `comptime` has no source-language pointer types or pointer operators. |

### Compile-Time-Only Values, Containers, `Type`, and `BitVec` Writeback

The pointer-free value and value-reference model extends uniformly across every compile-time domain:

1. **Arbitrary-precision `Integer` and exact `Float`:**
   Compile-time-only arbitrary-precision `Integer` and exact decimal `Float` values can be read and updated in `comptime` local slots and struct fields without declaring runtime `Copy` merely because the interpreter represents them with bignum storage:

   ```flurry
   struct Counter {
       value: Integer,
   }

   impl Counter {
       comptime fn increment(self) {
           self.value = self.value + 1;
       }
   }

   comptime fn count() -> Integer {
       var counter = Counter { value: 1000000000000000000000000000000000000000000 };
       counter.increment();
       counter.value
   }
   ```

   Bignum copies and arithmetic continue to consume execution budget. Neither `Integer`, exact `Float`, nor active value references may escape into runtime storage or materialized runtime constants.

2. **Built-in `meta.List<T>`:**
   `meta.List<T>` follows the same pointer-free value and value-reference semantics without requiring runtime `Copy`:
   - Reading a list by value yields an independent list snapshot. Replacing the original slot or mutating the caller's list through a `self` method (such as `append`) does **not** alter any snapshot that was previously read out.
   - This applies uniformly to `meta.List<Type>` and nested lists.
   - Reads, writes, and validation checks consume invocation budget. If pre-write validation fails, the original slot remains unchanged. None of these rules grant runtime copyability.

3. **Aggregates containing `Type` fields:**
   Structs and tuples containing `Type` fields (for example, `struct Schema { word: Type }`) can be read and updated in `comptime` either by value or through `self` value references while preserving each field's exact `Type` identity (including opaque normal-form heads). A `Type` value read out earlier is unaffected by subsequent writes to the struct field. This neither grants `Type` automatic runtime `Copy` nor permits `Type` or aggregates containing `Type` fields to enter runtime storage.

4. **Generic `comptime` functions and methods:**
   Generic `comptime` functions and methods validate structural, purity, and budget contracts on concrete types during post-instantiation invocation. A generic type parameter cannot smuggle pointer types (`*T`) or dereferences (`p.*`) into `comptime` execution.

5. **`BitVec` slice writeback in `comptime`:**
   Slice writeback on `BitVec` values stored in `var` bindings, struct fields, or `self` value references is supported during `comptime` execution:
   - Evaluation fixes the target slot first.
   - Selection bounds and the right-hand side are evaluated in source order.
   - Unselected bits are preserved when the write commits; an empty range still evaluates the right-hand side.
   - Width, range bounds, and representation validity remain checked. An early `return` during range or right-hand-side evaluation skips subsequent right-hand-side work and commits no write.

```flurry
struct Flags {
    bits: BitVec<8>,
}

impl Flags {
    comptime fn set_low_nibble(self, nibble: BitVec<4>) {
        self.bits[0..4] = nibble;
    }
}

comptime fn build_flags() -> BitVec<8> {
    var flags = Flags { bits: 0b1010_0000'bitvec };
    flags.set_low_nibble(0b0101'bitvec);
    -- Upper nibble 1010 is preserved; lower nibble becomes 0101.
    flags.bits
}
```

### Snapshot Independence for `meta.List<T>` and `Type`-Bearing Structs

Because `comptime` uses value semantics on reads and value-reference semantics only on active `self` receivers, earlier snapshots remain insulated from subsequent in-place mutations:

```flurry
struct Schema {
    word: Type,
}

impl Schema {
    comptime fn set_word(self, next: Type) {
        self.word = next;
    }
}

comptime fn snapshot_isolation() -> bool {
    var schema = Schema { word: u32 };
    let original_word = schema.word;
    schema.set_word(u64);
    -- `original_word` stays `u32`, while `schema.word` is now `u64`.
    original_word == u32 and schema.word == u64
}
```

The identical isolation rule governs `meta.List<T>` and nested lists: reading `let prev = list;` copies an independent list value, so subsequent `list.append(item)` mutates `list` through its `self` value reference without modifying `prev`. If a write fails pre-write validation or exhausts budget, the target slot retains its pre-write value intact.

---

## Syntax Overview

This section summarizes the primary `comptime` surface forms. Non-terminals such as `expr`, `parameter`, `result`, `clauses`, `statement`, and `block` reuse the [Global Grammar](../grammar/syntax).

```text
comptime_function  -> pure? comptime fn id(parameter*) (-> result)? clauses? block
comptime_parameter -> comptime parameter
comptime_block     -> comptime { (definition | statement)* }
inline_if          -> inline if expr block (else block)?
defer_expr         -> defer expr
```

- Placing `comptime` before `fn`, a parameter, or a block constrains respectively the function's execution stage, the parameter's availability stage, and the stage of the block's computation.
- `defer expr` retains an expression whose concrete evaluation is deferred until required inputs arrive. Its placement and checking rules are specified in [Normalization and Instantiation](./normalization-and-instantiation.md).

---

## Checking Strength, Cross-Stage Flow, and Local `const` Semantics

### Operations and Checking Strength (`ordinary` vs. `loose`)

Flurry distinguishes two checking regimes:

- **`ordinary` context:** Requires specified operation legality checks to succeed during `normalization`. Checking relies on parameter constraints, active path propositions, and result contracts from preceding operations.
- **`loose` context:** Permits specified constraint checks to be deferred until `instantiation`, while still rejecting errors already detectable at definition time. `loose` does **not** waive final verification.

`comptime` functions and `comptime` blocks operate in `loose` context. Any `runtime` function defined *inside* a `comptime` function or `comptime` block reverts to `ordinary` context. Full rules appear in [Normalization and Instantiation](./normalization-and-instantiation.md).

### Cross-Stage Value Delivery

Within a runtime context, a subexpression that carries no runtime obligations and whose required inputs are statically known evaluates preferentially at `comptime`. When the resulting value actually enters runtime data flow, it obeys that type's cross-stage protocol:

- **`comptime` parameters** are erased from the runtime calling convention after instantiation.
- **Ordinary values crossing into runtime** use the `Splice` protocol, which may materialize static constants or retain a specialized runtime constructor call. See [Cross-Stage Value Passing](./quoting-and-splicing.md).
- **Typed code values** (`'(...)` and `~<...>`) follow [Contextual Modal Type Theory (CMTT)](../cmtt/index.md), where quoted expressions, patterns, and match arms carry explicit contexts and splicing contracts separately from ordinary value splicing.

### Local `const` Bindings in `runtime` and `comptime` Bodies

Local `const` declarations bridge compile-time calculation and local bindings with strict phase isolation:

1. **Runtime-body local `const`:**
   Inside a `runtime` function body, local `const` supports compile-time-evaluated scalars, `Type` values, tuples, and nominal aggregates, including irrefutable destructuring bindings. Subsequent uses consume the completed compile-time data with no residual runtime initializer. A `const` initializer cannot read runtime parameters, read runtime local state, or call runtime functions.

   ```flurry
   pure comptime fn invert(value: bool) -> bool {
       const result = not value;
       result
   }

   fn configured() -> bool {
       const Flag = bool;
       const (enabled, disabled): Tuple<Flag, Flag> = (invert(false), invert(true));
       const code = '(enabled and not disabled);
       ~<code>
   }
   ```

2. **`comptime`-function data `const`:**
   Inside a `comptime` function, a data `const` establishes its binding per invocation from that invocation's concrete inputs; definition checking does not require knowing call-site arguments in advance.
3. **`Type` constants and normal-form opacity:**
   A `Type` constant inside a runtime function may retain the enclosing function's generic type parameters. Normal-form heads remain opaque: creating a local alias never makes `Identity<T>` equal to `T`. Quoted code values follow their own code-value path and compose cleanly with ordinary data and type aliases.

### Structural `Type` Evidence Observation in `comptime` `let` Bindings

Inside `comptime` functions, immutable ordinary `let` bindings can preserve statically checked `Type` structural evidence for subsequent type annotations without changing evaluation semantics:

```flurry
comptime fn local_type() -> bool {
    let (T, enabled) = (bool, true);
    let Alias = T;
    let result: Alias = enabled;
    result
}
```

Key boundaries of structural `Type` observation:

| Construct | Preserved Structural Evidence | Preserved Execution Semantics |
|---|---|---|
| Tuples and records | Observation penetrates known tuple/record layouts field-by-field; one unevaluated field does not erase known `Type` fields elsewhere in the same aggregate. | Ordinary bindings retain their storage, initializers, and reads; observation never turns them into specialization inputs or calls initializer functions early. |
| Read-only alias chains and shadowing | Read-only alias chains propagate evidence; inner block shadowing follows standard lexical scoping. | Mutable (`var`) `Type` bindings provide **no** fixed type evidence; ordinary `let` in runtime code does not acquire `comptime` stage. Normal-form heads stay opaque. |
| Unknown-condition `if` and `match` | Branches contribute their **common** structural evidence field-by-field; differing `Type` values or mismatched aggregate shapes are not conflated. Known conditions use the selected branch's evidence. | Observation never evaluates conditions, guards, or branch functions, and never alters invocation order or call counts. |
| Local `do { ... }` blocks | Immutable declarations, destructuring, and aliases inside a block deliver checked `Type` evidence with the block's result after block temporaries leave scope (carrying no VM storage). | Nested blocks and branches keep same-named bindings independent; assignments, control transfers, and unknown `Type`-returning calls are not treated as static evaluation steps. |
| Immutable `meta.List<T>` indexing | When the list has full `meta.List<T>` identity (never conflated with tuples) and the index is statically known and in bounds, the selected element's `Type` and nested fields/lists remain usable in annotations. | Evaluation still runs in source order, including unselected elements' initializers and failures. Unknown, mutable, negative, or out-of-bounds indices produce no fixed evidence and never invent fallback elements or unfold normal-form heads. |
| Branch-merged `meta.List<T>` | Branches returning lists of the same list type preserve element-wise common evidence across their shared prefix (e.g., `[bool, u8]` merged with `[bool, u16]` retains `bool` at index `0` and leaves index `1` unconstrained). | Differing lengths retain only the common prefix's evidence without truncating the actual list or equating prefix length with runtime/comptime list length. |

Examples illustrating branch-merged evidence, block delivery, and list indexing:

```flurry
comptime fn select_flag(flag: bool) -> bool {
    let (T, value) = if flag { (bool, true) } else { (bool, false) };
    let result: T = value;
    result
}

comptime fn observed_flag(flag: bool) -> bool {
    flag
}

comptime fn block_local_type() -> bool {
    let (T, flag) = do {
        let descriptor = (bool, observed_flag(true));
        descriptor
    };
    let result: T = flag;
    result
}

comptime fn indexed_type() -> bool {
    let types: meta.List<Type> = [bool, u8];
    let T = types[0];
    let value: T = true;
    value
}
```

In `block_local_type`, `observed_flag(true)` still executes exactly once per invocation; observation inspects structure without invoking it. Notice also that structural observation is strictly bounded: it does **not** substitute for arbitrary invocation-computed dynamic `Type` values in local annotations.

#### Branch-Merged `meta.List<Type>` Prefix Evidence and Rejected Cases

When two branches of a conditional return `meta.List<Type>` values of the same list type, structural observation merges element evidence across their common prefix:

```flurry
comptime fn merge_list_prefix(flag: bool) -> bool {
    let types: meta.List<Type> = if flag {
        [bool, u8]
    } else {
        [bool, u16, u32]
    };
    -- Index 0 is `bool` in both branches, so `T0` carries fixed evidence `bool`.
    let T0 = types[0];
    let ok: T0 = true;
    ok
}
```

Here index `0` is `bool` on both branches, so `T0` is valid in the annotation `let ok: T0 = true`. Index `1` disagrees (`u8` vs. `u16`), and index `2` exists only on one branch; neither index provides fixed `Type` evidence, yet the actual list returned by the `else` branch retains all three elements (prefix merging never truncates the runtime/comptime list value).

By contrast, the following patterns yield **no** fixed `Type` evidence:

```flurry
-- Rejected: mutable `var` Type binding provides no fixed structural evidence.
-- comptime fn bad_mutable_type() -> bool {
--     var T = bool;
--     let x: T = true;
--     x
-- }

-- Rejected: negative, variable, or out-of-bounds index yields no fixed evidence.
-- comptime fn bad_dynamic_index(idx: usize) -> bool {
--     let types: meta.List<Type> = [bool, bool];
--     let T = types[idx];
--     let x: T = true;
--     x
-- }
```

### Functions, Closures, Pattern Selection, and Type Member Projection in Local `const`

Local `const` bindings support rich compile-time values with precise snapshot and selection rules:

1. **Function identities and closure snapshots:**
   - A local `const` may store runtime function declaration identities, concrete generic function instances, and tuples/records containing function values. Storing a function identity does not invoke the function.
   - Closures constructed inside a `const` initializer remain `comptime` closures: subsequent `const` computations may call them, but runtime code cannot call a `comptime` closure directly.
   - Captured closure environments are reconstructed with their current field values, including mutations performed by earlier calls during initialization.
   - Shared references to the same closure within a constant object graph (including nested shared references) remain shared inside a single materialization snapshot; separately constructed by-value closures maintain independent environments.
   - Each constant materialization allocates fresh internal local identities and an independent environment snapshot, preventing cross-snapshot state leakage.
   - Capturing external live pointers or cyclic closure object graphs is rejected.

   ```flurry
   fn invert_runtime(value: bool) -> bool {
       not value
   }

   fn selected_callback() -> bool {
       const action = invert_runtime;
       action(false)
   }

   fn computed_with_closure() -> bool {
       const action = do {
           let enabled = true;
           |value: bool| enabled and value
       };
       const result = action(true);
       result
   }

   fn toggled_twice() -> bool {
       const actions = do {
           var flag = false;
           let toggle = || {
               flag = not flag;
               flag
           };
           (toggle, toggle)
       };
       const result = do {
           let (first, second) = actions;
           first() and not second()
       };
       result
   }
   ```

   In `toggled_twice`, `first` and `second` share one closure environment inside the `actions` snapshot, so `first()` yields `true` and `second()` yields `false`, making `result` equal `true`. Two separately written lambdas that each capture `flag` by value would not share `flag`'s storage.

2. **Refutable `const` pattern selection with `else`:**
   Data `const` declarations in runtime bodies support compile-time pattern matching and guards with a diverging runtime `else` fallback (quoted-code `const` bindings still require unconditional bindings):

   ```flurry
   comptime fn enabled(flag: bool) -> bool {
       flag
   }

   fn configured(comptime flag: bool) -> bool {
       const found if enabled(found) = flag else { return false; }
       found
   }
   ```

   - The initializer, in-pattern computations, and guard execute at compile time.
   - If the pattern fails, the guard does not run. Only when both pattern and guard succeed are bindings exported, together with any legal closure-environment updates made by the guard.
   - Compile-time selection cannot read runtime parameters or invoke runtime functions.
   - The `else` block executes at its original runtime control-flow position, cannot access bindings from the failed declaration, and must diverge (`NoReturn`). `return`, `break`, and `continue` preserve their original targets and scope cleanup.
   - Even when an instance matches successfully, the `else` block is still type-checked and scope-checked.
   - Runtime functions with ordinary `comptime` parameters undergo definition checking first, followed by per-instance selection. Definition checking preserves `Type` evidence already present in the initializer structure (including `Type` fields inside tuples/records) so exported bindings remain usable in subsequent annotations, without unfolding normal-form heads or treating unknown type equalities as `false`.

3. **Normal-form head destructuring in `const`:**
   A known normal-form type may be destructured directly to extract its explicit inputs; earlier type parameters establish the domain for subsequent value parameters, and extracted type bindings are immediately usable in annotations:

   ```flurry
   pure comptime fn Descriptor<T, value: T> -> Type {
       T
   }

   fn configured_from_description(comptime flag: bool) -> bool {
       const Descriptor<T, value> = Descriptor<bool, true> else { return false; }
       let checked: T = value;
       checked and flag
   }
   ```

   Destructuring matches the head identity `Descriptor` and its explicit arguments without executing `Descriptor`'s body. Nested normal-form and `Tuple` type patterns propagate candidate evidence identically; a different head or unknown structure does not provide that evidence. This does not fabricate dependent pattern deduction for arbitrary unknown `Type` scrutinees.

4. **Type-member projection through `Type` constants:**
   Ordinary `Type` constants preserve definition-site evidence and act as valid receivers for nominal container type members (such as `typealias`):

   ```flurry
   struct Settings where T {
       pub typealias Value = T;
   }

   fn configured_from_alias(comptime flag: bool) -> bool {
       const Container = Settings<bool>;
       const T = Container.Value;
       let value: T = flag;
       value
   }
   ```

   Member access obeys visibility rules at the use site, and ordinary data field access does not change meaning merely because a type member shares a field's name. When a container's value arguments await invocation, definition checking retains the checked constructor and its outer staged inputs for member selection; this does not turn an incomplete construction into a finalized `Type`, nor does it lift runtime parameters into `comptime`.

### Summary of Local `const` Capabilities and Boundaries

| Feature Inside Local `const` | Supported? | Key Boundary / Constraint |
|---|---|---|
| Scalars, `Type`, tuples, nominal aggregates | Yes | Initializer cannot read runtime parameters/locals or call runtime functions. |
| Irrefutable destructuring (`const (a, b) = ...`) | Yes | Materializes completed data; leaves no runtime initializer. |
| Refutable pattern + guard + diverging `else` | Yes (data `const`) | Pattern/guard run at `comptime`; `else` runs at runtime, must diverge (`NoReturn`), still type-checked when matched. Quoted-code `const` requires unconditional binding. |
| Normal-form head destructuring (`const Head<T, v> = ...`) | Yes | Matches head identity and explicit args without invoking `Head`'s body. |
| Runtime function identity / concrete generic instance | Yes | Storing the identity does not call the function; runtime body may call the bound function. |
| `comptime` closure constructed in `const` | Yes (for `comptime` use) | Callable by subsequent `const` expressions; **cannot** be called directly at runtime; cyclic graphs and live pointers rejected. |
| Type-member projection (`const T = Container.Value`) | Yes | Respects use-site visibility; never collides with ordinary data fields. |

---

## Architecture Map: How `comptime` Interacts with Sibling Subsystems

Flurry avoids overlapping ad-hoc metaprogramming hacks by giving each layer a sharp responsibility:

| Subsystem | Stage | Input / Output | Primary Responsibility |
|---|---|---|---|
| **Template Macros** ([`template-macro.md`](../macro/template-macro.md)) | Pre-parse lexical | Raw tokens -> raw tokens | File-local token substitution (`define`, `$macro`). |
| **Construction Macros** ([`construction-macro.md`](../macro/construction-macro.md)) | Frontend parse-time (`comptime` handler) | AST / PEG / `TokenBuffer` / raw `str` -> `TokenBuffer` | Structured syntax extension and embedded DSLs (`@define_macro1/2`, `^macro3/4`). |
| **Semantic `comptime`** (this section) | Elaboration & `ComptimeVm` | Typed values, `Type`, `meta.List<T>`, `meta.Object` | Type-level computation, attributes, trait phases, `inline` control flow, PTC. |
| **CMTT** ([`cmtt/index.md`](../cmtt/index.md)) | Staged typed code (`comptime` values describing `runtime` code) | Contextual `<Γ \|- T>` code, patterns, arms | Hygienic, context-checked code quotation (`'(...)`) and splicing (`~<...>`). |
| **`Splice` Protocol** ([`quoting-and-splicing.md`](./quoting-and-splicing.md)) | `comptime` input -> `runtime` method | Comptime value `Self` -> `RuntimeTarget` | Explicit, safe value conversion crossing into target executable data flow. |

---

## Generic Floating-Point Literal Formation Stage

A generic function may use propositional type constraints to declare the target floating-point domain of a decimal literal. The exact same literal can form an exact compile-time `Float` or round directly into a machine floating-point width:

```flurry
comptime fn decimal() -> T
where T, requires T == Float or T == f32 or T == f64
{
    1.0000000596046447753906250000000001
}

fn run() -> bool {
    const exact = decimal<Float>();
    const rounded = decimal<f32>();
    const precise = exact == 1.0000000596046447753906250000000001;
    precise and rounded'bitvec == 1065353217
}
```

Normative formation rules:

1. **Exact decimal preservation:** The compiler preserves the exact decimal digits and sign until the concrete type argument `T` is resolved.
2. **Single-step rounding:** Forming `f32` rounds directly from the exact decimal representation without routing through `f64`, eliminating double-rounding artifacts. The sign of negative zero (`-0.0`) is preserved.
3. **Required domain proof:** Constraints must prove that `T` belongs exclusively to allowed floating-point domains. An unconstrained `T`, a union domain containing non-floating types such as `bool`, or an opaque normal-form head whose body happens to return `f32` is insufficient to accept a floating-point literal.
4. **Stage and range independence:** Exact `Float` remains `comptime`-only and cannot be stored as the result of an ordinary runtime function. Range/overflow checking runs independently per machine instantiation: overflowing in `decimal<f32>()` does not invalidate a legal `decimal<f64>()` instantiation of the same generic function.

```flurry
-- Rejected: unconstrained `T` does not prove a valid floating-point target domain.
-- comptime fn bad_unconstrained() -> T where T {
--     1.25
-- }

-- Rejected: union containing `bool` is not an exclusively floating-point domain.
-- comptime fn bad_mixed() -> T
-- where T, requires T == f32 or T == bool
-- {
--     1.25
-- }

-- Rejected: opaque normal-form head does not expose `f32` representation.
-- pure comptime fn OpaqueF32<> -> Type { f32 }
-- comptime fn bad_opaque() -> OpaqueF32<> {
--     1.25
-- }
```

---

## Reading Guide Across the `comptime` Specification

| Order | Chapter | Primary Questions Answered |
|---|---|---|
| 1 | [Normalization and Instantiation](./normalization-and-instantiation.md) | What can be checked before inputs are known? How do `ordinary`/`loose`, `defer`, and PTC cooperate? |
| 2 | [Comptime Functions, Purity, and Normal Forms](./purity-and-normal-form.md) | How are `comptime` functions written? What does `pure` promise? Why do normal-form heads stay opaque? |
| 3 | [Comptime Blocks and Inline Control Flow](./inlining-comptime-code.md) | How are branches selected and loops unrolled at compile time while retaining runtime bodies? |
| 4 | [Cross-Stage Value Passing](./quoting-and-splicing.md) | How do `comptime` values cross into runtime via `Splice`, and where do `quote` and `lift` stop? |
| 5 | [Comptime and Runtime Phases of Traits](./the-comptime-phases-of-traits.md) | How do `^attrs.comptime_phase`, `pure comptime trait`, and shared coherence dispatch across phases? |
| 6 | [Case Study: Statically Shaped Tensor Addition](./static-shaped-tensors.md) | How do shapes, PTC predicates, broadcasting contracts, and runtime element arithmetic compose? |

Related specifications:

- [Attribute System](./attribute.md) uses compile-time expressions evaluating to `meta.Object` to attach structured metadata.
- [Official Attribute Key Registry](./official-attribute-keys.md) standardizes all `__flurry_*` keys and their `attrs` wrappers.
- [Contextual Modal Type Theory (CMTT)](../cmtt/index.md) defines typed code quotation (`'(...)`), contextual splicing (`~<...>`), and quoted patterns/arms.
- [Compilation Pipeline](../compilation/phases.md) specifies the compiler's end-to-end phase inputs and outputs.

---

## Common Examples

### Compile-Time Arithmetic Mixed with Runtime Output

```flurry
pure comptime fn square(value: Integer) -> Integer {
    value * value
}

fn print_values() {
    println("{}", 1 + 23);
    println("{}", square(12));
}
```

In `print_values`, `1 + 23` evaluates at compile time to `24` and `square(12)` evaluates at compile time to `144`. Both `println` calls execute at runtime.

### Compile-Time Branch Selection over Runtime Values

```flurry
fn select_value(comptime first: bool, left: i32, right: i32) -> i32 {
    inline if first {
        left
    } else {
        right
    }
}
```

The `comptime` parameter `first` determines which branch survives into the instantiated runtime function; `left` and `right` remain runtime parameters and are never read during compile-time selection.

### Combining `comptime` Parameters, Local `const`, and Type Reflection

```flurry
pure comptime fn pick_word(comptime wide: bool) -> Type {
    if wide { u64 } else { u32 }
}

fn zero_word(comptime wide: bool) -> defer pick_word(wide) {
    inline if wide {
        0u64
    } else {
        0u32
    }
}

test word_sizes {
    let narrow: u32 = zero_word(false);
    let wide: u64 = zero_word(true);
    let ok = narrow == 0u32 and wide == 0u64;
}
```

In `zero_word`, `wide` controls both the deferred return type `defer pick_word(wide)` and the `inline if` branch selection. Instantiating `zero_word(false)` erases `wide` and emits a zero-argument runtime function returning `u32`; instantiating `zero_word(true)` emits a distinct instance returning `u64`. Both instances retain distinct keys in verification views even though `wide` vanishes from the runtime ABI.

### Three-Axis Expression Tracking Example

Consider how the compiler tracks the three orthogonal axes (**Execution Stage**, **Checking State**, **Evaluation State**) inside a single generic runtime function:

```flurry
fn scale_if(comptime enabled: bool, factor: i32, x: i32) -> i32 {
    const BIAS = 10;
    inline if enabled {
        x * factor + BIAS
    } else {
        x
    }
}
```

| Subexpression | Execution Stage | State After `normalization` | State After `instantiation(enabled = true)` |
|---|---|---|---|
| `const BIAS = 10` | `comptime` | Checked, Evaluated (`10`) | Materialized constant `10` |
| `enabled` | `comptime` | Checked (`bool`), WaitingForInput | Evaluated (`true`) |
| `inline if enabled { ... }` | Branch decision: `comptime`; bodies: `runtime` | Both branches checked (`i32`), decision WaitingForInput | `then` branch selected; `else` omitted |
| `x * factor + BIAS` | `runtime` | Checked (`i32`), runtime residual | Lowered into runtime IIR |

This three-axis separation ensures that waiting on `enabled` never turns `enabled` into a runtime value, and checking `else` during normalization never executes `else` at runtime.

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | `const fn` may evaluate in constant contexts or be called as an ordinary runtime function; Flurry's `comptime fn` belongs to a distinct execution stage separated from runtime functions. ([Rust Reference](https://doc.rust-lang.org/reference/const_eval.html#const-functions)) |
| Zig | `comptime` parameters similarly require compile-time values at call sites; Flurry additionally requires `ordinary` definitions to satisfy operation-contract checks at definition time rather than deferring all checking to instantiation. ([Zig Reference](https://ziglang.org/documentation/master/#Compile-Time-Parameters)) |
| C11 | Provides constant expressions, preprocessor macros, and external generators rather than first-class typed compile-time functions. ([C11 Draft §6.6, §6.10](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| C++ | `constexpr` functions can participate in either compile-time or runtime evaluation; Flurry's `comptime` functions execute exclusively in the `comptime` stage. ([C++ Working Draft](https://eel.is/c++draft/dcl.constexpr)) |

---

## Runtime Implementation Guidelines

Generated target code must uphold the following runtime boundary contract:

1. **Erased `comptime` parameters:** Runtime function entry points receive only the instance's runtime parameters, never erased `comptime` parameters.
2. **Residual runtime operations:** Compiled instances execute the control flow, calls, and data operations that remain after compile-time selection and specialization.
3. **Value-crossing semantics:** When an ordinary compile-time value crosses into runtime data flow, the runtime executes either the instantiated `Splice` method or a semantics-preserving optimization thereof.

### Runtime Invariants

- The runtime never performs ad-hoc "re-inference" of compile-time types.
- If any required compile-time check fails, no executable instance depending on that failed check may be delivered.
- Runtime cost is determined by the residual operations kept in the instance; the mere presence of `comptime` syntax in source code never implies zero runtime cost.
- **Instance identity during verification:** When verifying a runtime instance, the residual function body and its full instance key must be retrieved together. Ordinary `comptime` inputs may vanish from the residual runtime signature, yet they remain part of instance identity and must not be re-substituted as clause arguments of the original template. Cleanup verification views, memory summaries, and callback result analyses all index residual bodies by `(declaration, full_instance_args)`. Erasing a parameter never merges distinct instance identities and never unfolds normal-form type heads.

For example, instantiating `select_value(true, a, b)` and `select_value(false, a, b)` produces two runtime functions sharing the same erased ABI signature `(i32, i32) -> i32`, yet they remain completely distinct entries in every verification view:

| Verification Index Key | Erased Runtime Signature | Residual Body |
|---|---|---|
| `(select_value, [first = true])` | `(i32, i32) -> i32` | returns `left` |
| `(select_value, [first = false])` | `(i32, i32) -> i32` | returns `right` |

Indexing by erased runtime signature alone would collide the two bodies and corrupt cleanup, memory-summary, and purity verification. Keeping the full `(declaration, full_instance_args)` key guarantees exact per-instance verification without re-feeding erased `comptime` inputs into template clause slots.

---

## Compiler Implementation Guidelines

The compiler must track three orthogonal properties for every expression rather than collapsing them into a single flag:

1. **Execution stage:** Does the expression belong to `comptime` or `runtime`?
2. **Checking state:** Have all required legality checks for the current context (`ordinary` or `loose`) succeeded?
3. **Evaluation state:** Has a concrete compile-time value been produced, or is it still pending input?

### High-Level Pipeline

1. Classify stage and `ordinary`/`loose` checking strength from syntactic declaration structure and enclosing context.
2. Check operations against currently available contracts; evaluate ready `comptime` subexpressions whose control dependencies permit execution.
3. Retain residual computations waiting on unknown inputs alongside the result contracts available to downstream checkers.
4. During instantiation, supply concrete inputs, drive remaining evaluations and checks to completion, and emit either the finalized runtime instance or the compile-time value.

Checking completion does not imply evaluation completion, and an unknown concrete value does not force all downstream checks to block. Detailed query scheduling, freezing, and error attribution algorithms are specified in [Normalization and Instantiation](./normalization-and-instantiation.md#compiler-implementation-guidelines).

### Compiler Verification Checklist for `comptime` Boundaries

Before emitting a finalized runtime instance or materialized `const`, compiler passes enforce five end-to-end invariants:

1. **Zero pointer leakage:** No `*T`, `*self`, `.ref`, or `.*` survived into `ComptimeVm` bytecode or `comptime` HIR.
2. **Zero active-reference escape:** No live `ComptimeSlots` value reference escaped into a frozen constant, closure snapshot, normal-form argument, or runtime path.
3. **Zero comptime-only type escape:** No `Type`, `Integer`, exact `Float`, or `meta.Object` entered a runtime ABI parameter, return value, or runtime storage slot without an authorized `Splice` conversion.
4. **Opaque normal-form preservation:** No alias resolution, pattern check, or specialization key unfolded a normal-form head's body.
5. **Full-key verification indexing:** Cleanup, memory-summary, and purity verifiers retrieve residual bodies by `(declaration, full_instance_args)` rather than erased runtime signatures.
