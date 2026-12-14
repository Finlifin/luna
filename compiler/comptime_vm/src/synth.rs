//! Transactional comptime type & local-definition synthesis (`BuildStruct`, `BuildEnum`,
//! `BuildNewtype`, `PublishLocalDef`) with deterministic content-addressed [`SynthDeclKey`]
//! and zero-pollution rollback (`03-body-ir-and-comptime.md` §三.6.2).

use std::sync::Arc;

use body_ir::{BodyIr, LocalIdx};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, AnalUnitKind, AssociatedRecipeData, BodyIrHandle, ContractBoundary, DeclAttrBits,
    DeclFlags, DeclKind, DeclMeta, DeclSigData, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId,
    NominalHeaderData, NominalLayoutData, PackageId, SafetyLevel, StableDefHash128,
    SynthDeclKey as FcuSynthDeclKey, SynthMethodData, TypeHeadKey,
};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{
    AbiKind, DeclId, ExtraSlice, OptDeclId, OptSymId, OptTermId, PackedMode, ParamSpec,
    SemanticPool, Sort, StableHasher, SymId, TermData, TermId, TermKey, ThreadId, VariantShape,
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

/// Staged method inside a comptime-synthesized inherent or trait `impl` block (`meta.ImplBuilder`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedMethodDef {
    pub name: SymId,
    pub is_public: bool,
    pub is_comptime: bool,
    pub is_pure: bool,
    pub is_unsafe: bool,
    pub is_inline: bool,
    pub is_variadic: bool,
    pub is_weak: bool,
    pub abi: Option<AbiKind>,
    pub link_name: Option<String>,
    pub params: Vec<(SymId, TermId)>,
    pub param_defaults: Vec<(bool, Option<String>)>,
    pub return_type: TermId,
    pub return_reach_slots: Vec<u32>,
    pub error_row: Option<TermId>,
    pub body_source: Option<String>,
    pub type_bindings: Vec<(SymId, TermId)>,
}

/// Staged inherent or trait `impl` block published via `meta.ImplBuilder.publish`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedImplDef {
    pub staged_id: DeclId,
    pub key: SynthDeclKey,
    pub target_ty: TermId,
    pub trait_ty: Option<TermId>,
    pub assoc_bindings: Vec<(SymId, TermId)>,
    pub methods: Vec<StagedMethodDef>,
}

/// O(1) rollback checkpoint for speculative elaboration (`LocalUndoLog`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynthCheckpoint {
    pub next_seq: u32,
    pub nominals_len: usize,
    pub locals_len: usize,
    pub impls_len: usize,
    pub link_libs_len: usize,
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
    impls: Vec<StagedImplDef>,
    link_libs: Vec<String>,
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
            impls: Vec::new(),
            link_libs: Vec::new(),
            nominal_index: FxHashMap::default(),
            local_index: FxHashMap::default(),
        }
    }

    #[inline]
    pub fn owner_unit(&self) -> AnalUnit {
        self.owner_unit
    }

    #[inline]
    pub fn pkg(&self) -> PackageId {
        self.pkg
    }

    #[inline]
    pub fn total_staged(&self) -> usize {
        self.nominals.len() + self.locals.len() + self.impls.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nominals.is_empty()
            && self.locals.is_empty()
            && self.impls.is_empty()
            && self.link_libs.is_empty()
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
            impls_len: self.impls.len(),
            link_libs_len: self.link_libs.len(),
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
        self.impls.truncate(cp.impls_len);
        self.link_libs.truncate(cp.link_libs_len);
    }

    /// Discard all staged definitions cleanly (e.g. on comptime error or budget exhaustion).
    pub fn discard(&mut self) {
        self.next_seq = 0;
        self.nominals.clear();
        self.locals.clear();
        self.impls.clear();
        self.link_libs.clear();
        self.nominal_index.clear();
        self.local_index.clear();
    }

    /// Stage a native link library directive (e.g. `"m"`, `"z"`).
    pub fn stage_link_library(&mut self, lib: String) {
        if !lib.is_empty() && !self.link_libs.iter().any(|l| l == &lib) {
            self.link_libs.push(lib);
        }
    }

    /// A draft must satisfy the same ownership rule as a source inherent impl.
    /// An uncommitted identity belongs only to the VM that staged it.
    pub(crate) fn owns_impl_target(
        &self,
        pool: &SemanticPool,
        fcu: Option<&Fcu>,
        target: TermId,
    ) -> bool {
        let builtin_pkg =
            |pkg| fcu.is_some_and(|f| f.protocols.builtin_implementation_packages.contains(&pkg));
        match pool.view(target) {
            TermData::Nominal { decl, .. } if is_staged_decl(decl) => {
                self.lookup_nominal(decl).is_some()
            }
            TermData::Nominal { decl, .. } | TermData::NormalForm { head: decl, .. } => {
                fcu.and_then(|f| f.decls.meta(decl)).is_some_and(|m| {
                    m.pkg == self.pkg || (builtin_pkg(self.pkg) && builtin_pkg(m.pkg))
                })
            }
            TermData::Primitive(_)
            | TermData::Pointer(_)
            | TermData::Optional(_)
            | TermData::Tuple(_)
            | TermData::ErrorResult { .. }
            | TermData::DeferredErrorResult { .. }
            | TermData::Function { .. }
            | TermData::PureFunction(_)
            | TermData::UnsafeFunction(_)
            | TermData::AbiFunction { .. }
            | TermData::ComptimeFunction(_)
            | TermData::NormalFormFunction { .. }
            | TermData::CodeExpr { .. }
            | TermData::CodePattern { .. } => builtin_pkg(self.pkg),
            _ => false,
        }
    }

    /// Check trait impl orphan ownership: either the trait or the target must belong to this package.
    pub(crate) fn owns_trait_impl(
        &self,
        pool: &SemanticPool,
        fcu: Option<&Fcu>,
        target: TermId,
        trait_ty: TermId,
    ) -> bool {
        let Some(trait_decl) = extract_trait_decl(pool, fcu, trait_ty) else {
            return false;
        };
        if self.owns_impl_target(pool, fcu, target) {
            return true;
        }
        let builtin_pkg =
            |pkg| fcu.is_some_and(|f| f.protocols.builtin_implementation_packages.contains(&pkg));
        fcu.and_then(|f| f.decls.meta(trait_decl))
            .is_some_and(|m| m.pkg == self.pkg || (builtin_pkg(self.pkg) && builtin_pkg(m.pkg)))
    }

    /// Stage a complete inherent or trait method batch. A conflict leaves the checkpoint and all
    /// previous batches intact, so error handling can amend and retry the draft.
    pub fn stage_impl(
        &mut self,
        pool: &SemanticPool,
        fcu: Option<&Fcu>,
        target_ty: TermId,
        trait_ty: Option<TermId>,
        assoc_bindings: Vec<(SymId, TermId)>,
        methods: Vec<StagedMethodDef>,
        max_synth_defs: usize,
    ) -> VmResult<Option<DeclId>> {
        let mut names = FxHashSet::default();
        for m in &methods {
            if m.name == SymId::EMPTY || !names.insert(m.name) {
                return Ok(None);
            }
        }
        if let Some(tr_ty) = trait_ty {
            let Some(trait_decl) = extract_trait_decl(pool, fcu, tr_ty) else {
                return Ok(None);
            };
            // Conflict against any prior staged trait impl for the same (trait, target).
            if self.impls.iter().any(|prior| {
                prior.target_ty == target_ty
                    && prior
                        .trait_ty
                        .and_then(|pt| extract_trait_decl(pool, fcu, pt))
                        == Some(trait_decl)
            }) {
                return Ok(None);
            }
            // Conflict against already-committed impls in `Fcu` for the same (trait, target).
            if let Some(fcu) = fcu {
                if let Some(head) = type_head_of_committed_term(pool, target_ty) {
                    let mut existing = fcu.impl_index.lookup_bucket(trait_decl, head);
                    existing.extend(fcu.hir.syntactic_impl_candidates(trait_decl, head));
                    for imp_decl in existing {
                        if let Some(hdr) = fcu.decls.impls.get(imp_decl.0) {
                            if hdr.trait_decl == trait_decl
                                && hdr.named_impl.is_none()
                                && hdr.subject == target_ty
                            {
                                return Ok(None);
                            }
                        }
                    }
                }
            }
        } else {
            if self.impls.iter().any(|prior| {
                prior.trait_ty.is_none()
                    && prior.target_ty == target_ty
                    && prior.methods.iter().any(|m| names.contains(&m.name))
            }) {
                return Ok(None);
            }
            if let Some(fcu) = fcu
                && let Some(head) = type_head_of_committed_term(pool, target_ty)
            {
                for &m_name in &names {
                    for existing_m in fcu.inherent_index.lookup(head, m_name) {
                        if let Some(parent) =
                            fcu.decls.meta(existing_m).and_then(|m| m.parent.get())
                            && let Some(hdr) = fcu.decls.impls.get(parent.0)
                            && hdr.subject == target_ty
                        {
                            return Ok(None);
                        }
                    }
                }
            }
        }
        self.check_limit(max_synth_defs)?;
        let mut h1 = StableHasher::new(0x5359_4E54_4849_4D50);
        let mut h2 = StableHasher::new(0x5359_4E54_4849_4D51);
        h1.write_u64(pool.stable_hash(target_ty));
        h2.write_u64(pool.stable_hash(target_ty).rotate_left(17));
        h1.write_u8(trait_ty.is_some() as u8);
        if let Some(tr_ty) = trait_ty {
            h1.write_u64(pool.stable_hash(tr_ty));
            h2.write_u64(pool.stable_hash(tr_ty).rotate_left(11));
        }
        h1.write_u32(assoc_bindings.len() as u32);
        for &(aname, aty) in &assoc_bindings {
            h1.write_u64(pool.sym_hash(aname));
            h2.write_u64(pool.stable_hash(aty));
        }
        h1.write_u32(methods.len() as u32);
        for m in &methods {
            h1.write_u64(pool.sym_hash(m.name));
            h2.write_u64(pool.stable_hash(m.return_type));
            h1.write_u8(m.is_public as u8);
            h1.write_u8(m.is_comptime as u8);
            h1.write_u8(m.is_pure as u8);
            h1.write_u8(m.is_unsafe as u8);
            h1.write_u8(m.is_inline as u8);
            h1.write_u8(m.is_variadic as u8);
            h1.write_u8(m.is_weak as u8);
            h1.write_u8(m.abi.map_or(u8::MAX, |abi| abi as u8));
            h1.write_u8(m.error_row.is_some() as u8);
            if let Some(row) = m.error_row {
                h1.write_u64(pool.stable_hash(row));
            }
            h1.write_u32(m.return_reach_slots.len() as u32);
            for &slot in &m.return_reach_slots {
                h1.write_u32(slot);
            }
            h1.write_u32(m.param_defaults.len() as u32);
            for (is_named, def_src) in &m.param_defaults {
                h1.write_u8(*is_named as u8);
                h2.write_u8(def_src.is_some() as u8);
                if let Some(text) = def_src {
                    h2.write_u64(text.len() as u64);
                    for byte in text.bytes() {
                        h2.write_u8(byte);
                    }
                }
            }
            for bindings in [&m.params, &m.type_bindings] {
                h1.write_u32(bindings.len() as u32);
                for &(name, ty) in bindings {
                    h1.write_u64(pool.sym_hash(name));
                    h2.write_u64(pool.stable_hash(ty));
                }
            }
            for text in [&m.link_name, &m.body_source] {
                h2.write_u8(text.is_some() as u8);
                if let Some(text) = text {
                    h2.write_u64(text.len() as u64);
                    for byte in text.bytes() {
                        h2.write_u8(byte);
                    }
                }
            }
        }
        let canonical_hash =
            StableDefHash128::from_u128((h1.finish() as u128) | ((h2.finish() as u128) << 64));
        let site_seq = self.alloc_seq();
        let staged_id = DeclId(STAGED_DECL_BIT | site_seq);
        let key = SynthDeclKey {
            owner_unit: self.owner_unit,
            site_seq,
            kind: SynthDeclKind::LocalImpl,
            canonical_hash,
        };
        self.impls.push(StagedImplDef {
            staged_id,
            key,
            target_ty,
            trait_ty,
            assoc_bindings,
            methods,
        });
        Ok(Some(staged_id))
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
        if align_override != 0
            && (!align_override.is_power_of_two() || packed_mode != PackedMode::None)
        {
            return Err(VmError::InvalidOperation("invalid struct alignment".into()));
        }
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
            let nom_stable_hash = provenance_stable_hash(
                fcu,
                nom.key.owner_unit,
                nom.key.site_seq,
                nom.key.canonical_hash,
            );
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
                stable_hash: nom_stable_hash,
            };
            let decl_id = fcu.decls.intern_synth_decl(fcu_key, meta);

            // Drafts can refer to earlier products of the same factory. Do not
            // leak VM-local handles through fields, variants or newtype payloads.
            let remap = |ty| remap_staged_term(&fcu.pool, tid, ty, &commit.staged_to_committed);
            let mut fields = nom.fields.clone();
            let mut variants = nom.variants.clone();
            for field in fields
                .iter_mut()
                .chain(variants.iter_mut().flat_map(|v| &mut v.fields))
            {
                field.ty = remap(field.ty);
            }
            let fields_slice = encode_synth_fields(&fcu.pool, tid, &fields);
            let variants_slice = encode_synth_variants(&fcu.pool, tid, &variants);

            let header = NominalHeaderData {
                kind: nom.key.kind.to_decl_kind(),
                packed_mode: nom.packed_mode as u8,
                is_sized: nom.is_sized,
                is_comptime_only: nom.is_comptime_only,
                align_override: nom.align_override,
                type_params: ExtraSlice::EMPTY,
                fields: fields_slice,
                variants: variants_slice,
                nf_result_ty: nom
                    .representation
                    .get()
                    .map_or(OptTermId::NONE, |ty| remap(ty).some()),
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
            let local_stable_hash = provenance_stable_hash(
                fcu,
                local.key.owner_unit,
                local.key.site_seq,
                local.key.canonical_hash,
            );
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
                stable_hash: local_stable_hash,
            };
            let decl_id = fcu.decls.intern_synth_decl(fcu_key, meta);
            if let Some(body) = &local.body {
                let handle = fcu.body_store.insert(Arc::clone(body));
                fcu.decls.bodies.set(decl_id.0, handle);
            }
            commit.staged_to_committed.insert(local.staged_id, decl_id);
            commit.committed.push((local.key, decl_id));
        }

        for lib in &self.link_libs {
            fcu.add_link_library(lib);
        }

        let owner_is_local_body = matches!(
            self.owner_unit.kind,
            AnalUnitKind::FnBody | AnalUnitKind::OpenInstance
        );
        for imp in &self.impls {
            let target_ty =
                remap_staged_term(&fcu.pool, tid, imp.target_ty, &commit.staged_to_committed);
            let remapped_trait_ty = imp
                .trait_ty
                .map(|tr| remap_staged_term(&fcu.pool, tid, tr, &commit.staged_to_committed));
            let trait_decl = remapped_trait_ty
                .and_then(|tr| extract_trait_decl(&fcu.pool, Some(fcu), tr))
                .unwrap_or(DeclId(u32::MAX));
            // Fresh types carry their own methods out of any factory, and module-level
            // declarations (`const` / `typealias` / `comptime` items) publish package-visible
            // inherent or trait impls on local types. Extensions on pre-existing types staged
            // inside a function body remain lexical (`IS_LOCAL_IMPL`).
            let is_fresh_staged = matches!(
                fcu.pool.view(imp.target_ty),
                TermData::Nominal { decl, .. } if is_staged_decl(decl)
            );
            let target_head = if is_fresh_staged || !owner_is_local_body {
                type_head_of_committed_term(&fcu.pool, target_ty)
            } else {
                None
            };
            let scope_flags = if target_head.is_none() {
                DeclFlags::IS_LOCAL_IMPL
            } else {
                DeclFlags::empty()
            };
            let impl_fcu_key = FcuSynthDeclKey::Provenance {
                parent: imp.key.owner_unit,
                site_seq: imp.key.site_seq,
            };
            let impl_stable_hash = provenance_stable_hash(
                fcu,
                imp.key.owner_unit,
                imp.key.site_seq,
                imp.key.canonical_hash,
            );
            let impl_meta = DeclMeta {
                pkg: self.pkg,
                kind: DeclKind::Impl,
                boundary: ContractBoundary::Public,
                file: self.file,
                module: self.module,
                flags: DeclFlags::IS_SYNTHETIC | scope_flags,
                hir_item: 0,
                name: SymId::EMPTY,
                parent: OptDeclId::NONE,
                stable_hash: impl_stable_hash,
            };
            let impl_decl = fcu.decls.intern_synth_decl(impl_fcu_key, impl_meta);

            // Publish any associated type bindings on trait impls.
            let mut remapped_assocs: Vec<(SymId, TermId)> =
                Vec::with_capacity(imp.assoc_bindings.len());
            let mut assoc_decls: Vec<u32> = Vec::with_capacity(imp.assoc_bindings.len());
            if trait_decl != DeclId(u32::MAX) && !imp.assoc_bindings.is_empty() {
                let trait_members: Vec<DeclId> = fcu
                    .decls
                    .traits
                    .get(trait_decl.0)
                    .map(|th| {
                        fcu.pool
                            .extra_slice(th.members)
                            .iter()
                            .copied()
                            .map(DeclId)
                            .collect()
                    })
                    .unwrap_or_default();
                let base_hash = u128::from_le_bytes(impl_stable_hash.0);
                for (ai, &(aname, raw_aty)) in imp.assoc_bindings.iter().enumerate() {
                    let aty =
                        remap_staged_term(&fcu.pool, tid, raw_aty, &commit.staged_to_committed);
                    remapped_assocs.push((aname, aty));
                    let member_decl = trait_members
                        .iter()
                        .copied()
                        .find(|&tm| {
                            fcu.decls
                                .meta(tm)
                                .is_some_and(|m| m.name == aname && m.kind == DeclKind::AssocType)
                        })
                        .unwrap_or(DeclId(0));
                    let mut ah = StableHasher::new(0x5359_4E54_4841_5353);
                    ah.write_u64(base_hash as u64);
                    ah.write_u64((base_hash >> 64) as u64);
                    ah.write_u32(ai as u32);
                    ah.write_u64(fcu.pool.sym_hash(aname));
                    let a_hash = StableDefHash128::from_u128(
                        (ah.finish() as u128) | ((base_hash >> 64) << 64),
                    );
                    let assoc_fcu_key = FcuSynthDeclKey::ImplAssoc {
                        impl_decl,
                        assoc_idx: ai as u32,
                    };
                    let assoc_meta = DeclMeta {
                        pkg: self.pkg,
                        kind: DeclKind::AssocType,
                        boundary: ContractBoundary::Public,
                        file: self.file,
                        module: self.module,
                        flags: DeclFlags::IS_SYNTHETIC | DeclFlags::IS_PUBLIC | scope_flags,
                        hir_item: 0,
                        name: aname,
                        parent: impl_decl.some(),
                        stable_hash: a_hash,
                    };
                    let assoc_decl = fcu.decls.intern_synth_decl(assoc_fcu_key, assoc_meta);
                    fcu.decls.assoc_recipes.publish(
                        assoc_decl.0,
                        AssociatedRecipeData {
                            impl_decl,
                            member_decl,
                            equation_term: OptTermId::some(aty),
                            init_body: BodyIrHandle::NONE,
                        },
                    );
                    assoc_decls.push(assoc_decl.0);
                }
            }

            let mut method_decls: Vec<u32> = Vec::with_capacity(imp.methods.len());

            for (mi, m) in imp.methods.iter().enumerate() {
                let remapped_params: Vec<(SymId, TermId)> = m
                    .params
                    .iter()
                    .map(|&(pn, pt)| {
                        (
                            pn,
                            remap_staged_term(&fcu.pool, tid, pt, &commit.staged_to_committed),
                        )
                    })
                    .collect();
                let raw_ret =
                    remap_staged_term(&fcu.pool, tid, m.return_type, &commit.staged_to_committed);
                let final_ret = if let Some(err_ty) = m.error_row {
                    let remapped_err =
                        remap_staged_term(&fcu.pool, tid, err_ty, &commit.staged_to_committed);
                    if matches!(fcu.pool.view(raw_ret), TermData::ErrorResult { .. }) {
                        raw_ret
                    } else {
                        fcu.pool.intern_term(
                            tid,
                            &TermKey::ErrorResult {
                                errors: &[remapped_err],
                                result: raw_ret,
                            },
                        )
                    }
                } else {
                    raw_ret
                };
                let mut remapped_bindings: Vec<(SymId, TermId)> = m
                    .type_bindings
                    .iter()
                    .map(|&(bn, bt)| {
                        (
                            bn,
                            remap_staged_term(&fcu.pool, tid, bt, &commit.staged_to_committed),
                        )
                    })
                    .collect();
                for &(aname, aty) in &remapped_assocs {
                    if !remapped_bindings.iter().any(|&(bn, _)| bn == aname) {
                        remapped_bindings.push((aname, aty));
                    }
                }

                let param_sort = if m.is_comptime {
                    Sort::ComptimeValue
                } else {
                    Sort::Runtime
                };
                let param_specs: Vec<ParamSpec> = remapped_params
                    .iter()
                    .map(|&(_, ty)| ParamSpec {
                        ty,
                        sort: param_sort,
                    })
                    .collect();
                let param_domains: Vec<TermId> =
                    remapped_params.iter().map(|&(_, ty)| ty).collect();
                let mut default_indices: Vec<u32> = Vec::new();
                for (pi, &(is_named, ref def_src)) in m.param_defaults.iter().enumerate() {
                    if is_named || def_src.is_some() {
                        default_indices.push(pi as u32);
                    }
                }
                let mut sig_term = fcu.pool.intern_term(
                    tid,
                    &TermKey::Function {
                        params: &param_specs,
                        result: final_ret,
                    },
                );
                if m.is_comptime {
                    sig_term = fcu
                        .pool
                        .intern_term(tid, &TermKey::ComptimeFunction(sig_term));
                }
                if m.is_pure {
                    sig_term = fcu.pool.intern_term(tid, &TermKey::PureFunction(sig_term));
                } else if m.is_unsafe {
                    sig_term = fcu
                        .pool
                        .intern_term(tid, &TermKey::UnsafeFunction(sig_term));
                }

                let mut m_flags = DeclFlags::IS_SYNTHETIC | scope_flags;
                if m.is_public || trait_decl != DeclId(u32::MAX) {
                    m_flags |= DeclFlags::IS_PUBLIC;
                }
                if m.is_comptime {
                    m_flags |= DeclFlags::IS_COMPTIME;
                }
                if m.is_pure {
                    m_flags |= DeclFlags::IS_PURE;
                }
                if m.is_unsafe {
                    m_flags |= DeclFlags::IS_UNSAFE;
                }
                if m.is_inline {
                    m_flags |= DeclFlags::IS_INLINE;
                }
                if m.is_variadic {
                    m_flags |= DeclFlags::C_VARIADIC;
                }
                if m.is_weak {
                    m_flags |= DeclFlags::WEAK_LINKAGE;
                }
                if let Some(abi) = m.abi {
                    m_flags |= DeclFlags::C_ABI;
                    match abi {
                        AbiKind::C => {}
                        AbiKind::System => m_flags |= DeclFlags::SYSTEM_ABI,
                        AbiKind::Stdcall => m_flags |= DeclFlags::STDCALL_ABI,
                        AbiKind::Win64 => m_flags |= DeclFlags::WIN64_ABI,
                        AbiKind::Sysv64 => m_flags |= DeclFlags::SYSV64_ABI,
                    }
                }

                let mut m_attrs = DeclAttrBits::empty();
                if m.is_inline {
                    m_attrs |= DeclAttrBits::INLINE_ALWAYS;
                }
                if m.is_comptime && m.is_pure {
                    m_attrs |= DeclAttrBits::PURE_COMPTIME;
                }
                if m.abi.is_some() && m.body_source.is_none() {
                    m_attrs |= DeclAttrBits::NO_MANGLE;
                }

                let mut guarantee_words: Vec<u32> = Vec::new();
                for &slot in &m.return_reach_slots {
                    SignatureGuarantee::Reach(slot, &[]).encode(&mut guarantee_words);
                }

                let base_hash = u128::from_le_bytes(impl_stable_hash.0);
                let mut mh = StableHasher::new(0x5359_4E54_484D_4554);
                mh.write_u64(base_hash as u64);
                mh.write_u64((base_hash >> 64) as u64);
                mh.write_u32(mi as u32);
                mh.write_u64(fcu.pool.sym_hash(m.name));
                let m_hash =
                    StableDefHash128::from_u128((mh.finish() as u128) | ((base_hash >> 64) << 64));
                let method_fcu_key = FcuSynthDeclKey::ImplMethod {
                    impl_decl,
                    method_idx: mi as u32,
                };
                let method_meta = DeclMeta {
                    pkg: self.pkg,
                    kind: DeclKind::Function,
                    boundary: if m.is_public || trait_decl != DeclId(u32::MAX) {
                        ContractBoundary::Public
                    } else {
                        ContractBoundary::Private
                    },
                    file: self.file,
                    module: self.module,
                    flags: m_flags,
                    hir_item: 0,
                    name: m.name,
                    parent: impl_decl.some(),
                    stable_hash: m_hash,
                };
                let method_decl = fcu.decls.intern_synth_decl(method_fcu_key, method_meta);
                let domains_slice = fcu.pool.alloc_term_slice(tid, &param_domains);
                let sig_data = DeclSigData {
                    sig: sig_term,
                    type_params: ExtraSlice::EMPTY,
                    normal_params: domains_slice,
                    param_domains: domains_slice,
                    capabilities: ExtraSlice::EMPTY,
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: if guarantee_words.is_empty() {
                        ExtraSlice::EMPTY
                    } else {
                        fcu.pool.alloc_extra(tid, &guarantee_words)
                    },
                    defaults: if default_indices.is_empty() {
                        ExtraSlice::EMPTY
                    } else {
                        fcu.pool.alloc_extra(tid, &default_indices)
                    },
                    lexical_plan_id: 0,
                    safety_level: if m.is_unsafe {
                        SafetyLevel::Unsafe
                    } else {
                        SafetyLevel::Safe
                    },
                    attrs: m_attrs,
                };
                fcu.decls.sigs.publish(method_decl.0, sig_data);

                if let Some(ref lname) = m.link_name {
                    fcu.decls
                        .external_link_names
                        .write()
                        .insert(method_decl, lname.clone());
                }
                if let Some(ref src) = m.body_source {
                    fcu.decls.synth_methods.write().insert(
                        method_decl,
                        SynthMethodData {
                            target_ty,
                            params: remapped_params,
                            param_defaults: m.param_defaults.clone(),
                            return_type: final_ret,
                            body_source: src.clone(),
                            type_bindings: remapped_bindings,
                            scope_pkg: self.pkg,
                            scope_file: self.file,
                            scope_module: self.module,
                        },
                    );
                }
                method_decls.push(method_decl.0);
            }

            let methods_slice = fcu.pool.alloc_extra(tid, &method_decls);
            let assoc_slice = if assoc_decls.is_empty() {
                ExtraSlice::EMPTY
            } else {
                fcu.pool.alloc_extra(tid, &assoc_decls)
            };
            let impl_phase = if trait_decl != DeclId(u32::MAX)
                && fcu
                    .decls
                    .meta(trait_decl)
                    .is_some_and(|tm| tm.flags.contains(DeclFlags::IS_COMPTIME))
            {
                ImplPhase::Comptime
            } else if !imp.methods.is_empty() && imp.methods.iter().all(|m| m.is_comptime) {
                ImplPhase::Comptime
            } else {
                ImplPhase::Runtime
            };
            fcu.decls.impls.publish(
                impl_decl.0,
                ImplHeaderData {
                    trait_decl,
                    subject: target_ty,
                    type_params: ExtraSlice::EMPTY,
                    clauses: ExtraSlice::EMPTY,
                    phase: impl_phase,
                    named_impl: OptSymId::NONE,
                    assoc_recipes: assoc_slice,
                    methods: methods_slice,
                },
            );
            // Publish lookup entries only once every member and the parent
            // header can be queried. Failed staging never reaches this index.
            if let Some(head) = target_head {
                if trait_decl != DeclId(u32::MAX) {
                    fcu.hir
                        .register_syntactic_impl_head(trait_decl, head, impl_decl);
                    let mut bucket = fcu.impl_index.lookup_bucket(trait_decl, head);
                    if !bucket.contains(&impl_decl) {
                        bucket.push(impl_decl);
                        fcu.impl_index.publish_bucket(trait_decl, head, bucket);
                    }
                } else {
                    for (m, &raw) in imp.methods.iter().zip(&method_decls) {
                        fcu.inherent_index.insert(head, m.name, DeclId(raw));
                    }
                }
            }
            commit.staged_to_committed.insert(imp.staged_id, impl_decl);
            commit.committed.push((imp.key, impl_decl));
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

/// Mix `(owner_unit, site_seq)` provenance into a synthesized definition's structural
/// `StableDefHash128` so identically-shaped synthesized types/impls from distinct call sites
/// (e.g. two modules each invoking `std.ffi.c.DynamicLink` with identical symbol sets) receive
/// distinct `DeclMeta.stable_hash` entries in `stable_hash_map` and `.flimg` images.
fn provenance_stable_hash(
    fcu: &Fcu,
    owner_unit: AnalUnit,
    site_seq: u32,
    canonical_hash: StableDefHash128,
) -> StableDefHash128 {
    let base = u128::from_le_bytes(canonical_hash.0);
    let mut h1 = StableHasher::new(0x5359_4E54_4850_5231);
    let mut h2 = StableHasher::new(0x5359_4E54_4850_5232);
    h1.write_u64(base as u64);
    h2.write_u64((base >> 64) as u64);
    h1.write_u32(owner_unit.kind as u32);
    h2.write_u32(site_seq);
    h1.write_u32(owner_unit.sub as u32);
    if !owner_unit.is_none()
        && let Some(owner_meta) = fcu.decls.meta(DeclId(owner_unit.id))
        && owner_meta.stable_hash != StableDefHash128::ZERO
    {
        let oh = u128::from_le_bytes(owner_meta.stable_hash.0);
        h1.write_u64(oh as u64);
        h2.write_u64((oh >> 64) as u64);
    } else {
        h1.write_u64(owner_unit.pack_u64());
        h2.write_u64(owner_unit.pack_u64().rotate_left(23));
    }
    StableDefHash128::from_u128((h1.finish() as u128) | ((h2.finish() as u128) << 64))
}

/// Recursively remap unit-local staged `DeclId`s into their committed `Fcu` `DeclId`s.
fn remap_staged_term(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    map: &FxHashMap<DeclId, DeclId>,
) -> TermId {
    if map.is_empty() || term.is_preinterned() {
        return term;
    }
    match pool.view(term) {
        TermData::Nominal { decl, args } => {
            let new_decl = map.get(&decl).copied().unwrap_or(decl);
            let new_args: SmallVec<[TermId; 4]> = args
                .iter()
                .map(|&a| remap_staged_term(pool, tid, a, map))
                .collect();
            if new_decl == decl && new_args.as_slice() == args.as_slice() {
                term
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: new_decl,
                        args: &new_args,
                    },
                )
            }
        }
        TermData::NormalForm { head, args, sort } => {
            let new_args: SmallVec<[TermId; 4]> = args
                .iter()
                .map(|&a| remap_staged_term(pool, tid, a, map))
                .collect();
            if new_args.as_slice() == args.as_slice() {
                term
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::NormalForm {
                        head,
                        args: &new_args,
                        sort,
                    },
                )
            }
        }
        TermData::Pointer(inner) => {
            let ni = remap_staged_term(pool, tid, inner, map);
            if ni == inner {
                term
            } else {
                pool.intern_term(tid, &TermKey::Pointer(ni))
            }
        }
        TermData::Optional(inner) => {
            let ni = remap_staged_term(pool, tid, inner, map);
            if ni == inner {
                term
            } else {
                pool.intern_term(tid, &TermKey::Optional(ni))
            }
        }
        TermData::ErrorResult { errors, result } => {
            let nr = remap_staged_term(pool, tid, result, map);
            let ne: SmallVec<[TermId; 4]> = errors
                .into_iter()
                .map(|e| remap_staged_term(pool, tid, e, map))
                .collect();
            pool.intern_term(
                tid,
                &TermKey::ErrorResult {
                    errors: &ne,
                    result: nr,
                },
            )
        }
        TermData::Function { params, result } => {
            let nr = remap_staged_term(pool, tid, result, map);
            let np: SmallVec<[ParamSpec; 8]> = params
                .into_iter()
                .map(|p| ParamSpec {
                    ty: remap_staged_term(pool, tid, p.ty, map),
                    sort: p.sort,
                })
                .collect();
            pool.intern_term(
                tid,
                &TermKey::Function {
                    params: &np,
                    result: nr,
                },
            )
        }
        TermData::UnsafeFunction(inner) => {
            let ni = remap_staged_term(pool, tid, inner, map);
            if ni == inner {
                term
            } else {
                pool.intern_term(tid, &TermKey::UnsafeFunction(ni))
            }
        }
        TermData::PureFunction(inner) => {
            let ni = remap_staged_term(pool, tid, inner, map);
            if ni == inner {
                term
            } else {
                pool.intern_term(tid, &TermKey::PureFunction(ni))
            }
        }
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => {
            let ni = remap_staged_term(pool, tid, inner, map);
            if ni == inner {
                term
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::AbiFunction {
                        abi,
                        variadic,
                        inner: ni,
                    },
                )
            }
        }
        TermData::Tuple(elems) => {
            let ne: SmallVec<[TermId; 4]> = elems
                .into_iter()
                .map(|e| remap_staged_term(pool, tid, e, map))
                .collect();
            pool.intern_term(tid, &TermKey::Tuple(&ne))
        }
        _ => term,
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

fn extract_trait_decl(pool: &SemanticPool, fcu: Option<&Fcu>, ty: TermId) -> Option<DeclId> {
    let decl = match pool.view(ty) {
        TermData::TraitObject { interface, .. } => interface,
        TermData::Nominal { decl, .. } | TermData::NormalForm { head: decl, .. } => decl,
        _ => return None,
    };
    if let Some(fcu) = fcu {
        if fcu
            .decls
            .meta(decl)
            .is_some_and(|m| m.kind == DeclKind::Trait)
        {
            return Some(decl);
        }
        return None;
    }
    Some(decl)
}

fn type_head_of_committed_term(pool: &SemanticPool, ty: TermId) -> Option<TypeHeadKey> {
    match pool.view(ty) {
        TermData::Nominal { decl, .. } if !is_staged_decl(decl) => Some(TypeHeadKey::nominal(decl)),
        TermData::NormalForm { head, .. } if !is_staged_decl(head) => {
            Some(TypeHeadKey::normal_form(head))
        }
        TermData::TraitObject { interface, .. } => Some(TypeHeadKey::trait_object(interface)),
        TermData::Primitive(p) => p.fixed_id().map(TypeHeadKey::primitive),
        TermData::Pointer(_) => Some(TypeHeadKey::pointer()),
        TermData::Optional(_) => Some(TypeHeadKey::optional()),
        _ => None,
    }
}
