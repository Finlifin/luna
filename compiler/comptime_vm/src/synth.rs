//! Transactional comptime type & local-definition synthesis (`BuildStruct`, `BuildEnum`,
//! `BuildNewtype`, `PublishLocalDef`) with deterministic content-addressed [`SynthDeclKey`]
//! and zero-pollution rollback (`03-body-ir-and-comptime.md` §三.6.2).

use std::sync::Arc;

use body_ir::{BodyIr, LocalIdx};
use fcu::{
    AnalUnit, ContractBoundary, DeclFlags, DeclKind, DeclMeta, Fcu, FileId, ModuleId,
    NominalHeaderData, NominalLayoutData, PackageId, StableDefHash128,
    SynthDeclKey as FcuSynthDeclKey,
};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{
    DeclId, ExtraSlice, OptDeclId, OptTermId, PackedMode, SemanticPool, StableHasher, SymId,
    TermId, ThreadId, VariantShape,
};
use smallvec::SmallVec;

use crate::error::{VmError, VmResult};

/// High bit marking unit-local staged `DeclId`s prior to atomic `Fcu` commit.
///
/// Within the originating `ComptimeVm` session, reflection and construction queries
/// consult [`StagedSynthDefs`] before falling back to `Fcu`.
pub const STAGED_DECL_BIT: u32 = 0x8000_0000;

/// Returns `true` if `decl` is a unit-local staged declaration handle not yet committed to `Fcu`.
#[inline(always)]
pub const fn is_staged_decl(decl: DeclId) -> bool {
    (decl.0 & STAGED_DECL_BIT) != 0
}

/// Kind of synthesized declaration produced by comptime evaluation.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SynthDeclKind {
    Struct = 0,
    Newtype = 1,
    Enum = 2,
    LocalImpl = 3,
    LocalFn = 4,
}

impl SynthDeclKind {
    #[inline]
    pub const fn to_decl_kind(self) -> DeclKind {
        match self {
            Self::Struct => DeclKind::SyntheticStruct,
            Self::Newtype => DeclKind::Newtype,
            Self::Enum => DeclKind::SyntheticEnum,
            Self::LocalImpl => DeclKind::Impl,
            Self::LocalFn => DeclKind::Function,
        }
    }
}

/// Deterministic provenance + content key for a synthesized declaration
/// (`03-body-ir-and-comptime.md` §三.6.2).
///
/// Strictly independent of thread scheduling and process-local counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SynthDeclKey {
    pub owner_unit: AnalUnit,
    pub site_seq: u32,
    pub kind: SynthDeclKind,
    pub canonical_hash: StableDefHash128,
}

/// One field inside a staged synthesized struct or newtype.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SynthFieldSpec {
    pub name: SymId,
    pub ty: TermId,
}

/// One variant inside a staged synthesized enum.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SynthVariantSpec {
    pub name: SymId,
    pub shape: VariantShape,
    pub fields: SmallVec<[SynthFieldSpec; 4]>,
}

/// Staged nominal type definition (`BuildStruct` / `BuildNewtype` / `BuildEnum`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedNominalDef {
    pub staged_id: DeclId,
    pub key: SynthDeclKey,
    pub name: SymId,
    pub packed_mode: PackedMode,
    pub align_override: u32,
    pub is_sized: bool,
    pub is_comptime_only: bool,
    pub fields: Vec<SynthFieldSpec>,
    pub variants: Vec<SynthVariantSpec>,
    pub representation: OptTermId,
}

/// Staged local definition published via `Op::PublishLocalDef`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedLocalDef {
    pub staged_id: DeclId,
    pub key: SynthDeclKey,
    pub template: DeclId,
    pub captures: Vec<(LocalIdx, TermId)>,
    pub body: Option<Arc<BodyIr>>,
}

/// O(1) rollback checkpoint for speculative elaboration (`LocalUndoLog`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynthCheckpoint {
    pub next_seq: u32,
    pub nominals_len: usize,
    pub locals_len: usize,
}

/// Result of atomically committing [`StagedSynthDefs`] into an [`Fcu`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SynthCommit {
    /// Maps each unit-local staged `DeclId` to its deterministic committed `Fcu` `DeclId`.
    pub staged_to_committed: FxHashMap<DeclId, DeclId>,
    /// Deterministic ordered list of `(SynthDeclKey, committed DeclId)`.
    pub committed: Vec<(SynthDeclKey, DeclId)>,
}

/// Unit-local transactional staging buffer for comptime-synthesized declarations.
///
/// Discarding this struct on VM error or speculative probe rollback leaves `Fcu` 100% untouched.
#[derive(Clone, Debug)]
pub struct StagedSynthDefs {
    owner_unit: AnalUnit,
    pkg: PackageId,
    file: FileId,
    module: ModuleId,
    next_seq: u32,
    nominals: Vec<StagedNominalDef>,
    locals: Vec<StagedLocalDef>,
    nominal_index: FxHashMap<DeclId, usize>,
    local_index: FxHashMap<DeclId, usize>,
}

impl StagedSynthDefs {
    pub fn new(owner_unit: AnalUnit, pkg: PackageId, file: FileId, module: ModuleId) -> Self {
        Self {
            owner_unit,
            pkg,
            file,
            module,
            next_seq: 0,
            nominals: Vec::new(),
            locals: Vec::new(),
            nominal_index: FxHashMap::default(),
            local_index: FxHashMap::default(),
        }
    }

    #[inline]
    pub fn owner_unit(&self) -> AnalUnit {
        self.owner_unit
    }

    #[inline]
    pub fn total_staged(&self) -> usize {
        self.nominals.len() + self.locals.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nominals.is_empty() && self.locals.is_empty()
    }

    #[inline]
    pub fn nominals(&self) -> &[StagedNominalDef] {
        &self.nominals
    }

    #[inline]
    pub fn locals(&self) -> &[StagedLocalDef] {
        &self.locals
    }

    /// Capture an O(1) rollback checkpoint for speculative probes.
    #[inline]
    pub fn checkpoint(&self) -> SynthCheckpoint {
        SynthCheckpoint {
            next_seq: self.next_seq,
            nominals_len: self.nominals.len(),
            locals_len: self.locals.len(),
        }
    }

    /// Roll back all definitions staged after `cp` in O(removed), leaving `Fcu` untouched.
    pub fn rollback(&mut self, cp: SynthCheckpoint) {
        self.next_seq = cp.next_seq;
        while self.nominals.len() > cp.nominals_len {
            if let Some(removed) = self.nominals.pop() {
                self.nominal_index.remove(&removed.staged_id);
            }
        }
        while self.locals.len() > cp.locals_len {
            if let Some(removed) = self.locals.pop() {
                self.local_index.remove(&removed.staged_id);
            }
        }
    }

    /// Discard all staged definitions cleanly (e.g. on comptime error or budget exhaustion).
    pub fn discard(&mut self) {
        self.next_seq = 0;
        self.nominals.clear();
        self.locals.clear();
        self.nominal_index.clear();
        self.local_index.clear();
    }

    #[inline]
    pub fn lookup_nominal(&self, decl: DeclId) -> Option<&StagedNominalDef> {
        let &idx = self.nominal_index.get(&decl)?;
        self.nominals.get(idx)
    }

    #[inline]
    pub fn lookup_local(&self, decl: DeclId) -> Option<&StagedLocalDef> {
        let &idx = self.local_index.get(&decl)?;
        self.locals.get(idx)
    }

    /// Stage a `BuildStruct` nominal definition after validating field uniqueness.
    pub fn stage_struct(
        &mut self,
        pool: &SemanticPool,
        name: SymId,
        fields: Vec<SynthFieldSpec>,
        packed_mode: PackedMode,
        align_override: u32,
        is_comptime_only: bool,
        max_synth_defs: usize,
    ) -> VmResult<DeclId> {
        self.check_limit(max_synth_defs)?;
        validate_unique_field_names(pool, &fields)?;
        let is_comptime_only = is_comptime_only
            || fields
                .iter()
                .any(|f| synth_term_is_comptime_only(pool, f.ty, 0));

        let canonical_hash = hash_nominal_spec(
            pool,
            SynthDeclKind::Struct,
            name,
            packed_mode,
            align_override,
            &fields,
            &[],
            OptTermId::NONE,
        );
        let site_seq = self.alloc_seq();
        let staged_id = DeclId(STAGED_DECL_BIT | site_seq);
        let key = SynthDeclKey {
            owner_unit: self.owner_unit,
            site_seq,
            kind: SynthDeclKind::Struct,
            canonical_hash,
        };
        let idx = self.nominals.len();
        self.nominals.push(StagedNominalDef {
            staged_id,
            key,
            name,
            packed_mode,
            align_override,
            is_sized: !is_comptime_only,
            is_comptime_only,
            fields,
            variants: Vec::new(),
            representation: OptTermId::NONE,
        });
        self.nominal_index.insert(staged_id, idx);
        Ok(staged_id)
    }

    /// Stage a `BuildNewtype` nominal definition wrapping `representation`.
    pub fn stage_newtype(
        &mut self,
        pool: &SemanticPool,
        name: SymId,
        representation: TermId,
        align_override: u32,
        is_comptime_only: bool,
        max_synth_defs: usize,
    ) -> VmResult<DeclId> {
        self.check_limit(max_synth_defs)?;
        let is_comptime_only =
            is_comptime_only || synth_term_is_comptime_only(pool, representation, 0);

        let fields = vec![SynthFieldSpec {
            name: SymId::EMPTY,
            ty: representation,
        }];
        let canonical_hash = hash_nominal_spec(
            pool,
            SynthDeclKind::Newtype,
            name,
            PackedMode::None,
            align_override,
            &fields,
            &[],
            representation.some(),
        );
        let site_seq = self.alloc_seq();
        let staged_id = DeclId(STAGED_DECL_BIT | site_seq);
        let key = SynthDeclKey {
            owner_unit: self.owner_unit,
            site_seq,
            kind: SynthDeclKind::Newtype,
            canonical_hash,
        };
        let idx = self.nominals.len();
        self.nominals.push(StagedNominalDef {
            staged_id,
            key,
            name,
            packed_mode: PackedMode::None,
            align_override,
            is_sized: !is_comptime_only,
            is_comptime_only,
            fields,
            variants: Vec::new(),
            representation: representation.some(),
        });
        self.nominal_index.insert(staged_id, idx);
        Ok(staged_id)
    }

    /// Stage a `BuildEnum` nominal definition after validating variant & field uniqueness.
    pub fn stage_enum(
        &mut self,
        pool: &SemanticPool,
        name: SymId,
        variants: Vec<SynthVariantSpec>,
        align_override: u32,
        is_comptime_only: bool,
        max_synth_defs: usize,
    ) -> VmResult<DeclId> {
        self.check_limit(max_synth_defs)?;
        let is_comptime_only = is_comptime_only
            || variants.iter().any(|v| {
                v.fields
                    .iter()
                    .any(|f| synth_term_is_comptime_only(pool, f.ty, 0))
            });
        let mut seen_variants = FxHashSet::default();
        for v in &variants {
            if !seen_variants.insert(v.name) {
                return Err(VmError::SynthError(format!(
                    "duplicate variant {:?} in synthesized enum",
                    pool.sym_str(v.name)
                )));
            }
            if v.shape == VariantShape::Struct {
                validate_unique_field_names(pool, &v.fields)?;
            }
        }

        let canonical_hash = hash_nominal_spec(
            pool,
            SynthDeclKind::Enum,
            name,
            PackedMode::None,
            align_override,
            &[],
            &variants,
            OptTermId::NONE,
        );
        let site_seq = self.alloc_seq();
        let staged_id = DeclId(STAGED_DECL_BIT | site_seq);
        let key = SynthDeclKey {
            owner_unit: self.owner_unit,
            site_seq,
            kind: SynthDeclKind::Enum,
            canonical_hash,
        };
        let idx = self.nominals.len();
        self.nominals.push(StagedNominalDef {
            staged_id,
            key,
            name,
            packed_mode: PackedMode::None,
            align_override,
            is_sized: !is_comptime_only,
            is_comptime_only,
            fields: Vec::new(),
            variants,
            representation: OptTermId::NONE,
        });
        self.nominal_index.insert(staged_id, idx);
        Ok(staged_id)
    }

    /// Stage a `PublishLocalDef` definition capturing concrete closed `TermId` values.
    pub fn stage_local_def(
        &mut self,
        pool: &SemanticPool,
        kind: SynthDeclKind,
        template: DeclId,
        captures: Vec<(LocalIdx, TermId)>,
        body: Option<Arc<BodyIr>>,
        max_synth_defs: usize,
    ) -> VmResult<DeclId> {
        self.check_limit(max_synth_defs)?;

        let mut h = StableHasher::new(0x5359_4E54_484C_4F43);
        h.write_u8(kind as u8);
        h.write_u32(template.0);
        h.write_u32(captures.len() as u32);
        for &(local, val) in &captures {
            h.write_u32(local.0);
            h.write_u64(pool.stable_hash(val));
        }
        let h1 = h.finish();
        let mut h2_hasher = StableHasher::new(0x5359_4E54_484C_4F44);
        h2_hasher.write_u64(h1);
        h2_hasher.write_u32(template.0);
        let h2 = h2_hasher.finish();
        let canonical_hash = StableDefHash128::from_u128((h1 as u128) | ((h2 as u128) << 64));

        let site_seq = self.alloc_seq();
        let staged_id = DeclId(STAGED_DECL_BIT | site_seq);
        let key = SynthDeclKey {
            owner_unit: self.owner_unit,
            site_seq,
            kind,
            canonical_hash,
        };
        let idx = self.locals.len();
        self.locals.push(StagedLocalDef {
            staged_id,
            key,
            template,
            captures,
            body,
        });
        self.local_index.insert(staged_id, idx);
        Ok(staged_id)
    }

    /// Atomically commit all staged definitions into `fcu` on unit freeze/success.
    ///
    /// Idempotent across incremental rebuilds with matching [`SynthDeclKey`]: re-committing
    /// identical synthesized definitions resolves to the exact same `DeclId`.
    pub fn commit_to_fcu(&self, fcu: &Fcu, tid: ThreadId) -> SynthCommit {
        let mut commit = SynthCommit::default();

        for nom in &self.nominals {
            let fcu_key = FcuSynthDeclKey::Provenance {
                parent: nom.key.owner_unit,
                site_seq: nom.key.site_seq,
            };
            let meta = DeclMeta {
                pkg: self.pkg,
                kind: nom.key.kind.to_decl_kind(),
                boundary: ContractBoundary::Private,
                file: self.file,
                module: self.module,
                flags: DeclFlags::IS_SYNTHETIC
                    | if nom.packed_mode != PackedMode::None {
                        DeclFlags::PACKED
                    } else {
                        DeclFlags::empty()
                    },
                hir_item: 0,
                name: nom.name,
                parent: OptDeclId::NONE,
                stable_hash: nom.key.canonical_hash,
            };
            let decl_id = fcu.decls.intern_synth_decl(fcu_key, meta);

            // Encode fields as flat `(SymId.0, TermId.0)` pairs in `SemanticPool`.
            let fields_slice = encode_synth_fields(&fcu.pool, tid, &nom.fields);
            // Encode variants as flat `[name, shape, field_count, (field_name, field_ty)...]`.
            let variants_slice = encode_synth_variants(&fcu.pool, tid, &nom.variants);

            let header = NominalHeaderData {
                kind: nom.key.kind.to_decl_kind(),
                packed_mode: nom.packed_mode as u8,
                is_sized: nom.is_sized,
                is_comptime_only: nom.is_comptime_only,
                align_override: nom.align_override,
                type_params: ExtraSlice::EMPTY,
                fields: fields_slice,
                variants: variants_slice,
                nf_result_ty: nom.representation,
            };
            fcu.decls.nominals.publish(decl_id.0, header);

            commit.staged_to_committed.insert(nom.staged_id, decl_id);
            commit.committed.push((nom.key, decl_id));
        }

        for local in &self.locals {
            let fcu_key = FcuSynthDeclKey::Provenance {
                parent: local.key.owner_unit,
                site_seq: local.key.site_seq,
            };
            let meta = DeclMeta {
                pkg: self.pkg,
                kind: local.key.kind.to_decl_kind(),
                boundary: ContractBoundary::Private,
                file: self.file,
                module: self.module,
                flags: DeclFlags::IS_SYNTHETIC,
                hir_item: 0,
                name: SymId::EMPTY,
                parent: local.template.some(),
                stable_hash: local.key.canonical_hash,
            };
            let decl_id = fcu.decls.intern_synth_decl(fcu_key, meta);
            if let Some(body) = &local.body {
                let handle = fcu.body_store.insert(Arc::clone(body));
                fcu.decls.bodies.set(decl_id.0, handle);
            }
            commit.staged_to_committed.insert(local.staged_id, decl_id);
            commit.committed.push((local.key, decl_id));
        }

        commit
    }

    /// Publish precomputed layout for a committed synthesized nominal into `fcu.decls.layouts`.
    pub fn publish_committed_layout(fcu: &Fcu, decl_id: DeclId, layout: NominalLayoutData) {
        fcu.decls.layouts.publish(decl_id.0, layout);
    }

    fn alloc_seq(&mut self) -> u32 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.checked_add(1).expect("site_seq overflow");
        seq
    }

    fn check_limit(&self, max_synth_defs: usize) -> VmResult<()> {
        if self.total_staged() >= max_synth_defs {
            return Err(VmError::SynthLimitExceeded {
                limit: max_synth_defs,
            });
        }
        Ok(())
    }
}

/// Encode nominal struct fields as `(SymId.0, TermId.0)` pairs into `SemanticPool.extra`.
pub fn encode_synth_fields(
    pool: &SemanticPool,
    tid: ThreadId,
    fields: &[SynthFieldSpec],
) -> ExtraSlice {
    if fields.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let mut words = Vec::with_capacity(fields.len() * 2);
    for f in fields {
        words.push(f.name.0);
        words.push(f.ty.0);
    }
    pool.alloc_extra(tid, &words)
}

/// Decode nominal struct fields encoded as `(SymId.0, TermId.0)` pairs from `SemanticPool.extra`.
pub fn decode_nominal_fields(pool: &SemanticPool, slice: ExtraSlice) -> Vec<SynthFieldSpec> {
    if slice.is_empty() {
        return Vec::new();
    }
    let words = pool.extra_slice(slice);
    words
        .chunks_exact(2)
        .map(|w| SynthFieldSpec {
            name: SymId(w[0]),
            ty: TermId(w[1]),
        })
        .collect()
}

fn synth_term_is_comptime_only(pool: &SemanticPool, ty: TermId, depth: u32) -> bool {
    if depth > 16 {
        return false;
    }
    match pool.view(ty) {
        semantic_pool::TermData::Primitive(p) => p.is_comptime_only(),
        semantic_pool::TermData::DomainMarker(_)
        | semantic_pool::TermData::ComptimeFunction(_)
        | semantic_pool::TermData::NormalFormFunction { .. }
        | semantic_pool::TermData::CodeExpr { .. }
        | semantic_pool::TermData::CodePattern { .. } => true,
        semantic_pool::TermData::Optional(inner)
        | semantic_pool::TermData::Pointer(inner)
        | semantic_pool::TermData::Lift(inner) => {
            synth_term_is_comptime_only(pool, inner, depth + 1)
        }
        semantic_pool::TermData::Tuple(elems) => elems
            .into_iter()
            .any(|e| synth_term_is_comptime_only(pool, e, depth + 1)),
        semantic_pool::TermData::Record(fields) => fields
            .into_iter()
            .any(|(_, fty)| synth_term_is_comptime_only(pool, fty, depth + 1)),
        semantic_pool::TermData::ErrorResult { errors, result } => {
            synth_term_is_comptime_only(pool, result, depth + 1)
                || errors
                    .into_iter()
                    .any(|e| synth_term_is_comptime_only(pool, e, depth + 1))
        }
        _ => false,
    }
}

/// Encode nominal enum variants into `SemanticPool.extra`:
/// `[variant_count, (name, shape_u32, field_count, (field_name, field_ty)...)...]`.
pub fn encode_synth_variants(
    pool: &SemanticPool,
    tid: ThreadId,
    variants: &[SynthVariantSpec],
) -> ExtraSlice {
    if variants.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let mut words = Vec::with_capacity(1 + variants.len() * 4);
    words.push(variants.len() as u32);
    for v in variants {
        words.push(v.name.0);
        words.push(v.shape as u32);
        words.push(v.fields.len() as u32);
        for f in &v.fields {
            words.push(f.name.0);
            words.push(f.ty.0);
        }
    }
    pool.alloc_extra(tid, &words)
}

/// Decode nominal enum variants encoded by [`encode_synth_variants`].
pub fn decode_nominal_variants(pool: &SemanticPool, slice: ExtraSlice) -> Vec<SynthVariantSpec> {
    if slice.is_empty() {
        return Vec::new();
    }
    let words = pool.extra_slice(slice);
    if words.is_empty() {
        return Vec::new();
    }
    let count = words[0] as usize;
    let mut out = Vec::with_capacity(count);
    let mut cursor = 1usize;
    for _ in 0..count {
        if cursor + 3 > words.len() {
            break;
        }
        let name = SymId(words[cursor]);
        let shape = match words[cursor + 1] {
            0 => VariantShape::Unit,
            1 => VariantShape::Tuple,
            _ => VariantShape::Struct,
        };
        let field_count = words[cursor + 2] as usize;
        cursor += 3;
        let mut fields = SmallVec::with_capacity(field_count);
        for _ in 0..field_count {
            if cursor + 2 > words.len() {
                break;
            }
            fields.push(SynthFieldSpec {
                name: SymId(words[cursor]),
                ty: TermId(words[cursor + 1]),
            });
            cursor += 2;
        }
        out.push(SynthVariantSpec {
            name,
            shape,
            fields,
        });
    }
    out
}

fn validate_unique_field_names(pool: &SemanticPool, fields: &[SynthFieldSpec]) -> VmResult<()> {
    let mut seen = FxHashSet::default();
    for f in fields {
        if f.name != SymId::EMPTY && !seen.insert(f.name) {
            return Err(VmError::SynthError(format!(
                "duplicate field {:?} in synthesized type",
                pool.sym_str(f.name)
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn hash_nominal_spec(
    pool: &SemanticPool,
    kind: SynthDeclKind,
    name: SymId,
    packed_mode: PackedMode,
    align_override: u32,
    fields: &[SynthFieldSpec],
    variants: &[SynthVariantSpec],
    representation: OptTermId,
) -> StableDefHash128 {
    let mut h1 = StableHasher::new(0x5359_4E54_484E_4F4D);
    let mut h2 = StableHasher::new(0x5359_4E54_484E_4F4E);

    macro_rules! feed_u32 {
        ($v:expr) => {{
            let val: u32 = $v;
            h1.write_u32(val);
            h2.write_u32(val.rotate_left(13));
        }};
    }
    macro_rules! feed_u64 {
        ($v:expr) => {{
            let val: u64 = $v;
            h1.write_u64(val);
            h2.write_u64(val.rotate_left(29));
        }};
    }

    feed_u32!(kind as u32);
    feed_u64!(pool.sym_hash(name));
    feed_u32!(packed_mode as u32);
    feed_u32!(align_override);
    if let Some(rep) = representation.get() {
        feed_u32!(1);
        feed_u64!(pool.stable_hash(rep));
    } else {
        feed_u32!(0);
    }

    feed_u32!(fields.len() as u32);
    for f in fields {
        feed_u64!(pool.sym_hash(f.name));
        feed_u64!(pool.stable_hash(f.ty));
    }

    feed_u32!(variants.len() as u32);
    for v in variants {
        feed_u64!(pool.sym_hash(v.name));
        feed_u32!(v.shape as u32);
        feed_u32!(v.fields.len() as u32);
        for f in &v.fields {
            feed_u64!(pool.sym_hash(f.name));
            feed_u64!(pool.stable_hash(f.ty));
        }
    }

    let lo = h1.finish() as u128;
    let hi = h2.finish() as u128;
    StableDefHash128::from_u128(lo | (hi << 64))
}
