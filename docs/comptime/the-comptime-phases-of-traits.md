# Comptime and Runtime Phases of Traits

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/the-comptime-phases-of-traits.md)

## Overview

A single Flurry type often participates in both the runtime universe and the compile-time universe—for example, comparing values for equality at runtime and also serving as a query cache key at compile time, or exposing a pattern-matching view for both runtime data and compile-time `meta.List<T>`.

Flurry models this cleanly by separating two orthogonal properties:

1. **Trait phase membership (`runtime phase` vs. `comptime phase`):** Which phase of a trait a method or associated item belongs to, and therefore whether it is fulfilled by an ordinary `impl`/`derive` or by a `comptime impl`/`comptime derive`.
2. **Function execution stage (`fn` vs. `comptime fn`, and `comptime` parameters):** The stage in which an individual method executes and which stage its parameters occupy.

Ordinary traits partition their members across phases using the `^attrs.comptime_phase` attribute, while `pure comptime trait` defines a standalone nominal interface whose entire member set belongs exclusively to the `comptime` phase. Both strategies share Flurry's unified trait resolution, structural specificity ordering, and coherence rules.

---

## Syntax

Non-terminals for definitions, attributes, parameters, clauses, and associated items reuse the [Global Grammar](../grammar/syntax).

```text
trait_def      -> (pure comptime)? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
impl_trait_def -> comptime? impl expr for expr clauses? { (assoc_decl | definition | statement)* }
derive_def     -> comptime? derive expr for expr clauses?
attr_def       -> ^expr definition
function       -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id ( parameter* ) (-> result)? clauses? (block | (= expr))?
```

Key syntactic rules:

- Inside an ordinary `trait`, members belong to the **runtime phase** by default. Annotating a method or associated item with `^attrs.comptime_phase` (or `^comptime_phase` after `use attrs.comptime_phase;`) assigns that member to the **comptime phase**.
- Ordinary `impl` and `derive` fulfill **runtime phase** members; `comptime impl` and `comptime derive` fulfill **comptime phase** members.
- `pure comptime trait` declares an interface restricted exclusively to the **comptime phase**. Here `pure` means **only** (comptime-phase-only)—it does **not** mean functional purity or side-effect freedom. Flurry has **no** standalone `comptime trait` or `pure trait` declaration syntax.

---

## Normative Semantics

### Orthogonality of Trait Phase Membership and Function Execution Stage

Every trait member call is checked along two independent axes:

1. **Trait phase axis:**
   - In an ordinary `trait`, unannotated methods and `assoc` declarations belong to the **runtime phase**; members marked `^attrs.comptime_phase` belong to the **comptime phase**.
   - In a `pure comptime trait`, every method, associated item, and default member belongs automatically to the **comptime phase**.
2. **Function execution-stage axis:**
   - The presence or absence of `comptime` on `fn` (`comptime fn` vs. `fn`) independently determines whether the function body runs at compile time or runtime.
   - The `comptime` modifier on an individual parameter independently marks that parameter as compile-time.
   - Consequently, a **runtime-phase** trait method may legally take `comptime` parameters (such as `Splice.splice`, `LiteralInto.literal_into`, or `ConcatPatternView.concat_pattern_view_prefix`) or even act as a compile-time helper method if so declared. The compiler **never** silently reclassifies a member into the other trait phase merely because its signature includes `comptime fn` or a `comptime` parameter.

| Trait Declaration Form | Member Annotation | Trait Phase | Fulfilled By |
|---|---|---|---|
| `trait Tr` | *(none)* | Runtime phase | `impl Tr for T` / `derive Tr for T` |
| `trait Tr` | `^attrs.comptime_phase` | Comptime phase | `comptime impl Tr for T` / `comptime derive Tr for T` |
| `pure comptime trait CTr` | *(implicit; `^attrs.comptime_phase` optional/idempotent)* | Comptime phase only | `comptime impl CTr for T` / `comptime derive CTr for T` |

Implementing one phase of a trait never automatically satisfies the other phase, and an evaluation or check failure in one phase never causes the compiler to silently fall back to the other phase.

### Comptime-Phase-Only Interfaces (`pure comptime trait`)

`pure comptime trait` establishes an independent nominal trait identity dedicated strictly to compile-time protocols:

1. **Implicit comptime phase for all members:** Every method, `assoc` item, and default implementation inside a `pure comptime trait` belongs to the comptime phase automatically. Writing `^attrs.comptime_phase` on a member is redundant and does not alter its meaning. Adding a runtime-phase member to a `pure comptime trait` is forbidden.
2. **Explicit `comptime impl` and `comptime derive`:** Implementations must use `comptime impl` and derivations must use `comptime derive`. Writing an ordinary `impl` or `derive` for a `pure comptime trait` is rejected—it neither creates an empty runtime phase nor silently rewrites itself into `comptime impl`.
3. **Supertrait obligations:** Supertraits (`pure comptime trait Sub :- Super`) must supply evidence in the required comptime phase. Referencing an ordinary trait as a supertrait does **not** automatically synthesize a `comptime impl` for that parent trait.
4. **No implicit `comptime fn` or `pure` rewrite:** Marking a trait `pure comptime trait` does **not** implicitly turn its methods into `comptime fn` or `pure comptime fn`:
   - Methods intended to execute at compile time must still explicitly declare `comptime fn` in their signatures.
   - Parameter stages, resource constraints, and side effects are checked strictly from each method's own signature.
   - `pure comptime trait` grants no purity guarantee, forbids no compile-time side effects, and makes no results automatically cacheable.
5. **Coexistence with two-phase ordinary traits:** Single-trait two-phase design via `^attrs.comptime_phase` remains first-class and does not need to be split when a mixed protocol fits naturally in one trait.

### Choosing Between Dual-Track Traits and Single-Trait Two-Phase Design

Flurry applies a clear architectural guideline across its built-in packages and ecosystem:

- **Dual-track (`Trait` + `pure comptime trait ComptimeTrait`):** Used when the same type exists in both runtime and comptime and **users directly call identically named methods** in both stages (for example `Eq`/`Hash` with `eq`/`ne`/`hash`, `OptionalOps` on `?T`, error-qualified type operations, and `str` methods). Users call `x.eq(y)` or `opt.is_some()` with no `comptime_` prefix; compile-time member lookup prioritizes the `pure comptime trait`.
- **Single-trait two-phase (`trait Protocol` with `^attrs.comptime_phase` members):** Preferred for **compiler-driven protocol traits** whose methods are invoked by the compiler rather than directly by users (such as custom pattern views or variadic collectors). The compiler routes automatically to the runtime phase or comptime phase according to the active expression stage.

| Design Criterion | Dual-Track (`Trait` + `pure comptime trait`) | Single-Trait Two-Phase (`^attrs.comptime_phase`) |
|---|---|---|
| Primary caller | Users calling `x.method(...)` directly in both stages | Compiler protocols / stage-aware internal dispatch |
| Method naming | Identical user-facing names (`eq`, `hash`, `is_some`) without `comptime_` prefix | Distinct member declarations within one trait's member table |
| Trait identity & associated items | Two independent traits; associated items need not match | One unified trait; shared signature-level `assoc` items must match across `impl`/`comptime impl` |
| Coherence relationship | Independent trait worlds (do not form complementary halves) | Shared implementation world; matching `impl` and `comptime impl` form complementary halves |
| Unqualified comptime lookup priority | `pure comptime trait` enters Priority Tier 1 | Remains in Tier 2 (ordinary trait tier) |
| Representative built-in examples | `builtin.Eq`/`meta.ComptimeEq`, `builtin.Hash`/`meta.ComptimeHash`, `OptionalOps`/`ComptimeOptionalOps` | Custom pattern views, variadic collectors, mixed hardware/compile-time descriptors |

### Unqualified Member Lookup Priority in Comptime Contexts

When a type participates in both universes through two separate traits exposing identically named methods (without `comptime_` prefixes, and without registering duplicate method names inside one trait), unqualified member lookup in a **comptime expression context** follows a deterministic two-tier source priority rule:

1. **Two source tiers:** Collect all eligible trait member sources obeying normal visibility, generic capability, receiver type, and full trait-instance matching:
   - **Priority tier:** Eligible implementations of `pure comptime trait`s.
   - **Secondary tier:** All other eligible trait sources.
   Priority depends **strictly** on the `pure comptime trait` declaration kind—never on trait name spelling, a `Comptime` prefix, import order, or declaration order.
2. **Unique resolution vs. same-tier ambiguity:**
   - If the priority tier contains a **single** eligible source, that trait and its complete instance are locked in as the resolved source.
   - If the priority tier contains **multiple** distinct traits, lookup remains **ambiguous** and requires explicit disambiguation (`.as(Trait)`) or stronger type evidence. The compiler **never** compares implementation specificity across two different traits to break ties.
3. **Strict handling of pending contenders:** If any contender in the priority tier is still unresolved (unknown type variable, unfinished instantiation, or budget exhaustion), lookup **waits** (or diagnoses the failure). Unresolved status is **never** treated as "absent" to drop prematurely into the secondary tier. Only when the priority tier has zero valid sources and zero pending contenders does lookup fall through to the secondary tier under ordinary rules.
4. **No cross-source fallback after lock-in:** Once a source trait is fixed, implementation selection within that trait uses standard structural specificity and coherence. If the selected source lacks the required phase, fails signature matching, violates a contract, or fails evaluation, the compiler diagnoses that error directly—it **never** backtracks to pick an ordinary trait's same-named method to make the call pass.

Important scope boundaries of this rule:

- **Member lookup hierarchy unchanged:** This is a deterministic rule solely for *trait member source selection*, not cross-trait specialization. It does not alter existing lookup precedence for struct fields, inherent methods, or lexical identifiers. An ordinary trait that manually marks individual methods with `^attrs.comptime_phase` does **not** enter the `pure comptime trait` priority tier.
- **Explicit and protocol-bound lookups bypass tiering:**
  - Explicit projections `value.as(Trait).method()` already name their source trait and bypass priority competition (while still checking phase and execution stage).
  - Trait bounds (`T :- Trait`), supertrait requirements, named associated-item projections, and syntax protocols bound to a specific trait retain their exact nominal trait identity and never swap silently to a same-named trait.
  - Consumers such as query-cache `Eq`/`Hash` or operators explicitly bind their target trait identity rather than pairing traits by method name.
- **Expression-level stage sensitivity:** Context is determined by the **current expression's evaluation stage**, not merely the outermost function's header:
  - A `comptime` subexpression inside a `runtime` function uses comptime lookup rules.
  - Runtime residual code generated inside a `comptime` function or `quote` uses runtime lookup rules.
  - Runtime member lookup **never** uses `pure comptime trait` implementations to fill missing runtime capabilities.
- **Definition-site lock-in for generics:** Generic definitions resolve member sources strictly from capabilities visible and valid at the definition site. Once locked, later instantiations fulfill that exact source and never reinterpret a checked call merely because a concrete type also implements another `pure comptime trait`.

#### Two-Tier Unqualified Comptime Member Lookup Algorithm

The deterministic lookup order for an unqualified method call `recv.name(args)` inside a **comptime expression context** (after field lookup and inherent method lookup) follows this exact procedure:

```text
resolve_comptime_trait_member(recv_type, name, scope):
    -- Step 1: Collect all visible, applicable trait candidates.
    tier1_candidates = []   -- from `pure comptime trait` declarations
    tier2_candidates = []   -- from ordinary `trait` declarations
    tier1_pending    = false

    for trait_cand in visible_traits_defining(scope, name):
        status = check_applicability(trait_cand, recv_type)
        if trait_cand.is_pure_comptime_trait:
            if status == Applicable:
                tier1_candidates.push(trait_cand)
            else if status == PendingOrUnknown:
                tier1_pending = true
        else:
            if status == Applicable:
                tier2_candidates.push(trait_cand)

    -- Step 2: Pending contenders in Tier 1 block fallback to Tier 2.
    if tier1_pending:
        return WaitForResolution()

    -- Step 3: Evaluate Tier 1.
    if len(tier1_candidates) == 1:
        -- Lock this exact trait source; never fall back to Tier 2 on error.
        return CheckMemberInLockedTrait(tier1_candidates[0], recv_type, name)
    if len(tier1_candidates) > 1:
        return Error("ambiguous pure comptime trait member", tier1_candidates)

    -- Step 4: Only when Tier 1 is provably empty, consult Tier 2 under normal rules.
    return ResolveOrdinaryTraitTier(tier2_candidates, recv_type, name)
```

#### Expression-Stage Context Matrix

Because member lookup tracks the **current expression's evaluation stage** rather than merely the enclosing function header, nested stage crossings behave predictably:

| Enclosing Function | Subexpression Context | Active Lookup Stage | Can Select `pure comptime trait` Unqualified? |
|---|---|---|---|
| `fn f()` (`runtime`) | Ordinary runtime body | `runtime` | **No** (runtime never uses `pure comptime trait`) |
| `fn f()` (`runtime`) | Inside `const X = ...;` or `comptime { ... }` | `comptime` | **Yes** (Tier 1 priority active) |
| `comptime fn g()` | Ordinary comptime body | `comptime` | **Yes** (Tier 1 priority active) |
| `comptime fn g()` | Inside CMTT quoted runtime expression `'(recv.is_some())` | `runtime` | **No** (quoted expression targets runtime stage) |
| Generic `fn h(x: T)` (`where T :- Tr`) | Call `x.m()` bound by `Tr` | Locked to `Tr` | Bypasses tiering; locked to `Tr` at definition site |

### Associated Items and Cross-Phase Sharing

Associated items (`assoc`) inside an ordinary trait are likewise partitioned by `^attrs.comptime_phase`:

- **Read-only signature sharing:** Read-only signature-level associated items declared in the default (runtime) phase—such as associated `Type`s or compile-time constants—may be referenced in the signatures of `^attrs.comptime_phase` members of the same trait.
- **Consistency across complementary implementations:** When the same subject type and full trait instance supply both `impl Trait for T` and `comptime impl Trait for T`, every cross-phase shared associated item must evaluate to an identical result in both halves.
- **No leakage of capability or stage:** Sharing a signature-level associated item never makes the opposite phase's methods callable and never turns runtime object contents into compile-time constants.

#### Cross-Phase Associated-Item Consistency Example

```flurry
use attrs.comptime_phase;

trait CodecInfo {
    assoc WireWidth: usize;

    fn encode_len(*self) -> usize;

    ^comptime_phase
    comptime fn static_width(self) -> usize;
}

struct Header {
    tag: u16,
}

impl CodecInfo for Header {
    assoc WireWidth: usize = 2usize;

    fn encode_len(*self) -> usize {
        Header.as(CodecInfo).WireWidth
    }
}

-- Valid complementary comptime phase: agrees on `WireWidth = 2usize`.
comptime impl CodecInfo for Header {
    assoc WireWidth: usize = 2usize;

    ^comptime_phase
    comptime fn static_width(self) -> usize {
        Header.as(CodecInfo).WireWidth
    }
}

-- Rejected if instead written with a conflicting associated item:
-- comptime impl CodecInfo for Header {
--     assoc WireWidth: usize = 4usize;   -- Error: disagrees with runtime `impl` (2usize)
--     ^comptime_phase
--     comptime fn static_width(self) -> usize { 4usize }
-- }
```

### Unified Implementation World and Shared Coherence

For any given ordinary trait, its runtime phase and comptime phase inhabit **one shared implementation world**, governed by a single structural specificity ordering and a single [Coherence](../traits/coherence.md) checker:

1. **No phase-excused overlaps:** Two equal-specificity implementations that would overlap cannot coexist merely because one is `impl` and the other is `comptime impl` for incompatible heads/conditions.
2. **Complementary halves of one relation:** An `impl` and a `comptime impl` sharing the exact same normalized head and applicability conditions form the two complementary phase halves of a **single** implementation relation.
3. **No fallback on missing phase:** During resolution, the compiler first selects the most specific implementation relation using unified structural specificity, and only *then* checks whether that winning relation supplies the requested phase. If the winning relation omits the needed phase, compilation **fails immediately with a missing-phase error**—it **never** falls back to a less specific implementation that happens to define that phase.
4. **Independence of `pure comptime trait`:** Shared complementary relations apply within one trait's two phases. A `pure comptime trait` has only a comptime phase; it does not form a complementary relation with a separate ordinary trait exposing same-named methods, nor must their associated items agree.
5. **Open definitions in `loose` contexts:** Implementations in static scopes check first; open implementations generated inside `loose` contexts obey linear visibility during normalization and undergo full coherence verification upon instantiation (see [Normalization and Instantiation: Open Definitions](./normalization-and-instantiation.md#open-definitions-and-coherence-in-loose-contexts)).

#### Worked Example: Winning Specific Relation Missing Comptime Phase (No Fallback)

Because runtime and comptime phases share one structural-specificity ordering, a specialized runtime `impl` that omits `comptime impl` **blocks** falling back to a blanket `comptime impl`:

```flurry
use attrs.comptime_phase;

trait Inspect {
    fn runtime_tag(*self) -> u32;

    ^comptime_phase
    comptime fn static_tag(self) -> u32;
}

-- Blanket relation: provides BOTH runtime and comptime phases for any `T`.
impl Inspect for T where T {
    fn runtime_tag(*self) -> u32 { 0u32 }
}

comptime impl Inspect for T where T {
    ^comptime_phase
    comptime fn static_tag(self) -> u32 { 0u32 }
}

struct Special {
    id: u32,
}

-- More specific relation for `Special`: provides ONLY the runtime phase.
impl Inspect for Special {
    fn runtime_tag(*self) -> u32 { self.id.* }
}

-- Rejected: resolution picks the more specific `Inspect for Special` relation first,
-- then diagnoses that it lacks a `comptime impl` rather than silently falling back
-- to the blanket `comptime impl Inspect for T`.
-- comptime fn bad_fallback() -> u32 {
--     let s = Special { id: 9u32 };
--     s.static_tag()
-- }
```

This rule guarantees coherence between runtime and comptime behavior: if `Special` overrides `Inspect`, its comptime behavior cannot silently diverge by inheriting an unrelated blanket `comptime impl`. To support comptime inspection on `Special`, the author provides an explicit complementary `comptime impl Inspect for Special`.

### `Eq`, `Hash`, `Splice`, and Built-In Compiler Protocols

| Trait / Family | Phase & Stage Architecture | Role in Compile-Time Computation |
|---|---|---|
| `builtin.Eq` / `builtin.Hash` and `meta.ComptimeEq` / `meta.ComptimeHash` | Dual-track: ordinary runtime traits + independent `pure comptime trait`s (`eq`, `ne`, `hash` with no `comptime_` prefix; `meta.prelude` exports the comptime traits) | Query caching explicitly binds `meta.ComptimeEq` and `meta.ComptimeHash` by declaration identity; binding runtime `Eq`/`Hash` never auto-swaps. |
| `Splice` | Default runtime phase; method `fn splice(comptime data: Self) -> RuntimeTarget` | Instantiates a runtime conversion method from a `comptime` source value. |
| Compiler-driven protocols (e.g., pattern views, variadic collectors) | Preferred single-trait two-phase via `^attrs.comptime_phase`, fulfilled by `impl` and `comptime impl` | Compiler dispatches to runtime phase or comptime phase automatically from context stage. |

Note that `ComptimeEq`/`ComptimeHash` serve query caching and value comparison—they are **not** equivalent to PTC logical equality proofs. For `Splice` automatic derivation boundaries, see [Cross-Stage Value Passing: Limited Automatic Derivation](./quoting-and-splicing.md#limited-automatic-derivation-of-splice).

---

## Common Examples

### Identical Method Names Across Stages via Dual-Track Traits

Optional values (`?T`) expose the same method name `is_some` in both runtime and compile-time contexts through two independent traits:

```flurry
trait OptionalOps where T {
    fn is_some(self) -> bool;
}

pure comptime trait ComptimeOptionalOps where T {
    comptime fn is_some(self) -> bool;
}

impl OptionalOps<T> for ?T where T {
    fn is_some(self) -> bool = self match {
        _? => true,
        null => false,
    }
}

comptime impl ComptimeOptionalOps<T> for ?T where T {
    comptime fn is_some(self) -> bool = self match {
        _? => true,
        null => false,
    }
}

fn runtime_check(value: ?bool) -> bool {
    value.is_some()
}

comptime fn compiletime_check(value: ?bool) -> bool {
    value.is_some()
}

comptime fn explicit_check(value: ?bool) -> bool {
    value.as(ComptimeOptionalOps<bool>).is_some()
}
```

- `runtime_check` resolves to `OptionalOps.is_some`.
- `compiletime_check` prioritizes `ComptimeOptionalOps.is_some` in comptime lookup.
- `explicit_check` names `ComptimeOptionalOps<bool>` directly, skipping priority tiering.
- Each `is_some` retains its own execution-stage contract; the fact that `bool` exists in both stages never permits runtime `OptionalOps.is_some` to execute implicitly at compile time.
- If a second in-scope `pure comptime trait` also defines `is_some` for `?bool`, unqualified `value.is_some()` in comptime is rejected as ambiguous rather than picking one arbitrarily.

### Single Trait with Both Phases and Shared Associated Type

`ReadCode` below combines a runtime-phase method (`read_code`), a `^comptime_phase` method (`static_code`), and a shared read-only signature-level associated type (`Code`):

```flurry
use attrs.comptime_phase;

trait ReadCode {
    assoc Code: Type = u32;

    fn read_code(*self) -> Code;

    ^comptime_phase
    comptime fn static_code(self) -> Code;
}

struct DeviceTag {
    code: u32,
}

impl ReadCode for DeviceTag {
    fn read_code(*self) -> u32 {
        self.code.*
    }
}

comptime impl ReadCode for DeviceTag {
    ^comptime_phase
    comptime fn static_code(self) -> u32 {
        self.code
    }
}

test {
    let runtime_tag = DeviceTag { code: 7 };
    let comptime_tag = comptime {
        let tag = DeviceTag { code: 42 };
        tag.static_code()
    }
    println("{} {}", runtime_tag.read_code(), comptime_tag);
}
```

This prints `7 42`. Notice how `read_code(*self)` uses a runtime pointer receiver in the runtime phase while `static_code(self)` uses pointer-free value-reference `self` in the comptime phase. Both complementary halves agree on `Code = u32`. Removing `comptime impl ReadCode for DeviceTag` causes `tag.static_code()` to fail with a missing comptime-phase implementation error rather than falling back to the runtime `impl`.

### Distinct Per-Phase Associated Types in a Mixed Protocol

When a single mixed protocol needs separate associated types for its runtime and comptime phases, `^comptime_phase` can be applied to associated items as well (note that Flurry's built-in list pattern protocol uses separate runtime and `pure comptime trait ComptimeListPatternView` traits sharing the name `Element`):

```flurry
use attrs.comptime_phase;

trait ListPatternView {
    assoc Element: Type;
    fn list_pattern_view_get_len(*self) -> usize;
    fn list_pattern_view_get_element(*self, comptime index: usize) -> Element;

    ^comptime_phase
    assoc ElementComptime: Type;
    ^comptime_phase
    comptime fn list_pattern_view_get_len_comptime(self) -> usize;
    ^comptime_phase
    comptime fn list_pattern_view_get_element_comptime(self, index: usize) -> ElementComptime;
}
```

Although `list_pattern_view_get_element` takes `comptime index: usize`, it lacks `^comptime_phase`, so it belongs to the default **runtime phase** and is implemented inside an ordinary `impl ListPatternView for ...`.

### Explicit Disambiguation Between Two `pure comptime trait`s

When two visible `pure comptime trait`s both provide a method with the same name for the same receiver type, Tier 1 reports an ambiguity error rather than choosing by import order, name spelling, or implementation specificity. Callers disambiguate explicitly via `.as(Trait)`:

```flurry
pure comptime trait ShortLabel {
    comptime fn label(self) -> str;
}

pure comptime trait VerboseLabel {
    comptime fn label(self) -> str;
}

struct TokenKind {
    id: u16,
}

comptime impl ShortLabel for TokenKind {
    comptime fn label(self) -> str { "tok" }
}

comptime impl VerboseLabel for TokenKind {
    comptime fn label(self) -> str { "token_kind" }
}

comptime fn read_both() -> bool {
    let k = TokenKind { id: 1u16 };
    -- Rejected if unqualified: `k.label()` is ambiguous in Tier 1.
    let short_name = k.as(ShortLabel).label();
    let long_name = k.as(VerboseLabel).label();
    short_name != long_name
}
```

### Supertraits and `comptime derive`

Supertrait constraints on a `pure comptime trait` are discharged strictly in the **comptime phase**:

```flurry
pure comptime trait ComptimeKey :- meta.ComptimeEq {
    comptime fn key_tag(self) -> u32;
}

struct FieldId {
    index: u32,
}

-- Derives comptime-phase equality explicitly; runtime `derive builtin.Eq`
-- alone would NOT satisfy `meta.ComptimeEq`.
comptime derive meta.ComptimeEq for FieldId;

comptime impl ComptimeKey for FieldId {
    comptime fn key_tag(self) -> u32 {
        self.index
    }
}
```

Note the syntax placement: supertraits always use `:-` **before** any `where` clause, and `comptime derive` fulfills comptime-phase derivations while ordinary `derive` fulfills runtime-phase derivations.

### Rejected Phase Violations

```flurry
-- Rejected: ordinary `impl` cannot implement a `pure comptime trait`.
-- impl ComptimeOptionalOps<bool> for ?bool {
--     comptime fn is_some(self) -> bool { false }
-- }

-- Rejected: cannot place a runtime-phase member inside a `pure comptime trait`.
-- pure comptime trait BadOnly {
--     fn run_only(*self) -> u32;
-- }

-- Rejected: runtime function cannot call a `pure comptime trait` method directly
-- to fill a missing runtime capability.
-- pure comptime trait ComptimeOnlyName {
--     comptime fn label(self) -> str;
-- }
-- comptime impl ComptimeOnlyName for u32 {
--     comptime fn label(self) -> str { "u32" }
-- }
-- fn bad_runtime_call(x: u32) -> str {
--     x.label()
-- }

-- `pure comptime trait` does NOT implicitly turn `fn` into `comptime fn`:
-- methods intended to execute at compile time must still declare `comptime fn`.
-- Calling a non-`comptime fn` method in a comptime context fails stage checking:
-- pure comptime trait NonComptimeFnMethod {
--     fn compute(self) -> u32;
-- }
-- comptime impl NonComptimeFnMethod for u32 {
--     fn compute(self) -> u32 { self }
-- }
-- comptime fn bad_comptime_call() -> u32 {
--     42u32.as(NonComptimeFnMethod).compute()   -- Error: `compute` is not a `comptime fn`
-- }
```

#### Summary of Diagnostic Failure Modes

| Violation | Diagnostic Stage | Why Never Auto-Recovered |
|---|---|---|
| Ordinary `impl`/`derive` targeting `pure comptime trait` | Declaration checking | `pure comptime trait` has no runtime phase; never silently rewritten to `comptime impl`. |
| Winning specific relation lacks requested phase | Trait resolution | Falling back to a coarser `impl` would break cross-phase consistency and coherence. |
| Multiple `pure comptime trait`s define the same method name | Unqualified comptime lookup | Cross-trait specificity comparison is forbidden; requires explicit `.as(Trait)`. |
| Locked `pure comptime trait` fails signature/contract/eval | Call checking / invocation | Falling back to an ordinary runtime trait would mask genuine errors. |
| Complementary `impl` and `comptime impl` disagree on shared `assoc` | Coherence / phase checking | Breaks cross-phase type/constant soundness. |
| Unqualified lookup in runtime code targeting `pure comptime trait` | Runtime resolution | `pure comptime trait` never supplies runtime capabilities. |

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | Traits contain methods, associated types, and associated constants without an orthogonal trait-phase attribute or `comptime impl` phase split. ([Rust Traits](https://doc.rust-lang.org/reference/items/traits.html)) |
| Zig | Uses `comptime` parameters and structural compile-time checks rather than a nominal two-phase trait system with coherence. ([Zig Reference](https://ziglang.org/documentation/master/#Compile-Time-Parameters)) |
| C11 | Lacks traits; polymorphism uses manual function-pointer tables and separate metadata constants. ([C11 Draft §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| C++ | Concepts constrain template operations and member functions carry `constexpr`/`consteval`; Flurry separates trait phase membership (`^attrs.comptime_phase` / `pure comptime trait`) from function execution stage and unifies both phases under shared coherence. ([C++ Constraints](https://eel.is/c++draft/temp.constr), [`constexpr`](https://eel.is/c++draft/dcl.constexpr)) |

---

## Runtime Implementation Guidelines

1. **Ordinary dispatch for runtime-phase methods:** Lower checked runtime-phase calls to their specialized instances and calling conventions; erase `comptime` parameters while keeping runtime parameters and return values.
2. **Exclude comptime-phase members from `dyn Trait`:** Comptime-phase members exist solely for compile-time queries and evaluation and never enter dynamic interface (`dyn Trait`) vtables.
3. **Resolve compile-time dependencies before codegen:** All constants, layouts, associated types, and structural code selections required by a runtime method must be finalized before emitting runtime code.

Having `^attrs.comptime_phase` members on a trait never introduces a runtime `comptime` engine for ordinary calls, and sharing coherence across phases never implies that runtime and comptime calls share one dispatch mechanism.

---

## Compiler Implementation Guidelines

1. **Record phase metadata in stable trait descriptors:** Store whether a trait is `pure comptime trait` and each member's phase membership separately from function execution stage (`comptime fn` vs. `fn`) and parameter stages. Persist this in the stable interface description rather than guessing from member names or mutable caches.
2. **Phase-matched fulfillment:** Validate ordinary `impl`/`derive` strictly against runtime-phase requirements and `comptime impl`/`comptime derive` strictly against comptime-phase requirements.
3. **Cross-phase associated-item consistency:** Check read-only signature visibility from default phase into comptime phase, and verify identical associated-item results across complementary `impl`/`comptime impl` pairs.
4. **Unified coherence and specificity index:** Check package ownership (orphan rules, respecting the built-in package exemption for compiler builtin types), structural specificity, and equal-specificity overlap in one unified index. Merge complementary `impl`/`comptime impl` halves sharing normalized head and conditions into one implementation relation; once selected, never fall back to a coarser relation when the needed phase is missing.
5. **Two-tier unqualified comptime lookup:** Apply the `pure comptime trait` priority tier strictly to unqualified comptime-context member lookup, waiting on pending contenders and locking the resolved trait identity; bypass tiering for explicit `.as(Trait)` projections and bound protocols.
6. **Stage-appropriate lowering:** Connect resolved comptime calls to evaluation queries and resolved runtime calls to instantiation and contract checking.

**Core Invariants:** Missing an implementation for a requested phase always means missing that capability—never silence it by ignoring `^attrs.comptime_phase`, ignoring function execution stage, or falling back to a coarser `impl`. Cache `ComptimeEq`/`ComptimeHash` hooks must preserve full comparison contracts, and `Splice` must always lower through ordinary runtime-method instantiation.
