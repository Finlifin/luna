# Proposal 0021 — Evaluate attributes once and share checked results across stages

**Languages**　English · [简体中文](../../i18n/zh-CN/docs/proposal/0021-attribute-evaluation-and-consumption.md)

**Discussion draft v0.1 · 2026-12-30**　This proposal covers Flurry, its six builtin packages, the bootstrap compiler and Neo. It proposes decisions without changing the [current specification](../comptime/attribute.md) or implementation. See the [Neo consumer inventory](../../compiler-neo/docs/research/attribute-consumers.md) for source locations and reproductions.

Renaming a user constant from `note` to `volatile` can make an existing Stage-1 reject a pure function. Introducing a local variable before returning the result of `max_frame` can make the native driver miss the frame limit. Both refactorings preserve the value. Authors should need to answer just three questions.

1. **Where does it attach?** `^expr` decorates the next element. `.key expr` adds user data to the enclosing definition or module.
2. **What does it return?** Ordinary lookup, calls and comptime evaluation apply. A prefix returns a `meta.Object`. User keys are open. The public `attrs` API constructs official entries. Aliases, re-exports, constants and forwarding functions preserve values.
3. **Who interprets it?** `target'attribute` reads the locally merged object. Each official contract has one checking entry point. Layout, calls, verification, optimization and emission share its results.

**Invariant**　For a fixed target, substitution and build inputs, legal expressions returning the same ordered entries have identical reflection, checking and artifact semantics. Source locations may change diagnostics and dependencies. They grant no authority. Consumers can require different information without having to infer the meaning of an expression independently.

## 1. Three examples define the observable behavior

```flurry
pure comptime fn cache_line() -> meta.Object {
    let policy = attrs.layout.align(64usize);
    policy
}

^{ note: .public_api }
^{ note: .internal, revision: 2u32 }
^cache_line()
struct Header {
    .revision 1u32,
    ^{ wire: .little }
    count: u32,
}
```

Here `note` is `.public_api`, `revision` is `2u32`, and the field's `wire` stays out of `Header'attribute`. Layout and [meta's alignment query](../../library/meta/reflection/structure.fl#L1049) both see an explicit request for 64. A direct call, an alias or a generic function forwarding the same object gives the same result. The actual layout still depends on the fields and target ABI.

```flurry
const direct_passing = { label: true }
^direct_passing
effect echo(x: u32) -> u32;
```

This is an ordinary effect with a parameter. Substituting `^attrs.effects.direct_passing` triggers the zero-parameter check. The same principle applies to user bindings named `volatile`, `stable_since` or `attrs`. Imports and shadowing obey lexical scope.

```flurry
^attrs.pipeline.profile(.max_opt)
^attrs.codegen.max_frame(128usize)
mod codec {
    ^attrs.codegen.max_frame(64usize)
    pub fn bump(x: u32) -> u32 { x + 1u32 }
}
```

`bump'attribute` contains only the local 64. Its effective plan requests `.max_opt` and 64. A child request for 256 produces a frontend error citing 256, the inherited 128 and the target. If register allocation cannot meet the legal request for 64, artifact verification reports the measured size. The frontend establishes the obligation and the backend discharges it.

## 2. One input, two questions

### 2.1 Attachment and evaluation

Follow [Syntax and HIR](../compilation/syntax-and-hir.md). Record prefixes separately for each legal site, including declarations, file, directory and inline modules, parameters and clause parameters, fields, enum groups, leaf variants, payload fields, statements, arguments, pattern list elements, condition and match arms, and function types where admitted. Do not extend the grammar to arbitrary operands. Report exhausted budgets without truncating input.

- Separate prefix and configuration edges from semantic children. Give file roots module identity. Associate the prefixes on a cross-file `mod` declaration with the target module's contents. Apply file configuration first and declaration prefixes once thereafter. Re-exports do not duplicate attachments. Nested members do not leak to their parents.
- Evaluate in the lexical environment of the expression with the target's available substitution. Retain source order, target and expression spans, entry ordinal and generation origin. Use ordinary named and default arguments, generics, control transfer, resource and effect rules. Preserve argument evaluation count, order, moves and cleanup.
- Check every attachment reached by semantic analysis, even without a reflection reader. Existing staging rules govern unselected comptime branches. Diagnose non-object prefixes, invalid configuration and invalid references at their origin. An overridden expression must still be valid. Existing rules govern scheduling of independent expressions. Entries within one object evaluate once in source order.
- Keep the ordered result of each prefix. Object construction preserves named, positional, heterogeneous, nested and repeated entries, their original types and NF heads. Only top-level entries attach. Nested objects never activate their contents recursively. Ordinary configuration contributes a single user entry.

### 2.2 Local reflection and effective contracts

| Question | Input and order | Result |
|---|---|---|
| What was attached here? | Configuration in source order, then prefixes from nearest to farthest, each object's entries from first to last | Local merged Object. Last write wins for ordinary keys. No implicit parent, defaults or inferred flags |
| What obligations apply here? | The same entries, selected by the rules in §4. Only inheritable contracts consult parents | Checked facts such as minimum alignment, access mode, call requirements or the effective compilation plan |

**Proposed observable order.** Adopt the output order of [Object.merged](../../library/meta/data/object.fl#L239). Conceptually concatenate and remove each named entry with a later namesake, preserving positional entries. Thus `a₁, b, a₂` reflects as `b, a₂`. Neo currently produces `a₂, b`. The specification determines the winner. This choice affects enumeration compatibility. A reverse scan marking winners followed by forward emission takes expected linear time without invoking the library's nested loops.

**Reflection returns a value snapshot.** Given two pass prefixes A then B on one declaration, the plan executes A then B. The local reflected key retains the outer A. Reattaching that snapshot transfers A alone. To reuse both, keep and combine the original objects with `concat` or reuse a module policy. An explicit `merged` discards entries irreversibly. This draft adds no compiler-plan reflection API and never changes a reflected scalar to a list based on multiplicity.

A final dictionary alone cannot answer all queries. Reflection needs the winner, duplicate detection needs both locations, ordered extension needs every entry, and a frame constraint needs parent evidence. All four can use the same input.

## 3. Who can create an official entry?

### 3.1 Identity travels with the value

Use controlled `'builtin` bindings to construct official entries. Retain the [central binding layers](../code-organization/builtin-packages.md) and the constants and ordinary `pure comptime fn` API of `attrs`. Each public official key corresponds to one stable ID, a payload contract and a unique reserved Symbol. Constructors can compose entries and compute payloads freely. Recognition occurs at the binding layer. Use sites never inspect package names, function names, paths or HIR shapes.

- The public value remains an Object. Official entries participate in `len`, `key`, `EntryType`, `value`, `get`, iteration, freezing and reflection. A compact singleton representation must provide the same behavior in every Object operation. Merging must preserve official values.
- **Enforce reservation at Object writes.** Literals, configuration, dynamic Symbols, named argument collection and generated code cannot manufacture reserved entries. Public writes such as `replaced` and `set` cannot change an official payload in place. Use a constructor to supply a new whole entry. Copy, slice, concatenate, remove, replace ranges and forward while preserving surviving entries. Recheck the destination on attachment.
- This makes the [registry](../comptime/official-attribute-keys.md) precise and restricts dynamic editing. Ordinary identifiers remain legal. If converting a record to an Object would manufacture a reserved key, diagnose the conflict at conversion. Reading a Symbol grants no write authority. User metadata has the entire unreserved namespace with no obligation to use `attrs.metadata`.
- Each legal reserved key thus has one representation. IDs and public keys correspond one to one. Value identity still depends on ordered keys, types and values. Equivalent entries constructed at different call sites or via aliases are equal NF inputs. Locations and call stacks stay out of type identity. Equal objects must never gain different attachment privileges from hidden provenance bits.

### 3.2 Public markers and private declaration identities

Any package can forward the public `attrs.compilation.intrinsic_enum` marker. It permits [open operation tags](../pipeline-projection/intrinsics.md). The target pipeline chooses support by actual declaration and leaf identity. Calls still require unsafe.

Exclusive host operation families and language protocol identities belong to authorized builtin declaration bindings. Store them as a separate binding relation and check uniqueness, declaration kind, signature and conflicts. Even if bootstrap uses prefix syntax, consume these bindings at registration and keep them out of public attributes. Reflection, aliases, derivation and builders cannot copy private identity. In [0426](../../issues/0426-neo-intrinsics-inherit-builtin-privileges-and-dispatch/README.md), a same-named user enum cannot acquire a host implementation.

The worktree experiments with `BuiltinAttrId`, `val_builtin_attr` and `builtin_anchor` offer a starting point. Separate public attribute IDs from exclusive declaration bindings. Remove manual traversal of bounded constant chains. Dropping public markers from reflection and leaking private identities through reflection are opposite errors.

### 3.3 Alternatives

| Design | Benefit | Decision |
|---|---|---|
| Interpret string keys alone | Simplest Object implementation | Dynamic keys and edits could bypass constructors. Keep spelling for reflection and diagnostics |
| Require a direct official call | Cheap early recognition | Breaks constants, forwarding and re-exports. Establish identity at entry creation |
| Track a separate provenance label on Object | Allows ordinary data with reserved names | Adds rules to equality, freezing, editing and transport. Choose a reserved write boundary |
| Introduce a public Attribute type or register user callbacks | Could encode target constraints statically or allow open extensions | Requires conversions, plugin ordering and cache policy. Keep one Object and explicit library readers for user domains |
| Give every key dedicated syntax | Immediate recognition | Loses ordinary calls and composition. Keep only exclusive declaration identity at the binding layer |

## 4. One owner per official contract

The registry specifies stable ID, reflection key, payload type, targets, latest required stage, combination rule, checker and exported facts. Use one versioned data source to generate or verify mappings for Stage-0, Neo, the public library and documentation. Domain checkers retain layout, solving and code generation algorithms. Each group has one checking operation that may request other checked facts. Unknown reserved keys, mandatory contracts without handlers and unsupported target requests fail explicitly. Reflection-only entries require no emitter.

**Proposed combination rules.** Ordinary metadata follows override order. An official scalar or marker occurs at most once per target, with both sites diagnosed even for equal duplicates. This catches accidental copies and duplicate routes. To customize a preset, parameterize it or edit the object explicitly before attaching. Only the following specified cases repeat or inherit. Validate the type, domain and target of each occurrence, then combinations, parent constraints and target capabilities. Two attachments via aliases still count twice.

The table omits `__flurry_` and covers the current 44 keys plus `value_receiver` pending registration. Target and multiplicity choices beyond current documents are proposals.

| Contract and keys | Responsible check and published fact |
|---|---|
| Lifecycle　`stable`, `stable_since`, `experimental`, `deprecated`, `deprecated_reason`, `deprecated_since` | Declaration interfaces consolidate version and status. A version implies stability, incompatible with experimental. Deprecation details require deprecation, which can coexist with stability. Both version constructors use decoded strings. [type_id](../type/type_id.md) obtains its fallback separately |
| Metadata　`metadata` | All user metadata sites. Reflection only, ordinary override, nested Object preserved |
| Representation　`packed_mode`, `align`, `enum_base_type`, `enum_width`, `enum_discrete_tag`, `enum_dst` | Nominal headers validate applicable requests on structs, fields, enums and newtypes. Check alignment, packing exclusions, width, base type, patterns and DST consistency. Layout and place access share the constraints |
| Access　`volatile` | Structs, newtypes and fields. Projections preserve restrictions and forbid safe escape as a plain field pointer. Verification, alias analysis and emission share access facts. Distinguish a whole value containing volatile data from a particular volatile field |
| Calls and stages　`abi`, `comptime_phase`, `value_receiver` | Signature checking publishes calling convention, trait member phase and receiver contract. Keep the current phase rule until [0020](0020-independent-comptime-traits.md) is adopted, then retire it together. Check receiver requirements independently of purity tier |
| Effects and purity　`direct_passing`, `effect_strategy`, `purity` | Check zero arguments, non-async and continuation restrictions on operations. Check effect or function strategy against capture mode. A runtime purity request requires proof before optimization can rely on it |
| Derivation, patterns and templates　`derivation_default`, `pattern_stable`, `quote_fn_template_for_match_arms`, `quote_fn_template_allow_non_exhaustive_instance` | Check strategies, case views, templates and instances respectively. Select defaults by trait instance and visibility. Require the stability protocol before reusing views. Relaxing an instance preserves final exhaustiveness |
| Construction macros　`macro_kind`, `macro_variadic`, `macro_grammar` | Check a full descriptor. AST reads variadicity, PEG requires grammar, tokens and source reject extraneous fields. Preserve grammar origin. Aliasing cannot change mode |
| Inlining and ISA　`inline_always`, `inline_never`, `cold`, `target_feature` | Runtime functions. First two mutually exclusive, cold independent for placement. Repeated features accumulate with target validation, closure and deduplication. Reject incompatible enables and disables including implications. Calls, coercion, inlining and both backend paths share one result |
| Operations and projection　`intrinsic_enum`, `pipeline`, `pipeline_projection` | Enum marker as in §3. Mark a valid comptime protocol entry. Project selects a single protocol on fn, static or mod, overridable by a child. [Frontend projection](../pipeline-projection/declarations-and-interfaces.md) establishes the interface. Concrete IIR callbacks implement only the artifact step of the selected protocol |
| Ordered extensions　`pipeline_with_rules`, `pipeline_with_pass`, `pipeline_schedule` | Functions and module defaults. Check descriptors, anchors, input IR and applicable atom. Append in scope and source order, preserving duplicates. Running a pass twice can differ from running it once |
| Pipeline options　`pipeline_profile`, `pipeline_joint_ra_sched`, `pipeline_multiversion` | Functions and module defaults. A child replaces the whole option. Preserve variant order and validate target, duplicates and dispatch. Data atoms do not gain function variants |
| Placement　`pipeline_hydrate_group`, `pipeline_section`, `pipeline_align_section` | fn, static and mod, child overrides. Validate names and section alignment. Explicit section takes precedence over default cold placement. Section alignment leaves type layout unchanged |
| Stack and entry　`codegen_max_frame`, `naked` | Functions and modules may set a positive frame cap. A child may maintain or tighten it. Naked applies locally to unsafe functions and requires evidence of no automatic prologue or epilogue. A byte threshold alone cannot prove this |

**Inheritance follows definition ownership.** Package configuration → outer modules → inner modules → declaration. Module defaults reach only applicable descendants. A module pass skips statics but a pass attached directly to a static fails. Imports, call edges, impl mounts and generic use sites do not transfer policy. Cross-domain specialization follows the separate dependency rules of [0013](0013-pipeline-projection-and-native-compilation-stack.md). A downstream re-export never changes the policy of an upstream definition.

**Three compatibility decisions require explicit agreement.**

1. The [attribute document](../comptime/attribute.md) limits its ABI example to runtime functions and C. The library uses [C-layout structs](../../library/std/io/vectored.fl#L14) and [Windows system declarations](../../library/std/hal/windows.fl#L43). Explicitly allow supported target conventions for runtime functions and function types, and only `.c` representation for structs and unions. Check empty effect rows, FFI representability and aggregate layout separately. An existing whitelist cannot establish target support.
2. The bare-key example in [projection interfaces](../pipeline-projection/declarations-and-interfaces.md) conflicts with reserved-key governance. Use `attrs.compilation.project` and remove private native spellings and unknown-domain fallbacks. Proposal 0013 lists five anchors and the [registry](../comptime/official-attribute-keys.md) lists eight. Register eight, publish target capabilities and reject unsupported requests.
3. Preserve scalar constructor results, ordinary override for reflection and the ordered extension semantics of 0013. Remove implicit pass deduplication from plan construction. If duplicates are to be forbidden, diagnose them during combination and update the registry and tests together.

## 5. Where the compiler converges

### 5.1 One entry point and explicit boundaries

This is an internal query model. Each call can wait on existing queries. The implementation may materialize columns on demand without copying a full Object. It adds no public API.

```text
syntax / generated input
    -> HIR attachments(target)
    -> evaluate(target, substitution, build inputs) -> ordered entries
        -> local_object(entries)                   -> comptime reflection
        -> check(group, entries, parent facts)     -> published facts
            -> signature / layout / verification / projection / codegen
```

| Layer | Owns | Remove |
|---|---|---|
| Syntax and HIR | Target, expression, order and origin. Instantiation, snapshots, hashing and dumps traverse the same attachment edges | Node-specific indexing tricks to skip attributes |
| Base, pool and comptime | IDs, ordinary ordered Objects, reserved writes, freezing and relocation through the VM | Special values lost during generic Object operations, custom expression evaluators |
| Elab | One attribute module for queries, evaluation, merging, dispatch and composition diagnostics. Domain modules provide their checks | Constructor inspection in `infra_attrs.apply`, package-name fallback, effect dispatch by name and token reads for stable_since |
| FCU | Query state, dependencies and published facts. Store common flags in declaration or member columns, rare payloads by index, reflection separately from source locations | Reopening a Binder at every call and reconstructing facts from source after mounting |
| Driver, verify and IIR | Driver requests derivation and projection, verify consumes access facts and proof obligations, IIR carries checked call, memory and artifact requirements | Const scanning for derivation, HIR queries for volatile, driver argument decoding and discarded profile results |
| Pipeline and backends | Plan, fulfill and report based on checked domains, policies, bounds and capabilities | Independent source decoding, repeated inheritance and private aliases with silent defaults |

**Dependency direction.** Shared records use existing lower-layer declaration, type, value and stable enum identities. Elab has no dependency on driver, pipeline or a specific backend. The build session supplies explicit capability descriptions for frontend checks. Pipeline converts checked descriptors into its own handles at the boundary. Verify can run without FileHir. Domain algorithms stay in their modules, avoiding one large switch.

### 5.2 Bootstrap and cycles

Under the [current scheduler](../../compiler-neo/driver/src/jobs.fl#L922), derivation expansion precedes the full FCU. Signatures and layouts precede bulk constant initialization. Moving all evaluation to one global barrier introduces reverse dependencies.

1. Establish modules, declaration skeletons, lexical bindings, generic parameter domains and authorized builtin bindings. Assign traceable origins to strategies and pending generated items. Layout and implementation selection remain open.
2. Use existing [FCU queries and the wait graph](../compilation/fcu-architecture/02-fcu-and-concurrency.md) to request constants, signatures and comptime bodies on demand. Use the ordinary call engine. Central binding primitives produce foundational official entries. Their constructors' signatures cannot depend on the same incomplete declaration.
3. Default derivation needs facts about strategy declarations. Establish candidate heads and pending generation obligations, publish generated declarations after selection, then close the related impl sets. Lookups depending on open sets must wait. Never cache provisional absence as a negative answer. Report a cycle if a strategy requires the implementation it would generate.
4. Obtain required facts before publishing signatures, representations and projection interfaces. Validate statement and argument sites in their scope. Before checking completes, discharge outstanding checks for reached sites with no readers. The backend can discharge obligations without rewriting a published public type.
5. Generators submit ordered Objects and generation locations. If [AttributeSpec](../../library/meta/definitions/fields.fl#L122) continues to accept paths and arguments, resolve them in a captured lexical environment. Diagnose a missing environment. A path cannot confer authority. Builders lacking support must continue to reject attributes explicitly.

**A difficult cycle.** Suppose a prefix on T calls F, which requests T's layout. If F can return layout requirements, layout must wait for F while F waits for layout. Treat ordinary prefixes on the same target as whole-value dependencies. Report `layout(T) → prefix(T) → F → layout(T)`. This can reject introspective functions that would return only user keys. Explicit user configuration has a known key and can defer its value independently of layout. Only language-defined independence can remove an edge. Name scanning, optimizer success and cache state cannot affect legality. A finer statically provable return contract could be considered separately.

### 5.3 Generics, concurrency and failure

- **Once** means one evaluation per effective attachment in a semantic request. Two source occurrences each evaluate. Readers share committed results. Observable diagnostics and effects commit once with the transaction. Reuse across instances, builds or unrelated calls requires existing purity and dependency rules to permit it.
- Validate generic definitions as far as possible, keeping stable residuals and obligations for substitution, then discharge them before publishing an instance. Facts that determine a global candidate set or declaration kind must be settled before that set closes. Visiting one instance cannot change global selection. Use the original NF head and full arguments. Local data on a transparent alias cannot change the underlying type's identity. Explicit instance overrides require an existing language target.
- Key attachments by definition, target kind, stable member path or local occurrence, substitution and necessary lexical environment. Shared cores alone do not imply runtime-dependent type equality. Use only legal comptime identity inputs, never runtime values. Never freeze live inference variables, value references, candidate transactions or waiters.
- Distinguish unstarted, active, waiting, completed and failed requests. Local recursion and cross-thread waits use the same dependency graph. Failed candidates roll back local observations and diagnostics. Cancellation releases waiters. Edits permit retry. Only proven absence produces an empty object. Missing source, pending work, cycles, budget failures and version mismatches cannot masquerade as absence.

### 5.4 Stress tests for the boundaries

| Choice | Alternative and benefit | Decisive counterexample |
|---|---|---|
| Share ordered results of each attachment across checks | Run a separate query per key to minimize each result | A constructor supplying two constraints would execute twice. Read order cannot determine diagnostics. Index the result by key if needed |
| Evaluate on demand with validation deadlines | Eager evaluation simplifies diagnostics. Fully lazy evaluation saves work | A generic field attribute may need T, while an unread `^1u32` still requires a type error. Use input availability to set deadlines |
| Reflect locally and inherit explicitly | Reflecting final policy makes it easy to inspect effective values | A shared function can have different projection policies. Including those would give declaration reflection a reverse dependency on code generation. Tools can display both separately |
| Separate ordered addition from scalar values | Universal override is simple. Universal lists retain all duplicates | Override loses passes. Lists change the domain of `get(key, T)` with multiplicity. Only combination checks need occurrence history |
| One registry with checks grouped by domain | A monolithic interpreter is easy to search. Per-pass ownership maximizes flexibility | A monolith needs backend dependencies to check signatures. Per-pass interpretation splits profile decisions. Registry data routes requests and domain functions return reusable decisions |
| Publish stable conclusions and retain necessary reflection inputs | Flags alone are compact. Full HIR is convenient for replay | Flags cannot reflect heterogeneous data. Full HIR defeats source-free mounts. Save unspecialized residuals and checked facts for their respective queries |

**Trace one edit.** Change the module profile in §1 to `.release_small`. Module entries and effective policy change. The inheriting `bump` needs a new plan, but its local reflection, signature and frame cap stay unchanged. A sibling overriding the profile can stop at an unchanged result. An equivalent `let` rewrite of the constructor permits both paths to stop after revalidation. An invalid profile must fail checking without reusing a previous success. Restoring the source must succeed and clear the diagnostic.

## 6. Verification and emission must trace back to the same fact

| Case | Required connection | Commonly missed control |
|---|---|---|
| volatile | Type and field facts → place projection → BodyIR access → P0 and memory restrictions in IIR, FlowIR and LLVM | By-value read, nested field, cross-package newtype and plain pointer escape. A purity rejection cannot prove volatile loads or stores. Test ordinary access separately from explicit intrinsics |
| target_feature | Target baseline and function closure → direct calls, coercion, inlining and emitted features | Unsafe may discharge a call precondition. It cannot allow instructions to be inlined into an unequipped caller. Check cross-CGU and warm paths. See [official rules](../comptime/official-attribute-keys.md) |
| ABI, representation and version | One checked request serves layout, calls, FFI, reflection and identity | `stable(.since = v)` and `stable_since(v)` use identical decoded values. Check offsets, symbols and identity beyond source tokens |
| Profile, limits and projection | Discovery publishes the same descriptor that CGU construction consumes. Verify the finished artifact | [0466](../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) must inspect the selected function and an unaffected neighbor. Compare legal and excessive public max_frame requests, unselected callbacks, failures and artifact rollback |

**Incrementality and images.** Observe attachments, resolution and negative lookups, executed constructor bodies, constants, defaults, substitutions read, parent policies, build inputs and capability versions. Separate dependency changes from result changes. An equivalent constructor edit permits early cutoff after revalidation. Location-only changes refresh provenance. Enumeration changes invalidate readers of that order. Unobserved user metadata alone should not force machine code regeneration.

Persist necessary local objects, replayable stable residuals, required facts, module policy and relocatable origins across packages. Downstream users should not need the original FileHir. Version registry, object encoding, declaration image and derived caches. Check IDs, domains and payloads on load. Rebuild or reject incompatible versions. Fingerprint stable definitions, full types and values, order, target and relevant inputs. Include inline policy, group names, callback and extension implementation dependencies. Exclude temporary group numbers, process-local indices and positions. Executing a callback requires observing its implementation separately from its declaration.

**Cost.** Share an empty result when both local and inherited inputs are empty. Even an unannotated child must observe a parent policy. Materialize the reflected Object on demand, use direct flags and shared list segments, and separate cold origin data. Avoid copying ancestor lists into every child. Measure entries, VM executions, repeated read costs, image size, invalidation sets and peak memory without skipping checks.

**Diagnostics.** Distinguish expression failure, illegal write, invalid target or payload, combination conflict, dependency failure and inability to deliver. Point to the prefix or argument, with related locations for the target, conflicting occurrence, inherited policy or generation site. Preserve the earliest cause instead of collapsing errors into missing dependencies. Use stable S-expressions to trace a target to local entries and effective facts. Private bindings appear only in internal debug views.

## 7. Migration and decisions

1. **Pin observable behavior.** Use the real sysroot for §1 and the controls in the [inventory](../../compiler-neo/docs/research/attribute-consumers.md). Identify legacy differences explicitly. Reserve raw key fixtures for negative and encoding tests.
2. **Teach both compilers the representation before switching the library.** Share contracts for stable IDs, public entries and exclusive bindings. Verify Object operations, NF, re-exports and image round trips. Carry intrinsic_enum and parameterized align end to end. Never promote old strings into trusted entries during image loading.
3. **Connect attachments and queries.** Resolve skeletons, derivation, bootstrap, residuals and recovery. Then migrate signatures, layout, versions, macros and reflection. Switch one contract at a time, with only one authoritative path per version. Comparison runs cannot fall back to the old interpreter on failure.
4. **Migrate through observable behavior.** Follow volatile to machine accesses, ISA to inlining and pipeline requests to actual artifacts. Delete old scans, private spellings and silent defaults as each group switches. Update normative bilingual documents, libraries, examples and tools together.
5. **Check convergence.** Adding an official contract requires identity registration, a public constructor, the owning check and the necessary fact consumers. It must not introduce HIR searches, evaluators or another string table. Adding ordinary domain metadata requires only user library changes.

For each group compare direct and equivalent expressions, unrelated namesakes, repetitions, conflicts and recovery after correction. Cover local and mounted input, serial and parallel execution, cold and incremental builds, generated and handwritten sources, bootstrap and self-hosting. Check verifies the interface and all decidable obligations even without code generation. Build verifies delivery. Missing capabilities must be diagnosable.

**Decide first** on reserved writes, official multiplicity, reflection order and granularity of early dependencies. These choices determine editing compatibility, preset composition, enumeration and forwarding behavior, and which introspective programs form cycles. Storage and scheduling can evolve within those contracts.
