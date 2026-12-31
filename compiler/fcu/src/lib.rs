//! Flurry Compilation Unit (`Fcu`), `PerThread`, `AnalUnit` single-flight engine,
//! cross-thread `WaitGraph` cycle detector, cooperative Chase-Lev work-stealing scheduler,
//! Zig-style pooled `DepGraph` with Early Cutoff, 96B Pod `FnVerificationSummary`, and
//! zero-copy `.flimg` (`FLIM` v1) immutable `mmap` persistence.

pub mod decl_table;
pub mod dep_graph;
pub mod diagnostics;
pub mod fcu;
pub mod flimg;
pub mod handles;
pub mod hash;
pub mod per_thread;
mod resources;
pub mod runtime_env;
pub mod scheduler;
pub mod scratch;
pub mod single_flight;
pub mod summary;
pub mod tables;
pub mod unit;
pub mod wait_graph;

// ── Core Public Re-Exports ──────────────────────────────────────────────────

pub use body_ir::{BodyIr, BodyIrBudget, BodyIrRef, ExprId, LocalIdx, PatId};
pub use semantic_pool::{
    BuiltinAttrId, DeclId, ExtraSlice, FileId, GlobalRuntimeId, ModuleId, OpenInstanceId,
    OpenInstanceKey, OptDeclId, OptSymId, OptTermId, PackageId, RawTag, RuntimeEnvId, SemanticPool,
    Sort, SymId, TermId, TypeRef,
};

pub use decl_table::{
    AliasDefData, AssociatedRecipeData, ChunkedBodyRefSlab, ChunkedOnceSlab, ColdDeclDiag,
    ConstValData, ContractData, DeclAttrBits, DeclFlags, DeclKind, DeclMeta, DeclSigData,
    DenseDeclTable, ExpandedClauseEntry, ExpandedHostClauses, GeneratorData, ImplHeaderData,
    ImplPhase, NominalHeaderData, NominalLayoutData, OnceSlot, OpenDefData, StaticData,
    SynthDeclKey, SynthMethodData, TraitHeaderData, WhereTemplateData, WhereTemplateSlot,
};
pub use dep_graph::{
    AtomicBitMap2, CSR_HIGH_BIT_INLINE, CSR_INLINE_MASK, CsrDepSnapshot, CsrDepSnapshotHeader,
    DepEntry, DepEntryIdx, DepGraph, Dependee, EarlyCutoffOutcome, OutdatedKind, UnitStatus,
};
pub use diagnostics::{DiagNote, Diagnostic, DiagnosticStore, Severity, write_escaped_sexpr_str};
pub use fcu::{
    CommittedImplOrigin, CommittedTraitWitness, Fcu, FcuConfig, FcuTargetSpec,
    OptionCaseResolution, PatternEnumFieldSpec, PatternEnumLayout, PatternEnumVariantSpec,
    StructuralNiche, TraitDispatchKey, complement_bit_ranges, min_ge_matching_mask,
    normalize_bit_ranges,
};
pub use flimg::{
    BlanketEntryPod, BodySlicePod, CsrDepView, DISK_IMPORT_BIT, DISK_INDEX_MASK, DeclEntryPod,
    ExportSlotPod, FLIMG_CHUNK_SIZE, FLIMG_FLAG_HAS_BODIES, FLIMG_FLAG_MODULE_SHARD,
    FLIMG_FORMAT_VERSION, FLIMG_MAGIC, FLIMG_PAGE_SIZE, FLIMG_SECTION_COUNT, FlimgBuilder,
    FlimgError, FlimgHeader, FlimgStringPool, ImplSlotPod, ImportedDeclEntry, ImportedPkgEntry,
    MappedFlimg, ReflectionSpanPod, SectionEntry, SectionId,
};
pub use handles::{
    BodyIrHandle, BucketId, CguId, DiagId, FnSummaryId, MAX_THREADS, SourceSpan, StableDefHash128,
    ThreadId, TypeHeadKey, TypeHeadKind, UnitSlotIdx,
};
pub use per_thread::{NominalInput, PerThread, UnitExecutor};
pub use resources::ExactUseArgs;
pub use scheduler::{
    ChaseLevDeque, MAX_STEAL_NESTING, StealOutcome, WeightedUnit, WorkStealingPool,
};
pub use scratch::{BumpArena, BumpSlabLease, LocalDepSink, ThreadScratch, ThreadStats};
pub use single_flight::{DecodedState, InFlightGuard, SlotTag, UnitSlot, UnitTable, WaitNode};
pub use summary::{
    ContinuationStackLayout, ContractBoundary, DisplayWithFcu, FnVerificationSummary, MemoryEffect,
    PurityTier, SafetyLevel, StackBoundKind, SummaryInput, SummaryStore, VerifyFlags,
};
pub use tables::{
    BUILD_OBS_CODEC_VERSION, BodyStore, BuildConfigTracker, BuildFeatureValue, BuildInstance,
    BuildInstanceTable, BuildIntKind, BuildObservation, BuildObservationKind, BuildObservationLog,
    ColdMetaStore, ComptimeMemoKey, ComptimeMemoTable, ExpansionRecord, FileHir, FileHirBacking,
    FileHirItem, FrozenImplIndex, FrozenInherentIndex, FrozenSwissTable, GeneratedHirChunk,
    GlobalRuntimeOrigin, GlobalRuntimeOrigins, HirStore, ImplBucketKey, InherentBucketKey,
    ModuleEntry, ModuleTree, OpenInstanceTable, PackageEntry, PackageFlags, PackageTable,
    Protocols, RefinementPool, SourceFileLineIndex, canonical_type_key_of_term_basic,
    decode_build_observations, encode_build_observations, revalidate_build_observations,
};
pub use unit::{AnalUnit, AnalUnitKind, ElabError, ElabResult, VerifyKey};
pub use wait_graph::{WaitDecision, WaitEdge, WaitGraph, rotate_cycle_to_min};
