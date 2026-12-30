# Independent comptime traits

English · [简体中文](../../i18n/zh-CN/docs/comptime/the-comptime-phases-of-traits.md)

A trait declaration determines which implementations can satisfy a requirement. A member's signature determines where it executes. The expression context determines where unqualified member lookup starts.

## Declarations and contracts

```text
trait_def -> comptime? unsafe? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
```

| Declaration | Implementation | Derivation request |
|---|---|---|
| `trait T` | `impl T` | `derive T` |
| `unsafe trait T` | `unsafe impl T` | `unsafe derive T` |
| `comptime trait T` | `comptime impl T` | `comptime derive T` |
| `comptime unsafe trait T` | `comptime unsafe impl T` | `comptime unsafe derive T` |

Check the declaration kind at the implementation or derivation site, including generated and named implementations. The implementation must satisfy the entire contract, accounting for defaults. The unsafe modifier records implementation obligations. Each method has its own call safety, [purity](purity-and-normal-form.md), execution stage and parameter stages. A strategy always runs at compile time.

- A `fn` in either kind of trait runs at runtime. It may have individual `comptime` parameters. Only eligible runtime entries participate in a [dynamic interface](../traits/dynamic-interfaces.md).
- A `comptime fn` in either kind runs at compile time and receives `self` by value reference. Comptime has no pointers. The same rules hold for defaults and overrides.
- An ordinary `impl` can therefore provide `ImplicitPassing.pass`, a comptime function. The ordinary `Splice.splice` accepts compile-time data and delivers a runtime value.

## Member lookup

```flurry
struct Tag {}

trait Printed {
    fn code(self) -> u32;
}

comptime trait Describe {
    comptime fn code(self) -> u32;
    fn stamp(self) -> u32;
}

impl Printed for Tag {
    fn code(self) -> u32 = 1u32;
}

comptime impl Describe for Tag {
    comptime fn code(self) -> u32 = 2u32;
    fn stamp(self) -> u32 = 3u32;
}

fn read() -> u32 {
    let tag = Tag {}
    tag.code()
}

const recorded: u32 = comptime {
    let tag = Tag {}
    tag.code()
}

fn stamped() -> u32 {
    let tag = Tag {}
    tag.stamp()
}
```

`read()` returns 1. The constant is 2. For `stamped()`, no ordinary trait supplies the method. Lookup finds `Describe`, selects its `comptime impl`, then calls the runtime function, returning 3. Inside the constant, `tag.as(Printed).code()` would fail because the explicitly selected method requires runtime execution.

### Expression context

| Position | Lookup context |
|---|---|
| Ordinary function body, including one nested inside a generator | Runtime |
| `comptime fn`, `const` initializer or `comptime { ... }` | Comptime |
| Argument required at comptime | Comptime for that operand only |
| `inline if` in a runtime function | Comptime selector, runtime selected branch |
| Runtime quotation `'(...)` | Runtime inside the quotation |
| Splice `~<...>` | Comptime operand, inserted code in the destination context |

Restore the enclosing context on exit. Constant folding, suspension and deferred instantiation preserve established choices.

### Choosing a source

1. Follow [member projection](../type/member-projection.md) for fields, inherent methods and receiver adaptation. At the trait step gather visible definitions and generic capabilities. Collapse aliases and re-exports of each complete instance, retaining all trait arguments.
2. Runtime searches ordinary traits first, then comptime traits. Comptime searches comptime traits first, then ordinary traits. Proceed to the second group only when the first has no applicable or pending source. The result depends on this absence.
3. If an unresolved candidate could affect selection, wait for evidence or report the obligation. Distinct applicable sources within a group are ambiguous. Use an explicit projection to disambiguate. Specificity ranks implementations of a fixed definition only.
4. Lock the unique source and its arguments. Check the selected signature, stage, safety, purity and evaluation. A failure at this point is an error at the call. Deferred lookup uses the same algorithm.

An explicit `.as(Trait)`, bound `T :- Trait`, supertrait or qualified associated projection fixes the definition directly. A generic body establishes the source from its definition-site capabilities. Substitution selects a witness within that source. Renaming a trait or reordering imports preserves resolution when the same definitions remain visible.

## Coherence and projections

Each definition has its own [implementation set](../traits/coherence.md). Apply orphan checks, mounting, normalized head overlap, specificity and `final` within that definition. An ordinary specialization for `i32` can coexist with a separate comptime blanket implementation. The latter still answers the comptime trait requirement for `i32`. Removing it leaves the requirement unsatisfied.

Associated items of two definitions can differ even when they have the same name. Constrain both traits and state any required relation explicitly. Queries and package images preserve the full instance, member signatures and definition identities. Incompatible images must be rebuilt or rejected.

## Language protocols

Syntax selects a protocol by its builtin ID for the current context. Each ID is bound independently through a controlled `'builtin` binding. Check uniqueness, declaration kind and signature at registration. Missing bindings and missing implementations are errors. Export paths, package names and the prefix `Comptime` confer no privileges. Ordinary member calls still follow the lookup rules above.

| Operation | Runtime protocol | Comptime protocol |
|---|---|---|
| `a == b` | `Eq` | `ComptimeEq` |
| `a + b` | `Add` | `ComptimeAdd` |
| Finite list pattern | `ListPatternView` | `ComptimeListPatternView` |
| Endless list pattern | `ListPatternViewEndless` | `ComptimeListPatternViewEndless` |
| Range pattern | `RangePatternView` | `ComptimeRangePatternView` |
| Concatenation pattern | `ConcatPatternView` | `ComptimeConcatPatternView` |
| Map pattern | `MapPatternView` | `ComptimeMapPatternView` |
| Struct pattern | `StructPatternView` | `ComptimeStructPatternView` |
| Variant pattern | `VariantPatternView` | `ComptimeVariantPatternView` |
| Positional variadic collection | `VariadicCollector` | `ComptimeVariadicCollector` |
| Extended variadic collection | `ExtendedVariadicCollector` | `ComptimeExtendedVariadicCollector` |
| Custom literal | `LiteralInto` | `ComptimeLiteralInto` |
| Fallible variadic collection | `TryVariadicCollector` | `ComptimeTryVariadicCollector` |

The runtime collector initializes temporary storage and tracks borrows. Its comptime counterpart constructs the result directly from the argument pack. Each projects its own `Err` and preserves argument evaluation order and count. Query probes use the bound comptime equality and hash protocols under the [reuse rules](purity-and-normal-form.md). PTC retains its own logical equality.
