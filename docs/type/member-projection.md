# Member Projection and Origin Stability

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/member-projection.md)

## Overview

In Flurry, dot notation (`expr.id`) projects a member from a value, a type, or a module path. In non-generic code, member lookup often feels like a simple question: "Does this type have a member named `id`?" In parameterized and trait-bounded code, however, the decisive question is deeper: **"Which exact interface or declaration provides `id`?"**

Flurry enforces **definition-site origin stability**: once type checking selects the origin of a member at a generic definition site (such as a specific trait bound `T :- WireCode` or an inherent `impl`), that origin is permanently fixed for that expression. Concrete instantiation later resolves *which implementation* fulfills that fixed origin and substitutes any associated items, but it can **never** silently hijack the call and redirect it to a different same-named method or trait discovered on the concrete type.

This guarantee prevents subtle behavioral drift when concrete types accumulate additional trait implementations or inherent methods in downstream modules, ensuring that parameterized code retains identical semantics before and after monomorphization.

## Syntax

```text
projection  -> expr.id
as_expr     -> expr.as(expr)
application -> expr(argument*)
```

Qualified paths reuse projection syntax (`module.Type.item`). Reflexive receiver and type pronouns (`Self`, `Itself`, `itself`) are defined in [`Self`, `Itself`, and `itself`](self-reference.md), and automatic dereferencing, address-taking, and view-based receiver adaptation are defined in [Receiver Adaptation and Implicit Conversions](receiver-adaptation.md).

## Formal Definition

### Lookup Order: Type-Side vs. Value-Side

Member lookup separates **type-side projection** (e.g., `Status.default()`, `MyPtr.as(Deref).Target`) from **value-side projection** (e.g., `status.code()`, `point.x`):

| Lookup Side | Primary Search Order | Notes |
|---|---|---|
| **Type-side** (`T.member`) | 1. Own member container of `T` and static re-exports<br>2. Applicable `impl` / trait sources for `T` | Does **not** split type names and value names into separate lexical namespaces. Shadowing and path lookup follow [Scope and Paths](../code-organization/scope-and-paths.md); public exposure follows [Imports and Re-exports](../code-organization/imports-and-reexports.md). |
| **Value-side** (`val.member`) | 1. Trait capabilities established in the active propositional context (PTC / `where` bounds)<br>2. Structural members (fields) and inherent type members | Interacts with explicit `.as(...)` views and dereference chains as specified in [Receiver Adaptation](receiver-adaptation.md). |

### Four Orthogonal Conditions for Valid Member Access

Satisfying one prerequisite for a member never implies the others:

1. **Existence:** The member is declared on the struct, inherent `impl`, or applicable trait.
2. **Visibility:** The caller's module has permission (`pub` / `private`) to access that member.
3. **Unique origin:** Exactly one authorized source wins under the applicable lookup and disambiguation rules.
4. **Call legality:** Arguments, receiver adaptation, stage constraints (`comptime` vs. `runtime`), error/effect rows, and resource states (`Once`, pointer liveness) all check out.

A bare propositional existence fact in PTC (such as "this type has a field named `x`") **never** replaces full member resolution, visibility enforcement, or call legality checking.

### Origin Stability Across Instantiation

Once the checker binds `expr.id` to a specific origin (for example, `WireCode.code` from `where T :- WireCode`):

- Instantiating `T = Status` queries `impl WireCode for Status` to obtain the concrete method body and associated items.
- Even if `Status` also defines an inherent `fn code(*self) -> u32` or implements `DisplayCode.code`, instantiation **never** re-runs open name competition to let a different origin win.
- Conversely, if multiple in-scope capabilities provide `code` at the definition site without a unique winner, the compiler rejects the call at the definition site rather than postponing disambiguation to instantiation.

### Disambiguating Competing Origins

When candidate capabilities point to distinct origins, Flurry resolves competition in two steps:

1. **Stage-based origin tier:** For unqualified lookup inside a `comptime` evaluation stage, valid implementations of `pure comptime trait` take priority over ordinary traits (detailed below).
2. **Explicit disambiguation within the same tier:** If multiple candidates remain in the same priority tier, the compiler reports an ambiguity error. The caller must disambiguate explicitly using an **implementation view** (`expr.as(TraitExpr)`) or a tighter refinement requirement. Because the argument to `.as(...)` is a general expression, it directly accepts fully parameterized trait instances such as `expr.as(Encode<.json>)`.

### Comptime-Only Interface Origin Selection (`pure comptime trait`)

A `pure comptime trait` contains exclusively `comptime`-phase members (`pure` here means *comptime-only*, not "side-effect-free"). For types that exist in both runtime and compile-time stages (such as `str`, primitives, optional types, and error-qualified types), dual-stage libraries often provide same-named methods—such as `Eq`, `Hash`, or `OptionalOps`—via an ordinary trait for runtime and a `pure comptime trait` for compile-time contexts.

| Rule | Normative Specification |
|---|---|
| **Priority tier in unqualified `comptime` lookup** | Within the set of trait origins permitted by standard member lookup, unqualified lookup evaluated in a `comptime` expression prioritizes valid `pure comptime trait` origins. |
| **Attributed `comptime` methods on ordinary traits** | Marking a member of an ordinary trait with a `comptime`-phase attribute (e.g., `^attrs.comptime_phase`) does **not** promote that trait into the declaration-level `pure comptime trait` priority tier. |
| **Same-tier ambiguity** | Two distinct `pure comptime trait` origins providing the same member name still produce a same-tier ambiguity error requiring explicit `.as(...)` disambiguation. |
| **Pending competitors wait** | If a higher-priority `pure comptime trait` candidate is still `Unknown` (pending symbolic resolution), lookup **waits** rather than falling back to a lower-tier ordinary trait; a failed proof or failed call is never treated as a fallback signal. |
| **Unaffected lookups** | Explicit `.as(Trait)` views, already-fixed member origins, and syntax protocols bound to a specific trait never re-enter unqualified origin competition. Fields, inherent members, and ordinary lexical name lookup tiers are unchanged, and instantiation never switches traits. |
| **Actual expression stage** | Priority is determined by the **actual evaluation stage of the expression** performing the lookup—not merely whether an enclosing declaration contains the `comptime` keyword (for instance, a runtime `fn` nested inside a `comptime` block is still in the runtime stage). |

For the complete specification of two-phase traits and stage priority, see [Comptime Phases of Traits](../comptime/the-comptime-phases-of-traits.md).

### Parameterized Interface Members

When a member originates from a parameterized trait, callers may project the member first, supply the trait's parameters via normal-form application `<...>`, and then invoke the method:

```flurry
student.serialize<.json>()
```

Here, `<.json>` supplies the `format` parameter of `Serialize`, while `()` performs the ordinary method call on `serialize`.

This form is composed purely from standard projection, normal-form application, and call syntax, subject to strict attribution rules:

- The `<...>` arguments must belong unambiguously to an already-determined open trait origin.
- If multiple traits in scope expose a method named `serialize`, the compiler **never** speculatively trial-fills `<.json>` across competing traits to pick a winner. Instead, the caller writes the explicit interface view first: `student.as(Serialize<.json>).serialize()`.
- **Separating trait parameters, implementation dependencies, and method arguments:** Open `impl`-level runtime dependencies are bound directly on the implementation view—for example, `value.as(Trait)<.space = space>.method()` (see [Substitution and Dependency Delivery](substitution-inference.md)). Trait parameters, open `impl` dependencies, and the method's own parameters are checked as three distinct parameter lists.

## Common Examples

### Disambiguating Same-Named Trait Methods and Preserving Generic Origin

In the example below, `Status` implements two unrelated traits—`WireCode` (protocol wire numbering) and `DisplayCode` (UI display numbering)—both declaring `fn code(*self) -> u32`:

```flurry
trait WireCode {
    fn code(*self) -> u32;
}

trait DisplayCode {
    fn code(*self) -> u32;
}

struct Status {
    value: u32,
}

impl WireCode for Status {
    fn code(*self) -> u32 {
        self.value.*
    }
}

impl DisplayCode for Status {
    fn code(*self) -> u32 {
        self.value.* + 100
    }
}

fn protocol_code(status: *T) -> u32
where T :- WireCode
{
    status.code()
}

test {
    let status = Status { value: 7 };

    println("wire: {}", status.as(WireCode).code());
    println("display: {}", status.as(DisplayCode).code());
    println("generic wire: {}", protocol_code(status.ref));
}
```

Output: `wire: 7`, `display: 107`, `generic wire: 7`.

Trace why each call resolves deterministically:

1. `status.as(WireCode).code()` explicitly fixes the origin to `WireCode`.
2. `status.as(DisplayCode).code()` explicitly fixes the origin to `DisplayCode`.
3. Inside `protocol_code`, only `WireCode` is established in the generic context, so `status.code()` permanently binds to `WireCode.code`. When `protocol_code` is instantiated with `Status`, it does **not** become ambiguous even though `Status` also implements `DisplayCode`.

### Rejected Example: Unresolved Ambiguity When Both Bounds Are Active

Bringing both traits into the same generic context without disambiguating via `.as(...)` is a compile-time error, even though both methods share identical signatures and return types:

```flurry
fn ambiguous_code(status: *T) -> u32
where T :- WireCode + DisplayCode
{
    -- Compile error: ambiguous member `code`; candidates are `WireCode.code` and `DisplayCode.code`.
    -- Fix: write `status.as(WireCode).code()` or `status.as(DisplayCode).code()`.
    status.code()
}
```

### Associated Type Origin Qualification

The exact same origin-disambiguation rule governs associated types. When `MyPtr` implements `Deref`, `MyPtr.as(Deref).Target` unambiguously projects `Deref`'s associated `Target` type:

```flurry
trait Deref {
    assoc Target: Type;
    fn deref(*self) -> *Self.Target;
}

trait RenderTarget {
    assoc Target: Type;
}

fn target_size() -> usize
where P :- Deref + RenderTarget
{
    -- Explicitly selects `Deref`'s associated `Target`, never conflating with `RenderTarget.Target`.
    Type.size_of(P.as(Deref).Target)
}
```

Two associated items that happen to share the name `Target` on different traits are never automatically merged or equated.

### Parameterized Trait Method Invocation

```flurry
trait Encode where format: Symbol {
    fn encode(*self) -> str;
}

struct Record {
    id: u32,
}

impl Encode<.json> for Record {
    fn encode(*self) -> str { "{\"id\": 1}" }
}

fn serialize_record(r: *Record) -> str {
    -- Explicit trait instance view before method projection:
    r.as(Encode<.json>).encode()
}
```

When `Encode` is the unique open trait source in scope providing `encode`, callers may also supply the trait parameter directly on the projected member: `r.encode<.json>()`. If a second trait `Compress` also declared `encode`, `r.encode<.json>()` is rejected as ambiguous—the compiler never trial-fills `<.json>` across competing traits—and the caller must write `r.as(Encode<.json>).encode()`.

### Separating Trait Parameters, Open `impl` Dependencies, and Method Arguments

The three parameter lists attached to a call remain syntactically and semantically distinct:

```flurry
-- 1. Trait parameter on the trait instance:        Encode<.json>
-- 2. Open runtime dependency on the selected impl: <.buffer = buf.ref>
-- 3. Ordinary method arguments:                    (header)
record.as(Encode<.json>)<.buffer = buf.ref>.encode(header)
```

Each layer is validated against its own declaration: `.json` checks against `Encode`'s parameter clause, `.buffer = buf.ref` checks against the selected `impl`'s `quote` dependency clause, and `header` checks against `encode`'s method parameter list.

### Stage-Sensitive Priority for `pure comptime trait`

When a dual-stage type implements both an ordinary runtime trait and a `pure comptime trait` exposing a method of the same name:

```flurry
trait RuntimeEq {
    fn equals(*self, other: *Self) -> bool;
}

pure comptime trait ComptimeEq {
    fn equals(self, other: Self) -> bool;
}
```

- Inside a `runtime` expression (`fn f(...)`), unqualified `a.equals(b)` selects `RuntimeEq.equals` (since `pure comptime trait` members cannot execute at runtime).
- Inside a `comptime` expression (`comptime { ... }` or `comptime fn`), unqualified `a.equals(b)` prioritizes `ComptimeEq.equals` over `RuntimeEq.equals`.
- Inside an explicit view `a.as(RuntimeEq).equals(b)`, priority tiering does not apply—lookup goes strictly to `RuntimeEq`.

## Key Differences from Rust, Zig, C, and C++

- **Rust:** Rust uses fully qualified paths (`<Status as WireCode>::code(&status)`) to disambiguate trait methods and follows a fixed inherent-then-trait method lookup order. Flurry uses postfix expression views (`status.as(WireCode).code()`) and integrates `pure comptime trait` stage tiering and definition-site origin locking. See [Rust Reference: Qualified Paths](https://doc.rust-lang.org/reference/paths.html#qualified-paths) and [Rust Reference: Method-Call Expressions](https://doc.rust-lang.org/reference/expressions/method-call-expr.html).
- **C++:** C++ combines qualified names (`Base::f`), two-phase template name lookup, and ADL. Flurry replaces ADL and instantiation-time overload re-resolution with definition-site origin stability so instantiation never alters which interface a generic call targets.
- **C and Zig:** C dispatches explicitly through named functions or struct function-pointer fields; Zig selects declarations through explicit namespaces and struct scopes. Flurry builds nominal trait views and origin tracking directly into member projection.

## Runtime Implementation Guide

- **Static dispatch:** When a member's origin and concrete implementation are statically resolved, code generation lowers the call directly to the selected implementation's function entry point.
- **Runtime evidence delivery:** When the invocation mechanism requires runtime evidence (such as a `dyn Trait` vtable or a `quote` runtime-dependent environment), the backend delivers the exact evidence tied to the resolved origin. Implementations must **never** synthesize a global runtime name-lookup table keyed solely by method name.
- **Associated type erasure:** Associated types are erased completely before runtime, yet the concrete ABI representations they induce for parameters and return values must remain strictly consistent with the resolved entry point's calling convention.

## Compiler Implementation Guide

Every resolved member projection must produce a rich resolution record rather than a bare symbol ID or boolean flag. At minimum, record:

| Record Field | Contents |
|---|---|
| `subject` | The receiver value or target type expression |
| `origin_kind` | Struct field, inherent `impl`, trait `impl`, `pure comptime trait`, or module re-export |
| `decl_id` | Nominal declaration identity of the member and its owning container/trait |
| `instance_args` | Complete semantic arguments of the owning type/trait instance |
| `signature` | Instantiated parameter/return signature and required stage |
| `obligations` | Remaining PTC, trait, visibility, or stage obligations |
| `assoc_subst` | Associated-item substitution evidence |
| `receiver_plan` | Exact deref/ref/cast adaptation steps |
| `env_plan` | Implementation evidence and runtime environment acquisition plan (when `quote` dependencies exist) |

Execute member resolution in six deterministic stages:

1. **Collect candidate origins:** Gather all origins permitted by the syntactic form (type-side vs. value-side, explicit `.as(...)` view vs. open lookup).
2. **Filter by lexical scope and PTC evidence:** Verify visibility, active trait bounds, and propositional facts.
3. **Apply stage priority tiering:** For unqualified `comptime` trait lookups, partition candidates with `pure comptime trait` in the priority tier; pause if a higher-tier candidate is pending (`Unknown`), commit only on a unique winner, and report same-tier ambiguity. Other origins follow standard lookup order.
4. **Lock origin and emit call obligations:** Permanently fix the winning origin on the HIR/typed IR node and emit argument/effect/resource checks.
5. **Fulfill without re-competing at instantiation:** Instantiation resolves the concrete `impl` for the locked origin only; never re-run open name selection.
6. **Verify unified ABI evidence:** Confirm that associated-type substitutions and lowered call targets consume the exact same implementation evidence.

Never replace this structured resolution record with a single `HasSlot` or `Implements` boolean. On ambiguity errors, diagnostics must list every conflicting origin (trait name, declaration location, and active bound) so the developer can write the exact `.as(...)` view needed.
