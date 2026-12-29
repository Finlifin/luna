# Proposal 0018 — Hardware Descriptions and Optimization Costs in Flurry

**Languages** · English · [简体中文](../../i18n/zh-CN/docs/proposal/0018-hardware-database.md)

**Discussion draft v0.1 · 2026-12-29**　Declare hardware knowledge in Flurry in `packages/hardware_kit`. Validate, index and freeze it with comptime when building luna. The language specification, package interfaces and CLI remain unchanged pending adoption.

Consider two builds for x86-64-v3, one tuned for Zen 4 and one for Golden Cove. They may choose different instruction sequences. Both must run under the same ISA contract. Why did the compiler choose one sequence? Which measurement informed that choice? Which artifacts need rebuilding if we withdraw it? This proposal makes all three decisions auditable.

## 1. Starting point

At `1f47487f0` the [driver](../../compiler-neo/driver/src/target_backend.fl#L206) maps several configurations including x86-64-v3 to a single `zen4_5` profile. The [x86 scheduling table](../../compiler-neo/target_x86_64/src/schedule.fl) combines latencies from a reference model with local port estimates. The [Statewalk model](../../compiler-neo/egraph/src/statewalk_dp.fl#L117) holds only an architecture. These consumers need to determine instruction legality, execution behavior and the relative cost of equivalent implementations.

[Proposal 0001](0001-posterior-superoptimization-and-rule-packages.md) governs rule verification. [Proposal 0008](0008-simd-superoptimization.md) illustrates how SIMD profitability varies by call site. [Proposal 0013](0013-pipeline-projection-and-native-compilation-stack.md) defines the pipeline boundaries. This proposal supplies common hardware facts. Costs rank candidates only after they qualify. Existing checks still govern [target validation](../pipeline-projection/target-validation-and-assembly.md), equivalence, evaluation counts and order, traps, resources, effects and error paths.

## 2. A Flurry package as the single source of truth

Following the example of [package.fl](../../compiler-neo/package.fl), hardware declarations use ordinary Flurry name resolution, type checking and module dependencies. Type definitions supply the data contract. Constants hold facts, pure functions express operand-dependent rules and `pure comptime fn` builds indices. Builds require no external description text, data download, separate generator or compiler recognition of a package name. Maintainers edit one source. Derived tables can be discarded and rebuilt with the build cache.

| Owner | Inputs and responsibilities | Boundary |
|---|---|---|
| `hardware_kit.isa` | Define architectures, ISA features, CPU presets, dependencies and exclusions. Compute feature closure | Normalized capabilities retaining the origin of explicit switches |
| `hardware_kit.database` | Maintain identity matching, instruction forms, execution resources, memory hierarchy, evidence and queries | Typed values and read-only queries available to ordinary applications without compiler privileges |
| `luna_target_*` | Map a MachIR operation, encoding and operands to an instruction form or sequence | Mapping and coverage tests stay with the backend. The hardware package has no IR dependency |
| Driver and optimizers | Map triples to architectures, retain ABI and layout responsibilities, select snapshots and evaluate candidates | Each pass owns versioned policy. Benchmark-specific thresholds have no place in hardware facts |

Use a normal `package.fl` and explicit exports in `src/lib.fl`. The package defines identities and capabilities independently of external preset names and enum ordinals. Organize modules by responsibility into `isa`, `identity`, `forms`, `resources`, `memory`, `evidence`, `database` and individual processor families. Host probing and measurement depend on the pure query layer. The six built-in packages need no reverse dependency. Libraries can explicitly query a target model. Runtime dispatch must still check capabilities available on the executing machine.

## 3. Resolving targets and tuning

The proposed driver accepts the following requests. The first two specify a complete target for cross-compilation.

```sh
luna build app.fl --target=x86_64-unknown-linux-gnu --target-cpu=x86-64-v3 --tune-cpu=zen4
luna build app.fl --target=x86_64-unknown-linux-gnu --target-cpu=x86-64-v3 --tune-cpu=golden-cove
luna build app.fl --target-cpu=native --tune-cpu=native
```

1. Resolve legal capabilities from the target triple, ABI, CPU preset and explicit feature switches. Check dependencies, conflicts and backend support. Validate effective feature scopes for each reachable function and its instructions. Tuning cannot add or remove capabilities or alter data layout.
2. An explicit tuning name must exist and match the target architecture. When omitted, a named processor uses its registered model, an ISA level selects the architecture's generic model and a native target uses native discovery. Retire the inference of Zen from v3. Diagnose misspelled explicit names.
3. Probe only when the user requests native capabilities or tuning. Diagnose `native` for cross targets and suggest explicit settings. Probe once in the driver, recording CPU identity separately from OS-enabled features. For migratable threads intersect capabilities across eligible cores. Unknown identities or mixed core types retain proven features and fall back to generic tuning. Incomplete probing guarantees only the target baseline and reports why.
4. Record the resolved target, capabilities, model, fallback reason and model digest. Pin this snapshot throughout compilation. Live topology, current frequency and system load belong to explicit measurement or runtime queries. Fixed-target builds must never read them.

## 4. How a fact enters a model

Register models under stable identities. Match on architecture, vendor, family, model, stepping range and core type as appropriate. A more specific predicate takes precedence over a containing predicate. Overlapping predicates where neither contains the other require explicit disambiguation. Zen 4 and Zen 5 retain separate identities even when they share most data.

Each model may have one parent within its architecture. Merge individual fields. Omissions inherit. Explicit `unknown` cuts off inheritance and subsequent lookups must respect that decision. Replacement requires fresh evidence. This minimal example evaluates a single synthetic latency at compile time. Full records also carry evidence IDs and applicability conditions.

```flurry
enum Evidence { imported, inferred }

struct Latency {
    cycles: u16,
    origin: Evidence,
}

enum LatencyEdit {
    inherit,
    unknown,
    replace(Latency),
}

impl LatencyEdit {
    pure comptime fn resolve(self, parent: ?Latency) -> ?Latency {
        self match {
            .inherit => parent,
            .unknown => null,
            .replace(value) => value,
        }
    }
}

const BASE = Latency { cycles: 3u16, origin: .imported }
const EDIT: LatencyEdit = .unknown;
const CHILD: ?Latency = EDIT.resolve(BASE);
```

Here `CHILD` is absent. Choosing `.inherit` yields three cycles. A `.replace` carrying a five-cycle record yields five. Zero cycles remains a known latency. Expose optional cost fields and a separate explanation query distinguishing missing coverage, withdrawal, conflicting evidence and mismatched conditions.

| Data | Keys and units | Distinctions to preserve |
|---|---|---|
| Instruction form | Architecture, operation, encoding family, width, register or memory operands, addressing mode | Forms sharing a mnemonic, actual expansion of pseudo-instructions |
| Dependency latency | Input-output operand pair, cycles or interval | Flags, data and address paths, cache hit level and alignment |
| Throughput and resources | Rational cycles per instruction for reciprocal throughput. Each micro-op group records count, whether it can split across cycles, alternative resources, start offset and occupancy cycles | Account separately for decode, issue, execution occupancy and result readiness |
| Core and memory | Per-stage widths, queue capacities, fusion conditions, caches, TLBs, sharing scope and bandwidth units | Keep model-wide properties, machine topology and individual observations separate |

### Query boundary

Give architectures, instruction forms, execution resources and evidence IDs distinct types. Use type parameters to constrain form and resource membership in statically known architectures. For dynamically selected models, validate membership against the snapshot and forbid sharing dense indices across snapshots. Use distinct quantities for cycles, bytes and capacity per cycle. Pure rules depend only on explicit arguments. Preserve uncertainty when required conditions are unknown.

For example, the latency of a register add cannot directly answer a query for an add with a memory source. The backend supplies the actual form. Lookup matches operand paths and memory conditions. If the caller cannot establish an L1 hit, return a conditional estimate or no value. The optimizer can evaluate multiple scenarios. The record alone cannot establish that a particular access will hit.

### Evidence lifecycle

Each fact references versioned evidence. Distinguish vendor specifications, imported models, local measurements and inference. Imports record revision, source location, transformations and redistribution permission. Inferences list their dependencies. During migration attribute individual fields, keeping local estimates classified as inferences. Leave unsupported fields absent.

Run measurements explicitly with Flurry tools. Record CPU and microcode, OS, core affinity, frequency policy, instruction bytes, inputs, warmup, repetitions, timing reference, sample distribution and uncertainty interval. Use dependent chains for latency, independent chains for throughput and separate experiments for contention. Raw samples may live in binary attachments addressed by digest. Default builds require only reviewed `.fl` declarations.

New observations enter as candidates. Repeat the experiment before explicitly selecting a result in source. Preserve observations under different conditions. For conflicting observations under the same conditions, retain both and record the rationale for selection. Unresolved fields remain unknown. Withdrawing evidence rechecks dependent inferences and descendants. Dangling references fail validation. A local run cannot silently change the release model or the next build. Local calibration requires explicit selection and participates in the snapshot.

## 5. Construction, freezing and invalidation

**When building luna**, follow the [pure comptime rules](../comptime/purity-and-normal-form.md). Purity constrains input dependence. Traversals also need explicit finite bounds.

1. Collect profile constants explicitly and sort by stable key. Check duplicate identities, ambiguous matching, inheritance cycles, cross-architecture references and evidence links. Identify the model, field and both conflicting declarations in diagnostics.
2. Resolve fields in dependency order. Check operand indices, resource ownership, intersections of eligible resources, capacity, denominators and overflow in offsets and counts. Explicit uncertainty is valid. Malformed structure fails the build.
3. Map stable keys to dense snapshot-local indices. Freeze immutable scalar columns, offsets and variable-length resource sequences. Common queries need only bounded indexing and slice access. Read evidence details on demand. Keep comptime storage references, host pointers and temporary indices out of persistent identities.
4. Digest a canonical encoding with fixed field order, explicit integer widths and byte order, reduced fractions and explicit absence markers. Preserve semantically ordered sequences. Compare canonical outputs across Stage-0 and self-hosted builds. If freezing an ordinary Flurry value is unsupported, extend the general mechanism first.

**When compiling a program with luna**, select from the prepared tables. Include actual dependencies in the [codegen cache](../../compiler-neo/driver/src/codegen_cache.fl) and every earlier query that reads costs. The first version may invalidate at the granularity of the entire selected model.

```text
model = digest(schema_version, resolved_fields, conditions, evidence_selection)
tuning = digest(model, form_mapping_version, policy_version, explicit_calibration)
product = digest(existing_inputs, target, effective_isa, tuning)
```

Cover every decision-affecting rule implementation through versioning or a compiler content digest. Record evidence revisions and fallback paths separately for diagnostics. Changing a parent must invalidate a descendant that uses the field. Reordering unordered declarations must preserve the model digest. Resolve native selection before cache lookup. The literal string `native` is insufficient for reuse. Syntax-only queries need no cost dependencies.

## 6. Consumer decisions

**Scheduling example.** The current x86 table assigns ten micro-ops to integer division. The [reservation table](../../compiler-neo/mach_ir/src/sched.fl#L220) requires them all to fit in one cycle. With the modeled `zen4_5` width of six, even an empty table cannot satisfy that request. The 64-cycle search returns the end of the window. These figures describe the current compiler model.

Distinguish two synthetic descriptions. If ten micro-ops may issue in arbitrary batches and the sole constraint is six per cycle, an empty table permits six and then four over two cycles. A requirement to issue all ten simultaneously contradicts capacity and fails construction. Real division still needs independent evidence for execution-unit occupancy and result latency. Find a feasible reservation for the whole operation before committing any part. On search exhaustion abandon the reorder and retain the dependency-safe baseline order. Never treat the window boundary as a verified slot.

**Candidate selection example.** For fixed-mask bit extraction, first obtain an equivalent shift-and-mask sequence. Admit PEXT only with BMI2 and legal operands. Compare mask materialization, dependency chains, throughput, register pressure and encoded bytes. If a decisive cost is missing, retain the baseline and report the missing field. An operation requiring a specific instruction with no legal lowering retains its diagnostic. This example requires implementing and verifying the general baseline sequence first.

FlowIR loop decisions also account for trip count, vector width, guards and scalar tails. Statewalk prices the same subgraph under a particular snapshot and optimization objective. Instruction selection, scheduling before and after allocation, and spill decisions share that snapshot. Accumulate serial dependencies along critical paths and evaluate independent operations through resource contention. Each decision can explain forms, evidence, missing fields, candidate differences and fallback reasons.

## 7. Delivery and acceptance

| Stage | Independently verifiable outcome |
|---|---|
| H0 Target resolution | Switching tuning on a fixed v3 target preserves capabilities. Test mixed cores, unknown models, incompatible architecture and cross-target `native`. Two hosts resolve a fixed target to the same snapshot |
| H1 Pure Flurry package | Query generic x86-64 and AArch64 models and an initial Zen 4 model through the public package entry. Migrate tables and enumerate uncovered forms. Test inheritance, withdrawal, conflicts, bad references, reproducibility and invalidation |
| H2 Measurement | Repeat dependent and independent chains on hardware. Review one new record, trace a query to samples, withdraw it and check invalidation |
| H3 Machine code | Exercise multi-cycle reservations, contention and exhaustion fallback. Verify that selection, allocation and emission use the same snapshot. Check instruction legality and execution results |
| H4 Middle end | Change a FlowIR or Statewalk decision with controlled costs. Withdraw evidence to recover the baseline. Check semantics, code size and compilation overhead |
| H5 Multiple machines | Add independent measurements on a second microarchitecture. Verify the boundaries of fixed targeting, native tuning and runtime library queries |

Hold source, inputs, compiler revision and ISA fixed. Interleave repeated runs of generic, named tuning and explicit calibration. Report Stage-0 LLVM native fat LTO separately, retaining actual arguments and artifact digests. Verify outputs first. Report individual ratios, geometric mean, worst regression, confidence intervals, candidate ranking accuracy, compilation time and code size. Separate calibration and evaluation workloads. Cross-target execution checks results. Performance conclusions require the corresponding hardware.

Initial experiments should determine repeatability thresholds by measurement class and when finer field-level invalidation pays off. The first version uses explicit review and whole-model invalidation.
