//! Sharded concurrent SoA `SemanticPool`, unified 32-bit / 64-bit Pod handles,
//! lossless 62-variant `Term` encoding, two-layer runtime-dependent `TypeRef`,
//! `OpenInstanceKey` canonicalization, zero-copy `.flimg` mounted lanes, and
//! `PtcWorld` / `LayoutWorld` / `TypeIdWorld` kernels.

pub mod builtin_ids;
pub mod display;
pub mod handles;
pub mod hash;
pub mod inference;
pub mod layout;
pub mod local;
pub mod mounted;
pub mod open_key;
pub mod pool;
pub mod runtime_env;
pub mod shard;
pub mod term;
pub mod type_id;
pub mod worlds;

// ── Top-Level Canonical Re-exports (Cross-Document FCU API Contract) ─────────

pub use builtin_ids::BuiltinAttrId;
pub use display::{OpenInstanceKeyDisplay, RuntimeEnvDisplay, TermDisplay, TypeRefDisplay};
pub use handles::{
    DeclId, DiagId, DiskDeclId, DiskRuntimeEnvId, DiskSymId, DiskTermId, ExtraSlice, FileId,
    GlobalRuntimeId, LOCAL_IDX_MASK, MAX_MOUNTED_IMAGES, MAX_THREADS, MMAP_LANE_BASE, ModuleId,
    OpenInstanceId, OptDeclId, OptSymId, OptTermId, PREINTERNED_COUNT, PackageId, RawTag,
    RuntimeEnvId, SENTINEL_LANE, SliceId, Sort, SourceRange, SymId, TermId, ThreadId, TypeRef,
    pack_lane_idx, unpack_lane, unpack_local_idx,
};
pub use hash::{Sha256, StableHasher, content_hash128, content_sha256, mix64, stable_hash_bytes};
pub use inference::{
    BumpArena, InferTerm, InferTermId, InferenceArena, InferenceCheckpoint, InferenceError, MetaId,
};
pub use layout::{
    BitPackedError, BitPackedFieldLayout, BitPackedStructLayout, ErrorTagRepr, FieldLookup,
    LayoutError, LayoutWithNiche, Niche, NicheScalar, NominalLayoutIds,
    OPEN_ERROR_TYPE_ID_TAG_LAYOUT, TypeLayout, TypeLayoutQuery, TypeLayoutResult, TypeRepr,
    align_up, bit_packed_struct_layout, compute_bit_width, compute_field_offset, compute_has_niche,
    compute_is_zst, compute_layout, compute_layout_and_niche, compute_needs_drop, compute_stride,
    error_result_layout_with_tag, error_row_tag_repr, integer_layout,
    is_open_or_erased_error_member, struct_layout, sum_tag_bits, union_layout, unit_enum_tag_bits,
};
pub use local::{
    EXTRA_CHUNK_LEN, GlobalRuntimeDescriptor, GlobalRuntimeRegistry, PoolLocal, STR_CHUNK_LEN,
    TERM_CHUNK_LEN,
};
pub use mounted::{MountedBuffer, MountedImage, MountedImageBuilder, StaticSwissTable};
pub use open_key::{CanonicalizedOpenInstance, OpenInstanceCanonicalizer, OpenInstanceKey};
pub use pool::{PoolStats, SemanticPool};
pub use runtime_env::{
    RuntimeAtom, RuntimeAtomKind, RuntimeEnvEntry, RuntimeEnvFlags, compose_env,
    compose_type_ref_env, make_type_core, shift_bound, shift_type_ref_bound, subst_holes,
    subst_rigids, subst_term, subst_type_ref,
};
pub use shard::{
    CachePadded, DEFAULT_SHARD_COUNT, DepSliceId, MemoShard, MemoizedCallEntry, MemoizedCallKey,
    Shard,
};
pub use term::{
    AbiKind, BigIntData, BitVecData, DecimalData, DomainMarker, EffectOp, EffectOpRef, ParamSpec,
    Primitive, TermData, TermKey, callback_guarantee,
};
pub use type_id::{
    CanonicalDigest, ConcreteEnumInfoIds, ConcreteStructInfoIds, ConcreteVariantInfoIds,
    EnumEncodingSpec, SymbolEncodingSpec, TypeIdError, compute_type_id, digest_to_non_zero_u128,
};
pub use worlds::{
    CanonicalPathRef, LayoutWorld, NominalKind, NormalFormRole, PackageMetadata, PackedMode,
    PredicateRuleRef, PtcWorld, StructFieldSummaryRef, TargetData, TypeIdWorld, VariantShape,
};
