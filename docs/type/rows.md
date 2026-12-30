# Error Rows and Effect Rows

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/rows.md)

## Overview

A **row** describes either the set of error types a computation may fail with (**error row**) or the scoped collection of algebraic effect operations a computation may invoke (**effect row**). Drawing on row polymorphism from extensible record and variant type theory, rows allow generic functions and combinators to handle only the errors or effects they understand while passing all remaining labels transparently and type-safely to their callers.

Although error rows and effect rows share open-tail polymorphism and unified surface notation, **they carry fundamentally different semantic information** and therefore obey different algebras:

- An **error row** distinguishes **possible failure outcomes** of a value. Failing with `IoErr` from the first call or the second call produces the same error variant in the return type—error labels are **unique (set-like)**.
- An **effect row** distinguishes **which handler layer** intercepts an effect operation. An inner handler for `read_number` can itself invoke an outer `read_number` layer—effect labels **preserve duplicate same-label occurrences in relative order (scoped-label multiset / stack-like per label)**.

Consequently, error rows and effect rows **never** share deduplication rules.

## Syntax

```text
error_type  -> !expr expr
effect_type -> #expr expr
```

In source code, row expressions reuse ordinary Flurry parameter, list, and expression syntax—for example, `![IoErr, ParseErr] Frame`, `!IoErr u32`, `#[read_number] bool`, or `#Log #Metrics void`.

Throughout the formal specification below, the notations $\langle a \mid \rho \rangle$ (row extension), $\emptyset$ (closed empty row), `Lacks`, `Split`, and `Embed` are **mathematical and compiler-internal notation**. They do **not** introduce new surface syntax for writing open rows in `.fl` files.

## Formal Definition

### 1. Labels and Open Tails

Every entry in a row is a **complete semantic instance**, not a bare declaration name:

| Row Kind | What Constitutes a Label | Grouped Declarations |
|---|---|---|
| **Error row** (`!row T`) | A complete error type instance, including all type, value, and `quote` runtime-dependent arguments | Error enums / unions act by their complete type instance |
| **Effect row** (`#row T`) | A complete independent effect operation instance, including all semantic parameters | An `effect enum` groups multiple operations; once expanded, each operation instance participates individually in row algebra |

In the mathematical notation:

- $\langle a \mid \rho \rangle$ represents a row consisting of a head label $a$ combined with a tail row $\rho$.
- $\emptyset$ represents the **closed empty row** (no errors or no effects).
- An **open tail** (such as a row parameter or row metavariable $\rho$) represents an arbitrary remaining row—it **never** means "assume no other labels are present."
- Whenever labels contain symbolic parameters (for example, `DecodeErr<T>` and `DecodeErr<U>`, or `ask<T>` and `ask<U>`), both label equality ($a = b$) and label inequality ($a \neq b$) require formal proof (typically via PTC).

### 2. Error Rows: Finite Unique Labels

An error row is a **finite row of unique error labels**. Propagating the same error type through multiple intermediate calls or handlers does **not** create distinct parallel result branches for the same error identity.

| Operation | Algebraic Rule | Key Constraint |
|---|---|---|
| **Strict extension** $\langle e \mid \rho \rangle$ | Prepends label $e$ onto tail $\rho$ | Requires **`Lacks(\rho, e)`**—an explicit negative proposition proving $\rho$ does not contain $e$. "Not currently visible during search" is **never** valid proof of `Lacks`. |
| **Error row union / merge** | Combines error requirements from sequential or branching sub-computations | **Deduplicates** identical complete error labels (`![E] ![E] T == ![E] T`). Merging and strict extension are **distinct operations**. |
| **Commutation** | Distinct labels commute freely: $\langle e_1 \mid \langle e_2 \mid \rho \rangle \rangle = \langle e_2 \mid \langle e_1 \mid \rho \rangle \rangle$ | Requires $e_1 \neq e_2$ (already ensured when strict extension `Lacks` holds); payload and parameter relationships must still match each label's identity contract. |

### 3. Effect Rows: Scoped Labels Preserving Same-Label Layers

An effect row allows **duplicate labels** and obeys a scoped-label algebra:

1. **Provably distinct labels commute:** If $a \neq b$ is proved, $\langle a \mid \langle b \mid \varepsilon \rangle \rangle = \langle b \mid \langle a \mid \varepsilon \rangle \rangle$.
2. **Same-label occurrences preserve relative order:** Two occurrences of the same label $a$ can **never** be deduplicated into one and can **never** be arbitrarily permuted with each other. The innermost occurrence resolves to the nearest enclosing handler for $a$; the next occurrence resolves to the next enclosing handler outward.
3. **Duplicates denote handler layers, not invocation counts:** Calling `read_number()#` two, ten, or a thousand times in a function body still requires only **one** layer `#[read_number]`, because all invocations hit the same nearest handler entry. A second layer is required only when an inner handler's own arm invokes `read_number()#` outward (or when an explicit multi-layer requirement `#read_number #read_number` is declared).
4. **Sequential composition shares layers by depth:** When combining two sub-computations in sequence, each label shares handler entries layer by layer:
   - If sub-computation 1 requires **2 layers** of `read_number` and sub-computation 2 requires **1 layer**, the combined computation requires **2 layers** (the maximum depth, not $2 + 1 = 3$).
   - When instantiating `#[ask<T>, ask<U>]` with `T == U`, both originally independent single-layer demands fall onto the **nearest single layer** of `ask<T>`.
   - By contrast, an explicitly stacked two-layer type `#ask<T> #ask<T>` still demands **two distinct layers** after substitution.
5. **Symbolic labels never commute without inequality proof:** If `ask<T>` and `ask<U>` have not been proven distinct ($T \neq U$), the compiler **must not** swap their order. If a later instantiation sets $T = U$, an unjustified earlier swap would silently invert which handler layer each operation targets.

### 4. Equality, Inclusion, and Embedding

Row relations follow the exact algebraic separation above:

| Relation | Error Rows | Effect Rows |
|---|---|---|
| **Row equality** | Set-like up to permutation of provably distinct labels; unique labels | Multiset per label up to permutation of provably distinct labels; same-label order strictly preserved |
| **Row inclusion / embedding** | `EmbedError(ρ, σ)` maps each error label in `ρ` to the matching label in `σ`, preserving label identity and payload representation | `EmbedEffect(ε₁, ε₂)` must specify an **explicit occurrence-to-target-entry mapping** preserving existing routing. Mere existence of *some* embedding is insufficient if multiple routings are possible—the solver must **never** guess arbitrarily among ambiguous routes |
| **Membership (`RowContains`)** | Expresses existence only; cannot replace `Split` or `Lacks` | Expresses existence only; **cannot** alone yield a `Split` witness or handler routing |

Note that **closure environments** (`%env`) carry runtime value dependencies rather than error/effect labels and do **not** enter row algebra.

### 5. Composition and Modal Normalization

When composing sub-computations:

- Check every sub-computation under a common permitted row.
- Open polymorphic row schemes adapt to a shared environment through instantiation and unification.
- Fixed closed rows or independent rigid row parameters require an explicit, justified **embedding**—the compiler never forces two distinct closed rows to be equal.

Nested modal prefixes normalize according to kind (see [Proposal 0017](../proposal/0017-modal-types.md)):

| Modal Combination | Normalization Rule |
|---|---|
| Same-kind **effect** prefixes (`#E1 #E2 T`) | Concatenate explicit handler layers in order (`#ask<T> #ask<U> T` retains two layers even after `U = T`); sequential demands within a body merge by layer sharing (`#[ask<T>, ask<U>] T` shares one layer when `U = T`) |
| Same-kind **error** prefixes (`!E1 !E2 T`) | Merge unique error branches (`![E] ![E] T == ![E] T`) |
| Empty modal prefix (`![] T`, `#[] T`) | Eliminates to `T` |
| Cross-kind modal prefixes (`#E !Err T` vs. `!Err #E T`) | **Never** automatically commute under row normalization; their interaction carries distinct control-flow semantics |

## Common Examples

### Error Row Deduplication Across Repeated Propagations

Two fallible calls may both propagate `InputErr`; the enclosing function's error row lists `InputErr` once regardless of how many propagation sites exist:

```flurry
enum InputErr {
    OutOfRange(u32),
}

fn checked_byte(value: u32) -> ![InputErr] u32 {
    if value <= 255 {
        value
    } else {
        error InputErr.OutOfRange(value)
    }
}

fn byte_pair(left: u32, right: u32) -> ![InputErr] Tuple<u32, u32> {
    let first = checked_byte(left)!;
    let second = checked_byte(right)!;
    (first, second)
}

test {
    byte_pair(12, 300) match {
        (left, right)! => println("pair: {}, {}", left, right),
        error .OutOfRange(value) => println("invalid byte: {}", value),
    }
}
```

Output: `invalid byte: 300`. The error identity is `InputErr`, and its payload carries the offending value `300`. `byte_pair`'s error row does **not** record whether the failure originated from the first or second `checked_byte` call.

### Effect Rows: Shared Single Layer vs. Nested Same-Label Layers

Like error rows, effect rows do not grow with call count. Unlike error rows, nesting a handler whose own arm invokes the same effect requires two distinct layers:

```flurry
effect read_number() -> u32;

fn number_pair() -> #[read_number] Tuple<u32, u32> {
    let first = read_number()#;
    let second = read_number()#;
    (first, second)
}

fn translated_pair() -> #[read_number] Tuple<u32, u32> {
    number_pair()# {
        read_number() => {
            let outside = read_number()#;
            outside / 2
        },
    }
}

test {
    let (left, right) = translated_pair()# {
        read_number() => 10,
    };
    println("pair: {}, {}", left, right);
}
```

Output: `pair: 5, 5`.

Trace the two layers cleanly:

1. Inside `number_pair`, both `read_number()#` calls share the **inner** `read_number` handler installed by `translated_pair`.
2. Inside that inner handler's arm, `let outside = read_number()#;` targets the **outer** `read_number` handler installed in `test`, receiving `10` and returning `10 / 2 = 5`.
3. If the two `read_number` occurrences were deduplicated, the inner handler arm could no longer route outward to the outer provider without recursively calling itself.

### Compile-Time Equality Proof: Error Merging vs. Effect Layer Preservation

Continuing the `InputErr` and `read_number` declarations above, compile-time assertions verify the algebraic contrast directly:

```flurry
typealias OneErr = ![InputErr] u32;
typealias RepeatedErr = ![InputErr] ![InputErr] u32;
typealias OneLayer = #[read_number] u32;
typealias TwoLayers = #[read_number] #[read_number] u32;

comptime {
    assumes OneErr == RepeatedErr;
    assumes OneLayer != TwoLayers;
}
```

- `RepeatedErr` merges identical error identities, so `OneErr == RepeatedErr`.
- `TwoLayers` preserves two stacked handler layers of `read_number`, so `OneLayer != TwoLayers`.

Open rows carry these exact algebraic laws across unknown tail variables; listing currently visible head labels never substitutes for a proof over the unknown tail.

### Rejected Example: Commuting Unproven Symbolic Effect Labels

```flurry
effect ask() -> T where T;

-- Suppose a function expects two stacked effects `#ask<T> #ask<U> void`
-- with no proof that `T != U`.
-- The compiler MUST NOT treat `#ask<T> #ask<U> void` as equal to `#ask<U> #ask<T> void`:
-- if a caller instantiates `T = u32, U = u32`, swapping the two layers would invert
-- inner vs. outer handler routing.
```

### Layer Sharing vs. Explicit Multi-Layer Stacking Under Instantiation

Compare the two effect signatures below when `T` and `U` are instantiated to the **same** concrete type `u32`:

```flurry
effect ask() -> T where T;

-- Signature A: single combined row containing two symbolic operations
--   #[ask<T>, ask<U>] u32
-- When T = u32 and U = u32, both single-layer demands fall onto the SAME
-- nearest `ask<u32>` handler layer -> equivalent to #[ask<u32>] u32.

-- Signature B: two explicitly stacked effect modal prefixes
--   #ask<T> #ask<U> u32
-- Even after substituting U = T = u32, this explicitly requires TWO nested
-- `ask<u32>` handler layers -> #ask<u32> #ask<u32> u32.
```

This distinction ensures that generic code requesting two distinct independent effects (`#[ask<T>, ask<U>]`) degrades gracefully to one shared handler when `T == U`, whereas code that explicitly handles one layer and forwards to an outer layer (`#ask<T> #ask<T>`) never loses its outer layer.

### Cross-Kind Qualifiers Do Not Automatically Commute

Error qualifiers (`!`) and effect qualifiers (`#`) represent orthogonal control-flow mechanisms and **never** silently commute under qualifier normalization:

| Type | Meaning |
|---|---|
| `#Log !DecodeErr Frame` | Executing the computation may perform `Log` effects and eventually produce a `!DecodeErr Frame` value (success or `DecodeErr`) |
| `!DecodeErr #Log Frame` | Distinct nested qualifier order; cannot be equated with `#Log !DecodeErr Frame` by row-only normalization |

### Comparing `RowContains`, `Split`, `Lacks`, and `Embed`

| Relation / Witness | Kind | What It Proves | What It Does **Not** Provide |
|---|---|---|---|
| `RowContains(ρ, l)` | Both | Label `l` appears somewhere in row `ρ` | Remaining tail row, `Lacks`, or unique handler route |
| `Lacks(ρ, e)` | Error | Error label `e` is definitely absent from tail `ρ` | Does not apply to effect rows; never inferred from "not seen yet" |
| `SplitError(ρ, e)` | Error | Decomposes `ρ = ⟨e \| ρ'⟩` with `Lacks(ρ', e)` | Does not apply without checking `Lacks` |
| `SplitEffect(ε, a)` | Effect | Selects one specific occurrence of `a` plus permutation witness over provably distinct skipped labels | Does not deduplicate remaining occurrences of `a` in `ε'` |
| `EmbedError(ρ, σ)` | Error | Every error branch in `ρ` maps uniquely by identity to a branch in `σ` | Does not imply `ρ == σ` (target `σ` may be strictly wider) |
| `EmbedEffect(ε₁, ε₂)` | Effect | Explicit occurrence-by-occurrence routing map from every layer in `ε₁` to a specific handler entry in `ε₂` | Never chosen arbitrarily when two routes could match |

### Effect Enum Groups Expand to Independent Operation Instances

When multiple operations are grouped inside an `effect enum`, each variant represents an **independent effect operation** once expanded into an effect row:

```flurry
effect enum State where T {
    get() -> T,
    put(next: T),
}

fn increment() -> #[State<u32>.get, State<u32>.put] u32 {
    let current = State<u32>.get()#;
    State<u32>.put(current + 1)#;
    current + 1
}
```

Here, `State<u32>.get` and `State<u32>.put` are two distinct operation instances in the effect row (and `State<u32>.get` vs. `State<i32>.get` are also distinct because type arguments participate in label identity). Handling only `State<u32>.get` leaves `State<u32>.put` cleanly in the remaining effect row.

### Parameterized Error Types Distinguish Complete Instances

Just as parameterized effect labels include their semantic arguments in label identity, parameterized error types (including runtime-dependent error types) distinguish complete instances:

```flurry
enum BoundsErr where limit: usize {
    Exceeded(usize),
}

-- `BoundsErr<8>` and `BoundsErr<16>` are DISTINCT error labels in an error row
-- because their compile-time `limit` parameters differ (`8 != 16`).
typealias DualBounds = ![BoundsErr<8>, BoundsErr<16>] u32;
```

Two distinct instances `BoundsErr<8>` and `BoundsErr<16>` do **not** deduplicate into a single error branch, and `Lacks(ρ, BoundsErr<8>)` holds even when `ρ` contains `BoundsErr<16>`.

### Error Row Merging vs. Strict Extension

Keep these two operations strictly distinct when reading type rules:

| Operation | Input | Precondition | Output |
|---|---|---|---|
| **Strict extension** $\langle e \mid \rho \rangle$ | Label $e$ and tail $\rho$ | Requires **`Lacks(\rho, e)`** | New row with $e$ strictly disjoint from $\rho$ |
| **Error row merge / union** | Two error rows $\rho_1$ and $\rho_2$ (e.g., two sequential `!` propagations) | None for duplicate identical labels | Deduplicates identical complete labels while checking payload/parameter consistency |

## Key Differences from Rust, Zig, C, and C++

- **Rust `Result` and Zig error unions:** Both encode fallible results in return types—directly analogous to Flurry's error rows—though Flurry provides built-in row union, strict `Lacks` extension, and open row polymorphism without manual `From` wrapper enums. See [Rust `std::result`](https://doc.rust-lang.org/std/result/).
- **C and C++:** C returns integer error codes or tagged structs; C++ uses exceptions or library `expected` types. None of C, C++, Rust, or Zig has a direct language-level equivalent to Flurry's **scoped effect rows**; programs in those languages emulate similar structure via callbacks, explicit context parameters, or visitor protocols.
- **Scoped labels theory:** Flurry's effect-row layer discipline draws on scoped-label row polymorphism (see [Leijen, *Extensible Records with Scoped Labels*](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/scopedlabels.pdf)), adapted to Flurry's complete semantic instance identities, PTC label proofs, and runtime handler routing contracts.

## Runtime Implementation Guide

- **Error values:** An error-qualified return value carries a discriminant identifying the active branch (`0` for success, non-zero error identity for errors) together with its payload. Row embedding may re-encode discriminants across internal boundaries while preserving exact error identity and payload semantics.
- **Effect routing:** Effectful computations obtain handler entry points statically or through explicit evidence passing. Static routing lowers directly to direct-passing function parameters or direct call targets.
- **No name-only runtime lookup for duplicate labels:** Same-label effect occurrences must **never** be resolved at runtime by a bare name lookup that collapses layers. Assign each statically resolved occurrence its own slot or explicit evidence token, and ensure optimizations preserve the exact source-to-target entry mapping.
- **Reuse entries across calls, separate across layers:** Invoking the same handler layer multiple times does not require duplicating its environment. Installing an additional handler layer for the same operation may supply a distinct entry point and environment even though both layers share the same effect declaration.

## Compiler Implementation Guide

### Rigid Row Parameters vs. Assignable Metavariables

Internal row representation must strictly distinguish:

- **Rigid row parameters** introduced at generic definition sites (immutable during body checking; equalities must be proved, not solved by assignment).
- **Assignable row metavariables** introduced during call-site inference (may be bound only within permitted scopes and stages).

A `Split` operation on a row returns `(head_signature, tail_row, selection_evidence)`:

- An **error split** additionally produces `Lacks(tail_row, head_label)`.
- An **effect split** retains the selected occurrence identity together with the permutation evidence proving every skipped head label differs from the wanted label.

### `Expose` and `Unify` Core Algorithms

The algorithms below operate on finite extended rows and delegate label equality/inequality queries to PTC:

```text
Expose(kind, wanted, row, protected_tail):
    row := current_substitution(row)
    if row is an extension and its head provably equals wanted:
        return head_signature, tail(row), selection_evidence

    if row is an extension and its head provably differs from wanted:
        result := Expose(kind, wanted, tail(row), protected_tail)
        rebuild skipped head and record valid exchange
        return result

    if row is closed empty:
        return conflict

    if row is assignable metavariable beta:
        if beta aliases protected_tail:
            return structural_conflict
        gamma := fresh row metavariable in permitted scope
        Bind(beta, Extend(wanted, gamma))
        if kind is error: require Lacks(gamma, wanted)
        return exposed_head, gamma, extension_evidence

    return residual
```

When a head label's identity relative to `wanted` is `Unknown` (neither proved equal nor proved distinct), `Expose` **must not** treat them as distinct; it returns a residual constraint or lets the boolean solver explore justified equality/inequality branches. Comparing `beta` against `protected_tail` always uses current post-substitution identities so variable aliasing cannot bypass tail protection.

```text
Unify(kind, left, right):
    apply current substitutions
    if same row term: succeed
    if either is assignable metavariable:
        Bind with kind, occurs, scope and lacks checks
    else if left is an extension:
        protect current ultimate tail of left
        expose left head in right using that protection
        unify head signatures
        unify remaining rows
    else if both are empty:
        succeed
    else:
        conflict or residual according to known structure
```

Every `Bind` verifies row kind (`error` vs. `effect`), occurs-check, lexical scope escape, and accumulated `Lacks` constraints. All substitutions, label facts, and commutation witnesses participate in solver backtracking: retracting a speculative $a \neq b$ assumption must also retract any row normalization that depended on that swap.

### Termination Boundaries and Shared-Tail Solutions

Row unification must terminate cleanly on finite-row boundary equations:

```text
⟨a | α⟩ = ⟨a⟩       ==>  α = ∅
α = ⟨a | α⟩         ==>  no finite solution (rejected by occurs-check)
⟨a | α⟩ = ⟨b | α⟩   ==>  no finite solution when a ≠ b (rejected by protected_tail)
```

The third equation specifically motivates `protected_tail`: naive occurs-checking alone would repeatedly expand the shared tail $\alpha$ without terminating. Flurry requires finite rows and must never "approximate" a finite-row contradiction into an infinite cyclic row.

By contrast, unifying two **distinct** assignable metavariables yields a valid shared-tail solution:

```text
⟨a | α⟩ = ⟨b | β⟩   (where a ≠ b, fresh γ)
  α = ⟨b | γ⟩
  β = ⟨a | γ⟩
```

- For **error rows**, both `Lacks(γ, a)` and `Lacks(γ, b)` propagate to the fresh tail $\gamma$.
- For **effect rows**, extension introduces no `Lacks` constraint on $\gamma$.
- If $\alpha$ and $\beta$ are **rigid parameters** rather than assignable metavariables, the equation remains a proof obligation rather than performing assignment.

### Inclusion, Union, Indexing, and Complexity

- **Unique error-row inclusion** checks every explicit head label **and** preserves the remaining open-tail relationship; checking only currently visible head labels is unsound.
- **General effect embedding** must produce an explicit occurrence-to-occurrence routing map; simple membership atoms (such as `RowContains` / atom A17) cannot substitute for a routing map.
- **Indexed closed rows:** Closed error rows can be indexed uniquely by canonical label key; closed effect rows store an ordered sequence of occurrences per label key. Naive linked-list repeated `Expose` runs in $O(n^2)$ time in row length $n$ before accounting for label equality proofs, signature unification, and constraint propagation.
- **Actionable diagnostics:** Complete unification is not promised for arbitrary symbolic labels, unrestricted open row concatenations, or cross-theory constraints. Whenever solving stalls or fails, diagnostics must pinpoint the exact label identity, protected tail, `Lacks` violation, or ambiguous routing choice—never a generic "row mismatch."

### Worked Traces of `Expose` and `Unify`

**Trace 1 — Error row unification with shared tail (`⟨IoErr | α⟩ = ⟨ParseErr | β⟩`):**

1. `Unify(error, ⟨IoErr | α⟩, ⟨ParseErr | β⟩)` protects `α` (ultimate tail of left) and invokes `Expose(error, IoErr, ⟨ParseErr | β⟩, α)`.
2. `ParseErr` provably differs from `IoErr`, so `Expose` recurses into `β`.
3. `β` is an assignable metavariable distinct from `α`, so `Expose` allocates fresh `γ`, binds `β := ⟨IoErr | γ⟩`, records `Lacks(γ, IoErr)`, and returns remaining tail `⟨ParseErr | γ⟩`.
4. `Unify` now unifies the remaining tails `α = ⟨ParseErr | γ⟩`, binding `α := ⟨ParseErr | γ⟩` and recording `Lacks(γ, ParseErr)`.
5. Result: `α = ⟨ParseErr | γ⟩`, `β = ⟨IoErr | γ⟩`, with `Lacks(γ, IoErr)` and `Lacks(γ, ParseErr)`.

**Trace 2 — Protected-tail rejection (`⟨IoErr | α⟩ = ⟨ParseErr | α⟩`):**

1. `Unify(error, ⟨IoErr | α⟩, ⟨ParseErr | α⟩)` protects `α` and calls `Expose(error, IoErr, ⟨ParseErr | α⟩, α)`.
2. `ParseErr != IoErr`, so `Expose` recurses to `α`.
3. `α` aliases `protected_tail` $\to$ immediately returns `structural_conflict` instead of looping infinitely.

**Trace 3 — Effect row unification preserving two same-label layers (`⟨Log | ⟨Log | ∅⟩⟩` vs. `⟨Log | ∅⟩`):**

1. `Expose(effect, Log, ⟨Log | ∅⟩, ∅)` matches the first `Log`, leaving tail `∅` on the right and `⟨Log | ∅⟩` on the left.
2. Next step exposes the second `Log` in `∅` $\to$ hits closed empty row $\to$ returns `conflict`.
3. Thus two stacked `Log` layers never unify with a single `Log` layer.

### Row Diagnostic Taxonomy

| Failure Mode | Trigger | Diagnostic Requirement |
|---|---|---|
| **Duplicate error label (`Lacks` failure)** | Attempting strict extension $\langle e \mid \rho \rangle$ where $e$ already occurs in $\rho$ | Identify `e` and both sources introducing it |
| **Missing label in closed row** | `Expose` reaches closed empty row $\emptyset$ | Name the missing label and the closed row boundary |
| **Ambiguous symbolic commutation** | Head label equality with `wanted` is `Unknown` | Identify both symbolic labels and the missing `!=` / `==` proof |
| **Infinite row cycle** | Occurs-check or `protected_tail` collision | Report the conflicting tail variable and finite-row constraint |
| **Ambiguous effect routing** | Multiple valid occurrence embeddings exist for `EmbedEffect` | Display candidate layers and request explicit routing/handler scoping |

### Side-by-Side Algebra Summary: Error Rows vs. Effect Rows

| Algebraic Property | Error Rows (`!row T`) | Effect Rows (`#row T`) |
|---|---|---|
| **Duplicate identical labels** | Prohibited under strict extension (`Lacks`); deduplicated under merge (`![E] ![E] T == ![E] T`) | **Preserved in relative order** (`#[a] #[a] T != #[a] T`); each occurrence is a distinct handler layer |
| **Commutation of provably distinct labels** | Allowed (`a != b`) | Allowed (`a != b`) |
| **Commutation of symbolic labels without `!=` proof** | Prohibited (wait / branch via PTC) | Prohibited (swapping could invert same-label layers upon instantiation) |
| **Empty row (`![] T`, `#[] T`)** | Eliminates to `T` | Eliminates to `T` |
| **Closure environment (`%env`)** | Excluded from row algebra | Excluded from row algebra |
| **Indexed closed representation** | Unique map `label_key -> payload` | Ordered sequence map `label_key -> [layer_0, layer_1, ...]` |
| **Backtracking interaction** | Retracting `a != b` retracts dependent swaps & `Lacks` proofs | Retracting `a != b` retracts dependent swaps & occurrence routes |
| **Rigid params vs. metavariables** | Rigid definition params require proof; call-site metavars solve via `Bind` | Rigid definition params require proof; call-site metavars solve via `Bind` |

### Why Closure Environments Stay Outside Row Algebra

A closure modal type (`%{x: u32} fn() -> u32`) captures **runtime value bindings and resource ownership** rather than an extensible set of failure outcomes or dynamically routed effect operations. Keeping closure payloads outside row algebra avoids conflating affine capture environments (governed by reachability, `Once`, and `Drop`) with row unification (`Expose`, `Lacks`, `Split`).

### Rejected Examples: Common Row Mistakes

```flurry
-- 1. Assuming an open tail is empty:
-- Given a generic error row parameter `E` with no constraint `E == []`,
-- calling a function returning `!E u32` inside a function returning plain `u32`
-- without handling `E` is rejected: an open tail is NOT "empty by default".

-- 2. Treating two stacked effect layers as one:
-- Given `fn outer() -> #[read_number] #[read_number] u32`, wrapping it in ONLY ONE
-- `read_number` handler eliminates one layer and still leaves `#[read_number] u32`.
-- Returning that directly from a pure `fn() -> u32` is rejected statically.

-- 3. Treating `RowContains` as a handler route:
-- Proving `RowContains(E, Log)` alone proves only that `Log` appears somewhere in `E`;
-- it does NOT tell the compiler which layer of `Log` to route to or what the remaining
-- tail `E'` is after splitting out that layer.
```

### Backtracking Invariant for Speculative Label Assumptions

When PTC explores a conditional branch assuming `a != b` in order to commute two symbolic row labels during `Expose` or `Unify`, every resulting row swap, `Lacks` obligation, and occurrence-routing witness must be recorded on the solver's undo trail. If that branch later backtracks, every row normalization justified by `a != b` is reverted atomically so no stale commutation can survive into sibling branches.

### Complexity and Indexing Notes

- **Closed error rows:** Store a canonical map from complete error label identity to payload representation ($O(1)$ lookup per label).
- **Closed effect rows:** Store a canonical map from complete effect operation identity to an ordered list of handler layers (`[layer_0, layer_1, ...]`), preserving innermost-to-outermost occurrence order.
- **Open linked-list `Expose`:** Worst-case traversal over $n$ explicit head extensions is $O(n^2)$ before counting PTC label-equality proofs, signature unification, and constraint propagation.
