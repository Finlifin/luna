# Proposal 0016 — Reusing Signature Clauses with `template where`

**Languages** · English · [简体中文](../../i18n/zh-CN/docs/proposal/0016-where-templates.md)

**Adopted · Implemented in Stage-0 (`compiler/`) and `compiler-neo/` · 2026-12-29**　This proposal is adopted. `template where`, `where use` specialization and simultaneous renaming, Section 4 general allocator-type inference, and the `std.mem.{alloc_params, alloc_binding}` standard-library exports are implemented in both the Stage-0 compiler (`compiler/`) and the self-hosting compiler (`compiler-neo/`), as well as `library/std/mem/`.

[Function templates](../functions/templates.md) let two functions share an entire signature. What if `Vec`, `String`, and a function that reads a file share only the three clauses that select an allocator?

Let a library declare **an ordered sequence of clauses** with `template where`. A consumer writes `use` where those clauses would appear by hand. The design has a simple test. Replace the template use in a declaration with its handwritten equivalent. Callers, the type checker, and the resource checker should see the same interface and obligations.

## 1. Two allocator signatures

The [implementation of Vec](../../library/std/collections/vec.fl) repeats two similar declarations. A caller creating a container can omit the allocator. A method on an existing container gets its allocator from the container type. We propose that `std.mem` export two templates using the [existing allocator protocol](../../library/std/mem/allocator.fl).

```flurry
pub template where alloc_params {
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
}

pub template where alloc_binding {
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
}
```

### 1.1 Declaring an optional policy

```flurry
pub struct Vec
where T, use std.mem.alloc_params
{
    raw_addr: usize,
    raw_len: usize,
    raw_cap: usize,
}
```

The public interface remains `Vec<T, .A = A, .allocator = allocator>`. For example, `Vec<u8>` still selects the default handle. The template contributes no additional type argument. A separate library client can share the same defaults in a free function.

```flurry
use std.collections.Vec;
use std.mem.{DecideAllocErr, deliver_alloc}

pub fn byte_buffer(capacity: usize)
    -> !DecideAllocErr(allocator) Vec<u8, .A = A, .allocator = allocator>
where use std.mem.alloc_params
{
    deliver_alloc<allocator>(
        Vec<u8, .A = A, .allocator = allocator>.try_with_capacity(capacity),
    )
}
```

The template supplies parameters, defaults, and constraints. The function still spells out its error row and delivery policy. The result of `byte_buffer(64usize)` is `Vec<u8>`. With a custom instance, the result carries that instance's identity and retains `AllocErr`. Even another instance of the default allocator type retains the error. Only the default handle qualifies for elimination. A domain API can still use `!DecideAllocErr(allocator) !IoErr` and retain `IoErr` in both cases.

### 1.2 Matching an existing identity

Here is an excerpt of the inherent implementation containing `Vec.append`. The receiver supplies the destination allocator and `other` supplies the source allocator. Simultaneous renaming with `as` lets the method reuse the same template in a nested scope.

```flurry
impl Vec<T, .A = A, .allocator = alloc>
where T, use std.mem.alloc_binding
{
    pub fn append(*self, other: *Vec<T, .A = B, .allocator = b>) -> !DecideAllocErr(alloc) void
    where
        use std.mem.alloc_binding as { A = B, alloc = b },
        outcomes self.grow_effect(alloc) and modify(other) and kill(other.buffer()),
    {
        deliver_alloc<alloc>(self.try_append(other))
    }
}
```

The method's `use` contributes exactly the following clauses at that position.

```flurry
B: Type,
requires B :- Allocator,
quote b: lift *B,
```

The destination `alloc` determines allocation failure delivery. Even when `A == B`, the handles can name distinct arenas. The two uses introduce independent parameters. The caller may also supply the same allocator for both. The ordinary resource contract governs operations on the two actual containers. A `Drop` implementation likewise uses `alloc_binding` to recover the environment fixed by the owned type. It cannot select a new default.

## 2. Syntax and placement

Add one alternative each to `template_definition` and `clause` in the [grammar](../grammar/syntax). Here `clause_args` follows the existing `use tmpl<...>` clause argument syntax, including explicit empty `<>`.

```text
template_definition += template where id "{" item ("," item)* ","? "}"
item                 = decl_clause | requires_clause | where_use
clause              += where_use
where_use            = use path clause_args? renaming?
renaming             = as "{" rename ("," rename)* ","? "}"
rename               = id "=" id
```

- Ordinary visibility, module paths, and re-exports apply. The name denotes a clause sequence in a clause template position. It has no value, type, callable entry point, or executable body.
- Existing `where` lists may mix local clauses and multiple uses, including on types, functions, traits, implementations, and existing template signatures. Each host validates its complete expanded list. For example, `template test` still requires exactly one anchored body parameter.
- The initial scope covers declaration clauses, `requires` conditions checkable in the clause environment, and nested uses. The template has no implicit access to ordinary parameters, `self`, named results, or instance locals. The host can still state other contracts explicitly.
- `where use p` introduces clauses. `fn f use p` continues to require a whole function template. `impl use p` still attaches an implementation. Diagnose a mismatch between position and declaration kind directly. No new keyword is needed.

## 3. Binding, specialization, and composition

Follow [clause dependency order](../functions/comptime_fn.md) and the instantiation rules of [signature templates](../functions/templates.md). This example combines ordinary type parameters, a dependent default, and nested uses.

```flurry
template where pair_types {
    T,
    .U: Type = T,
}

template where comparable_pair {
    use pair_types,
    requires U :- Eq,
}

template fn choose_right(left: T, right: U) -> U
where use comparable_pair;

fn second use choose_right { right }
```

Both arguments of `second<u8>` are `u8`. The right argument and result of `second<u8, .U = bool>` are `bool`. Both instances must satisfy the corresponding `Eq` constraint. The outer function template supplies the whole signature. The clause templates contribute only `T`, `U`, and their constraint.

### 3.1 Resolve at definition and bind at each use

1. Resolve clauses in order in the template's definition environment. Later domains, defaults, and constraints can reference earlier bindings. Free names retain their definition-site identities. Diagnose an unbound name at the definition even if a consumer has a local with the same spelling.
2. Process each `use` from left to right in the host. Resolve the path and explicit arguments in the environment preceding the use, including earlier host clauses. Allocate fresh identities for the introduced parameters and substitute internal references by identity. Apply the same rule recursively to nested uses.
3. Specialize as described below, then rename simultaneously. Insert the remaining open slots in their original order. Fixed bindings remain visible in the host but callers cannot supply them again. Follow the host's ordinary visibility rules for later clauses, implementation heads, ordinary parameters, results, contracts, and bodies. Templates with executable bodies retain their contextual interfaces.
4. Check ordering, duplicate supply, variadic placement, stages, and constraints across the complete signature. Check every determined formation requirement at definition time, even without callers. Keep obligations that depend on open parameters in the signature and check them when their arguments become known. Cache hits and unused declarations cannot bypass these checks.

| Use | Resulting host interface |
|---|---|
| `use pair_types` | Keep `T` and optional `.U` open. Use the default only if needed when instantiating the host. |
| `use pair_types<u8>` | Fix `T = u8` and use the default to fix `U = u8`. |
| `where X, use pair_types<X, .U = bool>` | Only `X` remains available to callers. The template's `T` refers to `X` and `U` is fixed to `bool`. |
| `use std.mem.alloc_params<>` | Explicit application fixes both defaults. The host no longer offers allocator overrides. |
| `use pair_types<>` | Reject the missing required `T` in the absence of other inference evidence. |

Preserve the presence of angle brackets. Treating `use std.mem.alloc_params` as `use std.mem.alloc_params<>` would silently remove the caller's ability to select an arena. Evaluate explicit arguments once each in source order and complete defaults in dependency order in the definition environment. Substitution of a `quote` binding preserves the legal runtime dependency without reading a pointer at comptime.

### 3.2 Renaming is part of the interface

In `as { A = B, alloc = b }`, the left side names an export of the template and the right side names its binding in the host. Apply the map simultaneously and retain unlisted names. Domains, defaults, and constraints follow the same binding map. Nested templates export the names resulting from composition.

For optional named slots, renaming also changes public argument labels. After `alloc_params as { A = OA, allocator = out_alloc }`, callers override the defaults with `.OA` and `.out_alloc`. Specialization arguments still use the original labels. Reject unknown source names, repeated mappings, duplicate final names, and collisions in the same host scope. Never merge slots based on spelling or equal types.

## 4. Interaction with allocator type inference

[Runtime-dependent types](../type/runtime-dependent-type.md) already illustrate `Vec<T, .allocator = arena.ref>`. The [API style guide](../style/api-and-modules.md) also shows the explicit `.A` form. Examples here retain `.A` so clause reuse can be evaluated independently.

We propose testing the general inference rule separately. When a later explicit argument has an independently known type `*B` and its formal domain is `*A`, use that evidence to solve an omitted `A` before filling defaults. Reject evidence that conflicts with an explicit `A` or an identity already fixed by the type. With no evidence, apply ordinary defaults. Inferring the allocator type alone cannot supply a particular instance.

Handwritten and imported clauses must yield identical inference results. Both follow [runtime substitution and environment delivery](../type/substitution-inference.md). Templates add no container fields, change no ABI, preserve normal-form heads, and leave cleanup responsibility intact.

## 5. Implementation and acceptance

Preserve template declarations, paths, explicit application, renaming, and source locations in parsing and HIR. Create fresh bindings during host signature formation and pass them to ordinary clause checking. Type identity and coherence use the expanded semantic interface. Diagnostics retain the use chain and point to the failing argument, template clause, and conflicting locations. Detect direct and indirect cycles on the active expansion stack while allowing repeated independent uses.

Cross-package interfaces must track referenced templates, definition-environment dependencies, and the expanded public signature. Recheck affected hosts and callers after changes to public labels, defaults, or constraints. Internal rearrangements that preserve the semantic interface preserve downstream type identity. A cache may reuse stable interface descriptions. Each use still needs independent bindings.

| Acceptance case | Expected observation |
|---|---|
| Rewrite the same declaration with handwritten and imported clauses | Compare public signatures, call diagnostics, type identity, error rows, and environment delivery plans. Both versions agree. |
| Export across packages and shadow `DefaultAllocator` | The default still refers to its definition-site declaration. An unresolved template name fails even if visible in the host. |
| Ordering, specialization, and composition | Exercise every form in Section 3, skipped overridden defaults, rejected forward references, nested variadic conflicts, and an unused instance violating a fixed requirement. |
| Two renamed uses and recovery | Introduce two groups in one signature and check labels and dependent domains. Reject obsolete labels, collisions, and cycles. Rechecking succeeds after correction. |
| `Vec`, `append`, and `Drop` with a real sysroot | Cross default and custom allocators. Force destination growth to fail with a custom destination and verify `AllocErr`, preservation of both containers, and exactly one cleanup for each. Reject cross-instance substitution. |
| Change a dependency's template | Vary the default, constraint, and label independently. Incremental and clean checks agree and recover after reverting each change. |

## 6. Decisions for review

1. **Should renaming also change call labels?** We recommend changing both. One function can then expose two optional policies and still have a direct handwritten equivalent. A public rename can consequently affect callers.
2. **Should the first version support contract fragments?** We recommend starting with `requires` checkable in the clause environment. For example, the shared `outcomes` of `Vec.try_push` and `Vec.push` mention `self`, the element type, and the allocator. Reuse would require explicit inputs and connections for those bindings, with each host checked under [function contract rules](../functions/contracts-and-effects.md). A later extension could draw on existing contextual interfaces. The initial design excludes capture by spelling and automatic generation of `try_*` or error-delivery wrappers.
