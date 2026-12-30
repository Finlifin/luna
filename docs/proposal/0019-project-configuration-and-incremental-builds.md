# Proposal 0019 — Flurry Project Configuration and Incremental Builds

**Languages** · English · [简体中文](../../i18n/zh-CN/docs/proposal/0019-project-configuration-and-incremental-builds.md)

**Discussion draft v0.2 · 2026-12-29**　This document records the design direction, implementation progress (Stages A–D implemented across `library/build`, Stage-0 `compiler/`, and self-hosted `compiler-neo/`; Stage E external sourcing pending), and acceptance criteria. **All CLI references are illustrative. The CLI refactor in the other workspace owns commands, arguments, output and interaction.** Project management stays in the single `luna` executable.

Suppose an editor called `editor` depends on a typesetting library called `layout`. The author starts computing the glyph cache capacity with a function. The result is still 256. The next build should recheck that function, mount a fresh `build` module and reuse the verified typesetting code. If the capacity changes to 512, the compiler should be able to identify the constants, functions and artifacts that consumed it. A concurrent build can still use 256.

Together these cases define the contract. **Configuration consists of ordinary Flurry values. Each build gets an isolated mount. Reuse depends on the inputs actually consumed.**

## 1. Established boundaries and current implementation

- `package.fl` is a complete Flurry source file. Project discovery selects the configuration root and expected exports. The ordinary frontend handles parsing, name resolution, type checking, elaboration and comptime evaluation.
- luna bootstraps `builtin`, `meta`, `build`, `attrs` and `verification` with normal prelude rules, including provider self-exclusion. Configuration can use `build.util` before the application dependency graph exists. Access to `std` remains explicit. Declaring it for the application does not make it available during configuration.
- Each build mounts a fresh `build` module. Common configuration shapes progressively acquire named types. Additional information remains in `meta.Object`. Once configuration succeeds, luna binds the selected instances' data to `build` for package sources to read.
- [Packages and Umbrella](../code-organization/packages-and-umbrella.md), [Configuration, Scripts, and Builds](../code-organization/configuration-and-scripts.md) and [Builtin Packages](../code-organization/builtin-packages.md) govern ownership, staging, visibility and input dependencies.

The [build library](../../library/build/lib.fl) already exposes package graphs, targets, tasks, generated artifacts and contextual queries. The [Stage-0 manifest evaluator](../../compiler/pkg_manifest/src/manifest.rs) accepts a subset of constant expressions. The [self-hosted driver](../../compiler-neo/driver/src/semantic.fl) captures [BuildInputs](../../compiler-neo/elab/src/build_inputs.fl) before analysis. Its [project cache](../../compiler-neo/driver/src/project.fl) includes the mode and effective ISA features in the sysroot key. These pieces still need to be connected along the path below.

## 2. The package author's interface

### 2.1 Start with common fields

We propose author-facing types `Package`, `Dependency` and `Source` in `build.package`. They describe requests. The resolved `PackageId`, `PackageManifest` and `PackageGraph` continue to describe concrete packages and edges. Authors need no provider IDs, topological order or content digests up front.

A minimal library defaults to `src/lib.fl`. Default fields let authors omit empty task graphs and extension objects.

```flurry
use build.package.Package;

pub const PACKAGE = Package {
    name: "layout",
    version: "0.1.0",
}
```

In `editor/package.fl`, the dependency has a typed source and alias. The typesetting library defines its own cache parameter in an open set of fields.

```flurry
use build.package.{Dependency, Package, PackageKind, Source}

pure comptime fn cache_size(compact: bool) -> u32 {
    if compact { 64u32 } else { 256u32 }
}

pub const PACKAGE = Package {
    name: "editor",
    version: "0.1.0",
    kind: PackageKind.binary_app,
    dependencies: [
        Dependency {
            alias: "layout",
            source: Source.path("../layout"),
            features: { glyph_cache: cache_size(false) },
        },
    ],
    extra: { docs: { theme: .paper } },
}
```

The example selects an executable with the default entry `src/main.fl`. The following draft fields suffice for both examples. Reuse existing library definitions wherever they already serve the same role.

| Location | Proposed type and default | Validation boundary |
|---|---|---|
| `Package.name`, `version`, `namespace` | `str`, `?str`, `?str`, the latter two default to `null` | Validate names, version syntax and namespaces during normalization |
| `Package.kind` | Existing `PackageKind`, defaults to `library_pkg` | Kind selects the default root independently of incidental files in the directory |
| `Package.entry`, `targets` | `?str` defaults to `null`, named target list defaults to empty | Reject conflicting roots for the same target |
| `dependencies`, `dev_dependencies` | Empty `meta.List<Dependency>` | Check alias uniqueness and scope |
| `Dependency.alias`, `source` | `str`, payload enum `Source` | Distinct variants for local paths, member references and explicit sysroot dependencies |
| `Dependency.version`, `optional` | `?str` defaults to `null`, `bool` to `false` | Check version constraints and compute optional edge activation separately |
| `Dependency.features` | Empty `meta.Object` | Package parameters accepted by the provider, retaining the type of each value |
| `Package.extra` | Empty `meta.Object` | Tool-specific data kept separate from package parameters |

`Source.path("../layout")` resolves relative to the declaring manifest and can refer to a sibling. Generated artifacts must stay inside the output root. [build.util.BuildPath.relative](../../library/build/util/mod.fl) can check relative output paths. The two path domains have different rules.

### 2.2 Gradual typing of configuration fields

1. **Type the closed shapes first.** Misspelling `dependencies`, passing an integer alias or selecting conflicting sources should give a diagnostic at construction or validation, pointing to the expression. Common targets, link options, tasks and artifacts can adopt existing types from `build.targets` and `build.tasks`.
2. **Preserve types in open fields.** Tools consume their own keys under `extra`. Extensions cannot override core fields or implicitly create compiler options, dependencies or tasks. Ordinary Object ordering, duplicate keys and typed lookup retain their semantics. Protocols requiring unique keys must check the original entries during normalization.
3. **Promote stable contracts.** Once `layout` requires a `u32` for `glyph_cache`, the provider can declare its type, default and range during configuration. A request for `"256"` should point to both the requesting field and the provider contract. Extract a shared struct once several packages agree on the shape. During migration reject simultaneous old and new spellings to prevent silent overrides.
4. **Preserve existing projects.** We propose versioned adapters in `build` from existing `PACKAGE` and `UMBRELLA` objects to named descriptions. Evaluate ordinary Flurry first, then validate the result. Preserve the distinct meanings of legacy feature name lists, default sets and optional edges. Diagnose any lossy conversion to the new model. This requires only one expression evaluator.

The existing dependency metadata API fits the consumer in `editor`. This example assumes the provider accepted and published the parameter.

```flurry
const layout_features = build.package_metadata("layout").features;
const capacity = layout_features.get(.glyph_cache, u32);
```

`capacity` has type `?u32`. Missing fields and type mismatches both yield `null` under [MetadataFeatures](../../library/build/info/package.fl). Validate declared parameter contracts during configuration so a failed lookup cannot hide an invalid request. We propose a matching `build.features` view for `layout` to read its own accepted parameters. Target ISA switches remain on `build.target.features`.

## 3. From configuration root to source compilation

| Step | What luna does | Observable inputs and results |
|---|---|---|
| 1. Discover | Locate the package or umbrella, root files and configuration helpers | Record selected files, absent candidates and directories actually scanned. Keep configuration files out of the application module tree |
| 2. Bootstrap | Mount the five base packages and create a configuration context for this request | Separate host from requested target. Supplied mode, target and external options are read-only. Follow the interface contract on missing inputs |
| 3. Evaluate | Obtain typed comptime values of `PACKAGE` and `UMBRELLA` through normal compilation | Use ordinary functions, control flow, error rows and diagnostics. Retain field origins and consumed external inputs |
| 4. Resolve | Normalize declarations, select members and targets, recursively resolve explicit dependencies, check arguments and versions | Produce a legal dependency closure, instance configurations, preparation tasks and artifact edges |
| 5. Deliver | Freeze ready instance data, prepare required macros and generated inputs, then compile consumers | Package code observes final values through `build`. Publish only complete, successful results to consumers |

**Bootstrap cannot observe its own future result.** Configuration can use the requested target OS to choose a dependency. If it first needs that dependency's final metadata to decide whether to declare the edge, report the cycle with source locations. Explicit preparation edges can make declared inputs available earlier. Never fall back to a previous build or ambient process state. A custom type used during configuration must already be legally available at that stage. Compiling the pending application to discover a parameter type would introduce a cycle.

Configuration runs on the host. Helpers can compute values. Tracked file, environment and tool inputs leave observation records. Tasks handle external programs, output writes and generated source registration. Configuration locals never enter `src/` implicitly. The driver receives typed values and provenance through a versioned contract. Debug rendering cannot preserve the identities required for this exchange.

## 4. Packages, targets and instances

- A **package** owns nominal declarations and sets the boundaries for default visibility, orphan rules and `open fn` closure. An umbrella coordinates members, shared policies and pins without adding a path segment. A shared dependency table supplies specifications. Members still declare explicit edges.
- A **target** selects a root, source set, artifact kind and preparation inputs. Building one application includes only reachable packages and their relevant implementations. Development dependencies apply only to the requesting primary package's tests or examples. Recheck the implementation world when the dependency closure changes, even without new `use` statements.
- A **build instance** binds a package to a target, a host-tool or target-code role, effective configuration and resolved dependencies. A source tree may supply both a host generator and a target library. An alias is local to its requester. Names alone cannot identify two packages, two versions or edges to different instances.
- **Tasks and artifacts** describe production, delivery and reuse of inputs. One task may consume outputs from multiple instances. Isolating instances neither grants fresh language-level nominal ownership nor erases genuine differences in types or layout.

Dependency activation, package parameters and ISA features require distinct treatment. Determine active edges and then check provider contracts along those edges. If a provider receives two capacity requests, merge them only under an explicit contract. Otherwise retain separate instances where isolation is legal or report both conflicting paths. Section 9 leaves the rules for coexistence in one implementation world open.

## 5. A fresh build mount

Each build has its own logical mount. A new request in a resident process counts as a new build. A mount can reuse read-only declaration images compatible with its compiler, target and inputs. Keep these three lifetimes separate.

| Data | Sharing boundary | Constraint |
|---|---|---|
| Types, functions, named bindings and verified context-free results in `build` | Compatible sysroot images | Preserve declaration identity. Never write project-specific values into shared images |
| Request inputs, instance table and direct dependency maps | This mount | Immutable once constructed. Configuration and source compilation each see a ready snapshot |
| Observations and computed results | Revalidated queries or artifacts | Persist stable references and semantic fingerprints. Resolve handles again on mount |

The [self-hosted analysis scheduler](../../compiler-neo/driver/src/jobs.fl) can process several packages concurrently in a shared FCU in one process. Each analysis unit needs the build instance of its defining code. Worker identity, thread-local state, the current caller and a mutable global current package cannot select values. Work stealing, suspension, resumption and nested comptime calls preserve this rule.

A function in `layout` can read its own debug mode when called from a release build of `editor`. Saving a constant, aliasing or re-exporting it preserves its origin. `build.package_metadata("layout")` consults the direct dependency table of the definition performing the lookup. Template defaults resolve at the provider, instantiated bodies at the instance, and quoted code retains its established origin. Ordinary local shadowing still applies.

One declaration of `build.mode` can yield multiple contextual constant results within a request. Constant tables, comptime memoization and generic instance reuse must distinguish relevant environments. Persist a rebindable read or an evaluated value with complete observations. Session-local `TermId` values, addresses, thread numbers and mount counters cannot provide cross-build identities.

## 6. Incremental validation

### 6.1 Two opportunities to stop propagation

**Configuration evaluation** tracks the manifest, helper definitions invoked, request fields read, file contents, directory entries, environment values and tool identities actually used. Re-evaluate affected configurations after a change. If normalized targets, edges and arguments stay equal, update the observations and stop there. Even when the output is unchanged, the next build must use the new read set.

**Compilation and tasks** track their own consumed inputs. Look up candidate records by stable package origin, target slot, role and query subject, then revalidate them against the current instance. Several candidates may match. The index alone cannot authorize reuse. Avoid adding the entire configuration digest to every analysis unit's key. Concurrent instances in memory must remain distinguishable even when their candidate indexes coincide.

1. Check the record version, compiler compatibility, sources and dependencies, declaration origins, visible implementations and required layout or ABI conditions for this stage.
2. Replay previous build input observations. Each record carries a stable locator for the defining instance, operation, field path or alias, expected type and fingerprint of the result. A direct dependency query also checks the alias-to-provider mapping. Recompute if relocation fails, evidence is incomplete or the version is unsupported.
3. Reuse only when all necessary inputs agree. A caller retains its dependency on a nested result even on a cache hit. Replace the observed read set when control flow changes.
4. After recomputing, compare fingerprints for the actual results consumed downstream. Track signatures, constants, inlinable bodies, generic bodies, verification summaries and artifact contents separately. An unchanged public signature cannot justify reuse of an instance that depends on a changed body.
5. Publish results and observations atomically. Cancellation, failure or validation errors must never return a previous success as the current output. Restoring old inputs allows revalidation of the corresponding old records.

### 6.2 Observation granularity follows the operation

| Operation | What to revalidate |
|---|---|
| `build.mode`, `build.target.os` | Corresponding fields of the defining instance. Narrow to OS when the projection alone is observable |
| `features.get(.glyph_cache, u32)` | Provider, key, type identity and query result. Record absence to detect later additions |
| `features.has(.glyph_cache)` | Key presence. A value change may leave presence unchanged |
| `features.keys()` | Actual key sequence, preserving observable order and duplicate behavior |
| Passing a whole value, comparison, reflection or a normal-form argument | Track the whole typed value when a narrower read cannot be proved. Preserve heads, ordering and entry semantics |
| Reading target capabilities or emitting machine code | Track source queries independently of the toolchain's ABI, pointer width, ISA, tuning and link inputs |

Field tracking must work through ordinary Flurry methods, saved values and aliases. Matching the spelling of `build.target.is_linux()` cannot establish that dependency. If materializing a `Target` loses projection provenance, record the whole value. Narrow the current sysroot keys only once observations cover all paths. Rebuild or version out old images that lack evidence.

### 6.3 Expected outcomes for the typesetting example

Hold other inputs fixed. Compare observable results from cold and warm builds and inspect the queries that actually ran.

| Change | Required checks | Expected reuse |
|---|---|---|
| Fresh request, identical configuration | New mount and cache validation | Verified configuration, semantic results and artifacts |
| Different `cache_size` algorithm, still 256 | Configuration function and read set | Downstream results with unchanged inputs |
| Edit only `extra.docs.theme` | Documentation tasks reading the theme | Application and library code that never read the extensions |
| Capacity 256 → 512 | Library readers, consumer queries and affected derivatives | Unrelated packages and units that never observed the value |
| Add a missing key or retarget an alias | Relevant queries, edges and type identities | Unaffected dependencies |
| Change target data layout | Affected layouts, ABI, code generation and linking | Configuration computations proved target-independent |

## 7. Dependencies, locking and delivery

We propose three separate records. The current [v1 lockfile](../../compiler/luna/src/pkg/lockfile.rs) checks local sources. Keep that contract until migration.

| Record | Proposed responsibility |
|---|---|
| `luna.lock` v2 | Replayable resolutions, origins, exact versions, edges and revision or content digests for immutable sources |
| Build cache | Mutable local sources, observed configuration, generated inputs, tool and artifact fingerprints |
| Distribution snapshot | Explicitly frozen local and external sources, tool requirements and integrity evidence |

Local source edits trigger build validation. Configuration changes that affect dependency selection still require checking the locked resolution. Migrate v1 explicitly, show resolution differences and retain a v1 verifier. Locked mode forbids implicit rewrites. Offline mode forbids network access. They can be combined. Git, registries, vendoring and publication are later sourcing and distribution work. Define source identities, verification and offline replay policies before migration.

Project queries, editors, resident requests and command-line operations should consume the same versioned project result. It should explain target selection, dependency origins, task inputs, invalidation and the impact of failures. When a function computes dependencies, edit only declarations with reliable source locations. Otherwise show the origin and a suggested change to preserve user functions and comments.

## 8. An acceptance project for tasks and artifacts

Use [Silver Calculator](../../demos/silver/calculator/run.sh) to validate scheduling. Its script currently builds the Wayland backend, copies a shared library, builds the application and runs it. The proposed plan assigns responsibility to the packages owning the inputs.

| Producer | Explicit inputs | Output and consumers |
|---|---|---|
| Native build task of `silver_window` | Native sources, headers, target ABI, host tools and system library information | `libsilver_window.so` for the target |
| Calculator compilation and linking | Selected Flurry sources, dependency interfaces and actual link inputs | Executable |
| Run directory preparation | Executable, shared library and destination rules | Runnable directory for launch or packaging |

Only real artifact dependencies impose order. If the library is loaded only at run time, compilation can overlap the native build. Editing application code can reuse the native library. Editing native inputs must refresh the library and deployment. If a required artifact fails, report the failed edge and block launch, including launch from a stale directory.

Reuse `build.tasks.BuildDag`, `TaskSpec`, `Artifact` and `build.generated.GeneratedRegistry`. Check cycles, missing producers and duplicate outputs before scheduling. Prepare construction macros before parsing consumers. Track producer task, target, module path and content digest for generated sources and apply ordinary source checks. External tools may run as subprocesses. Compilation and tools share a resource budget. Package isolation requires no dedicated compiler process per package.

## 9. Delivery order and open decisions

| Stage | Status | Independently verifiable outcome |
|---|---|---|
| A · Configuration round trip | Implemented | Author-facing `build.package.{Package, Dependency, Source, NamedTarget, FeatureParam, Umbrella}`, `from_legacy_package_v1` / `from_legacy_umbrella_v1`, and `build.features` are live in `library/build`; ordinary Flurry configuration evaluation against a real sysroot with `build.util`, named declarations, legacy adapters, typed cross-package readback, and cycle/origin diagnostics |
| B · Isolation and reuse | Implemented | Per-build isolated `build` mounts, fine-grained observation tracking, and concurrent differently configured package builds (256 → 512 → 256 with cancellation, failure recovery, aliases, templates, and cache hits) |
| C · Project resolution | Implemented | Umbrella multi-target selection, `dev_dependencies` isolation, optional edge activation, `luna.lock` v2 alongside intact v1 verification, explicit `migrate_v1_to_v2` structured resolution diffs, `--locked`/`--offline` policy enforcement, `DistributionSnapshot` freeze/tamper verification, and versioned `project_query_v1` JSON |
| D · Task delivery | Implemented | Runtime `BuildDag` engine (`task_dag`) mirroring `build.tasks` and `build.generated`, pre-schedule validation (directed cycle paths, missing producers, duplicate outputs, sandbox relative-path safety, macro preparation cycles), BLAKE3 content-addressed task caching, pre-parse generated `.fl` mounting with frontend provenance, strict failure blocking with stale output removal, and the Silver Calculator native-shared-lib acceptance workflow |
| E · External sources | Pending | After defining the source protocol, verify pinned revisions, integrity failure, offline replay and distribution snapshots before publication and installation |

Stage A already requires isolated mounts. Conservative recomputation is acceptable while observations remain incomplete. Stage B adds precise reuse as an acceptance criterion. Measure configuration evaluations, cache hits per tier, recomputed units, elapsed time and peak memory on the same project's cold build, unchanged warm build and single-field edit.

Three decisions still need the author's direction (Stages A–D currently apply the conservative defaults noted below until explicitly finalized):

1. **Additional configuration dependencies.** How should configuration explicitly acquire `std` or third-party helpers beyond the five base packages? Conservative default: keep only the five implicit base packages available during configuration and require separately resolvable configuration dependencies rather than deriving them from the `PACKAGE` currently being evaluated.
2. **Conflicting arguments and multiple instances.** Can one implementation world contain different parameterizations of the same package? Conservative default: until nominal identity, coherence and cross-instance value exchange are settled, reject merges without demonstrated compatibility and report both paths.
3. **Lock integrity scope.** Should v2 move mutable local source checks into the build cache and explicit distribution snapshots? Conservative default: retain the v1 lockfile verifier intact for existing projects while providing opt-in v2 lockfiles (`lock_version = 2`), explicit `migrate_v1_to_v2` diffs, and `DistributionSnapshot` freezing until migration is approved.
