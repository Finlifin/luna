# Package Ownership and Implementation Coherence

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/traits/coherence.md)

## Overview

In an open package ecosystem, allowing arbitrary packages to declare trait implementations for arbitrary foreign types would let two independent libraries each compile cleanly in isolation while introducing mutually conflicting implementations whenever a downstream application depends on both. **Coherence** prevents this failure mode by combining two distinct mechanisms:

- **Package ownership (orphan rules)** determines *which package is permitted to declare* an implementation.
- **Overlap and conflict checking** determines *which implementations may coexist* within the same implementation world.

Satisfying package ownership does not waive coherence checking: even inside a single package, overlapping implementations that fail disjointness rules are rejected. Together, these two rules ensure that any legal dependency graph yields a single, deterministic implementation choice.

## Syntax

```text
impl_trait_def -> comptime? unsafe? final? impl (':' id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
impl_def -> comptime? impl (':' id)? expr clauses? { (definition | statement)* }
impl_use_def -> impl use use_path ';'?
newtype_def -> newtype id(<parameter*>)? = pub? expr
typealias_def -> typealias id(<parameter*>)? = expr
```

Ordinary `use` statements control only lexical name visibility and never alter the canonical implementation world. By contrast, `impl use path;` explicitly mounts a package-private named implementation (`impl:name` or `derive:name`) into a legal canonical scope (a module or a `struct`/`enum` body) within the same package, promoting it to a canonical implementation.

## Formal Definition

### Definition Ownership

Every nominal type declaration (`struct`, `enum`, `union`, `newtype`) and every `trait` declaration has a single **defining package**:

- **`typealias` preserves identity**: Aliasing a foreign type does not make it a local definition and confers no implementation ownership.
- **`newtype` creates identity**: Defining a `newtype` establishes a brand-new local nominal identity owned by the current package.
- **Plain values confer no ownership**: Ordinary values constructible by any package—such as integers, strings, or `Symbol` literals—never grant implementation ownership on their own.

Ownership of declarations splits into two cases:

1. **Inherent implementations** (`impl Subject { ... }`) are always owned by the defining package of the subject's nominal type.
2. **Trait implementations** (`impl Trait for Subject { ... }`) are permitted in the defining package of `Trait` directly; if `Trait` is foreign (defined in another package), the implementation must satisfy the **ordered local identity rule** below.

### Ordered Local Identity Rule

When implementing a **foreign trait**, the compiler inspects the **normalized subject** first, followed by the trait's **explicit semantic arguments** in their declared parameter order. Each term is traversed along its exposed normalized structure from outside to inside and from left to right:

1. The traversal **must encounter** at least one nominal definition identity owned by the current package.
2. Before reaching that first local nominal identity, the traversal **must not encounter** any freely substitutable quantified parameter (such as an unbound type variable `T`) or any undetermined structure.
3. Once a local nominal head has been reached, parameters nested inside that local head are exempt from the "no open parameter before local identity" restriction, and any subsequent positions after it may also contain quantified parameters.
4. A foreign type constructor or wrapper may contain a local identity among its arguments, but doing so does not turn the wrapper itself into a local definition; inspecting its arguments continues under the exact same left-to-right rule.

#### Normalization and Non-Bypassability

Only semantic identities present in the **actual normalized form** count toward ownership:

- Calling a local compile-time type factory that evaluates to a foreign type does not satisfy the rule merely because a local function name appeared in the source syntax.
- Type equalities placed in `requires` clauses (such as `requires T == LocalType`) cannot retroactively validate an open head; the structure that establishes local ownership must appear directly in the observable normalized head.

#### Concrete Ownership Examples

Assume `Label`, `Convert` (taking one type parameter `Target`), and `Pair` are defined in a foreign package `base`, while `Local` is defined in the current package:

| Implementation Head | Traversal Sequence (Subject First, Then Trait Args) | Result | Reason |
|---|---|---|---|
| `impl Label for Local<T> where T` | Subject: `Local` (local!) | **Accepted** | Reaches local nominal head immediately; `T` inside `Local` is allowed. |
| `impl Label for Pair<Local, T> where T` | Subject: `Pair` (foreign) -> `Local` (local!) -> `T` | **Accepted** | Reaches `Local` before any open parameter; trailing `T` is allowed. |
| `impl Label for Pair<T, Local> where T` | Subject: `Pair` (foreign) -> `T` (open!) | **Rejected** | Encounters freely substitutable `T` before reaching `Local`. |
| `impl Label for T where T, requires T == Local` | Subject: `T` (open!) | **Rejected** | Equality in `requires` cannot repair an open head. |
| `impl Convert<Local> for u32` | Subject: `u32` (foreign, concrete) -> Arg 1: `Local` (local!) | **Accepted** | Subject has no open parameters; traversal continues into trait args and hits `Local`. |
| `impl Convert<Local> for T where T` | Subject: `T` (open!) | **Rejected** | Subject is traversed *before* trait args, so open `T` precedes `Local`. |
| `impl Convert<Pair<T, Local>> for u32 where T` | Subject: `u32` -> Arg 1: `Pair` -> `T` (open!) | **Rejected** | Inside trait args, open `T` appears before `Local`. |

Notice why inspecting the subject before trait arguments matters: if `impl Convert<Local> for T where T` were permitted in package `a`, while package `b` defined `struct LocalB {}` and `impl Convert<U> for LocalB where U`, then `Convert<Local> for LocalB` would be implemented twice at the same specificity with no way for either package to know about the other. Strict subject-then-arguments ordering eliminates that blind spot statically.

This rule guarantees **traceable responsibility for conflicts** across independent packages. It does not guarantee that every future upstream version upgrade stays conflict-free (for example, if an upstream library adds a new blanket implementation); downstream packages must still run coherence verification after dependency graphs converge.

### Coherence Rules Across Declaration Kinds

Different implementation forms participate in ownership and overlap checking according to the following summary matrix:

| Declaration Form | Ownership Check | Overlap Check | Enters Canonical World? |
|---|---|---|---|
| Inherent `impl Subject` | Defining package of `Subject` | Duplicate inherent method signatures on overlapping heads | Yes (`InherentIndex`) |
| Positive `impl Tr for S` | Local `Tr`, or ordered local identity on `(S, args)` | Must be disjoint from same-specificity positive `impl` and **all** `impl not` | Yes (`ImplSlot`) |
| Negative `impl not Tr for S` | Identical to positive `impl` | Must be disjoint from **every** positive `impl` regardless of specificity | Yes (negative evidence) |
| `derive Tr for S` | Applied to generated `impl` (plus default-strategy registration rules) | Identical to hand-written `impl` | Yes (after full check) |
| Unmounted `impl:name` / `derive:name` | Defining package constraints on named impls | Checked at named-impl scope; does not collide with unrelated canonical impls | No (explicit `.as(name)` only) |
| Mounted `impl use path;` | Module-subtree orphan check at mount site (plus enclosing type match in `struct`/`enum`) | Full canonical first-order, specialization, two-phase, and overlap check | Yes (promoted, removed from named table) |
| Two-phase `comptime impl Tr for S` | Identical to runtime `impl` | Shares one unified coherence relation with runtime `impl` of `Tr` | Yes (comptime phase slot) |

### Visible World, Overlap, and Conflicts

The active **implementation world** is determined jointly by the legal dependency graph and static scope:

- Ordinary `use` imports control lexical name access only. Importing or not importing a module never hides a conflict that exists in the implementation world, and import ordering never changes implementation priority.
- Two independent implementations at the **same structural specificity** for the same subject and complete interface instance must prove that their common applicability domain is empty. If disjointness cannot be proved, the compiler rejects the implementation world rather than accepting it because "no counterexample has been found yet."
- Implementations at **different structural specificities** follow the ranking and overridability rules in [Implementation Resolution and Structural Indexing](implementation-resolution.md).
- Both phases of a two-phase trait (`runtime` and `comptime`) participate in a single shared coherence relation; see [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md).

#### Explicit Negative Implementations and Open-World Stability (DR-0013 A1 & DR-0014)

Explicit negative implementations (`impl not C for T where ...`) obey the **exact same** definition ownership and ordered local identity rules as positive implementations, and participate directly in coherence overlap checks:

- For a given subject and complete interface instance, a negative implementation **must not** share any common applicable instance with *any* positive implementation—regardless of whether their structural specificities match or differ.
- This cross-specificity exclusion lets the standard library declare `impl not Send` and `impl not Sync` on non-thread-safe types such as `*T`, `Rc<T>`, `MutexGuard<T>`, `Continuation`, and `Slice<T>` (DR-0014). Those negative implementations statically block downstream packages from injecting positive `Send` or `Sync` implementations for foreign wrappers parameterized by local types (such as `Rc<Local>`, `*Local`, or `MutexGuard<Local>`).
- **Closed local orphan pairs**: Only when the current package owns the defining package of *both* `T` and `C` may the local absence of a positive implementation serve as open-world-stable negative evidence. For every cross-package open pair, negative evidence must come from an explicit `impl not` declaration or a built-in exclusion rule.

#### Derived Products, Default Methods, and Loose Definitions

- Implementations produced by `derive` undergo the exact same ownership and overlap checks as hand-written `impl` blocks.
- Default methods belong to the same implementation declaration and never compete as a second implementation.
- Static definitions and definitions generated inside `loose` blocks obey their respective visibility rules and final coherence boundaries. Implementation evidence that has already been verified and delivered can never be swapped out by a subsequent lexical `use` import.

### Explicit Mounting of Named Implementations (`impl use`)

To allow modular organization of implementations within a package without polluting lexical namespaces or duplicating exports, Flurry allows package-private named implementations (`impl:name`, `comptime impl:name`, `derive:name`) without `pub` to be explicitly mounted into a canonical implementation position via `impl use path;`.

Supported path forms include ordinary lexical paths (`impl use helpers.gauge_reading;`), leading-dot parent-relative paths (`impl use .internal.gauge_reading;`), and grouped paths (`impl use codecs.{json_impl, text_impl};`). Legal mounting sites are module scopes and the direct body of a `struct` or `enum` definition.

Four strict rules govern `impl use`:

1. **Mounts without binding lexical names**:
   - `impl use` introduces no lexical identifier into the mounting scope.
   - Wildcards (`*`), aliases (`as`), visibility modifiers (`pub` / `private`), and `comptime` prefixes are forbidden on `impl use`.
   - `impl use` is forbidden inside function bodies, `trait` bodies, and `impl` bodies.
2. **No dual export and no post-mount named selection**:
   - The target named implementation must reside in the **same package** and **must not** be declared `pub`. This prevents a single implementation from being exported both canonically with its type/trait and separately as a public named view.
   - Once mounted, the implementation can no longer be selected explicitly via `.as(name)`.
3. **Promotion to canonical implementation with full checks**:
   - Each named implementation may be mounted **at most once**.
   - Mounting removes it from the named-implementation table and inserts it into the global `ImplSlot` / `InherentIndex`, where it participates in full first-order resolution, structural specialization, two-phase merging, and overlap checking.
   - Module-subtree orphan rules are evaluated at the **mount site's module**. When `impl use` appears directly inside a `struct` or `enum` body, the mounted implementation must additionally target that enclosing type.
4. **Automatic downstream export and incremental early cutoff**:
   - An implementation mounted via `impl use` in an upstream package is exported automatically to downstream packages as a canonical implementation attached to its type or trait.
   - Modifying only the method bodies of the mounted `impl:name` does not perturb the Stage 5 header hash of the mounting module or type, preserving incremental compilation early cutoff.

## Common Examples

### Local Adapter Type via `newtype` and Explicit View

When a package wants to implement a foreign trait for a foreign type (such as `u32`), it introduces a local `newtype` and exposes an explicit view:

```flurry
trait Code {
    fn code(*self) -> u32;
}

newtype LocalWord = u32;

impl Code for LocalWord {
    fn code(*self) -> u32 {
        16
    }
}

fn show_word(word: u32.as(LocalWord)) {
    println("code: {}", word.code());
}

test {
    show_word(7);
}
```

This outputs `code: 16`. Even when `Code` comes from a dependency package, `LocalWord`'s defining package owns `LocalWord` and is permitted to provide `impl Code for LocalWord`. The view `u32.as(LocalWord)` adapts only that specific parameter without globally injecting `Code` onto every `u32` across the program.

### Cross-Package Ordered Local Identity Check

Consider a base package `base` that exports a trait and a generic pair:

```flurry
-- In package `base`
pub trait Label {
    fn label(*self) -> str;
}

pub struct Pair
where A, B
{
    first: A,
    second: B,
}
```

In package `a` (which depends only on `base` and imports `Pair` and `Label`), placing the local type `LocalA` before the quantified parameter `T` satisfies the ordered local identity rule:

```flurry
-- In package `a`
struct LocalA {}

impl Label for Pair<LocalA, T>
where T
{
    fn label(*self) -> str {
        "a"
    }
}
```

In a sibling package `b` (which also depends only on `base`), placing the quantified parameter `U` *before* `LocalB` is **rejected**:

```flurry
-- In package `b`
struct LocalB {}

-- Rejected: encounters open parameter `U` before reaching local identity `LocalB`.
impl Label for Pair<U, LocalB>
where U
{
    fn label(*self) -> str {
        "b"
    }
}
```

If package `b`'s implementation were allowed, any downstream package depending on both `a` and `b` would face an unresolvable same-specificity conflict on `Pair<LocalA, LocalB>`. Rejecting package `b` at its own compilation boundary prevents that conflict before any downstream package constructs the colliding type. Note that this rejection depends on the declarations residing in distinct packages; placing `base`, `a`, and `b` in the same package changes ownership because `Label` becomes local.

### Mounting a Package-Private Named Implementation with `impl use`

```flurry
mod detail {
    use .Gauge;
    use .Reading;

    impl:gauge_reading Reading for Gauge {
        fn read(*self) -> u32 {
            self.value.*
        }
    }
}

pub trait Reading {
    fn read(*self) -> u32;
}

pub struct Gauge {
    value: u32,
    impl use detail.gauge_reading;
}
```

Here `detail.gauge_reading` is kept private to the package and mounted directly inside `Gauge`'s body. It becomes a canonical implementation of `Reading for Gauge`, is exported automatically with `Gauge`, and cannot be mounted a second time or invoked via `.as(gauge_reading)`.

### Rejected Examples: Invalid `impl use` Mounts

```flurry
mod bad_mounts {
    use .Gauge;
    use .Reading;

    pub impl:public_reading Reading for Gauge {
        fn read(*self) -> u32 { self.value.* }
    }

    impl:private_reading Reading for Gauge {
        fn read(*self) -> u32 { self.value.* }
    }
}

-- Rejected: cannot mount a `pub` named implementation (prevents dual export).
-- impl use bad_mounts.public_reading;

-- Rejected: cannot mount the same named implementation more than once.
-- impl use bad_mounts.private_reading;
-- impl use bad_mounts.private_reading;

-- Rejected: `impl use` forbids visibility modifiers, aliases, and wildcards.
-- pub impl use bad_mounts.private_reading;
-- impl use bad_mounts.private_reading as r;
-- impl use bad_mounts.*;

struct OtherDevice {
    id: u32,
    -- Rejected: mounting inside `OtherDevice` requires the target impl's subject to be `OtherDevice`, not `Gauge`.
    -- impl use bad_mounts.private_reading;
}
```

### Closed Local Orphan Pair vs. Open Cross-Package Pair

```flurry
-- Within the same package owning both `InternalToken` and `Restricted`:
trait Restricted {}
struct InternalToken {}

fn accept_unrestricted(value: T) -> T
where T, requires not (T :- Restricted)
{
    value
}

test {
    -- Valid: current package owns both `InternalToken` and `Restricted`
    -- (closed local orphan pair), and defines no `impl Restricted for InternalToken`.
    -- Downstream packages cannot add that implementation under orphan rules.
    let token = accept_unrestricted(InternalToken {});
}
```

By contrast, if `Restricted` were imported from a foreign package while `InternalToken` was local (or vice versa), the absence of a visible `impl Restricted for InternalToken` would **not** suffice to satisfy `requires not (T :- Restricted)` unless an explicit `impl not Restricted for InternalToken {}` were declared in the owning package.

### Blocking Downstream Forgery via Explicit Negative Implementation

```flurry
-- In package `sync_base`
pub unsafe trait Send {}
pub struct LocalCell where T {
    inner: T,
}

impl not Send for LocalCell<T>
where T
{}

-- In a downstream package depending on `sync_base`:
-- struct MyData {}
-- Rejected: overlaps with `impl not Send for LocalCell<T>` on `LocalCell<MyData>`,
-- even though `LocalCell<MyData>` has higher structural specificity than `LocalCell<T>`.
-- unsafe impl Send for LocalCell<MyData> {}
```

## Key Differences from Rust, Zig, C, and C++

Rust also enforces orphan rules and overlap checks, but its specific criteria—such as covered parameters and `#[fundamental]` types—differ from Flurry's ordered traversal over normalized exposed structure. See [Rust implementations](https://doc.rust-lang.org/reference/items/implementations.html).

C has no trait registration or coherence mechanism; function pointer tables are assembled explicitly by callers. Zig's `comptime` metaprogramming does not define a package-level nominal implementation ownership rule. C++ governs template specialization and concept constraints through its own declaration and instantiation rules rather than a package-level orphan admission algorithm. See [C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf), [Zig comptime](https://ziglang.org/documentation/master/#comptime), and [C++ constraints](https://eel.is/c++draft/temp.constr).

## Runtime Implementation Design Guidance

Package ownership and implementation conflicts are resolved strictly at compile time; the runtime never arbitrates conflicting implementations by dynamic load order or link order. Every static call target and dynamic dispatch table must reference a verified implementation identity.

Whenever a build change modifies the active implementation world—such as adding a more specific implementation or changing a mounted `impl use`—all affected instantiations and dynamic dispatch tables must be revalidated. Build caches must never reuse an older implementation selection solely because the function's surface signature did not change.

## Compiler Implementation Guidance

Coherence checking follows a seven-step verification sequence:

1. **Preserve nominal provenance**: Record each nominal declaration's defining package and stable declaration identity; expand `typealias` completely while preserving `newtype` boundaries.
2. **Normalize heads for traversal**: Normalize implementation subjects and trait arguments to their observable form and run the outside-in, left-to-right ordered ownership traversal.
3. **Check package admission**: Admit local-trait implementations directly; for foreign traits, verify that a local nominal identity is reached before any freely substitutable parameter or undetermined structure.
4. **Candidate-pair discovery**: Within the combined implementation world, use the structural index to retrieve pairs of declarations that could potentially intersect (same-specificity positive/positive pairs, plus cross-specificity positive/negative pairs).
5. **Formulate overlap queries**: Alpha-rename each declaration's quantified parameters to avoid collisions, conjoin subject equality, complete interface instance equality, and both declarations' `requires` clauses, and query satisfiability.
6. **Classify overlap results**:
   - **Unsatisfiable**: The pair is provably disjoint and allowed to coexist.
   - **Satisfiable**: Report a coherence conflict exhibiting a concrete or symbolic common instance.
   - **Unknown / Pending**: Retain up to the definition-checking boundary; if still unresolved at final verification, reject.
7. **Re-run after expansion**: Execute the exact same ownership and overlap checks over derived implementations, `impl use` mounts, and the finalized world after `loose` definitions complete.

### Additional Invariants and Complexity

- **No cross-trait overlap**: Implementations of distinct complete interface instances never enter overlap checking merely because they declare identically named methods; same-named methods across traits are handled by member-source disambiguation.
- **No environment-based splitting**: Open internal environment parameters of an implementation do not constitute a separate nominal identity and cannot distinguish two otherwise overlapping implementations on the same subject.
- **Complexity**: Ordered ownership traversal on a fixed head runs in `O(n)` in head size. Naive pairwise overlap checking within a bucket of `k` implementations requires up to `O(k^2)` satisfiability queries; compatible-structure pre-filtering may prune impossible pairs, but differing index hashes must never substitute for a formal disjointness proof.
