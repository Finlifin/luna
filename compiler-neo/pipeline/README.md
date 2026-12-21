# `luna_pipeline`

Layer 3A compilation pipeline orchestration core for `compiler-neo` (Proposal 0013 M1).

## Responsibilities

- **Atomic CGU Identity (`ids.fl`, `atom.fl`)**: Zero-niche `discrete_tag` handles (`DomainId`, `CguAtomId`, `PassId`, `HydrateNodeId`, `HydrateGroupId`, `RulePkgId`, `DialectId`), deterministic `CguAtomKey`, and canonical `AtomicCguSet`.
- **Attribute Routing & Augmentation (`attrs_plan.fl`)**: `package -> module -> item` deterministic merge for `^attrs.compilation.project`, `^attrs.pipeline.*`, and `^attrs.codegen.{max_frame, naked}` with conflict rejection, monotonic `max_frame` tightening, and canonical 128-bit `augment_hash`.
- **Domain Specs & Compliance (`target_spec.fl`)**: Immutable `TargetLayoutSpec` presets (`host.native`, `wasm.plugin`, `llvm.oracle`), `IsaFeatureMask`, and first-hop `run_compliance_gate` (including DR-0017 `target_feature` / `inline_always` checks).
- **Typed Pass DAG & Plugin Bridge (`pass_dag.fl`)**: Phantom stage tokens (`StageIir`, `StageFlow`, `StageMach`, `StageProduct`), `PipelinePass` with `1 -> N` forking and `AmbientBuild` `direct_passing`, `PassCacheKey`, `PassDag` validation, and Tier 0/1/2 plugin response gates.
- **Canonical `.flprod` Wire PODs (`product.fl`)**: Layer 3A single source of truth for 4 KiB `mmap`-aligned 3-region `.flprod` structures (`FlprodHeader` 128B, `SectionToc` 56B, `BbLayoutEntry`/`BbEdgeSummary`/`IpraFnSummary`/`CompactReloc`/`PatchPointEntry` 16B) and `CguProduct`.
- **HydrationGraph IR (`hydration.fl`)**: Flat DOD `SoaVec` graph for the 5 Hydration primitives (`merge`, `embed`, `sidecar`, `extract_meta`, `bridge`), single/multi-file `HydrationManifest`, and hard contract verification.
- **Bidirectional Reflection (`facts.fl`)**: Single-flight `CguFactsTable`, `Linear` `FactFlightGuard`, Proposal 0004 closure stack bound solver (with `flurry_rt`, OSDC truncation, and `Drop`-on-`S0`), monotonic `CertifiedBound`, and Early Cutoff.
- **Lisp S-Expression Display (`display.fl`)**: Context-carrying `Display` adapters (`AtomicCguSetDisplay`, `PassDagDisplay`, `CguProductDisplay`, `HydrationGraphDisplay`, `HydrationManifestDisplay`).

## Architecture Boundary

`luna_pipeline` is strictly target-ISA and LLVM agnostic; it has zero dependencies on `luna_flow_ir`, `luna_egraph`, `luna_mach_ir`, `luna_hydrate`, `target_*`, or `luna_backend_llvm`.
