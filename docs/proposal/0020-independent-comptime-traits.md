# Proposal 0020 — Replace Two-Phase Traits with Independent Comptime Traits

**Languages** · English · [简体中文](../../i18n/zh-CN/docs/proposal/0020-independent-comptime-traits.md)

**Discussion draft v0.1 · 2026-12-30**　This proposal replaces the [current trait phase rules](../comptime/the-comptime-phases-of-traits.md) and sets out a migration for the libraries and compilers. Examples use the proposed syntax. The existing grammar and implementations still require migration.

At compile time, `a.eq(b)` and `a == b` may call the same implementation. The first expression looks up a member in scope. The second uses the language protocol for equality. Writing `a.as(Eq).eq(b)` explicitly selects a definition. The compiler must check that call against `Eq` even when a `ComptimeEq` implementation is available.

**Each trait has one definition identity and one set of implementations.** Expression context determines where lookup starts. Once a definition is selected, it governs implementation selection, associated projections and call checking.

## 1. Trait declarations and member execution stages

| Current form | New form | Implemented by |
|---|---|---|
| `trait T` | `trait T` | `impl`, `derive` |
| `pure comptime trait T` | `comptime trait T` | `comptime impl`, `comptime derive` |
| Ordinary trait with `^attrs.comptime_phase` members | An ordinary trait and a separate comptime trait | Each implementation is checked against its entire definition |

Remove the member attribute `^attrs.comptime_phase`, its import aliases and the underlying key `__flurry_comptime_phase`. The use of `pure` to mean “comptime only” disappears from trait declarations. Function signatures keep their purity contracts, including existing `pure comptime fn` declarations.

Three questions have independent answers.

1. **Which definition does the implementation fulfill?** The trait declaration determines the form of the implementation or derivation. Diagnose a mismatch at the declaration. Derivation strategies still execute at compile time. Generated implementations undergo the same checks as handwritten ones.
2. **Where does the member execute?** Its own `fn` or `comptime fn` signature determines that. An ordinary trait may declare a `comptime fn` fulfilled by an ordinary `impl`. Neither `comptime trait` nor `comptime impl` adds implicit function modifiers. This also applies to default methods.
3. **When is an argument obtained?** Follow the parameter and call rules. An ordinary function may take a `comptime` parameter while its body continues to run at runtime.

For example, [`ImplicitPassing.pass`](../../library/builtin/protocols/implicit_passing.fl) is a compile-time function in an ordinary trait. [`Splice.splice`](../../library/builtin/protocols/staging.fl) takes compile-time data and produces a runtime value. Both keep ordinary implementations. Compile-time methods retain pointer-free value-reference `self`. Runtime borrowing, reachability, resource and effect contracts remain in force. Only runtime entries meeting the [dynamic interface](../traits/dynamic-interfaces.md) requirements can appear in a vtable.

## 2. Member lookup follows the expression context

These two user definitions have unrelated names. Neither requires registration as a language protocol.

```flurry
struct Tag {}

trait Printed {
    fn code(self) -> u32;
}

comptime trait Describe {
    comptime fn code(self) -> u32;
}

impl Printed for Tag {
    fn code(self) -> u32 = 1u32;
}

comptime impl Describe for Tag {
    comptime fn code(self) -> u32 = 2u32;
}

fn read() -> u32 {
    let tag = Tag {}
    tag.code()
}

const recorded: u32 = comptime {
    let tag = Tag {}
    tag.code()
}
```

`read()` returns `1` and `recorded` is `2`. Renaming `Describe` and updating explicit references preserves both results. Another package may provide a member of the same name under the ordinary import, visibility and ambiguity rules.

### 2.1 Context transitions

| Expression position | Context |
|---|---|
| Ordinary function body, including an ordinary function nested in a compile-time definition | Runtime |
| `comptime fn` body, `const` initializer, `comptime { ... }` | Comptime |
| Argument required at compile time in an ordinary call | Comptime for that operand, with the other operands following their own parameter rules |
| `inline if` in runtime code | Comptime selector, runtime selected branch |
| Interior of `'(...)` in a compile-time generator | Checked as generated runtime code |
| Code operand of `~<...>` inside a quotation | Back to comptime, with the inserted code checked in the destination context |

Restore the enclosing context on exit. Constant arguments, suspended inference, deferred instantiation and optimizer folding cannot change an established source. See [Comptime](../comptime/index.md) and [Quotation and Stages](../cmtt/quotation-and-stages.md).

### 2.2 Unqualified member calls

Preserve the [member projection](../type/member-projection.md) order for fields, inherent methods and receiver adaptation. Whenever lookup reaches trait sources, every package follows the same algorithm.

1. Start with visible declarations and generic capabilities at the use site. Deduplicate by original definition identity while retaining complete trait arguments. An instance reached through several aliases and re-exports counts once.
2. **Both contexts can resolve both kinds of trait.** Runtime searches ordinary traits first, then comptime traits. Comptime searches comptime traits first, then ordinary traits. Consult the second group only when the first has no applicable or pending source.
3. If a pending candidate could change the result, wait for evidence or report the unresolved obligation. Multiple distinct applicable sources in the group are ambiguous. Suggest an explicit projection. Never break ties by comparing specificity across definitions, spelling, import order or package of origin.
4. Lock the complete instance as soon as the source is unique. Report failures of signature, execution stage, contract or evaluation at that call. Never retry with another source.

This order selects a member source. Continuing the `Tag` example, if no ordinary trait provides `stamp`, the runtime call can still resolve the implementation of `Stamp`.

```flurry
comptime trait Stamp {
    fn stamp(self) -> u32;
}

comptime impl Stamp for Tag {
    fn stamp(self) -> u32 = 3u32;
}

fn stamped() -> u32 {
    let tag = Tag {}
    tag.stamp()
}
```

`stamped()` returns `3`. Changing both signatures of `stamp` to `comptime fn` still permits lookup to find `Stamp`, but that alone cannot make the function executable at runtime. Conversely, a comptime expression can find a `comptime fn` in an ordinary trait when the first group is empty.

### 2.3 Fixed sources

Explicit `.as(Trait)`, `T :- Trait`, supertraits and named associated projections specify their definitions directly. A generic body establishes the source from definition-site capabilities. Instantiation selects an implementation within that definition. These three calls on the same `tag` distinguish lookup order from source locking.

| Expression | Runtime context | Comptime context |
|---|---|---|
| `tag.code()` | Prefer `Printed` | Prefer `Describe` |
| `tag.as(Printed).code()` | Call `Printed.code` | Reject runtime execution without switching to `Describe` |
| `tag.as(Stamp).stamp()` | Call `Stamp.stamp` and return `3` | Reject runtime execution even though `Stamp` is a comptime trait |

Implementation queries must distinguish the expression's execution stage from the selected trait's declaration kind. For example, runtime `tag.stamp()` needs evidence from `comptime impl Stamp for Tag`, then instantiates `stamp` as an ordinary runtime function. A solver filtering impl kinds by the current expression context would discard every second-group candidate even after lookup found it.

## 3. The sole source of language protocol privileges

**The compiler may assign built-in semantics only by observing a builtin ID obtained through a `'builtin` binding.** The six built-in packages may establish these bindings in their centralized binding layer. Even inside the `builtin` package, a package identity, path, export name, `Comptime` prefix, member spelling or matching structure cannot grant privileges.

| Syntax | Public runtime protocol | Public comptime protocol |
|---|---|---|
| `a == b` | `Eq` | `ComptimeEq` |
| `a + b` | `Add` | `ComptimeAdd` |
| Finite list pattern `[a, b, ...rest]` | `ListPatternView` | `ComptimeListPatternView` |
| Custom literal `42px` | `LiteralInto` | `ComptimeLiteralInto` |

The table gives public library names. The syntax and current context directly determine the required builtin ID. Resolve its binding to a definition and select an implementation for the full protocol arguments. Bind each entry independently. Diagnose a missing binding or implementation. No lookup needs to infer a counterpart from a runtime definition. The same identity rule applies to protocols with a single entry.

Users may define `Eq` and `ComptimeEq` and call their `eq` methods. Those declarations cannot take over `==`. Renaming a public binding or re-exporting it through another module preserves its built-in semantics. Query-cache equality and hashing also use their respective compile-time protocol IDs. They cannot replace PTC logical equality.

[Open `'intrinsic` tags](../pipeline-projection/intrinsics.md) reach the target pipeline with the identity of the declared enum variant. This gives the declaration no built-in language semantics. [Issue 0426](../../issues/0426-neo-intrinsics-inherit-builtin-privileges-and-dispatch/README.md) covers that path separately.

## 4. Independent implementation selection

The old rules rank implementations across both phases of one trait and then check whether the winner supplies the requested phase. After the split, [coherence](../traits/coherence.md) applies within each independent definition. Preserve orphan checks, normalized heads, structural specificity, overlap rejection at equal specificity, `final` and named implementation mounting. Remove complementary merging, cross-phase associated-item consistency and missing-phase checks on the winner.

[Issue 0025's specialization case](../../issues/0025-two-phase-trait-coherence-and-closure-impl.md) illustrates an observable change. Suppose an ordinary trait has a blanket implementation for any `T` and a specialization for `i32`. The separate comptime trait has only a blanket implementation.

| Query | Result after the split |
|---|---|
| Ordinary trait on `i32` | Select the ordinary specialization |
| Comptime trait on `i32` | Select its blanket implementation. The ordinary specialization does not compete |
| Explicit requirement for that comptime trait after removing its blanket implementation | Missing implementation. The ordinary specialization supplies no evidence |

Associated items with the same name may produce different results. Algorithms requiring both capabilities must constrain both definitions explicitly and express any relation the algorithm needs at the use site. Supertrait obligations likewise refer to the declared identities.

### Fallible variadic collection

Split the [existing collector](../../library/builtin/protocols/ops.fl) according to its data flow. The example shows the member contracts and omits the layer binding language protocols to builtin IDs.

```flurry
pub trait TryVariadicCollector {
    assoc Tmp: pure comptime fn(Type) -> Type = |_s: Type| -> Type { void }
    assoc Err: Type;

    fn try_variadic_init() -> Tmp(S) where S;
    fn try_variadic_collect(tmp: *Tmp(S), args: S) -> &args !Err Self where S;
}

pub comptime trait ComptimeTryVariadicCollector {
    assoc Err: Type;

    comptime fn try_variadic_collect(args: S) -> !Err Self where S;
}
```

Runtime handles temporary storage initialization, borrowing and result reachability. Comptime constructs the value directly from the argument pack. Each path projects `Err` from its selected implementation and handles its own error row. A type supporting only one path needs only that implementation. Both paths preserve source order and evaluation counts.

## 5. Library migration inventory

Migrate existing `pure comptime trait` declarations directly, preserving names, signatures, complete parameters and export paths. This includes `Parse` and `ToTokens`, which have no `Comptime` prefix. Keep purity modifiers on functions.

The table covers the 11 mixed protocols in [pattern views](../../library/builtin/protocols/patterns.fl), [collectors](../../library/builtin/protocols/ops.fl) and [literals](../../library/builtin/protocols/conversion.fl). Inside the independent definitions, remove `comptime_`, `_comptime` and associated-item `Comptime` suffixes introduced solely to avoid collisions. Pairing public names is a library convention. User definitions can stand alone.

| Retained ordinary trait | Comptime destination | Comptime members |
|---|---|---|
| `ListPatternView` | `ComptimeListPatternView` | `Element`, `Rest`, `list_pattern_view_get_len`, `list_pattern_view_get_element`, `list_pattern_view_rest` |
| `ListPatternViewEndless` | `ComptimeListPatternViewEndless` | `Element`, `Rest`, `list_pattern_view_get_element`, `list_pattern_view_rest` |
| `RangePatternView` | `ComptimeRangePatternView` | `Bound`, `range_pattern_view_contains` |
| `ConcatPatternView` | `ComptimeConcatPatternView` | `Part`, `Rest`, `concat_pattern_view_strip_prefix`, `concat_pattern_view_strip_suffix` |
| `MapPatternView` | `ComptimeMapPatternView` | `FieldType`, `map_pattern_view_get` |
| `StructPatternView` | `ComptimeStructPatternView` | `FieldType`, `struct_pattern_view_get` |
| `VariantPatternView` | `ComptimeVariantPatternView` | `Tag`, `View`, `variant_pattern_view_tag`, `variant_pattern_view_payload` |
| `VariadicCollector` | `ComptimeVariadicCollector` | `variadic_collect` |
| `ExtendedVariadicCollector` | `ComptimeExtendedVariadicCollector` | `extended_variadic_collect` |
| `TryVariadicCollector` | `ComptimeTryVariadicCollector` | `Err`, `try_variadic_collect` |
| `LiteralInto` | `ComptimeLiteralInto` | `literal_into` |

- Reuse the existing [`meta.ComptimeListPatternView`](../../library/meta/data/patterns.fl). Preserve identity across multiple prelude exports. Migrate the supertrait constraints, implementations and stability obligations of `Stable*PatternView` along with the views. Sharing observations still requires the original stability guarantees.
- Migrate the affected implementations and callers for `str`, `meta.List`, `meta.Map`, `meta.Object` and `std.path.Path`. Preserve runtime borrowing and compile-time value references. Check built-in numeric literals and the `px` and `pct` suffixes in [Silver Layout](../../packages/silver_layout/src/geometry.fl).
- Split user protocols by contract. [Measure](../../tests/grand_challenge/gc_ds_persistent/src/ds_17/measure.fl) can retain separate names for incremental runtime combination and a compile-time fold over the entire input. Update generic bounds, projections, defaults, derivation targets, definition generators and public exports individually.

## 6. Compiler migration order

The following steps describe implementation dependencies. Stage-0 and self-hosted Neo must complete the transition against the same sysroot.

1. **Establish independent identities.** Support `comptime trait` in parsing, formatting, HIR, signatures, reflection and [TraitBuilder](../../library/meta/definitions/traits.fl). Store trait kind, function execution stage and parameter stages separately. Establish protocol bindings verified through `'builtin` and diagnose missing, conflicting and incompatible bindings. Teach the bootstrap compiler to read the migrated library first.
2. **Switch public contracts and consumers together, protocol by protocol.** Migrate impls, derivations, preludes, syntax lowering and real callers. Only unmigrated consumers may need old entries during the transition. Never guess a new entry by name. Cover operators, patterns, variadics, literals, resources and effects. Keep ordinary member lookup independent of protocol registration.
3. **Constrain implementation queries.** Remove Neo's [prefix and package registration](../../compiler-neo/elab/src/ingest.fl), [cross-definition candidate collection](../../compiler-neo/resolution/src/overlay.fl) and [complementary merging](../../compiler-neo/resolution/src/two_phase.fl). The query, deferred selection and final witness must agree on the complete trait instance. [Member probes](../../compiler-neo/elab/src/expr_methods.fl) must distinguish absence from unresolved constraints. [Unqualified lookup](../../compiler-neo/elab/src/expr_methods.fl#L617) needs the second group in runtime contexts. Use the same order for deferred and direct lookup. Update the corresponding [Stage-0 logic](../../compiler/fcu_tyres/src/impl_select.rs).
4. **Switch persistent formats and finish migration.** Remap declaration identities across package images while preserving builtin IDs and member signatures. Update format versions and cache dependencies. Reject reinterpretation of old two-phase records as independent implementations. Remove obsolete syntax, phase attributes and exports, member-name fallbacks and obsolete tests and guidance. Update the [global grammar](../../docs/grammar/syntax), bilingual specification and examples together.

### Representation details still to settle

- Protocol identities must come through `'builtin`. The declaration form linking a source trait contract to that ID still needs to be specified, including re-exports, mounting and conflict diagnostics. The public names above cannot serve as a registry.
- The [current grammar](../../docs/grammar/syntax) treats `unsafe` and `pure comptime` as mutually exclusive. Migrating existing `comptime unsafe impl` declarations must preserve safety obligations. The modifier combination for independent compile-time marker traits remains to be specified.

## 7. Acceptance criteria

| Case | Observable behavior |
|---|---|
| Unrelated user trait names | Section 2 works in an ordinary package. Reordering declarations, renaming and aliasing preserve both results |
| Nested contexts | The same receiver selects the correct source in runtime code, local `const`, quotations, splice operands and after returning to the outer context |
| Lookup in both directions | `stamped()` returns `3`. Comptime can call an ordinary trait's `comptime fn`. Test failure after first-group selection in both directions without retry |
| Ambiguity and pending evidence | Two applicable comptime sources are ambiguous. Explicit qualification works. Pending evidence blocks premature selection and resolution resumes when evidence arrives. A failed locked call keeps its source |
| Explicit projections and generics | A comptime implementation cannot replace an explicitly named ordinary trait. Adding another implementation on a concrete type cannot redirect a checked generic call |
| Member stages | A `comptime fn` in an ordinary `impl` is callable at compile time. Constant inputs cannot make an ordinary function executable at compile time. Reject incorrect impl and derive forms |
| Independent coherence | The specialization in section 4 and distinct `Err` results work. Equal-specificity overlap within one trait still fails |
| Protocol identity | Namesakes, structural matches and ordinary definitions in built-in packages receive no privilege. Real bindings retain their IDs across renaming, re-export and image round trips. A namesake cannot replace a missing binding |
| Real sysroot | Exercise public operators, list and concatenation patterns, collectors, literals and error rows in both contexts. Check argument evaluation counts, cleanup, receiver writeback and stability evidence |

These are migration acceptance criteria. Risks identified by static inspection of Neo still need reproduction on the compiler.
