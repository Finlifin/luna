# Official Attribute Key Registry

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/official-attribute-keys.md)

## Overview

Flurry's attribute system allows any `comptime` expression evaluating to `meta.Object` to attach metadata to declarations, fields, parameters, statements, and modules (see [Attribute System](./attribute.md)). To prevent namespace collisions between compiler-recognized attributes and user-defined metadata—and to ensure every official attribute exposes a type-checked, refactorable API—Flurry centralizes all official internal keys in this registry and routes every user-facing entry point through the built-in `attrs` package.

---

## Normative Governance Rules

1. **Uniform `__flurry_` prefix:** Every official reserved attribute key recognized or consumed by compiler phases, built-in packages, or the official macro system **must begin with `__flurry_`**. Introducing any unprefixed official key (such as bare `packed`, `abi`, or `flurry_macro_kind`) is strictly forbidden.
2. **No bare keys or `.id expr` configuration for official attributes; always wrap in `attrs`:**
   - Definition-body `configuration` syntax (`.id expr`, such as legacy `.packed true`) uses bare unprefixed key syntax. Consequently, official attributes **must never** be written with `.id expr` configuration syntax or bare `^{ __flurry_...: ... }` / `^{ key: value }` objects.
   - Every official attribute must be exposed as a public constant or `pure comptime fn` constructor in the `attrs` package—for example `^attrs.abi(.c)`, `^attrs.packed.byte`, `^attrs.packed.bit`, `^attrs.effects.direct_passing`, `^attrs.metadata(...)`, or `^attrs.stable_since(...)`. This guarantees static type checking of attribute arguments and prevents ecosystem code from coupling to raw internal key spellings.
   - **Exclusivity of `__flurry_*`:** Only internal implementation modules inside `library/attrs/` and their corresponding compiler attribute consumers may reference `__flurry_*` internal key names directly.
3. **Open namespace for user-defined metadata:** Outside the reserved `__flurry_*` prefix, the attribute system remains completely open to user-defined domain metadata. Users may attach arbitrary non-`__flurry_*` top-level keys directly via `^{ ... }` or internal `.id expr` configuration, merged by top-level key. `^attrs.metadata({ ... })` is provided purely as an optional helper wrapper and is **not** required for user metadata.

### Creation and composition

A versioned registry pairs each public reserved key with one stable builtin ID and payload contract. Only controlled bindings can create official entries. Reject reserved writes through literals, configuration, dynamic keys, named argument collection, record conversion, generation and Object edits, including `set` and `replaced`. Reading the key grants no write access. Copying, slicing, concatenating, removing and forwarding whole entries preserves surviving values. Supply a replacement through the constructor and recheck the destination. Locations stay out of value identity. Exclusive declaration bindings never appear in reflected Objects.

Check every occurrence before combining them. An official scalar or marker may occur once per target, even through aliases. Diagnose duplicates at both sites. Metadata follows the ordinary local override rule. Target features accumulate with implication and conflict checks. Append rules, passes and schedules in definition scope and source order, preserving duplicates. For example, prefixes A then B schedule A then B while reflection of their shared key retains A.

Only declared policies inherit along package, enclosing modules and definition. A child replaces projection, profile, joint scheduling, multiversion and placement options individually. Frame limits can stay equal or tighten. Apply module defaults only to eligible descendants. Imports, calls, mounts and generic use sites do not transfer policy. Reject unsupported capabilities explicitly. Verify artifact obligations, including actual frame size and the absence of automatic entry and exit code for naked functions.

---

## Centralized Registry of Official Attribute Keys

> **Registration invariant:** Before introducing any new official attribute key in the compiler or built-in packages, it **must** be registered in the table below and exposed through a public wrapper in `library/attrs/`.

### Versioning and API Lifecycle

| Canonical Internal Key | Public `attrs` Wrapper | Value Domain | Consumer & Semantics |
|---|---|---|---|
| `__flurry_stable` | `attrs.version.stable()` / `attrs.stable()` (`attrs.prelude`) | `bool` | Marks a declaration as API-stable. |
| `__flurry_stable_since` | `attrs.version.stable(.since = v)`, `attrs.version.stable_since(v)` (`attrs.prelude`) | `str` | Canonical version anchor for ABI `type_id` stability ([`type_id.md`](../type/type_id.md)). |
| `__flurry_experimental` | `attrs.version.experimental` / `attrs.experimental` (`attrs.prelude`) | `bool` | Marks an experimental API or protocol surface. |
| `__flurry_deprecated` / `__flurry_deprecated_reason` / `__flurry_deprecated_since` | `attrs.version.deprecated(.reason = ..., .since = ...)` (`attrs.prelude`) | `bool` / `?str` | Marks a deprecated API with optional migration reason and originating version. |

### Layout, Representation, and Memory Access

| Canonical Internal Key | Public `attrs` Wrapper | Value Domain | Consumer & Semantics |
|---|---|---|---|
| `__flurry_enum_base_type` | `attrs.layout.base_type(T)` | `Type` | Underlying representation base type for pattern / discrete-tag enums (`configuration` remains reserved for user keys). |
| `__flurry_enum_width` | `attrs.layout.width(bits: usize)` | `usize` | Explicit total bit width of a fixed-width pattern enum. |
| `__flurry_enum_discrete_tag` | `attrs.layout.discrete_tag` | `bool` | Declares that enum discrimination is carried by bit/constant patterns with no separate tag field. |
| `__flurry_enum_dst` | `attrs.layout.dst` | `bool` | Declares a dynamically sized pattern enum (DST) spanning elements. |
| `__flurry_packed_mode` | `attrs.packed.byte`, `attrs.packed.bit` (also exported as `attrs.layout.{byte, bit}`) | `Symbol` (`.byte` \| `.bit`) | Packed struct layout: `.byte` sets `align = 1` for arbitrary runtime fields (forbids taking aligned field pointers, `E2211`); `.bit` packs POD bitfields directly onto `BitVec<W>` (warns when `W > 256`). |
| `__flurry_align` | `attrs.layout.align(bytes: usize)` | `usize` (power of 2, `<= 2^29`) | Specifies minimum byte alignment for a `struct`, `enum`, `newtype`, or struct field. Mutually exclusive with packed layout; never written via `.id expr` configuration. |
| `__flurry_volatile` | `attrs.mem.volatile`, `attrs.volatile` | `bool` | Volatile memory / MMIO access control (`struct`/`newtype`/field-level `load volatile`/`store volatile` and purity downgrade to `P0`; forbids safe projection escaping plain `*T`—see DR-0015 below). |

### Traits, Effects, ABI, Purity, and Derivation

| Canonical Internal Key | Public `attrs` Wrapper | Value Domain | Consumer & Semantics |
|---|---|---|---|
| `__flurry_value_receiver` | `attrs.purity.value_receiver` | `bool` | Treat the direct contents of `*self` on a runtime trait’s `pure fn` as a read-only value input. Implementations inherit this obligation. Callers account for the read. Following stored pointers requires separate evidence. |
| `__flurry_direct_passing` | `attrs.effects.direct_passing` | `bool` | Checks zero-parameter non-`async` direct-passing effect contracts. |
| `__flurry_effect_strategy` | `attrs.effects.stack_strategy(mode: Symbol)` | `Symbol` (`.bounded_pool` \| `.guarded_pool` \| `.inline_frame`) | Declares stack allocation and inlining strategy for an effect or function. |
| `__flurry_abi` | `attrs.abi(name: Symbol)` | `Symbol` | Target-supported runtime function or function type convention, or `.c` struct or union representation. |
| `__flurry_purity` | `attrs.purity.{p0, p1, p2, p3, p4, p5}` | `Symbol` (`.p0` \| `.p1` \| `.p2` \| `.p3` \| `.p4` \| `.p5`) | Runtime function purity tier constraint (`P0`–`P5` compile-time purity, termination, and no-trap verification). |
| `__flurry_derivation_default` | `attrs.derivation.default` | `bool` | Marks the default trait derivation strategy. |
| `__flurry_metadata` | `attrs.metadata(data: Object)` (`attrs.prelude`) | `Object` | Optional helper wrapper for user-defined metadata. |

### Compilation Hints, Target Features, Pipeline Projection, and Codegen

| Canonical Internal Key | Public `attrs` Wrapper | Value Domain | Consumer & Semantics |
|---|---|---|---|
| `__flurry_inline_always` / `__flurry_inline_never` / `__flurry_cold` | `attrs.compilation.{inline_always, inline_never, cold}` | `bool` | Hints for forced hot-path inlining, prohibiting inlining, and isolating cold/slow paths. |
| `__flurry_target_feature` | `attrs.compilation.target_feature(features: str)` | `str` | Enables/disables target ISA features on a runtime function (call-site superset check, `inline_always` exclusion, and per-arch compile-time whitelist—see DR-0017 below). |
| `__flurry_pipeline` / `__flurry_intrinsic_enum` | `attrs.compilation.{pipeline, intrinsic_enum}` | `bool` | Marks a pipeline projection callback declaration or a target intrinsic enum. |
| `__flurry_pipeline_projection` | `attrs.compilation.project(protocol)` | Any registered `^attrs.compilation.pipeline` protocol/callback | Routes `fn`/`static`/`mod` to a target compilation domain and primary Pass DAG (mutually exclusive on same declaration: `E8301`; `package -> mod -> item` single-value override). |
| `__flurry_pipeline_with_rules` | `attrs.pipeline.with_rules(pkg)` | Rule-package identifier/descriptor `Object` | Attaches posterior superoptimization rule packages to the `FlowIR`/E-Graph stage (`package -> mod -> item` ordered append; folded into `augment_hash`). |
| `__flurry_pipeline_with_pass` | `attrs.pipeline.with_pass(anchor, pass)` | `Object { anchor: Symbol, pass: T }` | Injects a custom pass at a standard Typed Pass DAG anchor (`.after_iir`, `.before_inline`, `.after_inline`, `.before_egraph`, `.after_egraph`, `.before_isel`, `.post_ra`, `.before_emit`; ordered append). |
| `__flurry_pipeline_schedule` | `attrs.pipeline.schedule(cursor_fn)` | Exo 2 Cursor scheduling function | Attaches user-level RVSDG Cursor scheduling strategies to `fn`/`mod` (ordered append). |
| `__flurry_pipeline_profile` | `attrs.pipeline.profile(mode: Symbol)` | `Symbol` (`.debug` \| `.o1` \| `.release_safe` \| `.max_opt` \| `.release_small`) | Locally overrides the optimization profile (`package -> mod -> item` single-value override). |
| `__flurry_pipeline_joint_ra_sched` | `attrs.pipeline.joint_ra_sched(mode: Symbol)` | `Symbol` (`.auto` \| `.auto_select` \| `.spl_dp` \| `.bounded_unison` \| `.ssa_chordal`) | Selects the backend joint register-allocation and instruction-scheduling solver tier (single-value override). |
| `__flurry_pipeline_multiversion` | `attrs.pipeline.multiversion(targets: List<Symbol>)` | `List<Symbol>` | Forks a function `1 -> N` in the DAG across target ISA feature lists (e.g., `[.avx512, .avx2, .scalar]`) and synthesizes a CPUID dispatch shell. |
| `__flurry_pipeline_hydrate_group` | `attrs.pipeline.hydrate_group(group: Symbol)` | `Symbol` | Assigns a `fn`/`static`/`mod` atom to a `HydrationGraph` `Merge` group (single-value override). |
| `__flurry_pipeline_section` | `attrs.pipeline.section(name: str)` | `str` | Specifies the output object section name for `fn`/`static`/`mod` (e.g., `".rodata.hot"`; single-value override). |
| `__flurry_pipeline_align_section` | `attrs.pipeline.align_section(bytes: usize)` | `usize` (power of 2, `<= 2^29`) | Specifies minimum section byte alignment for `fn`/`static`/`mod` (single-value override). |
| `__flurry_codegen_max_frame` | `attrs.codegen.max_frame(bytes: usize)` | `usize` (non-zero byte upper bound) | Hard stack-frame upper bound in Push mode, verified by backend RA and monotonic `CertifiedBound` (`mod -> item` strictly intersects tighter bounds; relaxing reports `E8306`). |
| `__flurry_naked` | `attrs.codegen.naked` | `bool` | Declares a naked function with no compiler-generated prologue/epilogue (e.g., `flurry_rt._start`; requires `unsafe fn`). |

### Quoted Templates, Pattern Stability, and Construction Macros

| Canonical Internal Key | Public `attrs` Wrapper | Value Domain | Consumer & Semantics |
|---|---|---|---|
| `__flurry_quote_fn_template_for_match_arms` | `attrs.quote_fn_template.for_match_arms` | `bool` | Marks a bodyless `template quote fn` as a quoted match-arm template (`use expr` inside `match`). |
| `__flurry_quote_fn_template_allow_non_exhaustive_instance` | `attrs.quote_fn_template.allow_non_exhaustive_instance` | `bool` | Permits an individual `quote fn ... (case ...) use template` instance to be non-exhaustive (the final assembled `match` must still be exhaustive). |
| `__flurry_pattern_stable` | `attrs.pattern.stable` | `bool` | Certifies that a user `case` view is stably re-evaluatable/deduplicatable and eligible for `pattern_automata` decision-DAG synthesis. |
| `__flurry_macro_kind` / `__flurry_macro_variadic` / `__flurry_macro_grammar` | `attrs.macros.{ast, peg, macro3, macro4}` | `Symbol` / `bool` / `str` | Construction-macro kind, variadicity, and grammar metadata (legacy unprefixed or bare keys are forbidden). |

---

## Specialized Safety and Optimization Contracts

### `^attrs.mem.volatile` Field Projection and `P0` Purity Contract (DR-0015)

Flurry's pointer type `*T` intentionally does **not** carry a `volatile` qualifier. Without a projection boundary, forming a plain `*T` pointing into a volatile MMIO field would silently strip both volatile access semantics and `P0` impurity downgrading.

#### Normative Rules

1. **Prohibit safe projection escaping to plain `*T`:** In `safe` code, taking a bindable, passable, or returnable plain `*T` pointer from a `^attrs.mem.volatile` field—or from any field of a `^attrs.mem.volatile struct`—is forbidden (symmetric to `^attrs.packed.byte` prohibiting aligned field pointers under `E2211`).
2. **Permitted safe access paths:** `safe` code may read and write volatile fields exclusively through direct field access paths (such as `r.ctrl.*` and `r.ctrl.* = v`), where the compiler retains volatile provenance and emits `load volatile` / `store volatile`. Explicitly downgrading to a plain pointer requires an `unsafe` block.
3. **Passing MMIO registers across functions:** To pass a register reference across function boundaries safely without losing volatility:
   - Pass a pointer to the enclosing `^attrs.mem.volatile struct` (`*MmioStruct`), **or**
   - Declare a volatile newtype (`^attrs.mem.volatile newtype Reg32 = u32`) and pass `*Reg32`. Because the pointee type itself carries the `VOLATILE` attribute, independently compiled callees inherently emit `load volatile` / `store volatile`, downgrade purity to `P0`, and never emit `nosync`, `readonly`, or `memory(argmem: read)`.

```flurry
^attrs.mem.volatile
newtype Reg32 = u32;

^attrs.mem.volatile
struct UartRegs {
    ctrl: u32,
    status: Reg32,
}

fn poll_status(status: *Reg32) -> u32 {
    -- Valid: `*Reg32` preserves `VOLATILE` across separate compilation.
    status.*.as(u32)
}

fn enable_uart(regs: *UartRegs) -> u32 {
    -- Valid: direct field path write emits `store volatile`.
    regs.ctrl.* = 1u32;
    poll_status(regs.status)
}

-- Rejected in safe code: cannot escape plain `*u32` from volatile field `ctrl`.
-- fn bad_escape(regs: *UartRegs) -> *u32 {
--     regs.ctrl
-- }
```

### `^attrs.compilation.target_feature(...)` Safe Call and Inlining Contract (DR-0017 A + A2)

Hardware ISA extensions (such as `avx2`, `avx512f`, `neon`, `sve`) require matching CPU support at runtime; executing an unsupported instruction traps with `SIGILL`. Flurry enforces hardware capability soundness statically without forcing the entire body of a SIMD kernel to be `unsafe`:

1. **Safe function body with call-site superset check (A2):** A runtime function annotated with `^attrs.compilation.target_feature(...)` enabling features beyond the build target's baseline ISA may remain a `safe` `fn` (so memory safety inside its body remains compiler-checked). However, at **every call site**, the compiler verifies:
   $$\text{callee.features} \subseteq \text{caller.features} \cup \text{target.baseline\_features}$$
   Whenever this subset condition does not hold, the call **must** appear inside an `unsafe { ... }` block, making the caller explicitly accountable for runtime CPU feature detection (e.g., CPUID dispatch).
2. **No coercion to safe function pointers:** An ordinary safe function pointer `fn(...) -> ...` carries no ISA feature set. Coercing a function requiring non-baseline `target_feature`s into a safe function pointer in `safe` code is forbidden; callers must use `unsafe fn(...)` and discharge the hardware precondition at indirect call sites.
3. **Inlining restrictions:**
   - Declaring both `^attrs.compilation.inline_always` and a non-baseline `^attrs.compilation.target_feature(...)` on the same function is a compile error.
   - Backends must suppress inlining across a target-feature boundary whenever the caller does not statically possess every feature required by the callee, preventing LLVM or native passes from hoisting target-specific instructions above runtime feature checks.
4. **Compile-time per-architecture feature whitelist:** The compiler validates every feature name against the active build target architecture's official ISA feature whitelist at compile time. Unknown feature names or cross-architecture feature names (such as `avx2` on `aarch64`) are rejected immediately and never forwarded silently to LLVM.

```flurry
^attrs.compilation.target_feature("+avx2")
fn dot_avx2(a: u64, b: u64) -> u64 {
    a + b
}

^attrs.compilation.target_feature("+avx2,+fma")
fn caller_with_superset(a: u64, b: u64) -> u64 {
    -- Valid in safe code: {+avx2} ⊆ {+avx2, +fma} ∪ baseline.
    dot_avx2(a, b)
}

fn dispatch_dot(has_avx2: bool, a: u64, b: u64) -> u64 {
    if has_avx2 {
        -- Required: baseline caller lacks `+avx2`, so caller proves CPU support via `unsafe`.
        unsafe { dot_avx2(a, b) }
    } else {
        a + b
    }
}

-- Rejected: calling `+avx2` function from baseline safe code without `unsafe`.
-- fn bad_call(a: u64, b: u64) -> u64 {
--     dot_avx2(a, b)
-- }

-- Rejected: cannot combine `inline_always` with non-baseline `target_feature`.
-- ^attrs.compilation.inline_always
-- ^attrs.compilation.target_feature("+avx2")
-- fn bad_inline(a: u64) -> u64 { a }
```
