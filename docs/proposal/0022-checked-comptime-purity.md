# Proposal 0022 — Checked purity for comptime functions

**Languages**　English · [简体中文](../../i18n/zh-CN/docs/proposal/0022-checked-comptime-purity.md)

**Discussion draft v0.1 · 2026-12-30**　Implement after [0020](0020-independent-comptime-traits.md). This draft proposes changes to the [current trust and caching rules](../comptime/purity-and-normal-form.md). The examples describe the proposed checks.

A typesetting library reads the configured glyph cache capacity. The application wants a warning when it chooses the default. Checking a type that depends on the capacity should never print that warning.

```flurry
pure comptime fn configured_capacity() -> ?u32 {
    build.features.get(.glyph_cache, u32)
}

comptime fn select_capacity() -> u32 {
    configured_capacity() match {
        capacity? => capacity,
        null => {
            meta.compilation.warn("Using the default glyph cache capacity");
            256u32
        },
    }
}
```

**Use `pure comptime fn` when the answer is all the caller needs.** The function may read inputs the compiler can account for and change its own working state. Given the same complete inputs, it must give the same answer and leave no other observable change. The compiler checks that promise.

**Use `comptime fn` when doing the work matters.** Put the call to `select_capacity()` where the warning belongs. Bind its result once if several consumers should share that decision. Two separate calls still make two decisions. Compiler retries, reflection readers and cache hits do not create new source calls.

These are the only two forms authors need. The compiler tracks dependencies and decides when to reuse results. It may run a valid pure function every time. An unprovable `pure` promise is a compile error even with caching disabled.

## 1. What crosses the call boundary?

### Inputs include the context a function reads

[Build features](../../library/build/info/package.fl) belong to the defining package instance. A helper in `layout` still reads the configuration of `layout` when called from `editor`. [Type.fields](../../library/meta/reflection/members.fl) filters fields by caller visibility. Both are valid pure computations. Passing through an alias or a helper preserves the origin of each read.

A managed read has a provider that fixes the answer for the relevant snapshot and can identify what was read. The compiler may conservatively depend on that entire snapshot. An untracked clock or a live file read does not qualify. When a tool needs such an input, obtain it in an authorized build task and pass the resulting value to the pure computation. A build that should reproduce a timestamp can supply one explicitly.

### Local mutation stays local

```flurry
pure comptime fn capacities(primary: u32, fallback: u32) -> meta.List<u32> {
    var choices: meta.List<u32> = [];
    choices.push(primary);
    if fallback != primary {
        choices.push(fallback);
    }
    choices
}
```

[`List.push`](../../library/meta/data/list.fl) writes through its value-reference receiver. Here `choices` belongs to this call. Returning the completed list is sufficient. Replacing `push` itself with a previously returned `void` would lose its write. The same distinction applies to a fresh closure used as a local counter and a shared counter supplied by the caller.

For example, the following method is rejected. Removing `pure` is the intended way to expose the update. Callers that want a pure interface can instead return a new value.

```flurry
struct Counter {
    enabled: bool,
}

impl Counter {
    pure comptime fn toggle(self) {
        self.enabled = not self.enabled;
    }
}
```

Report the write, trace `self` to the caller, and point to the `pure` declaration. Writing a value and later restoring it still counts as a write. The same check follows indirect calls and captured aliases. A local name alone proves nothing about the state it reaches. Returning a frozen value must preserve [sharing inside the snapshot and independence across materializations](../comptime/index.md#L412).

### Failure is possible

An ordinary error result is an answer. A deterministic compilation failure such as [division by zero](../../library/meta/int_ops.fl) ends the computation with its diagnostic. Neither termination nor success is guaranteed. Preserve required calls even when the value is unused. Do not move a failure out of an unselected branch. A warning followed by a normal return is an additional output and belongs in an ordinary `comptime fn`. A pure helper may return a [diagnostic value](../../library/meta/diagnostics/mod.fl) for that caller to emit.

## 2. How the compiler checks a promise

Check the body with its prepared arguments. To check a **call expression**, also include every operation required to prepare it, in the existing evaluation order. This distinction applies recursively. A pure callee cannot hide a warning in an argument or a default from the enclosing checker.

Consider the [stateful selector](../functions/comptime_fn.md#L2498) that supplies `bool` for the parameter and `u8` for the result. Both annotations say `select()`. The two calls advance the same closure. Even if the body simply returns `7`, prepare both domains, keep the resulting signature and deliver the advanced state. A suspended call resumes at its next unfinished operation. A new call gets fresh preparation state. Keep [clause defaults and `defer`](../comptime/purity-and-normal-form.md) at their prescribed stages.

### Follow behavior through calls

1. **Summarize what a callee can do.** Record managed reads, writes relative to receivers and captures, calls through parameters, failures and outward actions. At each call substitute actual arguments. A write to the fresh `choices` above disappears from the outer summary. A warning in the same helper still propagates. Only operations with checked behavior may be treated this way. Unknown host operations remain opaque.

2. **Distinguish storing a callback from invoking it.** [`from_fn`](../../library/meta/iterator/mod.fl) can build an iterator with an arbitrary producer. `next` executes it. Check capture initialization when it happens. A function that calls an unknown callback needs a sufficient callable contract or a concrete checked target. One run over an empty list proves nothing about later calls.

3. **Keep public promises explicit.** Follow [0020](0020-independent-comptime-traits.md) to lock the member source before checking purity. Check default bodies, overrides and derived implementations against the same requirement. Never retry lookup after a purity error. A `comptime trait` gives its methods no implicit purity. A fixed helper can supply a checked summary across packages if the consumer depends on that summary. An open call can rely only on what all legal implementations guarantee.

4. **Check every permitted path.** Discharge what is known at definition time. Carry legitimate unresolved obligations with generic residuals and discharge them before relying on a specialization. Check branches without running their effects. Solve recursive groups together with conservative finite summaries. Recursion supplies no termination proof. An unresolved obligation at a required boundary rejects the pure use. A missing cache record merely costs another evaluation.

This changes the [current blanket exclusion of impure helpers](../comptime/purity-and-normal-form.md#L380). A checked enclosing computation may absorb local updates. A plain `comptime fn` receives no independent memoization privilege. The compiler must preserve all effects of calls actually required by the source, including repeated writes inside a fresh evaluation.

### Other contracts keep their meaning

- A [quotation](../cmtt/quotation-and-stages.md) may contain runtime I/O. Check the generator's own evaluation, including splice operands. Preserve the generated code's runtime obligations.

- A stable pattern observation needs evidence for the selected view methods and any operations they call, including element equality. Retire the [automatic stability of comptime views](../control-flow/pattern-matching/index.md#L1696). Without evidence, preserve sequential observations and require coverage valid under re-observation.

- Preserve opaque normal-form heads, [PTC's audited equalities](../type/propositional-constraints/theory-solvers.md) and runtime purity rules. An empty effect row alone proves none of the comptime guarantees.

## 3. When the work itself matters

An ordinary `comptime fn` is the escape hatch for updating a caller, reporting a warning or interacting with an authorized tool. Use an explicit `comptime` block at the point of execution when its placement matters. To share the expensive part, pass the tool's output into a pure helper. If the checker cannot prove a helper safe to call here, run it in the ordinary caller and pass its result as an argument. This draft adds no unchecked assertion of purity.

A [candidate trial](../compilation/candidate-solving.md) owns temporary state and can discard it. It cannot publish a warning, register a declaration or start an external action. If selection requires such an action, use an explicit projection or supply evidence before selection. A successful cache hit must obey the same restrictions. One attribute attachment under [0021](0021-attribute-evaluation-and-consumption.md) remains one logical evaluation across all readers.

**Tasks can reuse complete deliveries.** Change the [pipeline example](../pipeline-projection/backends-and-artifacts.md#L108) to an ordinary `comptime fn` wherever it invokes the host or publishes artifacts. Keep its `void` interface. A task may collect outputs privately and publish the verified bundle atomically. On a hit it must restore the code, entry associations, conformance evidence and dependencies. A successful check without artifacts cannot satisfy an artifact request.

Recheck authorization independently. A refused request may change control flow. A generator can inspect a declaration it just staged, so preserve ordering, owning module and generation site. Discard failed provisional outputs. A task with uncontrolled external actions must run when required. The compiler cannot promise to undo arbitrary host I/O after a crash. These rules apply to all task providers, including [host invocation](0002-meta-runtime-invoke-and-layered-execution.md).

## 4. What a cache hit has to preserve

**For the same request and logical limits, turning caching off must preserve the program's answer, required failures, diagnostics and delivered artifacts.** Apply this test to the VM, enclosing semantic queries, resident requests and package images. Disabling only an inner cache cannot protect a required action if the outer query skips it. Carry that obligation outward until an owner can fulfill it.

### 4.1 Follow the branch that ran

Suppose a package switches between two feature keys and uses 256 when the chosen key is missing. Only the resulting capacity goes downstream.

| Build | Read | Answer | What changes |
|---|---|---:|---|
| 1 | Switch selects `x`, present with 256 | 256 | Record the switch and `x` |
| 2 | Switch selects `y`, absent | 256 | Replace the reads with the switch and absence of `y`. Downstream may stop here |
| 3 | Same switch, `y` added with 512 | 512 | Recompute the consumers of capacity |

Follow [0019](0019-project-configuration-and-incremental-builds.md) for projections and package origins. Preserve child dependencies on hits. If validation can execute a child, validate its controlling reads first and abandon the old path on a change. A lookup that used the second group in 0020 depends on the absence of a viable first group. Pending evidence remains pending. Publish the answer and its new observations together.

### 4.2 Equal maps can give different answers

Insert `(x, 1)` and `(y, 2)` into two [`meta.Map`](../../library/meta/data/map.fl) values in opposite orders. Their `ComptimeEq` and `ComptimeHash` agree. `keys()` returns different lists. Even a search returning `true` for both may take more steps in one order.

First validate the declaration, formed signature, substitutions, selected implementations and relevant context. Use the protocol identities from 0020 for `ComptimeHash` and `ComptimeEq`. Hash selects candidates and equality checks collisions. **A match also requires indistinguishable inputs for this computation.** Start with the complete frozen representation, including order, binding identities and sharing. Narrow it only with proof covering results, dependencies, failures and logical cost. If evidence is missing, evaluate normally. Authors keep their natural definitions of equality.

### 4.3 Charge the computation once

A body costs ten steps. Hashing costs one and each comparison costs one. With eleven steps left, an empty bucket permits success while a warm bucket can fail after one comparison and the [required ten-step debit](../compilation/fcu-architecture/03-body-ir-and-comptime.md#L2171). Bucket contents can depend on worker scheduling.

Replace the [shared budget for key operations](../comptime/purity-and-normal-form.md#L381) with a bounded compiler budget for **optional** probes. Charge each logical invocation as on a cache-free run, including a hit. Explicit source calls to equality and hashing keep all ordinary costs and failures. Reuse requires compatible depth, memory and other limits. If a caller with a smaller budget could fail earlier, evaluate independently unless the compiler can restore the exact sequence of events up to that failure.

A protocol binding alone cannot authorize a probe. Require a ready, checked implementation whose writes are confined to private probe state, such as the accumulator of a [hasher](../../library/meta/data/hashing.fl). Run it on isolated snapshots. A probe may neither publish effects nor add waits to the program's dependency graph. On re-entry, pending work, limit exhaustion or failure confined to the probe, discard the entire attempt and evaluate the original request. No negative answer is learned. This explicitly makes errors arising solely from optional optimization unobservable. Errors in required signature formation, implementation checking and source evaluation still propagate.

### 4.4 Preserve the owner of each result

One producer may serve several consumers of the same query. Cancelling one leaves the others running. Rebind diagnostic origins to each logical use and deduplicate by that use. Revalidate cached failures before reporting them. Waiting, cancellation and missing evidence never stand for a completed answer. For [persistent queries](../compilation/incremental-queries.md), version the contracts and rebind stable identities. A missing observation record cannot certify an empty read set.

## 5. Migration and acceptance

After 0020, teach Stage-0 and Neo to compute the same summaries for bound operations, bodies and selected implementations. Use the same checks for interpreted expressions and VM invocations. Audit the six builtin packages with real callers before enforcing the new promise. Preserve local builders, separate reporting from calculation, and move host execution to ordinary callbacks. Version package images and invalidate records that depended on the old trust or budget rules.

Compare cache-free, cold, warm and edited builds with one and multiple workers. The following are proposed acceptance cases.

| Case | Required observation |
|---|---|
| Omit the capacity, bind one selection and read it twice | One warning. Two distinct selection sites retain their own origins. A discarded candidate emits none |
| Local list, caller counter, unknown callback | Accept the builder, reject the pure writeback, report an unproved callback at the use requiring purity |
| Suspend between selector calls | Resume with the same state. Obtain `bool`, then `u8`. A second call starts fresh |
| Reverse map insertion order and force hash collisions | Preserve both key orders. With a ten-step body, budgets of nine and ten fail and succeed respectively, regardless of bucket contents |
| Change the branch without changing capacity, then add the missing feature | Observe 256, 256, 512. A second concurrently mounted instance keeps its own values |
| Check, request code, cancel one consumer, then fail during publication | Checking alone supplies no code. The other consumer can finish. A failed attempt publishes no partial bundle |

## 6. Questions for reviewers

1. Is there a real use that needs to emit a warning from a pure API and cannot return a diagnostic value to an ordinary caller? Allowing that would make every wrapper responsible for preserving the output.

2. Can a library expose a useful stateful abstraction that the local write rule cannot express across an open interface? A concrete example would help decide whether a public contract for receiver-only updates is worth adding.

3. Can any program observe an optional cache probe under these rules? A counterexample should compare the same source request and logical budget with caching on and off.
