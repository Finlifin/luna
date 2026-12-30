//! Direct per-`MonoKey` `BodyIr` + `FnVerificationSummary` → `IirUnit` lowering
//! (`04-downstream-no-package.md` §3.1 — ZERO `nir::Package`, ZERO `iir::Package`!).
//!
//! Responsibilities:
//! - Substitutes generic `type_args`, `Rigid` parameters, `Bound` binders, and canonical
//!   runtime `Hole`s via `SemanticPool`.
//! - Applies `DefaultAllocator` zero-`AllocErr` reduction (`![] T` vs `![AllocErr] T`),
//!   eliminating `AllocErr` from the concrete error row and lowering `DefaultAllocator` OOM
//!   failures to `IirOp::AbortOom`.
//! - Lowers structured control flow (`if`, `loop`/`break`/`continue`, `match` + `CompactMatchPlan`),
//!   closures + capture environments, error transport (`ErrorWrap` / `ErrorElim`, strictly
//!   separate from effects!), direct algebraic effect ops & `#{}`, `BitSelection` updates,
//!   and concrete intrinsics.
//! - Applies `FnVerificationSummary::flow_elisions` zero-copy (proven `CheckPredicate`s become
//!   side-effect-preserving `IirOp::Discard`).
//! - Injects verified cleanup/drop sites from `FnVerificationSummary::cleanup_sites` into
//!   `IirOp::CleanupScope` + `IirOp::DropCall` / `IirOp::DropTraitObject`, collecting all
//!   discovered `DropGlueRoot`s, `DynVtableKey`s, and transitive callee `MonoKey`s.
//! - Computes `PhysicalCodegenKey`, deterministic mangled symbol, canonical `content_hash`, and
//!   runs strict [`verify_iir_unit_and_emit`] before returning `Ok(IirUnit)`.

use body_ir::{
    BodyIrRef, CompactMatchPlan, ErrorConversion, ExprId, ExprView, LocalFlags, LocalIdx,
    MatchPlanIdx, PatView, PatternStore, PredicateKind, RawPatOp, SourceRange, pack_flags24,
    pack_sub, pack2, unpack2,
};
use fcu::{
    AnalUnit, DeclFlags, DeclId, DeclKind, DiagId, ExtraSlice, Fcu, FileId, FnVerificationSummary,
    GlobalRuntimeId, ModuleId, OptTermId, PackageId, PerThread, RuntimeEnvId, Severity, Sort,
    SourceSpan, TermId, ThreadId, TypeRef, VerifyKey,
};
use flurry_hash::Sha256;
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{
    FieldLookup, LayoutError, LayoutWorld, NominalKind, NominalLayoutIds, NormalFormRole,
    RuntimeAtom, RuntimeAtomKind, SemanticPool, SymId, TargetData, TermData, TermKey, compose_env,
    compute_bit_width, compute_field_offset, compute_has_niche, compute_layout, compute_needs_drop,
    compute_stride, subst_holes, subst_rigids, subst_term,
};
use smallvec::SmallVec;

use crate::mono::{
    DropGlueRoot, DynVtableKey, EnvSlotDeliveryKind, MonoKey, RuntimeEnvShape, RuntimeEnvShapeId,
    compute_physical_codegen_key, intern_runtime_env_shape, resolve_runtime_env_shape,
};
use crate::unit::{
    AffineParamDisposition, BehaviorAttributes, CLEANUP_SCOPE_SYNTHETIC_BIT, CleanupActionKind,
    EnvDeliverySource, FunctionLinkAttrs, IirEnvParam, IirId, IirInstView, IirLocalMeta, IirOp,
    IirParam, IirUnit, LoweredCleanupSite, PointerParamAttrs, RuntimeEnvDeliveryEntry,
    RuntimeEnvDeliveryPlan, ScalarCmpOp, SummaryCleanupSite, convert_bit_selection,
    decode_callsite_behaviors, decode_cleanup_plan, decode_param_contracts,
    encode_iir_bit_selections, is_flow_check_elided,
};
use crate::verify::verify_iir_unit_and_emit;

/// Read-only [`LayoutWorld`] over an immutable [`Fcu`], ensuring that IIR
/// constant-folding of `Type.*` layout queries invokes the exact same
/// `semantic_pool::layout` kernel as `comptime_vm` and `fcu_elab`.
pub struct FcuLayoutWorld<'a> {
    pub fcu: &'a Fcu,
    pub tid: ThreadId,
}

impl<'a> FcuLayoutWorld<'a> {
    #[inline]
    pub fn new(fcu: &'a Fcu, tid: ThreadId) -> Self {
        Self { fcu, tid }
    }
}

/// Read-only [`comptime_vm::ComptimeHost`] over an immutable [`Fcu`], allowing IIR
/// lowering to evaluate general comptime argument expressions (including bitwise ops,
/// struct field access, control flow, and calls to `pure comptime fn`s) through the
/// unified [`comptime_vm::ComptimeVm`] without duplicating interpreter logic.
struct IirComptimeHost<'a> {
    fcu: &'a Fcu,
    tid: ThreadId,
}

impl<'a> IirComptimeHost<'a> {
    #[inline]
    fn new(fcu: &'a Fcu, tid: ThreadId) -> Self {
        Self { fcu, tid }
    }
}

impl comptime_vm::ComptimeHost for IirComptimeHost<'_> {
    #[inline]
    fn pool(&self) -> &SemanticPool {
        &self.fcu.pool
    }

    #[inline]
    fn tid(&self) -> ThreadId {
        self.tid
    }

    #[inline]
    fn fcu(&self) -> Option<&Fcu> {
        Some(self.fcu)
    }

    #[inline]
    fn target_data(&self) -> TargetData {
        TargetData::for_arch_os(
            &self.fcu.target_arch,
            &self.fcu.target_os,
            self.fcu.target_pointer_bits,
        )
        .unwrap_or_else(|_| TargetData::x86_64())
    }

    #[inline]
    fn record_dep(&mut self, _dependee: fcu::Dependee) {}

    fn ensure_decl_meta(&mut self, decl: DeclId) -> comptime_vm::VmResult<fcu::DeclMeta> {
        self.fcu
            .decls
            .meta(decl)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_decl_sig(&mut self, decl: DeclId) -> comptime_vm::VmResult<fcu::DeclSigData> {
        self.fcu
            .decls
            .sigs
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_decl_attrs(&mut self, decl: DeclId) -> comptime_vm::VmResult<fcu::DeclAttrBits> {
        if let Some(attrs) = self.fcu.decls.attributes.get(decl.0) {
            return Ok(attrs.2);
        }
        if self.fcu.decls.meta(decl).is_none()
            || self.fcu.decls.attribute_targets.get(decl.0).is_some()
        {
            return Err(comptime_vm::VmError::UnresolvedDecl(decl));
        }
        Ok(self
            .fcu
            .decls
            .sigs
            .get(decl.0)
            .map_or(fcu::DeclAttrBits::empty(), |sig| sig.attrs))
    }

    fn ensure_comptime_body(
        &mut self,
        decl: DeclId,
    ) -> comptime_vm::VmResult<std::sync::Arc<body_ir::BodyIr>> {
        if let Some(meta) = self.fcu.decls.meta(decl).copied() {
            let is_fn_like = matches!(meta.kind, DeclKind::Function | DeclKind::Method);
            if is_fn_like && !meta.flags.contains(DeclFlags::IS_COMPTIME) {
                let mut is_ct_sig = false;
                if let Some(sig) = self.fcu.decls.sigs.get(decl.0).copied() {
                    if sig.attrs.contains(fcu::DeclAttrBits::PURE_COMPTIME) {
                        is_ct_sig = true;
                    } else {
                        let mut cur = sig.sig;
                        for _ in 0..4 {
                            match self.fcu.pool.view(cur) {
                                TermData::ComptimeFunction(_)
                                | TermData::NormalFormFunction { .. } => {
                                    is_ct_sig = true;
                                    break;
                                }
                                TermData::PureFunction(inner)
                                | TermData::UnsafeFunction(inner)
                                | TermData::AbiFunction { inner, .. } => {
                                    cur = inner;
                                }
                                _ => break,
                            }
                        }
                    }
                }
                if !is_ct_sig {
                    return Err(comptime_vm::VmError::PhaseMismatch {
                        op: "call",
                        detail: "cannot call runtime function from comptime context",
                    });
                }
            }
        }
        let handle = self.fcu.decls.bodies.get(decl.0);
        if !handle.is_live() {
            return Err(comptime_vm::VmError::UnresolvedDecl(decl));
        }
        let body = self
            .fcu
            .body_store
            .get(handle)
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))?;
        if body.header.phase() == Some(body_ir::FunctionPhase::Runtime) {
            return Err(comptime_vm::VmError::PhaseMismatch {
                op: "call",
                detail: "cannot call runtime function from comptime context",
            });
        }
        Ok(body)
    }

    fn ensure_const_val(&mut self, decl: DeclId) -> comptime_vm::VmResult<fcu::ConstValData> {
        self.fcu
            .decls
            .consts
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_nominal_header(
        &mut self,
        decl: DeclId,
    ) -> comptime_vm::VmResult<fcu::NominalHeaderData> {
        self.fcu
            .decls
            .nominals
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_nominal_layout(
        &mut self,
        decl: DeclId,
    ) -> comptime_vm::VmResult<fcu::NominalLayoutData> {
        self.fcu
            .decls
            .layouts
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_alias_def(&mut self, decl: DeclId) -> comptime_vm::VmResult<fcu::AliasDefData> {
        self.fcu
            .decls
            .aliases
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_trait_header(&mut self, decl: DeclId) -> comptime_vm::VmResult<fcu::TraitHeaderData> {
        self.fcu
            .decls
            .traits
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_impl_bucket(
        &mut self,
        trait_id: DeclId,
        head: fcu::TypeHeadKey,
    ) -> comptime_vm::VmResult<Vec<DeclId>> {
        Ok(self.fcu.impl_index.lookup_bucket(trait_id, head))
    }

    fn ensure_impl_header(
        &mut self,
        impl_decl: DeclId,
    ) -> comptime_vm::VmResult<fcu::ImplHeaderData> {
        self.fcu
            .decls
            .impls
            .get(impl_decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(impl_decl))
    }

    fn ensure_trait_assoc(
        &mut self,
        decl: DeclId,
    ) -> comptime_vm::VmResult<fcu::AssociatedRecipeData> {
        self.fcu
            .decls
            .assoc_recipes
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_fn_verify(&mut self, decl: DeclId) -> comptime_vm::VmResult<FnVerificationSummary> {
        self.fcu
            .decls
            .verify_summaries
            .get(decl.0)
            .and_then(|sid| self.fcu.summaries.get(*sid))
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_code_generator(&mut self, decl: DeclId) -> comptime_vm::VmResult<fcu::GeneratorData> {
        self.fcu
            .decls
            .generators
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn ensure_pattern_generator(
        &mut self,
        decl: DeclId,
    ) -> comptime_vm::VmResult<fcu::GeneratorData> {
        self.fcu
            .decls
            .generators
            .get(decl.0)
            .copied()
            .ok_or(comptime_vm::VmError::UnresolvedDecl(decl))
    }

    fn decl_path(&self, decl: DeclId) -> Option<String> {
        self.fcu.cold_meta.decl_path(decl).or_else(|| {
            let meta = self.fcu.decls.meta(decl)?;
            Some(self.fcu.pool.sym_str(meta.name).to_string())
        })
    }
}

/// Canonical backend layout role for compiler-bound normal-form storage heads.
///
/// Resolved via `fcu.protocols.*`, builtin `.X'builtin` constant bindings, and
/// canonical builtin-package declaration identity rather than bare declaration
/// names so user-defined types named `Tuple`, `List`, `Array`, `SimdStorage`,
/// `Simd`, or `Slice` are never misrouted (`AGENTS.md` §5, `GAP-06-04`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuiltinNfLayoutKind {
    Tuple,
    List,
    Array,
    MaybeUninitStorage,
    ManuallyDropStorage,
    SimdStorage,
}

#[inline]
pub(crate) fn is_builtin_package(fcu: &Fcu, pkg: fcu::PackageId) -> bool {
    fcu.packages.is_builtin_impl_exempt(pkg)
        || fcu.protocols.builtin_implementation_packages.contains(&pkg)
}

#[inline]
fn fcu_has_registered_builtin_packages(fcu: &Fcu) -> bool {
    if !fcu.protocols.builtin_implementation_packages.is_empty() {
        return true;
    }
    for raw in 0..fcu.packages.len() {
        if fcu
            .packages
            .is_builtin_impl_exempt(fcu::PackageId(raw as u16))
        {
            return true;
        }
    }
    false
}

/// Classify a `TermData::NormalForm { head, .. }` declaration into its backend
/// storage layout role, returning `None` for every user-defined declaration.
pub(crate) fn classify_builtin_nf_head(fcu: &Fcu, head: DeclId) -> Option<BuiltinNfLayoutKind> {
    if fcu.protocols.tuple_nf_decl == Some(head) {
        return Some(BuiltinNfLayoutKind::Tuple);
    }
    if fcu.protocols.list_nf_decl == Some(head) {
        return Some(BuiltinNfLayoutKind::List);
    }
    let meta = fcu.decls.meta(head)?;
    if !matches!(
        meta.kind,
        fcu::DeclKind::Const | fcu::DeclKind::NormalFormHead
    ) {
        return None;
    }
    let in_builtin_pkg = is_builtin_package(fcu, meta.pkg);
    // 1. Authoritative compiler `.X'builtin` constant binding (`OwnedExprKind::Builtin`)
    //    published in `fcu.decls.consts` by `fcu_elab` inside builtin packages.
    if in_builtin_pkg
        && let Some(cv) = fcu.decls.consts.get(head.0)
        && let TermData::ValFunction { decl, args } = fcu.pool.view(cv.val)
        && decl == head
        && let Some(first) = args.into_iter().next()
        && let TermData::ValSymbol(bsym) = fcu.pool.view(first)
    {
        return match fcu.pool.sym_str(bsym) {
            "Tuple" => Some(BuiltinNfLayoutKind::Tuple),
            "List" => Some(BuiltinNfLayoutKind::List),
            "Array" => Some(BuiltinNfLayoutKind::Array),
            "MaybeUninitStorage" => Some(BuiltinNfLayoutKind::MaybeUninitStorage),
            "ManuallyDropStorage" => Some(BuiltinNfLayoutKind::ManuallyDropStorage),
            "SimdStorage" => Some(BuiltinNfLayoutKind::SimdStorage),
            _ => None,
        };
    }
    // 2. Canonical builtin-package declaration path fallback (covers pre-ConstVal
    //    normal-form heads mounted from `.flimg` and standalone unit-test `Fcu`s).
    //    Never matches bare `meta.name` or user-package declarations.
    if !in_builtin_pkg && fcu_has_registered_builtin_packages(fcu) {
        return None;
    }
    match fcu.cold_meta.decl_path(head).as_deref() {
        Some("builtin.Tuple") => Some(BuiltinNfLayoutKind::Tuple),
        Some("meta.List") => Some(BuiltinNfLayoutKind::List),
        Some("builtin.Array") => Some(BuiltinNfLayoutKind::Array),
        Some("builtin.MaybeUninitStorage") => Some(BuiltinNfLayoutKind::MaybeUninitStorage),
        Some("builtin.ManuallyDropStorage") => Some(BuiltinNfLayoutKind::ManuallyDropStorage),
        Some("std.SimdStorage") => Some(BuiltinNfLayoutKind::SimdStorage),
        _ => None,
    }
}

impl LayoutWorld for FcuLayoutWorld<'_> {
    fn pool(&self) -> &SemanticPool {
        &self.fcu.pool
    }

    fn target(&self) -> Option<TargetData> {
        TargetData::for_arch_os(
            &self.fcu.target_arch,
            &self.fcu.target_os,
            self.fcu.target_pointer_bits,
        )
        .ok()
    }

    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole> {
        classify_builtin_nf_head(self.fcu, head).map(|kind| match kind {
            BuiltinNfLayoutKind::Tuple => NormalFormRole::Tuple,
            BuiltinNfLayoutKind::List => NormalFormRole::List,
            BuiltinNfLayoutKind::Array => NormalFormRole::Array,
            BuiltinNfLayoutKind::MaybeUninitStorage => NormalFormRole::MaybeUninitStorage,
            BuiltinNfLayoutKind::ManuallyDropStorage => NormalFormRole::ManuallyDropStorage,
            BuiltinNfLayoutKind::SimdStorage => NormalFormRole::SimdVector,
        })
    }

    fn declaration_alignment(&mut self, decl: DeclId) -> Option<u64> {
        let hdr = self.fcu.decls.nominals.get(decl.0)?;
        (hdr.align_override > 0).then_some(u64::from(hdr.align_override))
    }

    fn field_alignment(&mut self, decl: DeclId, index: u32) -> Option<u64> {
        self.fcu.decls.field_alignment(&self.fcu.pool, decl, index)
    }

    fn is_c_abi_nominal(&mut self, decl: DeclId) -> bool {
        self.fcu
            .decls
            .checked_flags(decl)
            .contains(DeclFlags::C_ABI)
    }

    fn has_option_case_impl(&mut self, ty: TermId) -> bool {
        self.fcu.has_option_case_impl(ty)
    }

    fn drop_trait(&mut self) -> Option<DeclId> {
        self.fcu.protocols.drop_trait
    }

    fn nominal_implements_drop(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<bool>, LayoutError> {
        let TermData::Nominal { .. } = self.fcu.pool.view(ty) else {
            return Ok(None);
        };
        if let Some(drop_tr) = self.fcu.protocols.drop_trait {
            if self.fcu.type_satisfies_trait_impl(drop_tr, ty) {
                return Ok(Some(true));
            }
        }
        Ok(Some(false))
    }

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind> {
        if let Some(hdr) = self.fcu.decls.nominals.get(decl.0) {
            return match hdr.kind {
                DeclKind::Struct | DeclKind::SyntheticStruct => Some(NominalKind::Struct),
                DeclKind::Enum | DeclKind::SyntheticEnum => Some(NominalKind::Enum),
                DeclKind::Union => Some(NominalKind::Union),
                DeclKind::Newtype => Some(NominalKind::Newtype),
                _ => None,
            };
        }
        let meta = self.fcu.decls.meta(decl)?;
        match meta.kind {
            DeclKind::Struct | DeclKind::SyntheticStruct => Some(NominalKind::Struct),
            DeclKind::Enum | DeclKind::SyntheticEnum => Some(NominalKind::Enum),
            DeclKind::Union => Some(NominalKind::Union),
            DeclKind::Newtype => Some(NominalKind::Newtype),
            _ => None,
        }
    }

    fn nominal_layout(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<NominalLayoutIds>, LayoutError> {
        let TermData::Nominal { decl, args } = self.fcu.pool.view(ty) else {
            return Ok(None);
        };
        let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
            return Ok(None);
        };
        if hdr.is_comptime_only {
            return Err(LayoutError::ComptimeOnly(ty));
        }
        let pool = &self.fcu.pool;
        let tid = self.tid;
        let arg_vec: SmallVec<[TermId; 8]> = args.into_iter().collect();
        let instantiate = |t: TermId| {
            if arg_vec.is_empty() {
                t
            } else {
                subst_term(pool, tid, t, 0, &arg_vec)
            }
        };
        match hdr.kind {
            DeclKind::Struct | DeclKind::SyntheticStruct => {
                let words = pool.extra_slice(hdr.fields);
                let mut field_tys = SmallVec::<[TermId; 8]>::with_capacity(words.len() / 2);
                for chunk in words.chunks_exact(2) {
                    field_tys.push(instantiate(TermId(chunk[1])));
                }
                let ids = match hdr.packed_mode {
                    1 => NominalLayoutIds::PackedStruct(field_tys),
                    2 => NominalLayoutIds::BitPackedStruct(field_tys),
                    _ => NominalLayoutIds::Struct(field_tys),
                };
                Ok(Some(ids))
            }
            DeclKind::Union => {
                let words = self.fcu.pool.extra_slice(hdr.fields);
                let mut field_tys = SmallVec::<[TermId; 8]>::with_capacity(words.len() / 2);
                for pair in words.chunks_exact(2) {
                    field_tys.push(instantiate(TermId(pair[1])));
                }
                Ok(Some(NominalLayoutIds::Union(field_tys)))
            }
            DeclKind::Newtype => {
                if let Some(r) = hdr.nf_result_ty.get() {
                    return Ok(Some(NominalLayoutIds::Newtype(instantiate(r))));
                }
                let words = pool.extra_slice(hdr.fields);
                if let Some(first) = words.chunks_exact(2).next() {
                    Ok(Some(NominalLayoutIds::Newtype(instantiate(TermId(
                        first[1],
                    )))))
                } else {
                    Ok(Some(NominalLayoutIds::Newtype(TermId::VOID)))
                }
            }
            DeclKind::Enum | DeclKind::SyntheticEnum => {
                if let Some(pe) = self.fcu.pattern_enums.read().get(&decl) {
                    return Ok(Some(NominalLayoutIds::EnumFixedBits {
                        width: pe.bit_width,
                        exhaustive: pe.is_exhaustive(),
                        niche: pe.niche_range_u64(),
                    }));
                }
                let words = pool.extra_slice(hdr.variants);
                if words.is_empty() {
                    return Ok(Some(NominalLayoutIds::EnumUnit(0)));
                }
                let count = words[0] as usize;
                let mut cursor = 1usize;
                let mut payloads = Vec::with_capacity(count);
                let mut all_unit = true;
                for _ in 0..count {
                    if cursor + 3 > words.len() {
                        break;
                    }
                    let field_count = words[cursor + 2] as usize;
                    cursor += 3;
                    let mut p = SmallVec::<[TermId; 4]>::with_capacity(field_count);
                    for _ in 0..field_count {
                        if cursor + 2 > words.len() {
                            break;
                        }
                        all_unit = false;
                        p.push(instantiate(TermId(words[cursor + 1])));
                        cursor += 2;
                    }
                    payloads.push(p);
                }
                if all_unit {
                    Ok(Some(NominalLayoutIds::EnumUnit(payloads.len())))
                } else {
                    Ok(Some(NominalLayoutIds::EnumAggregate(payloads)))
                }
            }
            _ => Ok(None),
        }
    }

    fn nominal_field_index(
        &mut self,
        ty: TermId,
        field: SymId,
        _fuel: &mut usize,
    ) -> Result<FieldLookup, LayoutError> {
        let TermData::Nominal { decl, .. } = self.fcu.pool.view(ty) else {
            return Ok(FieldLookup::Unavailable);
        };
        let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
            return Ok(FieldLookup::Unavailable);
        };
        let words = self.fcu.pool.extra_slice(hdr.fields);
        let field_name = self.fcu.pool.try_sym_str(field);
        for (idx, chunk) in words.chunks_exact(2).enumerate() {
            let sym = SymId(chunk[0]);
            if sym == field
                || (field_name.is_some() && self.fcu.pool.try_sym_str(sym) == field_name)
            {
                return Ok(FieldLookup::Index(idx));
            }
        }
        Ok(FieldLookup::NotFound)
    }
}

/// Lower a single monomorphized function (`key`, `body`, `summary`) directly into a verified,
/// self-contained [`IirUnit`] without constructing `nir::Package` or `iir::Package`.
///
/// Resolves `key.env_shape` from the runtime environment shape table (`RuntimeEnvShapeId::EMPTY`,
/// `DEFAULT_ALLOCATOR`, `CUSTOM_ALLOCATOR_PTR`, or any interned shape).
pub fn lower_mono_unit(
    pt: &mut PerThread<'_>,
    key: MonoKey,
    body: BodyIrRef<'_>,
    summary: &FnVerificationSummary,
) -> Result<IirUnit, DiagId> {
    let shape = resolve_runtime_env_shape(key.env_shape);
    lower_mono_unit_with_shape(pt, key, &shape, body, summary)
}

/// Lower a single monomorphized function with an explicitly supplied [`RuntimeEnvShape`].
pub fn lower_mono_unit_with_shape(
    pt: &mut PerThread<'_>,
    key: MonoKey,
    shape: &RuntimeEnvShape,
    body: BodyIrRef<'_>,
    summary: &FnVerificationSummary,
) -> Result<IirUnit, DiagId> {
    let mut lowerer = UnitLowerer::new(pt.fcu, pt.tid, key, shape, body, summary);
    let unit = lowerer.lower()?;
    verify_iir_unit_and_emit(pt.fcu, &unit)?;
    Ok(unit)
}

struct UnitLowerer<'a> {
    fcu: &'a Fcu,
    tid: ThreadId,
    key: MonoKey,
    shape: &'a RuntimeEnvShape,
    body: BodyIrRef<'a>,
    summary: &'a FnVerificationSummary,

    // Substitution maps
    type_args: SmallVec<[TermId; 8]>,
    clause_arg_offset: usize,
    rigid_type_params: SmallVec<[DeclId; 4]>,
    comptime_param_values: FxHashMap<LocalIdx, TermId>,

    // Summary extras
    flow_elisions: &'a [u32],
    cleanup_by_expr: FxHashMap<u32, SmallVec<[SummaryCleanupSite; 2]>>,
    oneshot_closure_exprs: FxHashSet<u32>,
    declared_drop_roots: Vec<TermId>,
    callsite_by_expr: FxHashMap<u32, u32>,

    // Lowering state
    expr_map: FxHashMap<ExprId, IirId>,
    drop_flags: FxHashMap<(u32, Option<u32>), LocalIdx>,
    dispatch_hasher: Sha256,
    unsafe_depth: u32,
    closure_depth: u32,
    in_postcond_check: bool,
    entry_values: SmallVec<[(LocalIdx, LocalIdx); 2]>,
    pending_stmt_temp_drops: Vec<(LocalIdx, TypeRef)>,

    // Output unit being constructed
    unit: IirUnit,
}

impl<'a> UnitLowerer<'a> {
    fn new(
        fcu: &'a Fcu,
        tid: ThreadId,
        key: MonoKey,
        shape: &'a RuntimeEnvShape,
        body: BodyIrRef<'a>,
        summary: &'a FnVerificationSummary,
    ) -> Self {
        let type_args = fcu.pool.term_slice(key.type_args);

        let sig_param_count = fcu
            .decls
            .sigs
            .get(key.decl.0)
            .map_or(0, |sig| fcu.pool.extra_slice(sig.type_params).len() / 4);
        let parent_decl = fcu.decls.meta(key.decl).and_then(|m| m.parent.get());
        let parent_kind = parent_decl
            .and_then(|p| fcu.decls.meta(p))
            .map(|pm| pm.kind);
        let parent_is_deriver = parent_kind == Some(fcu::DeclKind::CodeGenerator);
        let parent_is_trait = parent_kind == Some(fcu::DeclKind::Trait);
        let trailing_ct_count = body
            .locals
            .iter()
            .take((body.header.param_count as usize).min(body.locals.len()))
            .filter(|l| l.flags.contains(LocalFlags::COMPTIME_REF))
            .count();
        let trait_has_prepended_self =
            parent_is_trait && type_args.len() > sig_param_count + trailing_ct_count;
        let clause_arg_offset = usize::from(trait_has_prepended_self);
        let mut rigid_type_params: SmallVec<[DeclId; 4]> =
            SmallVec::with_capacity(sig_param_count + clause_arg_offset);
        if trait_has_prepended_self {
            rigid_type_params.push(parent_decl.unwrap_or(key.decl));
        }
        for idx in 0..sig_param_count {
            if idx == 0 && parent_is_deriver {
                rigid_type_params.push(parent_decl.unwrap_or(key.decl));
            } else {
                rigid_type_params.push(DeclId(
                    key.decl.0.wrapping_mul(1024).wrapping_add(idx as u32 + 1),
                ));
            }
        }

        let flow_elisions = fcu.summaries.extra_slice(summary.flow_elisions);
        let decoded_plan = decode_cleanup_plan(fcu.summaries.extra_slice(summary.cleanup_sites));
        let mut cleanup_by_expr: FxHashMap<u32, SmallVec<[SummaryCleanupSite; 2]>> =
            FxHashMap::default();
        let mut oneshot_closure_exprs: FxHashSet<u32> = FxHashSet::default();
        for site in decoded_plan.sites {
            if site.action == CleanupActionKind::ConsumeClosureEnv {
                oneshot_closure_exprs.insert(site.body_expr_id);
                continue;
            }
            cleanup_by_expr
                .entry(site.body_expr_id)
                .or_default()
                .push(site);
        }
        let declared_drop_roots = decoded_plan.drop_glue_roots;

        let callsite_behaviors =
            decode_callsite_behaviors(fcu.summaries.extra_slice(summary.callsite_behaviors));
        let mut callsite_by_expr = FxHashMap::default();
        for (idx, cs) in callsite_behaviors.iter().enumerate() {
            callsite_by_expr.insert(cs.body_expr_id, idx as u32);
        }

        let (owner_pkg, owner_module, decl_flags, is_test_decl) = fcu
            .decls
            .meta(key.decl)
            .map(|m| (m.pkg, m.module, m.flags, m.kind == DeclKind::Test))
            .unwrap_or((PackageId(0), ModuleId(0), DeclFlags::empty(), false));
        let decl_attrs = fcu
            .decls
            .sigs
            .get(key.decl.0)
            .map(|s| s.attrs)
            .unwrap_or_default();
        let link_attrs = FunctionLinkAttrs::from_decl(decl_flags, decl_attrs, is_test_decl);
        let behavior = BehaviorAttributes::from_summary(summary);

        let param_contracts =
            decode_param_contracts(fcu.summaries.extra_slice(summary.param_contracts));

        let placeholder_pkey =
            compute_physical_codegen_key(fcu, tid, key, shape, TermId::EMPTY_ROW, 0);

        let unit = IirUnit {
            key,
            physical_key: placeholder_pkey,
            owner_pkg,
            owner_module,
            symbol: String::new(),
            link_digest: [0; 32],
            content_hash: [0u8; 32],
            abi_signature_hash: [0u8; 16],
            params: Vec::new(),
            env_params: Vec::new(),
            return_ty: TypeRef::from_closed(TermId::VOID),
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            env_delivery_plan: RuntimeEnvDeliveryPlan {
                entries: Vec::new(),
                eliminates_alloc_err: shape.eliminates_alloc_err,
            },
            behavior,
            separated_params: param_contracts.separated_pairs,
            callsite_behaviors: callsite_behaviors.clone(),
            link_attrs,
            cleanup_sites: Vec::new(),
            ops: Vec::with_capacity(body.ops.len()),
            data: Vec::with_capacity(body.ops.len()),
            tys: Vec::with_capacity(body.ops.len()),
            extra: Vec::with_capacity(body.extra.len()),
            spans: Vec::with_capacity(body.ops.len()),
            locals: Vec::with_capacity(body.locals.len()),
            patterns: PatternStore::new(),
            pat_exprs: Vec::new(),
            match_plans: Vec::with_capacity(body.match_plans.len()),
            root: IirId::NONE,
            callees: Vec::new(),
            callee_effect_rows: Vec::new(),
            callee_takes_exec_ctx: Vec::new(),
            drop_glues: Vec::new(),
            vtables: Vec::new(),
            nominals: Vec::new(),
            statics: Vec::new(),
        };

        let mut dispatch_hasher = Sha256::new();
        dispatch_hasher.update(b"FLURRY_DISPATCH_HASH_V1");

        let initial_unsafe_depth = if unit.behavior.safety_level == fcu::SafetyLevel::Unsafe {
            1
        } else {
            0
        };

        Self {
            fcu,
            tid,
            key,
            shape,
            body,
            summary,
            type_args,
            clause_arg_offset,
            rigid_type_params,
            comptime_param_values: FxHashMap::default(),
            flow_elisions,
            cleanup_by_expr,
            oneshot_closure_exprs,
            declared_drop_roots,
            callsite_by_expr,
            expr_map: FxHashMap::default(),
            drop_flags: FxHashMap::default(),
            dispatch_hasher,
            unsafe_depth: initial_unsafe_depth,
            closure_depth: 0,
            in_postcond_check: false,
            entry_values: SmallVec::new(),
            pending_stmt_temp_drops: Vec::new(),
            unit,
        }
    }

    fn emit_lower_error(&self, span: SourceRange, msg: impl Into<String>) -> DiagId {
        let file = self
            .fcu
            .decls
            .meta(self.key.decl)
            .map_or(FileId(0), |m| m.file);
        self.fcu.diags.emit(
            AnalUnit::fn_verify(VerifyKey::Decl(self.key.decl)),
            file,
            SourceSpan::new(span.start, span.end),
            Severity::Error,
            Some(8200),
            msg,
        )
    }

    fn lower(&mut self) -> Result<IirUnit, DiagId> {
        // Check decoded handles before substitutions can append new terms.
        for &ty in &self.declared_drop_roots {
            if !self.fcu.pool.contains_term(ty) {
                return Err(self.emit_lower_error(
                    self.body.header.body_span,
                    "invalid term handle in supplemental drop glue roots",
                ));
            }
        }
        if self.body.ops.contains(&body_ir::RawOp::PENDING_MEMBER_CALL) {
            return Err(self.emit_lower_error(
                self.body.header.body_span,
                "member dispatch must be resolved in the specialized body before lowering",
            ));
        }
        if self
            .body
            .header
            .flags
            .contains(body_ir::BodyFlags::DEFERRED_INLINE_FOR)
        {
            return Err(self.emit_lower_error(
                self.body.header.body_span,
                "`inline for` must be expanded in the specialized body before lowering",
            ));
        }
        let param_contracts =
            decode_param_contracts(self.fcu.summaries.extra_slice(self.summary.param_contracts));

        // 0. Pre-populate `comptime_param_values` BEFORE substituting local/return types so
        // dependent signatures like `enum_variant_field_ptr(comptime E, ptr: *E, comptime v, comptime f) -> ?*VariantFieldType(E, v, f)`
        // substitute ordinary parameter indices (`0 -> E`, `2 -> v`, `3 -> f`) accurately!
        let (clause_count, ct_mask, dep_ty_mask) = self.callee_param_staging(self.key.decl);
        let param_count = (self.body.header.param_count as usize).min(self.body.locals.len());
        {
            let mut ct_cursor = self.clause_arg_offset + clause_count;
            for i in 0..param_count {
                let is_ct_param = ct_mask.get(i).copied().unwrap_or(false);
                let is_dep_ty = !is_ct_param && dep_ty_mask.get(i).copied().unwrap_or(false);
                if is_dep_ty {
                    ct_cursor += 1;
                }
                if is_ct_param {
                    if let Some(&ct_val) = self.type_args.get(ct_cursor) {
                        self.comptime_param_values
                            .insert(LocalIdx(i as u32), ct_val);
                    }
                    ct_cursor += 1;
                }
            }
        }

        // 1. Substitute all locals (preserving dense LocalIdx indexing).
        for loc in self.body.locals {
            let mut ty = self.subst_type_ref_concrete(loc.ty);
            if matches!(
                self.fcu.pool.view(ty.core),
                TermData::CodeExpr { .. } | TermData::CodePattern { .. }
            ) {
                ty = TypeRef::from_closed(TermId::VOID);
            }
            self.unit.locals.push(IirLocalMeta {
                ty,
                name: loc.name,
                flags: loc.flags,
                scope_depth: loc.scope_depth,
            });
        }

        // 2. Build concrete runtime params (erasing comptime-only params).
        for i in 0..param_count {
            let loc = self.unit.locals[i];
            let is_ct_param = ct_mask.get(i).copied().unwrap_or(false);
            if is_ct_param {
                continue;
            }
            if loc.flags.contains(LocalFlags::COMPTIME_REF)
                || self.is_comptime_erased_type(loc.ty.core)
            {
                continue;
            }
            let (ptr_attrs, disposition) = param_contracts
                .params
                .get(i)
                .copied()
                .unwrap_or((PointerParamAttrs::empty(), AffineParamDisposition::Copy));
            // Issue 0177: Do NOT promote pairwise `separated(a, b)` to function-wide `NOALIAS`;
            // `fcu_verify::finalize_param_contracts` already certifies `PointerParamAttrs::NOALIAS`
            // strictly when a parameter is proven disjoint from EVERY other alias-capable parameter,
            // `quote` env_param, aggregate, global, and dynamic/effect call.
            self.unit.params.push(IirParam {
                local: LocalIdx(i as u32),
                name: loc.name,
                ty: loc.ty,
                ptr_attrs,
                disposition,
            });
        }

        // 3. Build RuntimeEnvDeliveryPlan & physical env_params.
        self.build_env_delivery_plan();
        // Local and parameter types were materialized before we knew which
        // logical witnesses share an ABI slot. Drop glue uses these types
        // directly, without lowering a local expression for each witness.
        for i in 0..self.unit.locals.len() {
            let env = self.unit.locals[i].ty.env;
            self.unit.locals[i].ty.env = self.subst_runtime_env(env);
        }
        for param in &mut self.unit.params {
            param.ty.env = self.unit.locals[param.local.index()].ty.env;
        }
        let expected = self.shape.physical_env_param_count() as usize;
        if expected != self.unit.env_params.len() {
            return Err(self.emit_lower_error(self.body.header.body_span, format!(
                "runtime environment arity mismatch: caller delivers {expected} argument(s), body requires {}",
                self.unit.env_params.len()
            )));
        }
        for (slot, param) in self.shape.physical_slots().zip(&self.unit.env_params) {
            let matches = match slot.kind {
                EnvSlotDeliveryKind::RuntimePointer => {
                    matches!(self.fcu.pool.view(param.ty.core), TermData::Pointer(_))
                }
                EnvSlotDeliveryKind::RuntimeValue => slot.carrier_ty == param.ty.core,
                _ => unreachable!(),
            };
            if !matches {
                return Err(self.emit_lower_error(self.body.header.body_span, format!(
                    "runtime environment carrier mismatch for hole {}: caller delivers {:?}, body requires {:?}",
                    slot.hole_id, slot.carrier_ty, param.ty.core
                )));
            }
        }

        // 4. Lower error_row and effect_row (strictly separate, applying DefaultAllocator zero-AllocErr!).
        let mut raw_error_row = self.subst_term_concrete(self.summary.error_row);
        if let TermData::ErrorResult { errors, .. } = self.fcu.pool.view(raw_error_row) {
            raw_error_row = if errors.is_empty() {
                TermId::EMPTY_ROW
            } else if errors.len() == 1 {
                errors[0]
            } else {
                let mut sorted: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                sorted.sort_by_key(|&e| crate::mono::hash_term_canonical_u64(self.fcu, e));
                self.fcu
                    .pool
                    .intern_term(self.tid, &TermKey::Tuple(&sorted))
            };
        }
        if self.term_has_pending_comptime(raw_error_row) && self.body.root.is_some() {
            let root_ty = self.subst_term_concrete(self.body.ty(self.body.root).core);
            raw_error_row = match self.fcu.pool.view(root_ty) {
                TermData::ErrorResult { errors, .. } if !errors.is_empty() => {
                    if errors.len() == 1 {
                        errors[0]
                    } else {
                        let mut sorted: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                        sorted.sort_by_key(|&e| crate::mono::hash_term_canonical_u64(self.fcu, e));
                        self.fcu
                            .pool
                            .intern_term(self.tid, &TermKey::Tuple(&sorted))
                    }
                }
                _ => TermId::EMPTY_ROW,
            };
        }
        self.unit.error_row = self.apply_alloc_err_policy(raw_error_row);
        let shifted_eff = if self.type_args.is_empty() {
            self.summary.effect_row
        } else {
            subst_term(
                &self.fcu.pool,
                self.tid,
                self.summary.effect_row,
                1,
                &self.type_args,
            )
        };
        let concrete_eff = self.subst_term_concrete(shifted_eff);
        self.unit.effect_row = self.strip_effect_row_result(concrete_eff);

        // 5. Lower patterns & match_plans (substituting concrete types).
        self.lower_patterns_and_match_plans()?;

        // 5b. Pre-allocate every dynamic drop flag referenced anywhere in `cleanup_by_expr`
        // in deterministic sorted order BEFORE lowering `body.root`, so `ConditionalDrop`
        // never sees a missing flag entry and falls back to an unconditional `DropCall`.
        {
            let mut flag_keys: Vec<(u32, Option<u32>)> = Vec::new();
            for sites in self.cleanup_by_expr.values() {
                for site in sites {
                    if site.guard_root {
                        flag_keys.push((site.local.0, None));
                    }
                    if matches!(
                        site.action,
                        CleanupActionKind::SetDropFlag
                            | CleanupActionKind::ClearDropFlag
                            | CleanupActionKind::ConditionalDrop
                    ) {
                        flag_keys.push((site.local.0, site.field_index));
                    }
                }
            }
            flag_keys.sort_unstable();
            flag_keys.dedup();
            for (loc_raw, field_idx) in flag_keys {
                self.get_or_alloc_drop_flag(LocalIdx(loc_raw), field_idx);
            }
            // Parameter drop flags are initialized to `true` at function entry
            // (`scope_depth == u16::MAX`), so drop any redundant entry-marker `SetDropFlag`
            // attached to `body.root` (unless `body.root` itself is an `AssignLocal` to that param).
            if self.body.root.is_some()
                && let Some(root_sites) = self.cleanup_by_expr.get_mut(&self.body.root.0)
            {
                let root_assign_local = match self.body.expr_view(self.body.root) {
                    ExprView::AssignLocal { root, .. } => Some(root),
                    _ => None,
                };
                root_sites.retain(|s| {
                    !(s.action == CleanupActionKind::SetDropFlag
                        && self.unit.params.iter().any(|p| p.local == s.local)
                        && root_assign_local != Some(s.local))
                });
                if root_sites.is_empty() {
                    self.cleanup_by_expr.remove(&self.body.root.0);
                }
            }
        }

        // 6. Lower expression DAG rooted at `body.root`.
        if self.body.root.is_some() {
            let mut root_iir =
                self.lower_isolated_temp_scope(self.body.root, self.body.span(self.body.root))?;
            let root_ty_core = self.unit.tys[root_iir.index()].core;
            if root_ty_core != TermId::NEVER {
                root_iir =
                    self.emit_postcondition_guards(root_iir, self.body.span(self.body.root))?;
            }
            // All checked returns (including early ones) share one set of
            // observations made before the first body instruction.
            let span = self.body.header.body_span;
            let mut entries = SmallVec::new();
            for &(param, snapshot) in &self.entry_values {
                let ty = self.unit.locals[param.index()].ty;
                let read = self.unit.push_inst(IirOp::Local, param.0 as u64, ty, span);
                entries.push(self.unit.push_inst(
                    IirOp::Let,
                    pack2(snapshot.0, read.0),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                ));
            }
            root_iir = self.wrap_with_hoisted_stmts(
                entries,
                root_iir,
                self.unit.tys[root_iir.index()],
                span,
            );
            self.unit.root = root_iir;
            let mut ret_ty = self.unit.tys[root_iir.index()];
            if let Some(sig_ret) = self.concrete_sig_return_type() {
                // Always honor the concrete signature return type when the body tail is
                // `ANY_TYPE`, `NEVER` (every path ended with an explicit `return ...;`),
                // `VOID` (statement-only body of a `-> !E void` function), or when the
                // signature wraps the unwrapped tail expression in an `ErrorResult`.
                let sig_is_err =
                    matches!(self.fcu.pool.view(sig_ret), TermData::ErrorResult { .. });
                let root_is_err = matches!(
                    self.fcu.pool.view(ret_ty.core),
                    TermData::ErrorResult { .. }
                );
                if ret_ty.core == TermId::ANY_TYPE {
                    ret_ty = TypeRef::new(sig_ret, ret_ty.env);
                    self.unit.tys[root_iir.index()] = ret_ty;
                } else if matches!(ret_ty.core, TermId::VOID | TermId::NEVER)
                    || (sig_is_err && !root_is_err)
                {
                    ret_ty = TypeRef::new(sig_ret, ret_ty.env);
                }
            } else if matches!(ret_ty.core, TermId::VOID | TermId::NEVER) {
                if let Some(inferred_ret) = self.infer_return_ty_from_returns(root_iir) {
                    ret_ty = inferred_ret;
                }
            }
            if matches!(
                self.fcu.pool.view(ret_ty.core),
                TermData::Computation { .. }
            ) {
                let mut flat_effects: Vec<(DeclId, Vec<TermId>)> = Vec::new();
                let mut cur = ret_ty.core;
                for (is_result, mut row) in [(true, ret_ty.core), (false, self.unit.effect_row)] {
                    while row != TermId::EMPTY_ROW
                        && let TermData::Computation { effects, result } = self.fcu.pool.view(row)
                    {
                        for op in effects {
                            let entry = (op.decl, op.args.into_iter().collect());
                            if !flat_effects.contains(&entry) {
                                flat_effects.push(entry);
                            }
                        }
                        row = result;
                    }
                    if is_result {
                        cur = row;
                    }
                }
                if !flat_effects.is_empty() {
                    let eff_refs: Vec<semantic_pool::EffectOpRef<'_>> = flat_effects
                        .iter()
                        .map(|(decl, args)| semantic_pool::EffectOpRef {
                            decl: *decl,
                            args: args.as_slice(),
                        })
                        .collect();
                    self.unit.effect_row = self.fcu.pool.intern_term(
                        self.tid,
                        &TermKey::Computation {
                            effects: &eff_refs,
                            result: TermId::EMPTY_ROW,
                        },
                    );
                }
                ret_ty = TypeRef::new(cur, ret_ty.env);
            }
            self.unit.return_ty = ret_ty;
        } else {
            self.unit.return_ty = TypeRef::from_closed(TermId::VOID);
        }

        // 6a. Register `builtin.OptionCase` niche helper callees (`option_case_null` and
        // `option_case_is_some`) for every `?T` where `T :- OptionCase` referenced anywhere
        // (including nested inside `Tuple<...>`, structs, enums, or error results) in this unit.
        {
            let mut seen_opt_inners: SmallVec<[TermId; 8]> = SmallVec::new();
            fn collect_opt_rec(fcu: &Fcu, ty: TermId, out: &mut SmallVec<[TermId; 8]>, depth: u32) {
                if depth > 8 {
                    return;
                }
                match fcu.pool.view(ty) {
                    TermData::Optional(inner) => {
                        if !out.contains(&inner) {
                            out.push(inner);
                        }
                        collect_opt_rec(fcu, inner, out, depth + 1);
                    }
                    TermData::Pointer(inner)
                    | TermData::Lift(inner)
                    | TermData::ErrorResult { result: inner, .. }
                    | TermData::DeferredErrorResult { result: inner, .. }
                    | TermData::Computation { result: inner, .. } => {
                        collect_opt_rec(fcu, inner, out, depth + 1);
                    }
                    TermData::Tuple(elems) | TermData::ValTuple(elems) => {
                        for e in elems {
                            collect_opt_rec(fcu, e, out, depth + 1);
                        }
                    }
                    TermData::ValListConcat { parts, .. } => {
                        for p in parts {
                            collect_opt_rec(fcu, p, out, depth + 1);
                        }
                    }
                    TermData::ValNominal { fields, .. } => {
                        for f in fields {
                            collect_opt_rec(fcu, f, out, depth + 1);
                        }
                    }
                    TermData::Record(fields) => {
                        for (_, ft) in fields {
                            collect_opt_rec(fcu, ft, out, depth + 1);
                        }
                    }
                    TermData::NormalForm { args, .. } => {
                        for a in args {
                            collect_opt_rec(fcu, a, out, depth + 1);
                        }
                    }
                    TermData::Nominal { args, .. } => {
                        for a in args {
                            collect_opt_rec(fcu, a, out, depth + 1);
                        }
                    }
                    _ => {}
                }
            }
            for &tr in &self.unit.tys {
                collect_opt_rec(self.fcu, tr.core, &mut seen_opt_inners, 0);
            }
            for loc in &self.unit.locals {
                collect_opt_rec(self.fcu, loc.ty.core, &mut seen_opt_inners, 0);
            }
            collect_opt_rec(self.fcu, self.unit.return_ty.core, &mut seen_opt_inners, 0);
            for inner in seen_opt_inners {
                if let Some(oc) = self.fcu.resolve_option_case_impl(inner) {
                    let args_slice = if oc.type_args.is_empty() {
                        ExtraSlice::EMPTY
                    } else {
                        self.fcu.pool.alloc_term_slice(self.tid, &oc.type_args)
                    };
                    let mut carriers = Vec::new();
                    fcu::runtime_env::collect_carried_runtime_holes(
                        self.fcu,
                        self.tid,
                        inner,
                        &mut carriers,
                    );
                    let oc_env_shape = if carriers.is_empty() {
                        RuntimeEnvShapeId::EMPTY
                    } else {
                        carriers.sort_unstable_by_key(|&(hole, _)| hole);
                        carriers.dedup_by_key(|(hole, _)| *hole);
                        let slots: SmallVec<[crate::mono::RuntimeEnvSlotSpec; 4]> = carriers
                            .into_iter()
                            .map(|(hole, cty)| {
                                crate::mono::RuntimeEnvSlotSpec::physical(&self.fcu.pool, hole, cty)
                            })
                            .collect();
                        intern_runtime_env_shape(RuntimeEnvShape {
                            slots,
                            eliminates_alloc_err: false,
                            alloc_err_ty: None,
                        })
                    };
                    for mdecl in [oc.null_decl, oc.is_some_decl] {
                        let mkey = MonoKey::new(mdecl, args_slice, oc_env_shape);
                        if !self.unit.callees.contains(&mkey) {
                            self.unit.callees.push(mkey);
                        }
                    }
                }
            }
        }

        // 6b. The verifier serializes a set in pool-local TermId order.
        // Only sort its additions. Cleanup instructions already reference
        // the prefix by index and must retain their execution order.
        let mut extra = SmallVec::<[DropGlueRoot; 4]>::new();
        for raw_ty in std::mem::take(&mut self.declared_drop_roots) {
            let concrete_ty = self.subst_term_concrete(raw_ty);
            if self.is_comptime_erased_type(concrete_ty) {
                continue;
            }
            let matching_tr = self
                .unit
                .locals
                .iter()
                .find(|l| l.ty.core == concrete_ty && !l.ty.env.is_empty())
                .map_or(TypeRef::from_closed(concrete_ty), |l| l.ty);
            let env_shape = self.infer_env_shape_for_type(matching_tr);
            let root = DropGlueRoot::new(concrete_ty, env_shape);
            if !self.unit.drop_glues.contains(&root) && !extra.contains(&root) {
                extra.push(root);
            }
        }
        if extra.len() > 1 {
            extra.sort_by_cached_key(|root| {
                let mut ty = Sha256::new();
                crate::mono::hash_term_canonical(self.fcu, root.ty, &mut ty);
                let shape = resolve_runtime_env_shape(root.env_shape);
                (ty.finalize(), crate::symbol::env(self.fcu, &shape))
            });
        }
        for root in extra {
            self.register_drop_glue(root);
        }

        // 7. Compute drop_and_dispatch_hash, PhysicalCodegenKey, deterministic symbol & content hash.
        let dispatch_digest = self.dispatch_hasher.clone().finalize();
        let drop_and_dispatch_hash = u64::from_le_bytes([
            dispatch_digest[0],
            dispatch_digest[1],
            dispatch_digest[2],
            dispatch_digest[3],
            dispatch_digest[4],
            dispatch_digest[5],
            dispatch_digest[6],
            dispatch_digest[7],
        ]);

        let pkey = compute_physical_codegen_key(
            self.fcu,
            self.tid,
            self.key,
            self.shape,
            self.unit.error_row,
            drop_and_dispatch_hash,
        );
        // Expansion indices belong to this BodyIr and cannot outlive it.
        for span in &mut self.unit.spans {
            if span.start == u32::MAX {
                *span =
                    body_ir::handles::resolve_original_source_range(*span, self.body.expansions)
                        .unwrap_or(SourceRange::new(0, 0));
            }
        }
        self.unit.physical_key = pkey;
        (self.unit.symbol, self.unit.link_digest) =
            crate::symbol::function(self.fcu, &self.unit, self.shape, dispatch_digest)
                .map_err(|msg| self.emit_lower_error(self.body.header.body_span, msg))?;
        self.unit.recompute_hashes(self.fcu);

        Ok(self.unit.clone())
    }

    // A constant address is encoded in the specialization key. Forwarding
    // a global quote through a local must preserve this zero-slot delivery.
    fn is_const_address_input(&self, expr: ExprId) -> bool {
        let gid = match self.body.expr_view(expr) {
            ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                let TermData::RuntimeGlobal(gid) =
                    self.fcu.pool.view(self.subst_term_concrete(tr.core))
                else {
                    return false;
                };
                gid
            }
            ExprView::Local(l) => {
                let Some(ep) = self.body.env_params.iter().find(|p| p.local == l) else {
                    return false;
                };
                let Some(entry) = self.unit.env_delivery_plan.find_by_hole(ep.hole_id) else {
                    return false;
                };
                let EnvDeliverySource::GlobalSingleton(gid) = entry.source else {
                    return false;
                };
                gid
            }
            _ => return false,
        };
        matches!(
            self.fcu.runtime_origins.origin(gid),
            Some(fcu::GlobalRuntimeOrigin::ConstAddr { .. })
        )
    }

    fn is_zero_size_static_env_expr(&self, expr: ExprId) -> bool {
        if self.is_const_address_input(expr) {
            return true;
        }
        if let ExprView::Local(l) = self.body.expr_view(expr)
            && let Some(ep) = self.body.env_params.iter().find(|e| e.local == l)
            && let Some(slot) = self.shape.slots.iter().find(|s| s.hole_id == ep.hole_id)
        {
            return slot.kind.is_zero_size_static();
        }
        false
    }

    fn build_env_delivery_plan(&mut self) {
        // Issue 0125 Part 3 & Issue 0088 (with `clause_arg_offset` from dev):
        // Map each declared `body.env_params[i]` via its formal `Sort::Runtime` type-parameter
        // argument in `self.type_args`:
        // - `RuntimeGlobal(gid)` -> zero-size `DefaultAllocatorZeroSize` / `GlobalSingleton(gid)`
        //   (never collides with carried holes from generic type arguments like `Vec<Span<#0, #1>>`!).
        // - `Hole(h, Runtime)` -> binds to caller slot `h`; multiple `body.env_params` mapped to the
        //   same caller hole `h` (e.g. `require_same(Tag<k>, Tag<k>)`) alias ONE physical `IirEnvParam`.
        // Physical `unit.env_params` are emitted in EXACT `self.shape.physical_slots()` order so
        // carried holes (e.g. `Span<#0, #1>`) and own `quote` params (`#2`) always align 1:1 with
        // the caller's physical env argument order!
        let mut quote_tp_indices: SmallVec<[(usize, u32); 4]> = SmallVec::new();
        if let Some(sig) = self.fcu.decls.sigs.get(self.key.decl.0) {
            for (tp_i, chunk) in self
                .fcu
                .pool
                .extra_slice(sig.type_params)
                .chunks_exact(4)
                .enumerate()
            {
                // Parameter declarations are encoded as sort, domain, default, name.
                // A default value is a term and cannot identify a retained quote.
                if let &[sort, _, _, name] = chunk
                    && sort == Sort::Runtime as u32
                {
                    quote_tp_indices.push((tp_i, name));
                }
            }
        }

        enum ParamTarget {
            DefaultAllocator,
            GlobalSingleton(GlobalRuntimeId),
            Hole(u32),
        }

        struct PreparedEnvParam {
            ep: body_ir::RuntimeEnvParam,
            ty: TypeRef,
            target: ParamTarget,
        }

        let mut prepared: SmallVec<[PreparedEnvParam; 4]> =
            SmallVec::with_capacity(self.body.env_params.len());
        for (i, ep) in self.body.env_params.iter().copied().enumerate() {
            let raw_ty = self.subst_type_ref_concrete(ep.ty);
            let ty = if raw_ty.core == TermId::ANY_TYPE
                || matches!(
                    self.fcu.pool.view(raw_ty.core),
                    TermData::FieldType { .. } | TermData::AssociatedType { .. }
                ) {
                TypeRef::from_closed(TermId::TY_PTR_U8)
            } else {
                raw_ty
            };
            if let Some(loc) = self.unit.locals.get_mut(ep.local.0 as usize) {
                if loc.ty.core != ty.core {
                    loc.ty = ty;
                }
            }
            // A carried identity from a generic input has no matching quote.
            // In particular, it can be the only physical argument when the
            // declaration's own quote was specialized to a static singleton.
            // Equal counts (or a common suffix) do not establish identity.
            let ep_name = self.body.locals[ep.local.index()].name;
            let matched_tp_i = if ep_name.is_none() {
                quote_tp_indices.get(i).map(|&(tp_i, _)| tp_i)
            } else {
                quote_tp_indices
                    .iter()
                    .find(|&&(_, name)| name == ep_name.0)
                    .map(|&(tp_i, _)| tp_i)
            };
            let target = match matched_tp_i
                .and_then(|tp_i| self.type_args.get(self.clause_arg_offset + tp_i).copied())
                .map(|arg| self.fcu.pool.view(arg))
            {
                Some(TermData::RuntimeGlobal(gid)) => {
                    let is_def = gid == GlobalRuntimeId(0)
                        || self.fcu.runtime_origins.origin(gid)
                            == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                        || self
                            .fcu
                            .pool
                            .global_runtime_info(gid)
                            .is_some_and(|d| d.label == "std.mem.DefaultAllocator.default");
                    if is_def {
                        ParamTarget::DefaultAllocator
                    } else {
                        ParamTarget::GlobalSingleton(gid)
                    }
                }
                Some(TermData::Hole {
                    index,
                    sort: Sort::Runtime,
                }) => ParamTarget::Hole(u32::from(index)),
                _ => ParamTarget::Hole(ep.hole_id),
            };
            prepared.push(PreparedEnvParam { ep, ty, target });
        }

        let mut hole_sources: SmallVec<[(u32, EnvDeliverySource); 4]> = SmallVec::new();

        // 1. Emit `unit.env_params` in EXACT `self.shape.slots` order.
        for slot in &self.shape.slots {
            match slot.kind {
                EnvSlotDeliveryKind::DefaultAllocator => {
                    self.unit.env_delivery_plan.eliminates_alloc_err = true;
                    hole_sources.push((slot.hole_id, EnvDeliverySource::DefaultAllocatorZeroSize));
                }
                EnvSlotDeliveryKind::GlobalSingleton => {
                    hole_sources.push((
                        slot.hole_id,
                        EnvDeliverySource::GlobalSingleton(
                            slot.global_id.unwrap_or(GlobalRuntimeId(0)),
                        ),
                    ));
                }
                EnvSlotDeliveryKind::FieldDerived => {
                    hole_sources.push((
                        slot.hole_id,
                        EnvDeliverySource::FieldOf {
                            base_entry: slot.base_slot,
                            field_index: slot.field_index,
                        },
                    ));
                }
                EnvSlotDeliveryKind::RuntimePointer | EnvSlotDeliveryKind::RuntimeValue => {
                    let env_param_idx = self.unit.env_params.len() as u16;
                    let matched = prepared
                        .iter()
                        .find(|p| matches!(p.target, ParamTarget::Hole(h) if h == slot.hole_id))
                        .or_else(|| {
                            // Cross-allocator methods whose outer `quote` params were elided to
                            // zero-size `DefaultAllocator` may receive compacted 0-based
                            // `self.shape.slots` while `prepared` still carries sparse uncompacted
                            // `Hole(h)` ids (e.g. `Pool.absorb` with `alloc=DefaultAllocator`,
                            // `ga=Hole(1)` vs `shape.slots=[Hole(0)]`). Match the next unmapped
                            // sparse hole so we bind `ga` to `env_param_idx` instead of emitting
                            // a duplicate physical parameter!
                            prepared.iter().find(|p| {
                                matches!(p.target, ParamTarget::Hole(h)
                                    if !self.shape.slots.iter().any(|s| s.hole_id == h)
                                        && !hole_sources.iter().any(|&(sh, _)| sh == h))
                            })
                        });
                    if let Some(p) = matched {
                        self.unit.env_params.push(IirEnvParam {
                            decl: p.ep.decl,
                            hole_id: slot.hole_id,
                            local: p.ep.local,
                            ty: p.ty,
                            delivery_kind: slot.kind,
                            global_id: None,
                        });
                        if let ParamTarget::Hole(h) = p.target
                            && h != slot.hole_id
                        {
                            hole_sources.push((h, EnvDeliverySource::EnvParam(env_param_idx)));
                        }
                    } else {
                        let local_idx = LocalIdx(self.unit.locals.len() as u32);
                        let carrier_ty = TypeRef::from_closed(slot.carrier_ty);
                        self.unit.locals.push(IirLocalMeta {
                            ty: carrier_ty,
                            name: fcu::OptSymId::NONE,
                            flags: body_ir::LocalFlags::empty(),
                            scope_depth: 0,
                        });
                        self.unit.env_params.push(IirEnvParam {
                            decl: self.key.decl,
                            hole_id: slot.hole_id,
                            local: local_idx,
                            ty: carrier_ty,
                            delivery_kind: slot.kind,
                            global_id: None,
                        });
                    }
                    hole_sources.push((slot.hole_id, EnvDeliverySource::EnvParam(env_param_idx)));
                }
            }
        }

        // 2. Record `env_delivery_plan` entries for every declared `body.env_params` (including
        //    zero-size static globals and duplicate-witness aliases).
        for p in &prepared {
            let source = match p.target {
                ParamTarget::DefaultAllocator => {
                    self.unit.env_delivery_plan.eliminates_alloc_err = true;
                    EnvDeliverySource::DefaultAllocatorZeroSize
                }
                ParamTarget::GlobalSingleton(gid) => EnvDeliverySource::GlobalSingleton(gid),
                ParamTarget::Hole(h) => {
                    if let Some(&(_, src)) = hole_sources.iter().find(|&&(sh, _)| sh == h) {
                        src
                    } else {
                        // Fallback when `self.shape.slots` omitted a slot for this declared param.
                        let env_param_idx = self.unit.env_params.len() as u16;
                        self.unit.env_params.push(IirEnvParam {
                            decl: p.ep.decl,
                            hole_id: p.ep.hole_id,
                            local: p.ep.local,
                            ty: p.ty,
                            delivery_kind: EnvSlotDeliveryKind::RuntimePointer,
                            global_id: None,
                        });
                        let src = EnvDeliverySource::EnvParam(env_param_idx);
                        hole_sources.push((h, src));
                        src
                    }
                }
            };
            self.unit
                .env_delivery_plan
                .entries
                .push(RuntimeEnvDeliveryEntry {
                    hole_id: p.ep.hole_id,
                    carrier_ty: p.ty.core,
                    source,
                });
        }

        // 3. Also record `env_delivery_plan` entries for synthesized carried holes not already covered.
        for &(h, src) in &hole_sources {
            if self.unit.env_delivery_plan.find_by_hole(h).is_none() {
                let carrier_ty = match src {
                    EnvDeliverySource::EnvParam(idx) => self
                        .unit
                        .env_params
                        .get(idx as usize)
                        .map_or(TermId::TY_PTR_VOID, |ep| ep.ty.core),
                    _ => TermId::TY_PTR_VOID,
                };
                self.unit
                    .env_delivery_plan
                    .entries
                    .push(RuntimeEnvDeliveryEntry {
                        hole_id: h,
                        carrier_ty,
                        source: src,
                    });
            }
        }

        // Also register body-local `runtime_deliveries` (e.g. `let alloc = ...` delivering a hole).
        for del in self.body.runtime_deliveries {
            if self
                .unit
                .env_delivery_plan
                .find_by_hole(del.hole_id)
                .is_some()
            {
                continue;
            }
            if del.expr.is_none() || del.expr.index() >= self.body.ops.len() {
                continue;
            }
            let carrier_ty = self.subst_term_concrete(self.body.ty(del.expr).core);
            let source = match self.body.expr_view(del.expr) {
                ExprView::Local(l) => EnvDeliverySource::LocalBinding(l),
                ExprView::StaticAddress(decl) => {
                    let gid = self
                        .fcu
                        .runtime_origins
                        .get_or_intern(fcu::GlobalRuntimeOrigin::StaticAddr(decl));
                    EnvDeliverySource::GlobalSingleton(gid)
                }
                _ => EnvDeliverySource::DefaultAllocatorZeroSize,
            };
            self.unit
                .env_delivery_plan
                .entries
                .push(RuntimeEnvDeliveryEntry {
                    hole_id: del.hole_id,
                    carrier_ty,
                    source,
                });
        }
    }

    fn lower_patterns_and_match_plans(&mut self) -> Result<(), DiagId> {
        let mut pat_store = self.body.patterns.to_owned();
        for i in 0..pat_store.ops.len() {
            match pat_store.ops[i] {
                RawPatOp::ERROR_RESULT => {
                    let (inner, label_raw) = unpack2(pat_store.data[i]);
                    if label_raw != u32::MAX {
                        let concrete = self.subst_term_concrete(TermId(label_raw));
                        pat_store.data[i] = pack2(inner, concrete.0);
                    }
                }
                RawPatOp::LIT_TERM => {
                    let concrete = self.subst_term_concrete(TermId(pat_store.data[i] as u32));
                    pat_store.data[i] = concrete.0 as u64;
                }
                RawPatOp::CODE_EVIDENCE => {
                    let (len, idx) = unpack2(pat_store.data[i]);
                    let s = idx as usize;
                    for j in 0..(len as usize) {
                        let base = s + j * 3;
                        if base + 2 < pat_store.extra.len() {
                            let tr = TypeRef {
                                core: TermId(pat_store.extra[base + 1]),
                                env: RuntimeEnvId(pat_store.extra[base + 2]),
                            };
                            let concrete = self.subst_type_ref_concrete(tr);
                            pat_store.extra[base + 1] = concrete.core.0;
                            pat_store.extra[base + 2] = concrete.env.0;
                        }
                    }
                }
                _ => {}
            }
        }
        self.unit.patterns = pat_store;

        for i in 0..self.body.match_plans.len() {
            if let Ok(Some(mp_ref)) = self.body.match_plan(MatchPlanIdx::from_usize(i)) {
                let mut mp: CompactMatchPlan = mp_ref.to_owned();
                mp.scrutinee_ty = self.subst_type_ref_concrete(mp.scrutinee_ty);
                for lv in &mut mp.list_views {
                    lv.size_type = self.subst_term_concrete(lv.size_type);
                    lv.element_type = self.subst_term_concrete(lv.element_type);
                    if let Some(rt) = lv.rest_type.get() {
                        lv.rest_type = OptTermId::some(self.subst_term_concrete(rt));
                    }
                }
                for cv in &mut mp.case_views {
                    cv.payload_type = self.subst_term_concrete(cv.payload_type);
                }
                for vc in &mut mp.view_calls {
                    let body_expr = body_ir::ExprId(vc.call_expr_raw);
                    if body_expr.is_some() && body_expr.index() < self.body.ops.len() {
                        let lowered_iir = self.lower_expr(body_expr)?;
                        vc.call_expr_raw = lowered_iir.0;
                    } else {
                        vc.call_expr_raw = IirId::NONE.0;
                    }
                }
                // Concretize generic `"E{term_id}"` error tags in `Switch::Error` nodes.
                for node in &mp.dag_nodes {
                    if node.tag == body_ir::dag_tag::SWITCH
                        && node.flags == body_ir::switch_tag::ERROR
                    {
                        let base = node.b as usize;
                        if base + 2 <= mp.dag_extra.len() {
                            let len = mp.dag_extra[base + 1] as usize;
                            if base + 2 + len * 2 <= mp.dag_extra.len() {
                                for k in 0..len {
                                    let sym_idx = base + 2 + k * 2;
                                    let sym = fcu::SymId(mp.dag_extra[sym_idx]);
                                    let s = self.fcu.pool.sym_str(sym);
                                    if let Some(raw) =
                                        s.strip_prefix('E').and_then(|d| d.parse::<u32>().ok())
                                    {
                                        let concrete = self.subst_term_concrete(TermId(raw));
                                        if concrete.0 != raw {
                                            let new_sym = self.fcu.pool.intern_sym(
                                                semantic_pool::ThreadId::MAIN,
                                                &format!("E{}", concrete.0),
                                            );
                                            mp.dag_extra[sym_idx] = new_sym.0;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                self.unit.match_plans.push(mp);
            }
        }
        Ok(())
    }

    // ── Type & Environment Substitution Helpers ──────────────────────────────

    fn is_comptime_erased_type(&self, term: TermId) -> bool {
        match self.fcu.pool.view(term) {
            TermData::Primitive(p) => p.is_comptime_only(),
            TermData::DomainMarker(_)
            | TermData::CodeExpr { .. }
            | TermData::CodePattern { .. } => true,
            _ => false,
        }
    }

    fn subst_type_ref_concrete(&self, ty: TypeRef) -> TypeRef {
        let mut env = self.subst_runtime_env(ty.env);
        let core = self.subst_term_concrete_with_runtime_holes(ty.core, None, Some(env));
        if let Some(max_hole) = max_runtime_hole_index(&self.fcu.pool, core, 0) {
            let needed = max_hole as usize + 1;
            let existing: SmallVec<[RuntimeAtom; 4]> = if env.is_empty() {
                SmallVec::new()
            } else {
                self.fcu.pool.env_atoms(env).iter().copied().collect()
            };
            if existing.len() < needed {
                let mut atoms = existing;
                for h in atoms.len() as u32..needed as u32 {
                    let atom = if let Some(slot) = self
                        .shape
                        .slots
                        .iter()
                        .find(|s| s.hole_id == h)
                        .or_else(|| self.shape.slots.get(h as usize))
                    {
                        match slot.kind {
                            EnvSlotDeliveryKind::DefaultAllocator => {
                                RuntimeAtom::global(GlobalRuntimeId(0))
                            }
                            EnvSlotDeliveryKind::GlobalSingleton => {
                                RuntimeAtom::global(slot.global_id.unwrap_or(GlobalRuntimeId(0)))
                            }
                            _ if (h as usize) < self.unit.env_params.len() => {
                                RuntimeAtom::bound(0, h)
                            }
                            _ => RuntimeAtom::global(GlobalRuntimeId(0)),
                        }
                    } else if self.unit.env_delivery_plan.find_by_hole(h).is_some()
                        || (h as usize) < self.unit.env_params.len()
                    {
                        RuntimeAtom::bound(0, h)
                    } else {
                        RuntimeAtom::global(GlobalRuntimeId(0))
                    };
                    atoms.push(atom);
                }
                env = self.fcu.pool.intern_env(self.tid, &atoms);
            }
        }
        TypeRef { core, env }
    }

    fn subst_runtime_env(&self, env: RuntimeEnvId) -> RuntimeEnvId {
        if env.is_empty() {
            return RuntimeEnvId::EMPTY;
        }
        let pool = &self.fcu.pool;
        compose_env(pool, self.tid, env, |atom| match atom.as_entry() {
            RuntimeAtomKind::Bound {
                depth: 0,
                param_index,
            } => {
                if let Some(slot) = self
                    .shape
                    .slots
                    .iter()
                    .find(|s| s.hole_id == param_index)
                    .or_else(|| self.shape.slots.get(param_index as usize))
                {
                    match slot.kind {
                        EnvSlotDeliveryKind::DefaultAllocator => {
                            RuntimeAtom::global(GlobalRuntimeId(0))
                        }
                        EnvSlotDeliveryKind::GlobalSingleton => {
                            RuntimeAtom::global(slot.global_id.unwrap_or(GlobalRuntimeId(0)))
                        }
                        _ => atom,
                    }
                } else {
                    atom
                }
            }
            RuntimeAtomKind::Local { owner, slot } => {
                if let Some(ep) = self.body.env_params.iter().find(|ep| ep.local.0 == slot)
                    && let Some(entry) = self.unit.env_delivery_plan.find_by_hole(ep.hole_id)
                    && let EnvDeliverySource::EnvParam(idx) = entry.source
                    && let Some(physical) = self.unit.env_params.get(idx as usize)
                {
                    return RuntimeAtom::local(owner, physical.local.0);
                }
                atom
            }
            RuntimeAtomKind::Rigid(decl) => {
                if let Some(ep) = self.body.env_params.iter().find(|e| e.decl == decl) {
                    if let Some(slot) = self.shape.slots.iter().find(|s| s.hole_id == ep.hole_id) {
                        match slot.kind {
                            EnvSlotDeliveryKind::DefaultAllocator => {
                                return RuntimeAtom::global(GlobalRuntimeId(0));
                            }
                            EnvSlotDeliveryKind::GlobalSingleton => {
                                return RuntimeAtom::global(
                                    slot.global_id.unwrap_or(GlobalRuntimeId(0)),
                                );
                            }
                            _ => {}
                        }
                    }
                }
                atom
            }
            _ => atom,
        })
    }

    fn strip_effect_row_result(&self, term: TermId) -> TermId {
        let mut flat_effects: Vec<(DeclId, Vec<TermId>)> = Vec::new();
        let mut cur = term;
        while let TermData::Computation { effects, result } = self.fcu.pool.view(cur) {
            for eff in effects {
                let args: Vec<TermId> = eff.args.into_iter().collect();
                if !flat_effects
                    .iter()
                    .any(|(d, a)| *d == eff.decl && *a == args)
                {
                    flat_effects.push((eff.decl, args));
                }
            }
            cur = result;
        }
        if flat_effects.is_empty() {
            return if cur == term { term } else { TermId::EMPTY_ROW };
        }
        let eff_refs: Vec<semantic_pool::EffectOpRef<'_>> = flat_effects
            .iter()
            .map(|(decl, args)| semantic_pool::EffectOpRef {
                decl: *decl,
                args: args.as_slice(),
            })
            .collect();
        self.fcu.pool.intern_term(
            self.tid,
            &TermKey::Computation {
                effects: &eff_refs,
                result: TermId::EMPTY_ROW,
            },
        )
    }

    fn subst_term_concrete(&self, term: TermId) -> TermId {
        self.subst_term_concrete_with_runtime_holes(term, None, None)
    }

    fn subst_callee_arg_concrete(&self, term: TermId, raw_env_args: &[ExprId]) -> TermId {
        if raw_env_args.is_empty() {
            self.subst_term_concrete(term)
        } else {
            self.subst_term_concrete_with_runtime_holes(term, Some(raw_env_args), None)
        }
    }

    fn subst_term_concrete_with_runtime_holes(
        &self,
        term: TermId,
        raw_env_args: Option<&[ExprId]>,
        local_env: Option<RuntimeEnvId>,
    ) -> TermId {
        let pool = &self.fcu.pool;
        let tid = self.tid;

        // 1. Substitute de Bruijn `Bound { depth: 0, index }`:
        //    - When ordinary `comptime` parameters exist (e.g. `enum_variant_field_ptr(comptime E, ptr, comptime v, comptime f)`),
        //      map `Bound(0, param_idx)` via `comptime_param_values` (preserving gaps for runtime params!)
        //      and substitute clause params at depth 1 (and depth 0 for non-comptime-param indices).
        //    - Otherwise substitute `Bound(0, index)` directly with `type_args`.
        let clause_args: &[TermId] = self.type_args.get(self.clause_arg_offset..).unwrap_or(&[]);
        let t1 = if !self.comptime_param_values.is_empty() {
            let max_p = self
                .comptime_param_values
                .keys()
                .map(|l| l.index())
                .max()
                .unwrap_or(0);
            let mut dep_vals: SmallVec<[TermId; 8]> = SmallVec::with_capacity(max_p + 1);
            for i in 0..=max_p {
                if let Some(&v) = self.comptime_param_values.get(&LocalIdx(i as u32)) {
                    dep_vals.push(v);
                } else {
                    dep_vals.push(pool.intern_term(
                        tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: i as u32,
                            sort: Sort::Type,
                        },
                    ));
                }
            }
            let after_clause = if clause_args.is_empty() {
                term
            } else {
                subst_term(pool, tid, term, 1, clause_args)
            };
            subst_term(pool, tid, after_clause, 0, &dep_vals)
        } else if clause_args.is_empty() {
            term
        } else {
            subst_term(pool, tid, term, 0, clause_args)
        };

        // 2. Substitute canonical `Hole { index, sort }`.
        let t2 = subst_holes(pool, tid, t1, &mut |idx, sort| match sort {
            Sort::Type | Sort::ComptimeValue => clause_args.get(idx as usize).copied(),
            Sort::Runtime => {
                if let Some(env_args) = raw_env_args {
                    let Some(&ea) = env_args.get(idx as usize) else {
                        return None;
                    };
                    if let ExprView::Local(l) = self.body.expr_view(ea)
                        && let Some(ep) = self.body.env_params.iter().find(|e| e.local == l)
                        && let Some(slot) =
                            self.shape.slots.iter().find(|s| s.hole_id == ep.hole_id)
                    {
                        match slot.kind {
                            EnvSlotDeliveryKind::DefaultAllocator => {
                                return Some(pool.intern_term(
                                    tid,
                                    &TermKey::RuntimeGlobal(GlobalRuntimeId(0)),
                                ));
                            }
                            EnvSlotDeliveryKind::GlobalSingleton => {
                                return Some(pool.intern_term(
                                    tid,
                                    &TermKey::RuntimeGlobal(
                                        slot.global_id.unwrap_or(GlobalRuntimeId(0)),
                                    ),
                                ));
                            }
                            EnvSlotDeliveryKind::RuntimePointer
                            | EnvSlotDeliveryKind::RuntimeValue
                            | EnvSlotDeliveryKind::FieldDerived => {}
                        }
                    }
                    // Preserve live call-site runtime args as compacted physical `Hole(_, Runtime)`
                    // indices matching `infer_callee_env_shape` instead of substituting via the
                    // caller's own `self.shape`!
                    if self.is_const_address_input(ea) {
                        return None;
                    }
                    let mut phys_idx = 0u16;
                    for &prev_ea in &env_args[..idx as usize] {
                        if self.is_const_address_input(prev_ea) {
                            continue;
                        }
                        if let ExprView::Local(l) = self.body.expr_view(prev_ea)
                            && let Some(ep) = self.body.env_params.iter().find(|e| e.local == l)
                            && let Some(slot) =
                                self.shape.slots.iter().find(|s| s.hole_id == ep.hole_id)
                            && matches!(
                                slot.kind,
                                EnvSlotDeliveryKind::DefaultAllocator
                                    | EnvSlotDeliveryKind::GlobalSingleton
                            )
                        {
                            continue;
                        }
                        phys_idx += 1;
                    }
                    if phys_idx != idx {
                        return Some(pool.intern_term(
                            tid,
                            &TermKey::Hole {
                                index: phys_idx,
                                sort: Sort::Runtime,
                            },
                        ));
                    }
                    return None;
                }
                // When substituting a `TypeRef` carrying its own `RuntimeEnvId`, a `Sort::Runtime`
                // hole at `idx` refers to `local_env[idx]` (e.g. a local `owner = p.ref` or `self`),
                // NOT directly to the enclosing unit's `self.shape.slots[idx]`. Only fold it into
                // `RuntimeGlobal` when `local_env[idx]` itself resolved to a `Global` singleton!
                if let Some(env_id) = local_env
                    && !env_id.is_empty()
                    && let Some(atom) = pool.env_atoms(env_id).get(idx as usize)
                {
                    return match atom.as_entry() {
                        RuntimeAtomKind::Global(gid) => {
                            Some(pool.intern_term(tid, &TermKey::RuntimeGlobal(gid)))
                        }
                        _ => None,
                    };
                }
                let slot = self
                    .shape
                    .slots
                    .iter()
                    .find(|s| s.hole_id == idx as u32)
                    .or_else(|| self.shape.slots.get(idx as usize))?;
                match slot.kind {
                    EnvSlotDeliveryKind::DefaultAllocator => {
                        Some(pool.intern_term(tid, &TermKey::RuntimeGlobal(GlobalRuntimeId(0))))
                    }
                    EnvSlotDeliveryKind::GlobalSingleton => Some(pool.intern_term(
                        tid,
                        &TermKey::RuntimeGlobal(slot.global_id.unwrap_or(GlobalRuntimeId(0))),
                    )),
                    // RuntimePointer/RuntimeValue/FieldDerived holes represent live runtime
                    // dependencies whose values live in `TypeRef.env` / `env_params`. Keep
                    // `Hole { index, sort: Runtime }` intact so nested generic calls and drop
                    // glues continue to observe and forward the runtime identity!
                    EnvSlotDeliveryKind::RuntimePointer
                    | EnvSlotDeliveryKind::RuntimeValue
                    | EnvSlotDeliveryKind::FieldDerived => None,
                }
            }
        });

        // 3. Substitute `Rigid { decl, .. }` from signature's `type_params` and comptime params.
        let t3 = if (self.rigid_type_params.is_empty() || self.type_args.is_empty())
            && self.comptime_param_values.is_empty()
        {
            t2
        } else {
            let fn_base = self.key.decl.0.wrapping_mul(1024);
            subst_rigids(pool, tid, t2, &mut |decl, _sort| {
                if let Some(pos) = self.rigid_type_params.iter().position(|&d| d == decl)
                    && let Some(&arg) = self.type_args.get(pos)
                {
                    return Some(arg);
                }
                if !self.comptime_param_values.is_empty() {
                    let offset = decl.0.wrapping_sub(fn_base);
                    if (512..1024).contains(&offset) {
                        if let Some(&v) = self.comptime_param_values.get(&LocalIdx(offset - 512)) {
                            return Some(v);
                        }
                    }
                }
                None
            })
        };

        // 3b. Project any concrete associated types (`FieldType`, e.g. `Stdout.as(ByteWriter).Err -> IoErr`).
        let t4 = self.normalize_field_types(t3, 0);

        // 4. Apply DefaultAllocator zero-AllocErr reduction on concrete error types.
        self.apply_alloc_err_policy(t4)
    }

    fn term_has_pending_comptime(&self, term: TermId) -> bool {
        match self.fcu.pool.view(term) {
            TermData::Bound { .. }
            | TermData::Hole {
                sort: Sort::Type | Sort::ComptimeValue,
                ..
            }
            | TermData::Rigid { .. }
            | TermData::FieldType { .. }
            | TermData::VariantFieldType { .. }
            | TermData::DeferredErrorResult { .. }
            | TermData::ComptimeCall { .. }
            | TermData::AssociatedType { .. } => true,
            TermData::Optional(t) | TermData::Pointer(t) | TermData::Lift(t) => {
                self.term_has_pending_comptime(t)
            }
            TermData::Tuple(ts) => ts.into_iter().any(|t| self.term_has_pending_comptime(t)),
            TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => {
                args.into_iter().any(|a| self.term_has_pending_comptime(a))
            }
            TermData::ErrorResult { errors, result } => {
                self.term_has_pending_comptime(result)
                    || errors
                        .into_iter()
                        .any(|e| self.term_has_pending_comptime(e))
            }
            _ => false,
        }
    }

    fn normalize_field_types(&self, term: TermId, depth: u32) -> TermId {
        if depth > 16 {
            return term;
        }
        let pool = &self.fcu.pool;
        match pool.view(term) {
            TermData::FieldType { subject, field } => {
                let subj_norm = self.normalize_field_types(subject, depth + 1);
                if let TermData::ValSymbol(field_sym) = pool.view(field) {
                    if let Some(proj) = self.project_assoc_type_from_impls(subj_norm, field_sym) {
                        return self.normalize_field_types(proj, depth + 1);
                    }
                }
                if subj_norm != subject {
                    pool.intern_term(
                        self.tid,
                        &TermKey::FieldType {
                            subject: subj_norm,
                            field,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::AssociatedType {
                interface,
                member,
                subject,
                args,
            } => {
                let subj_norm = self.normalize_field_types(subject, depth + 1);
                let mut norm_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
                for a in args {
                    norm_args.push(self.normalize_field_types(a, depth + 1));
                }
                if let Some(proj) =
                    self.project_associated_type_exact(interface, member, subj_norm, &norm_args)
                {
                    return self.normalize_field_types(proj, depth + 1);
                }
                if subj_norm != subject {
                    pool.intern_term(
                        self.tid,
                        &TermKey::AssociatedType {
                            interface,
                            member,
                            subject: subj_norm,
                            args: &norm_args,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::ComptimeCall {
                decl,
                ty,
                type_args,
                args,
            } => {
                let mut changed = false;
                let mut norm_args: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
                for a in args {
                    let na = self.normalize_field_types(a, depth + 1);
                    if na != a {
                        changed = true;
                    }
                    norm_args.push(na);
                }
                let decl_path = self.fcu.cold_meta.decl_path(decl);
                if norm_args.len() == 2
                    && decl_path
                        .as_deref()
                        .is_some_and(|p| p == "meta.FieldType" || p.ends_with(".FieldType"))
                {
                    if let Some(reduced) =
                        reduce_struct_field_type(self.fcu, self.tid, norm_args[0], norm_args[1])
                    {
                        return self.normalize_field_types(reduced, depth + 1);
                    }
                }
                if norm_args.len() == 3
                    && decl_path.as_deref().is_some_and(|p| {
                        p == "meta.VariantFieldType" || p.ends_with(".VariantFieldType")
                    })
                {
                    if let Some(reduced) = reduce_variant_field_type(
                        self.fcu,
                        self.tid,
                        norm_args[0],
                        norm_args[1],
                        norm_args[2],
                    ) {
                        return self.normalize_field_types(reduced, depth + 1);
                    }
                }
                if changed {
                    let ta_vec: SmallVec<[TermId; 4]> = type_args.into_iter().collect();
                    pool.intern_term(
                        self.tid,
                        &TermKey::ComptimeCall {
                            decl,
                            ty,
                            type_args: &ta_vec,
                            args: &norm_args,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::ErrorResult { errors, result } => {
                let mut changed = false;
                let res_n = self.normalize_field_types(result, depth + 1);
                if res_n != result {
                    changed = true;
                }
                let mut errs_n: SmallVec<[TermId; 4]> = SmallVec::with_capacity(errors.len());
                for e in errors {
                    let en = self.normalize_field_types(e, depth + 1);
                    if en != e {
                        changed = true;
                    }
                    errs_n.push(en);
                }
                if changed {
                    pool.intern_term(
                        self.tid,
                        &TermKey::ErrorResult {
                            errors: &errs_n,
                            result: res_n,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::Tuple(items) => {
                let mut changed = false;
                let mut out: SmallVec<[TermId; 4]> = SmallVec::with_capacity(items.len());
                for it in items {
                    let n = self.normalize_field_types(it, depth + 1);
                    if n != it {
                        changed = true;
                    }
                    out.push(n);
                }
                if changed {
                    pool.intern_term(self.tid, &TermKey::Tuple(&out))
                } else {
                    term
                }
            }
            TermData::Optional(inner) => {
                let n = self.normalize_field_types(inner, depth + 1);
                if n != inner {
                    pool.intern_term(self.tid, &TermKey::Optional(n))
                } else {
                    term
                }
            }
            TermData::Pointer(inner) => {
                let n = self.normalize_field_types(inner, depth + 1);
                if n != inner {
                    pool.intern_term(self.tid, &TermKey::Pointer(n))
                } else {
                    term
                }
            }
            // Closure signatures can contain projections of the enclosing
            // method's type parameters in both argument and result positions.
            TermData::Function { params, result } => {
                let mut normalized: SmallVec<[semantic_pool::ParamSpec; 8]> = SmallVec::new();
                let mut changed = false;
                for mut param in params {
                    let ty = self.normalize_field_types(param.ty, depth + 1);
                    changed |= ty != param.ty;
                    param.ty = ty;
                    normalized.push(param);
                }
                let output = self.normalize_field_types(result, depth + 1);
                if changed || output != result {
                    pool.intern_term(
                        self.tid,
                        &TermKey::Function {
                            params: &normalized,
                            result: output,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. } => {
                let normalized = self.normalize_field_types(inner, depth + 1);
                if normalized == inner {
                    return term;
                }
                let key = match pool.view(term) {
                    TermData::PureFunction(_) => TermKey::PureFunction(normalized),
                    TermData::UnsafeFunction(_) => TermKey::UnsafeFunction(normalized),
                    TermData::ComptimeFunction(_) => TermKey::ComptimeFunction(normalized),
                    TermData::AbiFunction { abi, variadic, .. } => TermKey::AbiFunction {
                        abi,
                        variadic,
                        inner: normalized,
                    },
                    _ => unreachable!(),
                };
                pool.intern_term(self.tid, &key)
            }
            TermData::RefinedCallback { base, .. } => self.normalize_field_types(base, depth + 1),
            TermData::ContextualClosure { context, signature } => {
                let nc = self.normalize_field_types(context, depth + 1);
                let ns = self.normalize_field_types(signature, depth + 1);
                if matches!(pool.view(ns), TermData::TraitObject { .. })
                    || pool.borrowed_dyn_target(ns).is_some()
                {
                    if nc != context || ns != signature {
                        pool.intern_term(
                            self.tid,
                            &TermKey::ContextualClosure {
                                context: nc,
                                signature: ns,
                            },
                        )
                    } else {
                        term
                    }
                } else {
                    match pool.view(nc) {
                        TermData::ClosureContextValue(env) | TermData::Tuple(env) => {
                            let env_vec: SmallVec<[TermId; 4]> = env.into_iter().collect();
                            pool.intern_term(
                                self.tid,
                                &TermKey::Closure {
                                    environment: &env_vec,
                                    signature: ns,
                                },
                            )
                        }
                        _ => {
                            if nc != context || ns != signature {
                                pool.intern_term(
                                    self.tid,
                                    &TermKey::ContextualClosure {
                                        context: nc,
                                        signature: ns,
                                    },
                                )
                            } else {
                                term
                            }
                        }
                    }
                }
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                let mut changed = false;
                let mut env_n: SmallVec<[TermId; 4]> = SmallVec::with_capacity(environment.len());
                for e in environment {
                    let en = self.normalize_field_types(e, depth + 1);
                    if en != e {
                        changed = true;
                    }
                    env_n.push(en);
                }
                let ns = self.normalize_field_types(signature, depth + 1);
                if ns != signature {
                    changed = true;
                }
                if changed {
                    pool.intern_term(
                        self.tid,
                        &TermKey::Closure {
                            environment: &env_n,
                            signature: ns,
                        },
                    )
                } else {
                    term
                }
            }
            TermData::Nominal { decl, args } => {
                let mut changed = false;
                let mut out: SmallVec<[TermId; 4]> = SmallVec::with_capacity(args.len());
                for a in args {
                    let n = self.normalize_field_types(a, depth + 1);
                    if n != a {
                        changed = true;
                    }
                    out.push(n);
                }
                if changed {
                    pool.intern_term(self.tid, &TermKey::Nominal { decl, args: &out })
                } else {
                    term
                }
            }
            _ => term,
        }
    }

    fn project_associated_type_exact(
        &self,
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        trait_args: &[TermId],
    ) -> Option<TermId> {
        let member_sym = self.fcu.decls.meta(member).map(|m| m.name)?;
        let pool = &self.fcu.pool;
        let subj_inner = match pool.view(subject) {
            TermData::Pointer(inner) => inner,
            _ => subject,
        };
        let (head_key, subj_args): (fcu::TypeHeadKey, SmallVec<[TermId; 4]>) =
            match pool.view(subj_inner) {
                TermData::Nominal { decl, args } => {
                    (fcu::TypeHeadKey::nominal(decl), args.into_iter().collect())
                }
                TermData::NormalForm { head, args, .. } => (
                    fcu::TypeHeadKey::normal_form(head),
                    args.into_iter().collect(),
                ),
                TermData::Primitive(p) => (
                    fcu::TypeHeadKey::primitive(p.fixed_id().unwrap_or(0) as u32),
                    SmallVec::new(),
                ),
                _ => return None,
            };
        let mut candidates = self.fcu.impl_index.lookup_bucket(interface, head_key);
        for b in self.fcu.impl_index.lookup_blankets(interface) {
            if !candidates.contains(&b) {
                candidates.push(b);
            }
        }
        fn match_pattern_bindings(
            pool: &semantic_pool::SemanticPool,
            pat: TermId,
            actual: TermId,
            bindings: &mut SmallVec<[TermId; 8]>,
        ) -> bool {
            if pat == actual {
                return true;
            }
            match (pool.view(pat), pool.view(actual)) {
                (TermData::Bound { index, .. }, _) => {
                    let idx = index as usize;
                    if idx >= bindings.len() {
                        bindings.resize(idx + 1, TermId::ANY_TYPE);
                    }
                    if bindings[idx] == TermId::ANY_TYPE {
                        bindings[idx] = actual;
                        true
                    } else {
                        bindings[idx] == actual
                    }
                }
                (TermData::ValInt(a), TermData::ValInt(b)) => a == b,
                (
                    TermData::Nominal { decl: d1, args: a1 },
                    TermData::Nominal { decl: d2, args: a2 },
                ) if d1 == d2 => {
                    let v1: SmallVec<[TermId; 4]> = a1.into_iter().collect();
                    let v2: SmallVec<[TermId; 4]> = a2.into_iter().collect();
                    v1.len() == v2.len()
                        && v1
                            .iter()
                            .zip(v2.iter())
                            .all(|(&x, &y)| match_pattern_bindings(pool, x, y, bindings))
                }
                (TermData::Pointer(p1), TermData::Pointer(p2))
                | (TermData::Optional(p1), TermData::Optional(p2)) => {
                    match_pattern_bindings(pool, p1, p2, bindings)
                }
                _ => false,
            }
        }
        for impl_decl in candidates {
            let Some(hdr) = self.fcu.decls.impls.get(impl_decl.0) else {
                continue;
            };
            let mut matched_bindings: SmallVec<[TermId; 8]> = SmallVec::new();
            if !match_pattern_bindings(pool, hdr.subject, subj_inner, &mut matched_bindings) {
                continue;
            }
            if !trait_args.is_empty() {
                // Extract positional `TraitArg` entries (`tag == 1`, `[1, term_id]`) from `hdr.clauses`.
                let words = pool.extra_slice(hdr.clauses);
                let mut impl_targs: SmallVec<[TermId; 4]> = SmallVec::new();
                let mut i = 0usize;
                while i < words.len() {
                    match words[i] {
                        1 if i + 1 < words.len() => {
                            impl_targs.push(TermId(words[i + 1]));
                            i += 2;
                        }
                        2 | 6 if i + 3 < words.len() => {
                            let arg_len = words[i + 3] as usize;
                            i += 4 + arg_len;
                        }
                        3..=5 | 7 if i + 2 < words.len() => {
                            i += 3;
                        }
                        8 if i + 3 < words.len() => {
                            i += 4;
                        }
                        _ => break,
                    }
                }
                if impl_targs.len() != trait_args.len() {
                    continue;
                }
                let mut ok = true;
                for (&it, &qt) in impl_targs.iter().zip(trait_args.iter()) {
                    if !match_pattern_bindings(pool, it, qt, &mut matched_bindings) {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    continue;
                }
            }
            let effective_args: &[TermId] = if matched_bindings.is_empty() {
                &subj_args
            } else {
                &matched_bindings
            };
            for &raw_a in pool.extra_slice(hdr.assoc_recipes) {
                let a_decl = DeclId(raw_a);
                if self
                    .fcu
                    .decls
                    .meta(a_decl)
                    .is_some_and(|meta| meta.name == member_sym)
                {
                    if let Some(recipe) = self.fcu.decls.assoc_recipes.get(a_decl.0) {
                        if let Some(mut val) = recipe.equation_term.get() {
                            if !effective_args.is_empty() {
                                val = subst_term(pool, self.tid, val, 0, effective_args);
                            }
                            if val != TermId::ANY_TYPE {
                                return Some(val);
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn project_assoc_type_from_impls(
        &self,
        subject: TermId,
        field_sym: fcu::SymId,
    ) -> Option<TermId> {
        let pool = &self.fcu.pool;
        let subj_inner = match pool.view(subject) {
            TermData::Pointer(inner) => inner,
            _ => subject,
        };
        let (head_key, subj_args): (fcu::TypeHeadKey, SmallVec<[TermId; 4]>) =
            match pool.view(subj_inner) {
                TermData::Nominal { decl, args } => {
                    (fcu::TypeHeadKey::nominal(decl), args.into_iter().collect())
                }
                TermData::NormalForm { head, args, .. } => (
                    fcu::TypeHeadKey::normal_form(head),
                    args.into_iter().collect(),
                ),
                TermData::Primitive(p) => (
                    fcu::TypeHeadKey::primitive(p.fixed_id().unwrap_or(0) as u32),
                    SmallVec::new(),
                ),
                _ => return None,
            };
        let mut mod_idx = 0u32;
        loop {
            let m = fcu::ModuleId(mod_idx);
            if self.fcu.modules.is_pkg_root(m) {
                for trait_id in self.fcu.modules.exported_traits(m) {
                    for impl_decl in self.fcu.impl_index.lookup_bucket(trait_id, head_key) {
                        let Some(hdr) = self.fcu.decls.impls.get(impl_decl.0) else {
                            continue;
                        };
                        let mut matched_bindings: SmallVec<[TermId; 8]> = SmallVec::new();
                        if !match_impl_subject_pattern(
                            pool,
                            hdr.subject,
                            subj_inner,
                            &mut matched_bindings,
                        ) {
                            continue;
                        }
                        let subst_args: &[TermId] = if matched_bindings.is_empty() {
                            &subj_args
                        } else {
                            &matched_bindings
                        };
                        for &raw_a in pool.extra_slice(hdr.assoc_recipes) {
                            let a_decl = DeclId(raw_a);
                            if self
                                .fcu
                                .decls
                                .meta(a_decl)
                                .is_some_and(|meta| meta.name == field_sym)
                            {
                                if let Some(recipe) = self.fcu.decls.assoc_recipes.get(a_decl.0) {
                                    if let Some(mut val) = recipe.equation_term.get() {
                                        if !subst_args.is_empty() {
                                            val = subst_term(pool, self.tid, val, 0, subst_args);
                                        }
                                        if val != TermId::ANY_TYPE {
                                            return Some(val);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if self.fcu.modules.parent(m).is_none() {
                break;
            }
            mod_idx += 1;
        }
        None
    }

    fn apply_alloc_err_policy(&self, term: TermId) -> TermId {
        let pool: &SemanticPool = &self.fcu.pool;
        let tid = self.tid;
        // Recurse through algebraic effect `Computation` wrappers so inner
        // `!DecideAllocErr(alloc) T` results are normalized cleanly too.
        if let TermData::Computation { effects, result } = pool.view(term) {
            let norm_res = self.apply_alloc_err_policy(result);
            if norm_res != result {
                let eff_owned: SmallVec<[(DeclId, SmallVec<[TermId; 2]>); 4]> = effects
                    .into_iter()
                    .map(|e| (e.decl, e.args.into_iter().collect()))
                    .collect();
                let eff_refs: SmallVec<[semantic_pool::EffectOpRef<'_>; 4]> = eff_owned
                    .iter()
                    .map(|(decl, args)| semantic_pool::EffectOpRef {
                        decl: *decl,
                        args: args.as_slice(),
                    })
                    .collect();
                return pool.intern_term(
                    tid,
                    &TermKey::Computation {
                        effects: &eff_refs,
                        result: norm_res,
                    },
                );
            }
        }
        // Normalize inner `DeferredErrorResult` / `![] T` layers inside canonicalized
        // `ErrorResult { [DomainErr], DeferredErrorResult { DecideAllocErr(alloc), T } }`,
        // `Optional`, and `Tuple` wrappers (`SemanticPool::intern_deferred_error_result_canonical`
        // lifts outer concrete `ErrorResult` layers above `DeferredErrorResult`).
        let mut term = term;
        if let TermData::ErrorResult { errors, result } = pool.view(term) {
            let norm_res = self.apply_alloc_err_policy(result);
            if errors.is_empty() {
                return norm_res;
            }
            if norm_res != result {
                let errs_vec: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                term = pool.intern_term(
                    tid,
                    &TermKey::ErrorResult {
                        errors: &errs_vec,
                        result: norm_res,
                    },
                );
            }
        } else if let TermData::Optional(inner) = pool.view(term) {
            let norm_inner = self.apply_alloc_err_policy(inner);
            return if norm_inner != inner {
                pool.intern_term(tid, &TermKey::Optional(norm_inner))
            } else {
                term
            };
        } else if let TermData::Tuple(items) = pool.view(term) {
            let mut changed = false;
            let mut norm_items: SmallVec<[TermId; 4]> = SmallVec::with_capacity(items.len());
            for it in items {
                let nit = self.apply_alloc_err_policy(it);
                if nit != it {
                    changed = true;
                }
                norm_items.push(nit);
            }
            if changed {
                term = pool.intern_term(tid, &TermKey::Tuple(&norm_items));
            }
        }
        // Normalize deferred `!DecideAllocErr(alloc) T` on cross-package specializations
        // whenever `alloc` is `DefaultAllocator.default` or `eliminates_alloc_err` is known.
        if let TermData::DeferredErrorResult { errors, result } = pool.view(term) {
            let (is_decide_alloc, arg_is_default_alloc) = match pool.view(errors) {
                TermData::ComptimeCall {
                    decl: head, args, ..
                }
                | TermData::NormalForm { head, args, .. } => {
                    let is_da = self.fcu.decls.meta(head).is_some_and(|m| {
                        is_builtin_package(self.fcu, m.pkg)
                            || !fcu_has_registered_builtin_packages(self.fcu)
                    }) && matches!(
                        self.fcu.cold_meta.decl_path(head).as_deref(),
                        Some("std.DecideAllocErr" | "std.mem.DecideAllocErr")
                    );
                    let is_def = args.into_iter().next().is_some_and(|a| {
                        matches!(
                            pool.view(a),
                            TermData::RuntimeGlobal(gid)
                                if gid == GlobalRuntimeId(0)
                                    || self.fcu.runtime_origins.origin(gid)
                                        == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                                    || pool
                                        .global_runtime_info(gid)
                                        .is_some_and(|d| {
                                            d.label == "std.mem.DefaultAllocator.default"
                                        })
                        )
                    });
                    (is_da, is_def)
                }
                _ => (false, false),
            };
            if is_decide_alloc {
                if self.shape.eliminates_alloc_err || arg_is_default_alloc {
                    return self.apply_alloc_err_policy(result);
                }
                let ae_opt = self
                    .shape
                    .alloc_err_ty
                    .or_else(|| self.find_alloc_err_term());
                if let Some(ae) = ae_opt {
                    let norm_res = self.apply_alloc_err_policy(result);
                    if let TermData::ErrorResult {
                        errors: inner_errs,
                        result: inner_res,
                    } = pool.view(norm_res)
                    {
                        let mut combined: SmallVec<[TermId; 4]> = SmallVec::new();
                        combined.push(ae);
                        for ie in inner_errs {
                            if !combined.contains(&ie) {
                                combined.push(ie);
                            }
                        }
                        return pool.intern_term(
                            tid,
                            &TermKey::ErrorResult {
                                errors: &combined,
                                result: inner_res,
                            },
                        );
                    }
                    return pool.intern_term(
                        tid,
                        &TermKey::ErrorResult {
                            errors: &[ae],
                            result: norm_res,
                        },
                    );
                }
            }
        }
        // Only strip explicit `AllocErr` when the shape carries an explicit `alloc_err_ty` policy
        // (functions using `DecideAllocErr(alloc)` have already normalized `DefaultAllocator` to
        // `![] T` during elaboration; functions explicitly declaring `-> !AllocErr T` like
        // `Vec.with_capacity` or `SoaVec.push_raw` MUST keep their `!AllocErr T` ABI!).
        if !self.shape.eliminates_alloc_err {
            return term;
        }
        let Some(ae) = self.shape.alloc_err_ty else {
            return term;
        };

        let is_alloc_err =
            |e: TermId| -> bool { e == ae || pool.stable_hash(e) == pool.stable_hash(ae) };

        match pool.view(term) {
            TermData::ErrorResult { errors, result } => {
                let remaining: SmallVec<[TermId; 4]> =
                    errors.into_iter().filter(|&e| !is_alloc_err(e)).collect();
                if remaining.is_empty() {
                    // `![] T` collapses strictly to `T`!
                    result
                } else {
                    pool.intern_term(
                        tid,
                        &TermKey::ErrorResult {
                            errors: &remaining,
                            result,
                        },
                    )
                }
            }
            TermData::Tuple(items)
                if !items.is_empty() && items.iter().all(|&e| is_alloc_err(e)) =>
            {
                TermId::EMPTY_ROW
            }
            _ if is_alloc_err(term) => TermId::EMPTY_ROW,
            _ => term,
        }
    }

    // ── Dependency Registration Helpers ──────────────────────────────────────

    fn register_callee(&mut self, callee: MonoKey) -> u32 {
        let pool = &self.fcu.pool;
        let args_hashes: SmallVec<[u64; 4]> = pool
            .term_slice(callee.type_args)
            .iter()
            .map(|&t| pool.stable_hash(t))
            .collect();
        for (i, existing) in self.unit.callees.iter().enumerate() {
            if existing.decl == callee.decl && existing.env_shape == callee.env_shape {
                let ex_hashes: SmallVec<[u64; 4]> = pool
                    .term_slice(existing.type_args)
                    .iter()
                    .map(|&t| pool.stable_hash(t))
                    .collect();
                if ex_hashes == args_hashes {
                    return i as u32;
                }
            }
        }
        let idx = self.unit.callees.len() as u32;
        self.unit.callees.push(callee);
        idx
    }

    fn register_drop_glue(&mut self, root: DropGlueRoot) -> u32 {
        if let Some(i) = self.unit.drop_glues.iter().position(|&old| old == root) {
            return i as u32;
        }
        // Dropping a concrete type distinguishes physical codegen if destructors differ!
        self.dispatch_hasher.update(b"DROP");
        crate::mono::hash_term_canonical(self.fcu, root.ty, &mut self.dispatch_hasher);
        let idx = self.unit.drop_glues.len() as u32;
        self.unit.drop_glues.push(root);
        idx
    }

    fn register_vtable(&mut self, vt: DynVtableKey) -> u32 {
        let pool = &self.fcu.pool;
        let subj_h = pool.stable_hash(vt.subject_ty);
        let arg_hashes: SmallVec<[u64; 4]> = pool
            .term_slice(vt.interface_args)
            .iter()
            .map(|&a| pool.stable_hash(a))
            .collect();
        for (i, existing) in self.unit.vtables.iter().enumerate() {
            if existing.interface == vt.interface
                && existing.env_shape == vt.env_shape
                && existing.owns_payload == vt.owns_payload
                && pool.stable_hash(existing.subject_ty) == subj_h
            {
                let existing_args = pool.term_slice(existing.interface_args);
                if existing_args.len() == arg_hashes.len()
                    && existing_args
                        .iter()
                        .zip(arg_hashes.iter())
                        .all(|(&ea, &ah)| pool.stable_hash(ea) == ah)
                {
                    return i as u32;
                }
            }
        }
        self.dispatch_hasher.update(b"VTABLE");
        crate::mono::hash_decl_canonical(self.fcu, vt.interface, &mut self.dispatch_hasher);
        for arg in pool.term_slice(vt.interface_args) {
            crate::mono::hash_term_canonical(self.fcu, arg, &mut self.dispatch_hasher);
        }
        crate::mono::hash_term_canonical(self.fcu, vt.subject_ty, &mut self.dispatch_hasher);
        self.dispatch_hasher.update(&[u8::from(vt.owns_payload)]);
        let idx = self.unit.vtables.len() as u32;
        self.unit.vtables.push(vt);
        idx
    }

    fn register_nominal(&mut self, nom: TermId) {
        let h = self.fcu.pool.stable_hash(nom);
        if !self
            .unit
            .nominals
            .iter()
            .any(|&n| self.fcu.pool.stable_hash(n) == h)
        {
            self.unit.nominals.push(nom);
        }
    }

    fn register_static(&mut self, decl: DeclId) {
        if !self.unit.statics.contains(&decl) {
            self.unit.statics.push(decl);
        }
    }

    fn get_or_alloc_drop_flag(&mut self, local: LocalIdx, field_index: Option<u32>) -> LocalIdx {
        let key = (local.0, field_index);
        if let Some(&flag_loc) = self.drop_flags.get(&key) {
            return flag_loc;
        }
        let is_param = self.unit.params.iter().any(|p| p.local == local);
        let idx = LocalIdx(self.unit.locals.len() as u32);
        self.unit.locals.push(IirLocalMeta {
            ty: TypeRef::from_closed(TermId::BOOL),
            name: fcu::OptSymId::NONE,
            flags: LocalFlags::MUTABLE,
            scope_depth: if is_param { u16::MAX } else { 0 },
        });
        self.drop_flags.insert(key, idx);
        idx
    }

    fn guard_drop(&mut self, flag_loc: LocalIdx, drop_id: IirId, span: SourceRange) -> IirId {
        let cond = self.unit.push_inst(
            IirOp::Local,
            flag_loc.0 as u64,
            TypeRef::from_closed(TermId::BOOL),
            span,
        );
        let nop = self
            .unit
            .push_inst(IirOp::Unit, 0, TypeRef::from_closed(TermId::VOID), span);
        let if_extra = self.unit.extra.len() as u32;
        self.unit.extra.extend_from_slice(&[drop_id.0, nop.0]);
        let if_id = self.unit.push_inst(
            IirOp::If,
            pack2(cond.0, if_extra),
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        if_id
    }

    fn lower_cleanup_site_inst(
        &mut self,
        site: SummaryCleanupSite,
        span: SourceRange,
    ) -> (IirId, OptTermId, Option<u32>) {
        if site.guard_root {
            let flag = self.drop_flags[&(site.local.0, None)];
            let (drop, ty, glue) = self.lower_cleanup_site_inst(
                SummaryCleanupSite {
                    guard_root: false,
                    ..site
                },
                span,
            );
            return (self.guard_drop(flag, drop, span), ty, glue);
        }
        match site.action {
            CleanupActionKind::RestoreStackPool => {
                let prev = self.unit.push_inst(
                    IirOp::Local,
                    site.local.0 as u64,
                    TypeRef::from_closed(TermId::TY_PTR_U8),
                    span,
                );
                let sym = self.fcu.pool.intern_sym(self.tid, "stack_pool_exit");
                let extra = self.unit.extra.len() as u32;
                self.unit
                    .extra
                    .extend_from_slice(&[0x4249_4C54, sym.0, TermId::VOID.0, 1, prev.0]);
                let restore = self.unit.push_inst(
                    IirOp::Intrinsic,
                    pack_flags24(0, 0, extra),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                );
                (restore, OptTermId::NONE, None)
            }
            CleanupActionKind::DropTraitObject => {
                let iface = DeclId(site.payload);
                let drop_id = self.unit.push_inst(
                    IirOp::DropTraitObject,
                    pack2(site.local.0, iface.0),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                );
                (drop_id, OptTermId::NONE, None)
            }
            CleanupActionKind::SetDropFlag => {
                let flag_loc = self.get_or_alloc_drop_flag(site.local, site.field_index);
                let lit_true = self.unit.push_inst(
                    IirOp::LitBool,
                    1,
                    TypeRef::from_closed(TermId::BOOL),
                    span,
                );
                let set_id = self.unit.push_inst(
                    IirOp::AssignLocal,
                    pack2(flag_loc.0, lit_true.0),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                );
                (set_id, OptTermId::NONE, None)
            }
            CleanupActionKind::ClearDropFlag => {
                let flag_loc = self.get_or_alloc_drop_flag(site.local, site.field_index);
                let lit_false = self.unit.push_inst(
                    IirOp::LitBool,
                    0,
                    TypeRef::from_closed(TermId::BOOL),
                    span,
                );
                let clr_id = self.unit.push_inst(
                    IirOp::AssignLocal,
                    pack2(flag_loc.0, lit_false.0),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                );
                (clr_id, OptTermId::NONE, None)
            }
            CleanupActionKind::ConditionalDrop => {
                let drop_ty = self.subst_term_concrete(TermId(site.payload));
                if self.is_comptime_erased_type(drop_ty) {
                    let nop = self.unit.push_inst(
                        IirOp::Unit,
                        0,
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    return (nop, OptTermId::NONE, None);
                }
                let local_tr = self
                    .unit
                    .locals
                    .get(site.local.index())
                    .map_or(TypeRef::from_closed(drop_ty), |l| l.ty);
                let (drop_id, glue_idx) = if let Some(field_idx) = site.field_index {
                    // Issue 0026 (D26-A) & Issue 0144: per-field conditional drop (`DropCallPtr`
                    // on field guarded by per-field dynamic drop flag), compacting the projected
                    // field's runtime holes against `local_tr.env`.
                    let raw_field_ty = crate::llvm_emit::project_field_term_fcu(
                        self.fcu,
                        local_tr.core,
                        field_idx,
                    )
                    .unwrap_or(drop_ty);
                    let field_tr = self.compact_projected_type_ref(raw_field_ty, local_tr.env);
                    let eff_drop_ty = field_tr.core;
                    let drop_env_shape =
                        if max_runtime_hole_index(&self.fcu.pool, eff_drop_ty, 0).is_some() {
                            self.infer_env_shape_for_type(field_tr)
                        } else {
                            RuntimeEnvShapeId::EMPTY
                        };
                    let glue_idx =
                        self.register_drop_glue(DropGlueRoot::new(eff_drop_ty, drop_env_shape));
                    let local_ptr_ty = self
                        .fcu
                        .pool
                        .intern_term(self.tid, &TermKey::Pointer(local_tr.core));
                    let field_ptr_ty = self
                        .fcu
                        .pool
                        .intern_term(self.tid, &TermKey::Pointer(eff_drop_ty));
                    let loc_val =
                        self.unit
                            .push_inst(IirOp::Local, site.local.0 as u64, local_tr, span);
                    let loc_addr = self.unit.push_inst(
                        IirOp::AddressOf,
                        loc_val.0 as u64,
                        TypeRef::new(local_ptr_ty, local_tr.env),
                        span,
                    );
                    let field_ptr_env =
                        if max_runtime_hole_index(&self.fcu.pool, field_ptr_ty, 0).is_some() {
                            field_tr.env
                        } else {
                            RuntimeEnvId::EMPTY
                        };
                    let fptr = self.unit.push_inst(
                        IirOp::PtrAnonField,
                        pack2(loc_addr.0, field_idx),
                        TypeRef::new(field_ptr_ty, field_ptr_env),
                        span,
                    );
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .extend_from_slice(&[fptr.0, eff_drop_ty.0, glue_idx]);
                    let drop_id = self.unit.push_inst(
                        IirOp::DropCallPtr,
                        pack_sub(site.action as u8, extra_idx),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    (drop_id, Some(glue_idx))
                } else if let Some(iface) = crate::unit::trait_object_interface(self.fcu, drop_ty) {
                    let drop_id = self.unit.push_inst(
                        IirOp::DropTraitObject,
                        pack2(site.local.0, iface.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    (drop_id, None)
                } else {
                    let drop_env_shape = self.infer_env_shape_for_type(local_tr);
                    let glue_idx =
                        self.register_drop_glue(DropGlueRoot::new(drop_ty, drop_env_shape));
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .extend_from_slice(&[site.local.0, drop_ty.0, glue_idx]);
                    let drop_id = self.unit.push_inst(
                        IirOp::DropCall,
                        pack_sub(site.action as u8, extra_idx),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    (drop_id, Some(glue_idx))
                };
                let ret_drop_ty = if glue_idx.is_some() {
                    OptTermId::some(drop_ty)
                } else {
                    OptTermId::NONE
                };
                if let Some(&flag_loc) = self.drop_flags.get(&(site.local.0, site.field_index)) {
                    (
                        self.guard_drop(flag_loc, drop_id, span),
                        ret_drop_ty,
                        glue_idx,
                    )
                } else {
                    (drop_id, ret_drop_ty, glue_idx)
                }
            }
            CleanupActionKind::ConsumeClosureEnv => {
                let nop =
                    self.unit
                        .push_inst(IirOp::Unit, 0, TypeRef::from_closed(TermId::VOID), span);
                (nop, OptTermId::NONE, None)
            }
            CleanupActionKind::InvokeDrop
            | CleanupActionKind::DropPartialField
            | CleanupActionKind::ScopeExitDrop
            | CleanupActionKind::DropOnRoot
            | CleanupActionKind::Release
            | CleanupActionKind::SwitchVariant => {
                let drop_ty = self.subst_term_concrete(TermId(site.payload));
                if self.is_comptime_erased_type(drop_ty) {
                    let nop = self.unit.push_inst(
                        IirOp::Unit,
                        0,
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    return (nop, OptTermId::NONE, None);
                }
                let local_tr = self
                    .unit
                    .locals
                    .get(site.local.index())
                    .map_or(TypeRef::from_closed(drop_ty), |l| l.ty);
                if site.action == CleanupActionKind::DropPartialField
                    && site.field_index.is_none()
                    && let Some(drop_call) =
                        self.emit_direct_user_drop_call(site.local, local_tr, span)
                {
                    return (drop_call, OptTermId::NONE, None);
                }
                if site.action == CleanupActionKind::DropPartialField
                    && let Some(field_idx) = site.field_index
                {
                    let raw_field_ty = crate::llvm_emit::project_field_term_fcu(
                        self.fcu,
                        local_tr.core,
                        field_idx,
                    )
                    .unwrap_or(drop_ty);
                    let field_tr = self.compact_projected_type_ref(raw_field_ty, local_tr.env);
                    let eff_drop_ty = field_tr.core;
                    let drop_env_shape =
                        if max_runtime_hole_index(&self.fcu.pool, eff_drop_ty, 0).is_some() {
                            self.infer_env_shape_for_type(field_tr)
                        } else {
                            RuntimeEnvShapeId::EMPTY
                        };
                    let glue_idx =
                        self.register_drop_glue(DropGlueRoot::new(eff_drop_ty, drop_env_shape));
                    let local_ptr_ty = self
                        .fcu
                        .pool
                        .intern_term(self.tid, &TermKey::Pointer(local_tr.core));
                    let field_ptr_ty = self
                        .fcu
                        .pool
                        .intern_term(self.tid, &TermKey::Pointer(eff_drop_ty));
                    let loc_val =
                        self.unit
                            .push_inst(IirOp::Local, site.local.0 as u64, local_tr, span);
                    let loc_addr = self.unit.push_inst(
                        IirOp::AddressOf,
                        loc_val.0 as u64,
                        TypeRef::new(local_ptr_ty, local_tr.env),
                        span,
                    );
                    let field_ptr_env =
                        if max_runtime_hole_index(&self.fcu.pool, field_ptr_ty, 0).is_some() {
                            field_tr.env
                        } else {
                            RuntimeEnvId::EMPTY
                        };
                    let fptr = self.unit.push_inst(
                        IirOp::PtrAnonField,
                        pack2(loc_addr.0, field_idx),
                        TypeRef::new(field_ptr_ty, field_ptr_env),
                        span,
                    );
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .extend_from_slice(&[fptr.0, eff_drop_ty.0, glue_idx]);
                    let drop_id = self.unit.push_inst(
                        IirOp::DropCallPtr,
                        pack_sub(site.action as u8, extra_idx),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    return (drop_id, OptTermId::some(eff_drop_ty), Some(glue_idx));
                }
                if let Some(iface) = crate::unit::trait_object_interface(self.fcu, drop_ty) {
                    let drop_id = self.unit.push_inst(
                        IirOp::DropTraitObject,
                        pack2(site.local.0, iface.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    return (drop_id, OptTermId::NONE, None);
                }
                let drop_env_shape = self.infer_env_shape_for_type(local_tr);
                let glue_idx = self.register_drop_glue(DropGlueRoot::new(drop_ty, drop_env_shape));
                let extra_idx = self.unit.extra.len() as u32;
                self.unit
                    .extra
                    .extend_from_slice(&[site.local.0, drop_ty.0, glue_idx]);
                let drop_id = self.unit.push_inst(
                    IirOp::DropCall,
                    pack_sub(site.action as u8, extra_idx),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                );
                (drop_id, OptTermId::some(drop_ty), Some(glue_idx))
            }
        }
    }

    fn lower_nested_partial_field_drop_inst(
        &mut self,
        site: SummaryCleanupSite,
        place_fields: &[u32],
        span: SourceRange,
    ) -> (IirId, OptTermId, Option<u32>) {
        let drop_ty = self.subst_term_concrete(TermId(site.payload));
        if self.is_comptime_erased_type(drop_ty) {
            let nop = self
                .unit
                .push_inst(IirOp::Unit, 0, TypeRef::from_closed(TermId::VOID), span);
            return (nop, OptTermId::NONE, None);
        }
        let local_tr = self
            .unit
            .locals
            .get(site.local.index())
            .map_or(TypeRef::from_closed(drop_ty), |l| l.ty);
        let mut cur_tr = local_tr;
        let local_ptr_ty = self
            .fcu
            .pool
            .intern_term(self.tid, &TermKey::Pointer(cur_tr.core));
        let loc_val = self
            .unit
            .push_inst(IirOp::Local, site.local.0 as u64, local_tr, span);
        let mut cur_ptr = self.unit.push_inst(
            IirOp::AddressOf,
            loc_val.0 as u64,
            TypeRef::new(local_ptr_ty, local_tr.env),
            span,
        );
        for (step_idx, &fidx) in place_fields.iter().enumerate() {
            let raw_next = self
                .project_concrete_field_ty(cur_tr.core, fidx)
                .or_else(|| crate::llvm_emit::project_field_term_fcu(self.fcu, cur_tr.core, fidx))
                .unwrap_or(drop_ty);
            let next_tr = if step_idx + 1 == place_fields.len() {
                self.compact_projected_type_ref(raw_next, cur_tr.env)
            } else {
                self.compact_projected_type_ref(raw_next, cur_tr.env)
            };
            let next_ptr_ty = self
                .fcu
                .pool
                .intern_term(self.tid, &TermKey::Pointer(next_tr.core));
            let next_ptr_env = if max_runtime_hole_index(&self.fcu.pool, next_ptr_ty, 0).is_some() {
                next_tr.env
            } else {
                RuntimeEnvId::EMPTY
            };
            cur_ptr = self.unit.push_inst(
                IirOp::PtrAnonField,
                pack2(cur_ptr.0, fidx),
                TypeRef::new(next_ptr_ty, next_ptr_env),
                span,
            );
            cur_tr = next_tr;
        }
        let eff_drop_ty = cur_tr.core;
        let drop_env_shape = if max_runtime_hole_index(&self.fcu.pool, eff_drop_ty, 0).is_some() {
            self.infer_env_shape_for_type(cur_tr)
        } else {
            RuntimeEnvShapeId::EMPTY
        };
        let glue_idx = self.register_drop_glue(DropGlueRoot::new(eff_drop_ty, drop_env_shape));
        let extra_idx = self.unit.extra.len() as u32;
        self.unit
            .extra
            .extend_from_slice(&[cur_ptr.0, eff_drop_ty.0, glue_idx]);
        let drop_id = self.unit.push_inst(
            IirOp::DropCallPtr,
            pack_sub(site.action as u8, extra_idx),
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        (drop_id, OptTermId::some(eff_drop_ty), Some(glue_idx))
    }

    fn project_concrete_field_ty(&self, cur_term: TermId, fidx: u32) -> Option<TermId> {
        let idx = fidx as usize;
        match self.fcu.pool.view(cur_term) {
            TermData::Nominal { decl, args } => {
                let hdr = self.fcu.decls.nominals.get(decl.0)?;
                let fw = self.fcu.pool.extra_slice(hdr.fields);
                let raw_ft = TermId(*fw.get(idx * 2 + 1)?);
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                if arg_vec.is_empty() {
                    Some(raw_ft)
                } else {
                    Some(semantic_pool::subst_term(
                        &self.fcu.pool,
                        self.tid,
                        raw_ft,
                        0,
                        &arg_vec,
                    ))
                }
            }
            TermData::Tuple(elems) => elems.get(idx).copied(),
            TermData::Record(fields) => fields.get(idx).map(|&(_, ft)| ft),
            _ => None,
        }
    }

    fn sort_cleanup_sites_lifo(sites: &mut [SummaryCleanupSite]) {
        // `fcu_verify::SummaryDraft::canonicalize` sorts `cleanup_sites` by ascending
        // `(expr_id, action, local)` for hash stability. Use a strict weak ordering:
        // phase 0: `ClearDropFlag` (clear flags before any drop on the same expr),
        // phase 1: LIFO locals, parent destructor before fields in reverse order,
        // phase 2: `SetDropFlag` and remaining non-drop actions.
        let phase = |k: CleanupActionKind| -> u8 {
            match k {
                CleanupActionKind::ClearDropFlag => 0,
                CleanupActionKind::InvokeDrop
                | CleanupActionKind::ConditionalDrop
                | CleanupActionKind::DropPartialField
                | CleanupActionKind::ScopeExitDrop
                | CleanupActionKind::RestoreStackPool
                | CleanupActionKind::DropOnRoot
                | CleanupActionKind::Release
                | CleanupActionKind::DropTraitObject
                | CleanupActionKind::SwitchVariant => 1,
                CleanupActionKind::SetDropFlag | CleanupActionKind::ConsumeClosureEnv => 2,
            }
        };
        sites.sort_by(|a, b| {
            let pa = phase(a.action);
            let pb = phase(b.action);
            pa.cmp(&pb).then_with(|| {
                if pa == 1 {
                    b.local
                        .0
                        .cmp(&a.local.0)
                        .then_with(|| a.field_index.is_some().cmp(&b.field_index.is_some()))
                        .then_with(|| b.field_index.cmp(&a.field_index))
                        .then_with(|| (a.action as u8).cmp(&(b.action as u8)))
                } else {
                    a.local
                        .0
                        .cmp(&b.local.0)
                        .then_with(|| a.field_index.cmp(&b.field_index))
                        .then_with(|| (a.action as u8).cmp(&(b.action as u8)))
                }
            })
        });
    }

    fn alloc_temp_local(&mut self, ty: TypeRef) -> LocalIdx {
        let idx = LocalIdx(self.unit.locals.len() as u32);
        self.unit.locals.push(IirLocalMeta {
            ty,
            name: fcu::OptSymId::NONE,
            flags: body_ir::LocalFlags::empty(),
            scope_depth: 0,
        });
        idx
    }

    fn ensure_temp_drop_glue(&mut self, ty: TypeRef) {
        if self.is_comptime_erased_type(ty.core)
            || !self.term_needs_drop_lower(ty.core)
            || crate::unit::trait_object_interface(self.fcu, ty.core).is_some()
        {
            return;
        }
        let drop_env_shape = if max_runtime_hole_index(&self.fcu.pool, ty.core, 0).is_some() {
            self.infer_env_shape_for_type(ty)
        } else {
            RuntimeEnvShapeId::EMPTY
        };
        let _ = self.register_drop_glue(DropGlueRoot::new(ty.core, drop_env_shape));
    }

    fn alloc_osdc_hoisted_temp(&mut self, ty: TypeRef) -> LocalIdx {
        self.ensure_temp_drop_glue(ty);
        let idx = LocalIdx(self.unit.locals.len() as u32);
        self.unit.locals.push(IirLocalMeta {
            ty,
            name: fcu::OptSymId::NONE,
            flags: body_ir::LocalFlags::empty(),
            scope_depth: crate::unit::OSDC_HOISTED_TEMP_DEPTH,
        });
        idx
    }

    fn iir_inst_may_suspend(&self, root: IirId) -> bool {
        let mut stack = vec![root];
        let mut visited: FxHashSet<IirId> = FxHashSet::default();
        while let Some(id) = stack.pop() {
            if id.is_none() || !visited.insert(id) {
                continue;
            }
            let Some(view) = self.unit.inst_view(id) else {
                continue;
            };
            stack.extend(view.bit_selection_operands());
            match view {
                IirInstView::EffectRequest { .. }
                | IirInstView::EffectRun { .. }
                | IirInstView::EffectResume(_)
                | IirInstView::EffectHandle { .. }
                | IirInstView::CallDirect { .. }
                | IirInstView::CallIndirect { .. }
                | IirInstView::DynCall { .. }
                | IirInstView::DropCall { .. }
                | IirInstView::DropCallPtr { .. }
                | IirInstView::DropTraitObject { .. } => return true,
                IirInstView::Block { stmts, result } => {
                    stack.extend(stmts);
                    stack.push(result);
                }
                IirInstView::CleanupScope { body, drops, .. } => {
                    stack.push(body);
                    stack.extend(drops);
                }
                IirInstView::If {
                    cond,
                    then_br,
                    else_br,
                } => {
                    stack.push(cond);
                    stack.push(then_br);
                    stack.push(else_br);
                }
                IirInstView::Match { value, arms, .. }
                | IirInstView::ErrorElim { value, arms, .. } => {
                    stack.push(value);
                    for a in arms {
                        stack.push(a.guard);
                        stack.push(a.body);
                    }
                }
                IirInstView::LetPattern {
                    value,
                    guard,
                    otherwise,
                    ..
                } => {
                    stack.push(value);
                    stack.push(guard);
                    stack.push(otherwise);
                }
                IirInstView::Let { value, .. }
                | IirInstView::AssignLocal { value, .. }
                | IirInstView::AssignPlace { value, .. }
                | IirInstView::Discard(value)
                | IirInstView::UnsafeScope(value)
                | IirInstView::Return(value)
                | IirInstView::Loop { body: value, .. }
                | IirInstView::IntNeg(value)
                | IirInstView::FloatNeg(value)
                | IirInstView::Not(value)
                | IirInstView::UnaryConv { operand: value, .. }
                | IirInstView::AddressOf(value)
                | IirInstView::ReadPtr(value)
                | IirInstView::Field { value, .. }
                | IirInstView::AnonField { value, .. }
                | IirInstView::PtrField { pointer: value, .. }
                | IirInstView::PtrAnonField { pointer: value, .. }
                | IirInstView::EnumVariantIndex { pointer: value }
                | IirInstView::OptionalPresent(value)
                | IirInstView::ErrorWrap { value, .. }
                | IirInstView::EffectComputation { body: value, .. }
                | IirInstView::BitSlice { value, .. }
                | IirInstView::BitAssign { value, .. }
                | IirInstView::BitUpdate { value, .. }
                | IirInstView::ConstAddr { value, .. }
                | IirInstView::RuntimeCheck { condition: value } => stack.push(value),
                IirInstView::DynCast {
                    value, env_args, ..
                } => {
                    stack.push(value);
                    stack.extend(env_args);
                }
                IirInstView::BitWindow { value, start, end } => {
                    stack.push(value);
                    stack.push(start);
                    stack.push(end);
                }
                IirInstView::WritePtr { pointer, value }
                | IirInstView::PtrElem {
                    pointer,
                    index: value,
                }
                | IirInstView::BitWritePtr { pointer, value, .. }
                | IirInstView::IntBinary {
                    left: pointer,
                    right: value,
                    ..
                }
                | IirInstView::FloatBinary {
                    left: pointer,
                    right: value,
                    ..
                }
                | IirInstView::ScalarCmp {
                    left: pointer,
                    right: value,
                    ..
                }
                | IirInstView::BitEq(pointer, value)
                | IirInstView::And(pointer, value)
                | IirInstView::Or(pointer, value)
                | IirInstView::BitIndex(pointer, value)
                | IirInstView::BitConcat(pointer, value) => {
                    stack.push(pointer);
                    stack.push(value);
                }
                IirInstView::Tuple(items)
                | IirInstView::Array(items)
                | IirInstView::AnonRecord(items)
                | IirInstView::Record { fields: items, .. }
                | IirInstView::Variant { fields: items, .. }
                | IirInstView::Intrinsic { inputs: items, .. } => {
                    stack.extend(items);
                }
                IirInstView::Closure { captures, .. } => {
                    for c in captures {
                        stack.push(c.initializer);
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Issue 0181: Whenever an earlier operand `operands[i]` produces a `Drop` value AND a later
    /// sibling operand `operands[j]` (`j > i`) may suspend/abort via a capturing effect, hoist
    /// `operands[0..=last_susp]` into temp locals in strict left-to-right evaluation order, marking
    /// each earlier `Drop` temp `osdc_hoisted = true` so OSDCU drops it if any later sibling aborts.
    fn hoist_drop_operands_before_suspend(
        &mut self,
        operands: &mut [IirId],
        span: SourceRange,
    ) -> SmallVec<[IirId; 4]> {
        if operands.len() < 2 {
            return SmallVec::new();
        }
        let Some(last_susp) = (1..operands.len())
            .rev()
            .find(|&idx| self.iir_inst_may_suspend(operands[idx]))
        else {
            return SmallVec::new();
        };
        let has_earlier_drop = (0..last_susp).any(|i| {
            let op_ty = self.unit.tys[operands[i].index()];
            !self.is_comptime_erased_type(op_ty.core) && self.term_needs_drop_lower(op_ty.core)
        });
        if !has_earlier_drop {
            return SmallVec::new();
        }
        let mut stmts: SmallVec<[IirId; 4]> = SmallVec::with_capacity(last_susp + 1);
        for i in 0..=last_susp {
            let op = operands[i];
            let op_ty = self.unit.tys[op.index()];
            let is_hoisted_drop = i < last_susp
                && !self.is_comptime_erased_type(op_ty.core)
                && self.term_needs_drop_lower(op_ty.core);
            let tmp = if is_hoisted_drop {
                self.alloc_osdc_hoisted_temp(op_ty)
            } else {
                self.alloc_temp_local(op_ty)
            };
            let let_id = self.unit.push_inst(
                IirOp::Let,
                pack2(tmp.0, op.0),
                TypeRef::from_closed(TermId::VOID),
                span,
            );
            stmts.push(let_id);
            operands[i] = self.unit.push_inst(IirOp::Local, tmp.0 as u64, op_ty, span);
        }
        stmts
    }

    fn wrap_with_hoisted_stmts(
        &mut self,
        stmts: SmallVec<[IirId; 4]>,
        result: IirId,
        ty: TypeRef,
        span: SourceRange,
    ) -> IirId {
        if stmts.is_empty() {
            return result;
        }
        let extra_idx = self.unit.extra.len() as u32;
        self.unit.extra.push(stmts.len() as u32);
        for s in stmts {
            self.unit.extra.push(s.0);
        }
        self.unit
            .push_inst(IirOp::Block, pack2(result.0, extra_idx), ty, span)
    }

    fn emit_temp_local_drop(&mut self, local: LocalIdx, ty: TypeRef, span: SourceRange) -> IirId {
        if let Some(iface) = crate::unit::trait_object_interface(self.fcu, ty.core) {
            return self.unit.push_inst(
                IirOp::DropTraitObject,
                pack2(local.0, iface.0),
                TypeRef::from_closed(TermId::VOID),
                span,
            );
        }
        let drop_env_shape = if max_runtime_hole_index(&self.fcu.pool, ty.core, 0).is_some() {
            self.infer_env_shape_for_type(ty)
        } else {
            RuntimeEnvShapeId::EMPTY
        };
        let glue_idx = self.register_drop_glue(DropGlueRoot::new(ty.core, drop_env_shape));
        let extra_idx = self.unit.extra.len() as u32;
        self.unit
            .extra
            .extend_from_slice(&[local.0, ty.core.0, glue_idx]);
        self.unit.push_inst(
            IirOp::DropCall,
            pack_sub(CleanupActionKind::ScopeExitDrop as u8, extra_idx),
            TypeRef::from_closed(TermId::VOID),
            span,
        )
    }

    fn is_borrowed_place_expr(&self, mut expr: ExprId) -> bool {
        for _ in 0..32 {
            match self.body.expr_view(expr) {
                ExprView::Local(_) | ExprView::ReadPtr(_) => return true,
                ExprView::Field { value, .. }
                | ExprView::AnonField { value, .. }
                | ExprView::NamedField { value, .. } => {
                    expr = value;
                }
                _ => return false,
            }
        }
        false
    }

    /// Lower a (possibly nested) value-projection chain (`Field` / `AnonField` / `NamedField`).
    /// When the chain is rooted at a temporary rvalue needing `Drop` (Issue 0045 Defect A),
    /// bind the temporary into a synthetic local, project the leaf, and wrap the projection in
    /// `CleanupScope` so the temporary (or its unmoved sibling fields) is deterministically
    /// dropped after extracting the projected field.
    fn lower_field_projection_chain(
        &mut self,
        expr: ExprId,
        leaf_ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        enum ProjStep {
            Field(fcu::OptDeclId, u32, TypeRef),
            AnonField(u32, TypeRef),
            NamedField(fcu::SymId, TypeRef),
        }

        let mut steps: SmallVec<[ProjStep; 4]> = SmallVec::new();
        let mut cur_expr = expr;
        for _ in 0..32 {
            let step_ty = if cur_expr == expr {
                leaf_ty
            } else {
                self.subst_type_ref_concrete(self.body.ty(cur_expr))
            };
            match self.body.expr_view(cur_expr) {
                ExprView::Field {
                    value,
                    declaration,
                    index,
                } => {
                    steps.push(ProjStep::Field(declaration, index, step_ty));
                    cur_expr = value;
                }
                ExprView::AnonField { value, index, .. } => {
                    steps.push(ProjStep::AnonField(index, step_ty));
                    cur_expr = value;
                }
                ExprView::NamedField { value, name } => {
                    let val_core = self.subst_type_ref_concrete(self.body.ty(value)).core;
                    if matches!(self.fcu.pool.view(val_core), TermData::Pointer(_)) {
                        break;
                    }
                    steps.push(ProjStep::NamedField(name, step_ty));
                    cur_expr = value;
                }
                _ => break,
            }
        }
        steps.reverse();

        let root_iir = self.lower_expr(cur_expr)?;
        let root_v_ty = self.unit.tys[root_iir.index()];
        let root_needs_temp_drop = !matches!(self.body.expr_view(cur_expr), ExprView::Local(_))
            && !matches!(self.fcu.pool.view(root_v_ty.core), TermData::Pointer(_))
            && !self.is_comptime_erased_type(root_v_ty.core)
            && self.term_needs_drop_lower(root_v_ty.core);

        let emit_steps = |this: &mut Self, mut base: IirId| -> (IirId, Option<u32>) {
            let mut first_field_idx = None;
            for (si, step) in steps.iter().enumerate() {
                let base_tr = this.unit.tys[base.index()];
                match *step {
                    ProjStep::Field(decl, index, mut step_ty) => {
                        if si == 0 {
                            first_field_idx = Some(index);
                        }
                        if step_ty.env.is_empty()
                            && !base_tr.env.is_empty()
                            && this.term_has_runtime_hole(step_ty.core, 0)
                        {
                            let raw_ft = crate::llvm_emit::project_field_term_fcu(
                                this.fcu,
                                base_tr.core,
                                index,
                            )
                            .unwrap_or(step_ty.core);
                            step_ty = this.compact_projected_type_ref(raw_ft, base_tr.env);
                        }
                        let extra_idx = this.unit.extra.len() as u32;
                        this.unit.extra.extend_from_slice(&[decl.0, index]);
                        base = this.unit.push_inst(
                            IirOp::Field,
                            pack2(base.0, extra_idx),
                            step_ty,
                            span,
                        );
                    }
                    ProjStep::AnonField(index, mut step_ty) => {
                        if si == 0 {
                            first_field_idx = Some(index);
                        }
                        if step_ty.env.is_empty()
                            && !base_tr.env.is_empty()
                            && this.term_has_runtime_hole(step_ty.core, 0)
                        {
                            let raw_ft = crate::llvm_emit::project_field_term_fcu(
                                this.fcu,
                                base_tr.core,
                                index,
                            )
                            .unwrap_or(step_ty.core);
                            step_ty = this.compact_projected_type_ref(raw_ft, base_tr.env);
                        }
                        base = this.unit.push_inst(
                            IirOp::AnonField,
                            pack2(base.0, index),
                            step_ty,
                            span,
                        );
                    }
                    ProjStep::NamedField(name, mut step_ty) => {
                        let base_ty = base_tr.core;
                        if let Some((decl, fidx)) = this.find_named_field_index(base_ty, name) {
                            if si == 0 {
                                first_field_idx = Some(fidx);
                            }
                            if step_ty.env.is_empty()
                                && !base_tr.env.is_empty()
                                && this.term_has_runtime_hole(step_ty.core, 0)
                            {
                                let raw_ft = crate::llvm_emit::project_field_term_fcu(
                                    this.fcu, base_ty, fidx,
                                )
                                .unwrap_or(step_ty.core);
                                step_ty = this.compact_projected_type_ref(raw_ft, base_tr.env);
                            }
                            let extra_idx = this.unit.extra.len() as u32;
                            this.unit.extra.extend_from_slice(&[decl.0, fidx]);
                            base = this.unit.push_inst(
                                IirOp::Field,
                                pack2(base.0, extra_idx),
                                step_ty,
                                span,
                            );
                        } else {
                            if step_ty.env.is_empty()
                                && !base_tr.env.is_empty()
                                && this.term_has_runtime_hole(step_ty.core, 0)
                            {
                                step_ty.env = base_tr.env;
                            }
                            base = this.unit.push_inst(IirOp::Unit, 0, step_ty, span);
                        }
                    }
                }
            }
            (base, first_field_idx)
        };

        if !root_needs_temp_drop {
            let (proj, _) = emit_steps(self, root_iir);
            return Ok(proj);
        }

        let tmp = self.alloc_temp_local(root_v_ty);
        let let_id = self.unit.push_inst(
            IirOp::Let,
            pack2(tmp.0, root_iir.0),
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        let loc_ref = self
            .unit
            .push_inst(IirOp::Local, tmp.0 as u64, root_v_ty, span);
        let (proj_id, first_field_idx) = emit_steps(self, loc_ref);

        let mut drops: SmallVec<[IirId; 4]> = SmallVec::new();
        if !self.term_needs_drop_lower(leaf_ty.core) {
            // Projected leaf does not transfer ownership of a droppable value: drop whole temp.
            drops.push(self.emit_temp_local_drop(tmp, root_v_ty, span));
        } else if let Some(moved_fi) = first_field_idx {
            // Issue 0097 (`docs/resource-management/drop-elaboration.md:30, 117-136`):
            // If the parent struct has a user `Drop.drop(*self)`, execute it FIRST (before
            // dropping unmoved sibling fields in reverse declaration order), without calling
            // the full recursive drop glue (which would double-drop `moved_fi`).
            if let Some(user_drop_call) = self.emit_direct_user_drop_call(tmp, root_v_ty, span) {
                drops.push(user_drop_call);
            }
            // Projected leaf moved out of field `moved_fi`: drop remaining droppable sibling fields
            // in LIFO reverse order without double-dropping `moved_fi`.
            let sibling_tys: SmallVec<[TermId; 8]> = match self.fcu.pool.view(root_v_ty.core) {
                TermData::Tuple(elems) => elems.into_iter().collect(),
                TermData::Record(fields) => fields.into_iter().map(|(_, ft)| ft).collect(),
                TermData::Nominal { decl, args } => {
                    let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                    let mut out = SmallVec::new();
                    if let Some(hdr) = self.fcu.decls.nominals.get(decl.0) {
                        for chunk in self.fcu.pool.extra_slice(hdr.fields).chunks_exact(2) {
                            let ft = if arg_vec.is_empty() {
                                TermId(chunk[1])
                            } else {
                                semantic_pool::subst_term(
                                    &self.fcu.pool,
                                    self.tid,
                                    TermId(chunk[1]),
                                    0,
                                    &arg_vec,
                                )
                            };
                            out.push(ft);
                        }
                    }
                    out
                }
                _ => SmallVec::new(),
            };
            let local_ptr_ty = self
                .fcu
                .pool
                .intern_term(self.tid, &TermKey::Pointer(root_v_ty.core));
            for (fi, ft) in sibling_tys.into_iter().enumerate().rev() {
                if fi as u32 == moved_fi || !self.term_needs_drop_lower(ft) {
                    continue;
                }
                let field_tr = self.compact_projected_type_ref(ft, root_v_ty.env);
                let eff_ft = field_tr.core;
                let drop_env_shape = if max_runtime_hole_index(&self.fcu.pool, eff_ft, 0).is_some()
                {
                    self.infer_env_shape_for_type(field_tr)
                } else {
                    RuntimeEnvShapeId::EMPTY
                };
                let glue_idx = self.register_drop_glue(DropGlueRoot::new(eff_ft, drop_env_shape));
                let field_ptr_ty = self
                    .fcu
                    .pool
                    .intern_term(self.tid, &TermKey::Pointer(eff_ft));
                let loc_val = self
                    .unit
                    .push_inst(IirOp::Local, tmp.0 as u64, root_v_ty, span);
                let loc_addr = self.unit.push_inst(
                    IirOp::AddressOf,
                    loc_val.0 as u64,
                    TypeRef::new(local_ptr_ty, root_v_ty.env),
                    span,
                );
                let field_ptr_env =
                    if max_runtime_hole_index(&self.fcu.pool, field_ptr_ty, 0).is_some() {
                        field_tr.env
                    } else {
                        RuntimeEnvId::EMPTY
                    };
                let fptr = self.unit.push_inst(
                    IirOp::PtrAnonField,
                    pack2(loc_addr.0, fi as u32),
                    TypeRef::new(field_ptr_ty, field_ptr_env),
                    span,
                );
                let extra_idx = self.unit.extra.len() as u32;
                self.unit
                    .extra
                    .extend_from_slice(&[fptr.0, eff_ft.0, glue_idx]);
                let drop_id = self.unit.push_inst(
                    IirOp::DropCallPtr,
                    pack_sub(CleanupActionKind::DropPartialField as u8, extra_idx),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                );
                drops.push(drop_id);
            }
        }

        let body_id = if drops.is_empty() {
            proj_id
        } else {
            let scope_extra = self.unit.extra.len() as u32;
            self.unit
                .extra
                .push((drops.len() as u32) | CLEANUP_SCOPE_SYNTHETIC_BIT);
            for d in drops {
                self.unit.extra.push(d.0);
            }
            self.unit.push_inst(
                IirOp::CleanupScope,
                pack2(proj_id.0, scope_extra),
                leaf_ty,
                span,
            )
        };
        let blk_extra = self.unit.extra.len() as u32;
        self.unit.extra.extend_from_slice(&[1, let_id.0]);
        Ok(self
            .unit
            .push_inst(IirOp::Block, pack2(body_id.0, blk_extra), leaf_ty, span))
    }

    /// Issue 0097: Emit a direct `CallDirect` to ONLY the user `Drop.drop(*self)` method for
    /// `local` (NOT the recursive field-dropping `DropGlue`), used for valid partial moves and
    /// struct destructuring so moved fields are never double-dropped while user `Drop` still runs.
    fn emit_direct_user_drop_call(
        &mut self,
        local: LocalIdx,
        local_tr: TypeRef,
        span: SourceRange,
    ) -> Option<IirId> {
        let drop_tr = self.fcu.protocols.drop_trait?;
        let impl_decl = self
            .fcu
            .find_matching_trait_impl(drop_tr, local_tr.core, &[], &[])?;
        let hdr = self.fcu.decls.impls.get(impl_decl.0)?;
        let method_words = self.fcu.pool.extra_slice(hdr.methods);
        let mut drop_method_decl = None;
        for &raw_m in method_words {
            let m = DeclId(raw_m);
            if let Some(mm) = self.fcu.decls.meta(m)
                && self.fcu.pool.sym_str(mm.name) == "drop"
            {
                drop_method_decl = Some(m);
                break;
            }
        }
        let dm = drop_method_decl?;
        let mut impl_args: SmallVec<[TermId; 4]> = SmallVec::new();
        match self.fcu.pool.view(hdr.subject) {
            TermData::Bound { .. } => {
                impl_args.push(local_tr.core);
            }
            TermData::Nominal { .. } => {
                if let TermData::Nominal { args, .. } = self.fcu.pool.view(local_tr.core) {
                    impl_args.extend(args.into_iter());
                }
            }
            _ => {}
        }
        let args_slice = if impl_args.is_empty() {
            ExtraSlice::EMPTY
        } else {
            self.fcu.pool.alloc_term_slice(self.tid, &impl_args)
        };
        let drop_env_shape = if max_runtime_hole_index(&self.fcu.pool, local_tr.core, 0).is_some() {
            self.infer_env_shape_for_type(local_tr)
        } else {
            RuntimeEnvShapeId::EMPTY
        };
        let shape = resolve_runtime_env_shape(drop_env_shape);
        let mut env_arg_insts: SmallVec<[IirId; 2]> = SmallVec::new();
        let atoms = self.fcu.pool.env_atoms(local_tr.env);
        for slot in shape.physical_slots() {
            if let Some(ep) = self
                .unit
                .env_params
                .iter()
                .find(|ep| ep.hole_id == slot.hole_id)
                .copied()
            {
                env_arg_insts.push(self.unit.push_inst(
                    IirOp::Local,
                    ep.local.0 as u64,
                    ep.ty,
                    span,
                ));
            } else if let Some(semantic_pool::RuntimeAtomKind::Local { slot: loc_slot, .. }) =
                atoms.get(slot.hole_id as usize).map(|a| a.as_entry())
            {
                let src_loc = LocalIdx(loc_slot);
                let src_ty = self
                    .unit
                    .locals
                    .get(src_loc.index())
                    .map_or(TypeRef::from_closed(slot.carrier_ty), |l| l.ty);
                let loc_inst = self
                    .unit
                    .push_inst(IirOp::Local, src_loc.0 as u64, src_ty, span);
                if slot.kind == EnvSlotDeliveryKind::RuntimePointer
                    && !matches!(self.fcu.pool.view(src_ty.core), TermData::Pointer(_))
                {
                    let ptr_ty = self
                        .fcu
                        .pool
                        .intern_term(self.tid, &TermKey::Pointer(src_ty.core));
                    env_arg_insts.push(self.unit.push_inst(
                        IirOp::AddressOf,
                        loc_inst.0 as u64,
                        TypeRef::from_closed(ptr_ty),
                        span,
                    ));
                } else {
                    env_arg_insts.push(loc_inst);
                }
            }
        }
        let callee_key = MonoKey::new(dm, args_slice, drop_env_shape);
        let callee_idx = self.register_callee(callee_key);
        let local_ptr_ty = self
            .fcu
            .pool
            .intern_term(self.tid, &TermKey::Pointer(local_tr.core));
        let loc_val = self
            .unit
            .push_inst(IirOp::Local, local.0 as u64, local_tr, span);
        let loc_addr = self.unit.push_inst(
            IirOp::AddressOf,
            loc_val.0 as u64,
            TypeRef::new(local_ptr_ty, local_tr.env),
            span,
        );
        let extra_idx = self.unit.extra.len() as u32;
        self.unit.extra.push(1); // alen = 1 (`*self`)
        self.unit.extra.push(env_arg_insts.len() as u32); // elen
        self.unit.extra.push(u32::MAX); // no callsite behavior
        self.unit.extra.push(loc_addr.0);
        for ea in env_arg_insts {
            self.unit.extra.push(ea.0);
        }
        Some(self.unit.push_inst(
            IirOp::CallDirect,
            pack2(callee_idx, extra_idx),
            TypeRef::from_closed(TermId::VOID),
            span,
        ))
    }

    /// Issue 0088: Propagate a scrutinee's `RuntimeEnvId` onto any pattern-bound locals whose
    /// lowered core type contains runtime holes and whose `BodyIr` local lacked an explicit env.
    /// Issue 0144: Merge element/capture `TypeRef`s into a single aggregate `RuntimeEnvId` by
    /// deduplicating identical `RuntimeAtom`s and alpha-shifting each element's `Sort::Runtime`
    /// `Hole(h)` indices so independent allocators never collide on `Hole(0)`.
    fn merge_aggregate_runtime_envs(
        &self,
        elem_trs: &[TypeRef],
    ) -> (SmallVec<[TermId; 8]>, RuntimeEnvId) {
        let mut merged_atoms: SmallVec<[RuntimeAtom; 4]> = SmallVec::new();
        let mut shifted_cores: SmallVec<[TermId; 8]> = SmallVec::with_capacity(elem_trs.len());
        for &tr in elem_trs {
            let atoms = self.fcu.pool.env_atoms(tr.env);
            if atoms.is_empty() {
                shifted_cores.push(tr.core);
                continue;
            }
            let shifted = subst_holes(&self.fcu.pool, self.tid, tr.core, &mut |idx, sort| {
                if sort != Sort::Runtime {
                    return None;
                }
                let atom = *atoms.get(idx as usize)?;
                let target_idx = if let Some(pos) = merged_atoms.iter().position(|&a| a == atom) {
                    pos
                } else {
                    let pos = merged_atoms.len();
                    merged_atoms.push(atom);
                    pos
                };
                Some(self.fcu.pool.intern_term(
                    self.tid,
                    &TermKey::Hole {
                        index: target_idx as u16,
                        sort: Sort::Runtime,
                    },
                ))
            });
            shifted_cores.push(shifted);
        }
        let merged_env = if merged_atoms.is_empty() {
            RuntimeEnvId::EMPTY
        } else {
            self.fcu.pool.intern_env(self.tid, &merged_atoms)
        };
        (shifted_cores, merged_env)
    }

    /// Issue 0144: Compact a projected field/element `field_core` against its parent aggregate's
    /// `parent_env`, slicing `parent_env` to only the runtime atoms referenced by `field_core` and
    /// remapping its `Sort::Runtime` holes back to canonical 0-based `Hole(0..k)`.
    fn compact_projected_type_ref(&self, field_core: TermId, parent_env: RuntimeEnvId) -> TypeRef {
        if parent_env.is_empty() {
            return TypeRef::from_closed(field_core);
        }
        let mut holes: SmallVec<[u16; 4]> = SmallVec::new();
        collect_runtime_hole_indices(&self.fcu.pool, field_core, &mut holes, 0);
        if holes.is_empty() {
            return TypeRef::from_closed(field_core);
        }
        holes.sort_unstable();
        let parent_atoms = self.fcu.pool.env_atoms(parent_env);
        let mut sub_atoms: SmallVec<[RuntimeAtom; 4]> = SmallVec::with_capacity(holes.len());
        for &h in &holes {
            let Some(&atom) = parent_atoms.get(h as usize) else {
                return TypeRef::new(field_core, parent_env);
            };
            sub_atoms.push(atom);
        }
        let compacted_core = if holes.iter().enumerate().all(|(i, &h)| usize::from(h) == i) {
            field_core
        } else {
            subst_holes(&self.fcu.pool, self.tid, field_core, &mut |idx, sort| {
                if sort != Sort::Runtime {
                    return None;
                }
                let pos = holes.iter().position(|&h| h == idx)?;
                Some(self.fcu.pool.intern_term(
                    self.tid,
                    &TermKey::Hole {
                        index: pos as u16,
                        sort: Sort::Runtime,
                    },
                ))
            })
        };
        let sub_env = self.fcu.pool.intern_env(self.tid, &sub_atoms);
        TypeRef::new(compacted_core, sub_env)
    }

    fn propagate_pattern_env(&mut self, pat: body_ir::PatId, scrut_ty: TypeRef) {
        if scrut_ty.env.is_empty() || pat.is_none() || pat.index() >= self.unit.patterns.len() {
            return;
        }
        match self.unit.patterns.view(pat) {
            PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
                let compact = self.compact_projected_type_ref(scrut_ty.core, scrut_ty.env);
                let raw_env_empty = self
                    .body
                    .locals
                    .get(local.index())
                    .is_none_or(|bl| bl.ty.env.is_empty());
                if let Some(meta_ty) = self.unit.locals.get(local.index()).map(|m| m.ty)
                    && (meta_ty.env.is_empty() || raw_env_empty)
                    && self.term_has_runtime_hole(meta_ty.core, 0)
                {
                    if !compact.env.is_empty() {
                        self.unit.locals[local.index()].ty.env = compact.env;
                        if compact.core != meta_ty.core
                            && self.term_has_runtime_hole(compact.core, 0)
                        {
                            self.unit.locals[local.index()].ty.core = compact.core;
                        }
                    } else {
                        self.unit.locals[local.index()].ty.env = scrut_ty.env;
                    }
                }
                if inner.is_some() {
                    self.propagate_pattern_env(inner, compact);
                }
            }
            PatView::OptionalPresent(inner) => {
                let (core, indirect) = match self.fcu.pool.view(scrut_ty.core) {
                    TermData::Pointer(p) => (p, true),
                    _ => (scrut_ty.core, false),
                };
                let inner_core = match self.fcu.pool.view(core) {
                    TermData::Optional(it) => {
                        if indirect {
                            self.fcu.pool.intern_term(
                                semantic_pool::ThreadId::MAIN,
                                &semantic_pool::TermKey::Pointer(it),
                            )
                        } else {
                            it
                        }
                    }
                    _ => scrut_ty.core,
                };
                let inner_tr = self.compact_projected_type_ref(inner_core, scrut_ty.env);
                self.propagate_pattern_env(inner, inner_tr);
            }
            PatView::ErrorResult { label, inner } => {
                let (core, indirect) = match self.fcu.pool.view(scrut_ty.core) {
                    TermData::Pointer(p) => (p, true),
                    _ => (scrut_ty.core, false),
                };
                let inner_core = match self.fcu.pool.view(core) {
                    TermData::ErrorResult { errors, result } => {
                        let base = match label.get() {
                            None => result,
                            Some(err_t) if err_t == TermId::ANY_TYPE => {
                                let mut ev: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                                if ev.len() == 1 { ev.remove(0) } else { core }
                            }
                            Some(err_t) => err_t,
                        };
                        if indirect {
                            self.fcu.pool.intern_term(
                                semantic_pool::ThreadId::MAIN,
                                &semantic_pool::TermKey::Pointer(base),
                            )
                        } else {
                            base
                        }
                    }
                    _ => scrut_ty.core,
                };
                let inner_tr = self.compact_projected_type_ref(inner_core, scrut_ty.env);
                self.propagate_pattern_env(inner, inner_tr);
            }
            PatView::Guard { pattern: inner, .. } | PatView::Remap { pattern: inner, .. } => {
                self.propagate_pattern_env(inner, scrut_ty);
            }
            PatView::Then { first, next, .. } => {
                self.propagate_pattern_env(first, scrut_ty);
                self.propagate_pattern_env(next, scrut_ty);
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                let args: SmallVec<[TermId; 4]> = match self.fcu.pool.view(scrut_ty.core) {
                    TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => SmallVec::new(),
                };
                let field_terms =
                    crate::llvm_emit::enum_variant_field_terms(self.fcu, declaration, index, &args);
                let items: SmallVec<[body_ir::PatId; 8]> = fields.iter().collect();
                for (fi, p) in items.into_iter().enumerate() {
                    let elem_tr = field_terms.get(fi).copied().map_or(scrut_ty, |ft| {
                        self.compact_projected_type_ref(ft, scrut_ty.env)
                    });
                    self.propagate_pattern_env(p, elem_tr);
                }
            }
            PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::Record { fields, .. }
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            } => {
                let items: SmallVec<[body_ir::PatId; 8]> = fields.iter().collect();
                for (fi, p) in items.into_iter().enumerate() {
                    let elem_tr = crate::llvm_emit::project_field_term_fcu(
                        self.fcu,
                        scrut_ty.core,
                        fi as u32,
                    )
                    .map_or(scrut_ty, |ft| {
                        self.compact_projected_type_ref(ft, scrut_ty.env)
                    });
                    self.propagate_pattern_env(p, elem_tr);
                }
            }
            PatView::Or(fields) => {
                let items: SmallVec<[body_ir::PatId; 8]> = fields.iter().collect();
                for p in items {
                    self.propagate_pattern_env(p, scrut_ty);
                }
            }
            PatView::AnonRecord(fields) => {
                let items: SmallVec<[body_ir::PatId; 8]> = fields.iter().map(|(_, p)| p).collect();
                for (fi, p) in items.into_iter().enumerate() {
                    let elem_tr = crate::llvm_emit::project_field_term_fcu(
                        self.fcu,
                        scrut_ty.core,
                        fi as u32,
                    )
                    .map_or(scrut_ty, |ft| {
                        self.compact_projected_type_ref(ft, scrut_ty.env)
                    });
                    self.propagate_pattern_env(p, elem_tr);
                }
            }
            _ => {}
        }
    }

    fn term_needs_drop_lower(&self, ty: TermId) -> bool {
        term_needs_drop_iir_with_tid(self.fcu, self.tid, ty, 0)
    }

    fn collect_pat_binding_locals(&self, pat: body_ir::PatId, out: &mut SmallVec<[LocalIdx; 4]>) {
        if pat.is_none() || pat.index() >= self.unit.patterns.len() {
            return;
        }
        match self.unit.patterns.view(pat) {
            PatView::Binding { local, inner } => {
                if !out.contains(&local) {
                    out.push(local);
                }
                self.collect_pat_binding_locals(inner, out);
            }
            PatView::Observe { inner, .. }
            | PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.collect_pat_binding_locals(inner, out);
            }
            PatView::Variant { fields, .. }
            | PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            }
            | PatView::Or(fields) => {
                for p in fields.iter() {
                    self.collect_pat_binding_locals(p, out);
                }
            }
            PatView::AnonRecord(fields) => {
                for (_, p) in fields.iter() {
                    self.collect_pat_binding_locals(p, out);
                }
            }
            PatView::Then { first, next, .. } => {
                self.collect_pat_binding_locals(first, out);
                self.collect_pat_binding_locals(next, out);
            }
            _ => {}
        }
    }

    /// Extract and lower arm-entry drop-flag transitions attached to `arm_body`
    /// (`ClearDropFlag` for a consumed `Match` scrutinee local and `SetDropFlag` for
    /// pattern-bound arm locals), removing them from `arm_body`'s post-body cleanup sites
    /// so they execute immediately upon entering the arm (after pattern + guard succeed).
    fn hoist_arm_entry_drop_flags(
        &mut self,
        pat: body_ir::PatId,
        arm_body: ExprId,
        direct_scrut_local: Option<LocalIdx>,
        span: SourceRange,
    ) -> SmallVec<[IirId; 4]> {
        let mut bindings = SmallVec::<[LocalIdx; 4]>::new();
        self.collect_pat_binding_locals(pat, &mut bindings);
        self.hoist_entry_drop_flags(arm_body, &bindings, direct_scrut_local, span)
    }

    /// Entry flags belong to the activation that receives the bindings.
    /// Leave unrelated cleanup (including capture moves) at its original site.
    fn hoist_entry_drop_flags(
        &mut self,
        expr: ExprId,
        bindings: &[LocalIdx],
        direct_scrut_local: Option<LocalIdx>,
        span: SourceRange,
    ) -> SmallVec<[IirId; 4]> {
        let mut entry_stmts = SmallVec::new();
        if !expr.is_some() || bindings.is_empty() {
            return entry_stmts;
        }
        let mut entry_sites: SmallVec<[SummaryCleanupSite; 4]> = SmallVec::new();
        if let Some(sites) = self.cleanup_by_expr.get_mut(&expr.0) {
            let mut kept: SmallVec<[SummaryCleanupSite; 2]> = SmallVec::with_capacity(sites.len());
            for site in sites.drain(..) {
                let is_scrut_clear = site.action == CleanupActionKind::ClearDropFlag
                    && Some(site.local) == direct_scrut_local;
                let is_binding_set =
                    site.action == CleanupActionKind::SetDropFlag && bindings.contains(&site.local);
                if is_scrut_clear || is_binding_set {
                    entry_sites.push(site);
                } else {
                    kept.push(site);
                }
            }
            if kept.is_empty() {
                self.cleanup_by_expr.remove(&expr.0);
            } else {
                *sites = kept;
            }
        }
        for site in entry_sites {
            let (inst_id, _, _) = self.lower_cleanup_site_inst(site, span);
            entry_stmts.push(inst_id);
        }
        entry_stmts
    }

    fn pat_moves_non_copy(&self, pat: body_ir::PatId) -> bool {
        match self.unit.patterns.view(pat) {
            PatView::Binding { local, inner } => {
                let binds_drop = self
                    .unit
                    .locals
                    .get(local.0 as usize)
                    .is_some_and(|meta| self.term_needs_drop_lower(meta.ty.core));
                binds_drop || self.pat_moves_non_copy(inner)
            }
            PatView::Observe { inner, .. }
            | PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => self.pat_moves_non_copy(inner),
            PatView::Variant { fields, .. }
            | PatView::Record { fields, .. }
            | PatView::Tuple(fields)
            | PatView::NominalType { fields, .. }
            | PatView::Or(fields) => fields.iter().any(|p| self.pat_moves_non_copy(p)),
            PatView::AnonRecord(fields) => fields.iter().any(|(_, p)| self.pat_moves_non_copy(p)),
            PatView::Then { first, next, .. } => {
                self.pat_moves_non_copy(first) || self.pat_moves_non_copy(next)
            }
            _ => false,
        }
    }

    fn register_pat_wild_drop_glues(
        &mut self,
        pat: body_ir::PatId,
        scrut_tr: TypeRef,
        in_aggregate: bool,
    ) {
        if pat.is_none() || pat.index() >= self.unit.patterns.len() {
            return;
        }
        let scrut_ty = scrut_tr.core;
        match self.unit.patterns.view(pat) {
            PatView::Wild => {
                if in_aggregate
                    && !self.is_comptime_erased_type(scrut_ty)
                    && self.term_needs_drop_lower(scrut_ty)
                {
                    let compact = self.compact_projected_type_ref(scrut_ty, scrut_tr.env);
                    let drop_env_shape =
                        if max_runtime_hole_index(&self.fcu.pool, compact.core, 0).is_some() {
                            self.infer_env_shape_for_type(compact)
                        } else {
                            RuntimeEnvShapeId::EMPTY
                        };
                    self.register_drop_glue(DropGlueRoot::new(compact.core, drop_env_shape));
                }
            }
            PatView::Binding { .. } => {
                // The binding owns the entire value at this position; do not drop any inner wildcards.
            }
            PatView::Observe { inner, .. }
            | PatView::Guard { pattern: inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.register_pat_wild_drop_glues(inner, scrut_tr, in_aggregate);
            }
            PatView::Or(alts) => {
                let alt_vec: SmallVec<[body_ir::PatId; 4]> = alts.iter().collect();
                for a in alt_vec {
                    self.register_pat_wild_drop_glues(a, scrut_tr, in_aggregate);
                }
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                if matches!(self.fcu.pool.view(scrut_ty), TermData::Pointer(_)) {
                    return;
                }
                let args: SmallVec<[TermId; 4]> = match self.fcu.pool.view(scrut_ty) {
                    TermData::Nominal { args, .. } => args.into_iter().collect(),
                    _ => SmallVec::new(),
                };
                let field_terms =
                    crate::llvm_emit::enum_variant_field_terms(self.fcu, declaration, index, &args);
                let sub_pats: SmallVec<[body_ir::PatId; 8]> = fields.iter().collect();
                for (fi, sp) in sub_pats.into_iter().enumerate() {
                    if let Some(&ft) = field_terms.get(fi) {
                        let ftr = self.compact_projected_type_ref(ft, scrut_tr.env);
                        self.register_pat_wild_drop_glues(sp, ftr, true);
                    }
                }
            }
            PatView::Tuple(fields)
            | PatView::TypeTuple(fields)
            | PatView::Record { fields, .. }
            | PatView::NominalType { fields, .. }
            | PatView::NormalForm {
                arguments: fields, ..
            } => {
                let sub_pats: SmallVec<[body_ir::PatId; 8]> = fields.iter().collect();
                for (fi, sp) in sub_pats.into_iter().enumerate() {
                    if let Some(ft) =
                        crate::llvm_emit::project_field_term_fcu(self.fcu, scrut_ty, fi as u32)
                    {
                        let ftr = self.compact_projected_type_ref(ft, scrut_tr.env);
                        self.register_pat_wild_drop_glues(sp, ftr, true);
                    }
                }
            }
            PatView::OptionalPresent(inner) => {
                if let TermData::Optional(it) = self.fcu.pool.view(scrut_ty) {
                    let itr = self.compact_projected_type_ref(it, scrut_tr.env);
                    self.register_pat_wild_drop_glues(inner, itr, true);
                }
            }
            PatView::ErrorResult { label, inner } => {
                if let TermData::ErrorResult { errors, result } = self.fcu.pool.view(scrut_ty)
                    && !errors.is_empty()
                {
                    let payload_ty = match label.get() {
                        None => Some(result),
                        Some(err_t) if err_t == TermId::ANY_TYPE => {
                            let mut err_vec: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                            (err_vec.len() == 1).then(|| err_vec.remove(0))
                        }
                        Some(err_t) => Some(err_t),
                    };
                    if let Some(pt) = payload_ty {
                        let ptr = self.compact_projected_type_ref(pt, scrut_tr.env);
                        self.register_pat_wild_drop_glues(inner, ptr, true);
                    }
                }
            }
            PatView::AnonRecord(fields) => {
                let sub_pats: SmallVec<[body_ir::PatId; 8]> =
                    fields.iter().map(|(_, p)| p).collect();
                for (fi, sp) in sub_pats.into_iter().enumerate() {
                    if let Some(ft) =
                        crate::llvm_emit::project_field_term_fcu(self.fcu, scrut_ty, fi as u32)
                    {
                        let ftr = self.compact_projected_type_ref(ft, scrut_tr.env);
                        self.register_pat_wild_drop_glues(sp, ftr, true);
                    }
                }
            }
            _ => {}
        }
    }

    fn wrap_cleanup_scope(
        &mut self,
        inner_iir: IirId,
        result_ty: TypeRef,
        sites: &[SummaryCleanupSite],
        span: SourceRange,
    ) -> IirId {
        let mut drop_insts: SmallVec<[IirId; 4]> = SmallVec::with_capacity(sites.len());
        let mut pending_records: SmallVec<
            [(IirId, CleanupActionKind, LocalIdx, OptTermId, Option<u32>); 4],
        > = SmallVec::with_capacity(sites.len());

        for &site in sites {
            let (inst_id, drop_ty, glue_idx) = self.lower_cleanup_site_inst(site, span);
            drop_insts.push(inst_id);
            pending_records.push((inst_id, site.action, site.local, drop_ty, glue_idx));
        }

        let scope_extra = self.unit.extra.len() as u32;
        self.unit.extra.push(drop_insts.len() as u32);
        for &d in &drop_insts {
            self.unit.extra.push(d.0);
        }
        let scope_id = self.unit.push_inst(
            IirOp::CleanupScope,
            pack2(inner_iir.0, scope_extra),
            result_ty,
            span,
        );
        for (drop_inst, action, local, drop_ty, drop_glue_idx) in pending_records {
            self.unit.cleanup_sites.push(LoweredCleanupSite {
                scope_inst: scope_id,
                drop_inst,
                action,
                local,
                drop_ty,
                drop_glue_idx,
            });
        }
        scope_id
    }

    // ── Expression Lowering ──────────────────────────────────────────────────

    fn lower_expr(&mut self, expr_id: ExprId) -> Result<IirId, DiagId> {
        if expr_id.is_none() {
            return Ok(IirId::NONE);
        }
        if let Some(&mapped) = self.expr_map.get(&expr_id) {
            return Ok(mapped);
        }

        // For `AssignLocal { root, value }` overwriting a live droppable local, evaluate `value`
        // FIRST, drop the old value of `root` BEFORE storing the new value, then perform
        // `AssignLocal`, and finally apply any post-assign `SetDropFlag` sites!
        if let ExprView::AssignLocal { root, value } = self.body.expr_view(expr_id) {
            if let Some(mut sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
                Self::sort_cleanup_sites_lifo(&mut sites);
                let has_overwrite_drop = sites.iter().any(|s| {
                    s.local == root
                        && matches!(
                            s.action,
                            CleanupActionKind::InvokeDrop
                                | CleanupActionKind::ConditionalDrop
                                | CleanupActionKind::DropPartialField
                                | CleanupActionKind::DropTraitObject
                        )
                });
                if has_overwrite_drop {
                    let span = self.body.span(expr_id);
                    let assign_ty = self.subst_type_ref_concrete(self.body.ty(expr_id));
                    let v = self.lower_expr(value)?;
                    let v_ty = self.unit.tys[v.index()];
                    let mut pre_insts: SmallVec<[IirId; 2]> = SmallVec::new();
                    let mut pre_records: SmallVec<
                        [(IirId, CleanupActionKind, LocalIdx, OptTermId, Option<u32>); 2],
                    > = SmallVec::new();
                    let mut post_insts: SmallVec<[IirId; 2]> = SmallVec::new();
                    let mut post_records: SmallVec<
                        [(IirId, CleanupActionKind, LocalIdx, OptTermId, Option<u32>); 2],
                    > = SmallVec::new();
                    for site in sites {
                        let is_pre = site.local == root
                            && matches!(
                                site.action,
                                CleanupActionKind::InvokeDrop
                                    | CleanupActionKind::ConditionalDrop
                                    | CleanupActionKind::DropPartialField
                                    | CleanupActionKind::DropTraitObject
                            );
                        let (inst_id, drop_ty, glue_idx) = self.lower_cleanup_site_inst(site, span);
                        if is_pre {
                            pre_insts.push(inst_id);
                            pre_records.push((inst_id, site.action, site.local, drop_ty, glue_idx));
                        } else {
                            post_insts.push(inst_id);
                            post_records.push((
                                inst_id,
                                site.action,
                                site.local,
                                drop_ty,
                                glue_idx,
                            ));
                        }
                    }
                    let pre_extra = self.unit.extra.len() as u32;
                    self.unit.extra.push(pre_insts.len() as u32);
                    for &d in &pre_insts {
                        self.unit.extra.push(d.0);
                    }
                    let pre_scope =
                        self.unit
                            .push_inst(IirOp::CleanupScope, pack2(v.0, pre_extra), v_ty, span);
                    for (drop_inst, action, local, drop_ty, drop_glue_idx) in pre_records {
                        self.unit.cleanup_sites.push(LoweredCleanupSite {
                            scope_inst: pre_scope,
                            drop_inst,
                            action,
                            local,
                            drop_ty,
                            drop_glue_idx,
                        });
                    }
                    let assign_id = self.unit.push_inst(
                        IirOp::AssignLocal,
                        pack2(root.0, pre_scope.0),
                        assign_ty,
                        span,
                    );
                    let final_iir = if post_insts.is_empty() {
                        assign_id
                    } else {
                        let post_extra = self.unit.extra.len() as u32;
                        self.unit.extra.push(post_insts.len() as u32);
                        for &d in &post_insts {
                            self.unit.extra.push(d.0);
                        }
                        let post_scope = self.unit.push_inst(
                            IirOp::CleanupScope,
                            pack2(assign_id.0, post_extra),
                            assign_ty,
                            span,
                        );
                        for (drop_inst, action, local, drop_ty, drop_glue_idx) in post_records {
                            self.unit.cleanup_sites.push(LoweredCleanupSite {
                                scope_inst: post_scope,
                                drop_inst,
                                action,
                                local,
                                drop_ty,
                                drop_glue_idx,
                            });
                        }
                        post_scope
                    };
                    self.expr_map.insert(expr_id, final_iir);
                    return Ok(final_iir);
                }
            }
        }

        // For `AssignPlace { place, value }` overwriting a live droppable field (`w.a = make(3)`),
        // evaluate `value` FIRST, drop the old field value via `DropPartialField`, then perform
        // `AssignPlace` (`docs/resource-management/bindings.md`, "覆盖赋值").
        if let ExprView::AssignPlace { place, value } = self.body.expr_view(expr_id) {
            if let Some(mut sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
                Self::sort_cleanup_sites_lifo(&mut sites);
                let has_field_drop = sites.iter().any(|s| {
                    s.local == place.root
                        && matches!(
                            s.action,
                            CleanupActionKind::DropPartialField
                                | CleanupActionKind::ConditionalDrop
                        )
                        && s.field_index.is_some()
                });
                if has_field_drop {
                    let span = self.body.span(expr_id);
                    let assign_ty = self.subst_type_ref_concrete(self.body.ty(expr_id));
                    let v = self.lower_expr(value)?;
                    let v_ty = self.unit.tys[v.index()];
                    let mut pre_insts: SmallVec<[IirId; 2]> = SmallVec::new();
                    let mut pre_records: SmallVec<
                        [(IirId, CleanupActionKind, LocalIdx, OptTermId, Option<u32>); 2],
                    > = SmallVec::new();
                    let mut post_sites: SmallVec<[SummaryCleanupSite; 2]> = SmallVec::new();
                    let place_fields: SmallVec<[u32; 4]> =
                        place.fields().map(|f| f.index).collect();
                    for site in sites {
                        if site.local == place.root
                            && matches!(
                                site.action,
                                CleanupActionKind::DropPartialField
                                    | CleanupActionKind::ConditionalDrop
                            )
                        {
                            let (inst_id, drop_ty, glue_idx) = if place_fields.len() > 1
                                && site.action == CleanupActionKind::DropPartialField
                            {
                                self.lower_nested_partial_field_drop_inst(site, &place_fields, span)
                            } else {
                                self.lower_cleanup_site_inst(site, span)
                            };
                            pre_insts.push(inst_id);
                            pre_records.push((inst_id, site.action, site.local, drop_ty, glue_idx));
                        } else {
                            post_sites.push(site);
                        }
                    }
                    let pre_extra = self.unit.extra.len() as u32;
                    self.unit.extra.push(pre_insts.len() as u32);
                    for &d in &pre_insts {
                        self.unit.extra.push(d.0);
                    }
                    let pre_scope =
                        self.unit
                            .push_inst(IirOp::CleanupScope, pack2(v.0, pre_extra), v_ty, span);
                    for (drop_inst, action, local, drop_ty, drop_glue_idx) in pre_records {
                        self.unit.cleanup_sites.push(LoweredCleanupSite {
                            scope_inst: pre_scope,
                            drop_inst,
                            action,
                            local,
                            drop_ty,
                            drop_glue_idx,
                        });
                    }
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit.extra.push(place.root.0);
                    self.unit.extra.push(place.field_count() as u32);
                    for fld in place.fields() {
                        self.unit.extra.push(fld.owner.to_raw());
                        self.unit.extra.push(fld.index);
                    }
                    let assign_id = self.unit.push_inst(
                        IirOp::AssignPlace,
                        pack2(pre_scope.0, extra_idx),
                        assign_ty,
                        span,
                    );
                    let final_iir = if !post_sites.is_empty() {
                        self.wrap_cleanup_scope(assign_id, assign_ty, &post_sites, span)
                    } else {
                        assign_id
                    };
                    self.expr_map.insert(expr_id, final_iir);
                    return Ok(final_iir);
                }
            }
        }

        // For control-transfer terminators (`Return`, `Break`, `Continue`) that carry scope-exit
        // cleanup sites, the LIFO drops MUST execute BEFORE the terminator transfers control!
        // Wrapping `IirOp::Return` inside `CleanupScope` would place drops after `ret`, where
        // `llvm_emit` skips them because `ctx.terminated == true`.
        match self.body.expr_view(expr_id) {
            ExprView::Return(val) => {
                if let Some(mut sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
                    let span = self.body.span(expr_id);
                    let ret_ty = self.subst_type_ref_concrete(self.body.ty(expr_id));
                    Self::sort_cleanup_sites_lifo(&mut sites);
                    let ret_id = if val.is_none() {
                        let unit_ty = TypeRef::from_closed(TermId::VOID);
                        let unit_id = self.unit.push_inst(IirOp::Unit, 0, unit_ty, span);
                        let checked_u = self.emit_postcondition_guards(unit_id, span)?;
                        let scoped_u = self.wrap_cleanup_scope(checked_u, unit_ty, &sites, span);
                        let r_id =
                            self.unit
                                .push_inst(IirOp::Return, IirId::NONE.0 as u64, ret_ty, span);
                        let stmts_extra = self.unit.extra.len() as u32;
                        self.unit.extra.push(1);
                        self.unit.extra.push(scoped_u.0);
                        self.unit
                            .push_inst(IirOp::Block, pack2(r_id.0, stmts_extra), ret_ty, span)
                    } else {
                        let v = self.lower_isolated_temp_scope(val, span)?;
                        let checked_v = self.emit_postcondition_guards(v, span)?;
                        let v_ty = self.unit.tys[checked_v.index()];
                        let scoped_v = self.wrap_cleanup_scope(checked_v, v_ty, &sites, span);
                        self.unit
                            .push_inst(IirOp::Return, scoped_v.0 as u64, ret_ty, span)
                    };
                    self.expr_map.insert(expr_id, ret_id);
                    return Ok(ret_id);
                }
            }
            ExprView::Break(label) => {
                if let Some(mut sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
                    let span = self.body.span(expr_id);
                    let term_ty = self.subst_type_ref_concrete(self.body.ty(expr_id));
                    let unit_ty = TypeRef::from_closed(TermId::VOID);
                    let unit_id = self.unit.push_inst(IirOp::Unit, 0, unit_ty, span);
                    Self::sort_cleanup_sites_lifo(&mut sites);
                    let scoped_u = self.wrap_cleanup_scope(unit_id, unit_ty, &sites, span);
                    let brk_id = self
                        .unit
                        .push_inst(IirOp::Break, label.0 as u64, term_ty, span);
                    let stmts_extra = self.unit.extra.len() as u32;
                    self.unit.extra.push(1);
                    self.unit.extra.push(scoped_u.0);
                    let blk_id = self.unit.push_inst(
                        IirOp::Block,
                        pack2(brk_id.0, stmts_extra),
                        term_ty,
                        span,
                    );
                    self.expr_map.insert(expr_id, blk_id);
                    return Ok(blk_id);
                }
            }
            ExprView::Continue(label) => {
                if let Some(mut sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
                    let span = self.body.span(expr_id);
                    let term_ty = self.subst_type_ref_concrete(self.body.ty(expr_id));
                    let unit_ty = TypeRef::from_closed(TermId::VOID);
                    let unit_id = self.unit.push_inst(IirOp::Unit, 0, unit_ty, span);
                    Self::sort_cleanup_sites_lifo(&mut sites);
                    let scoped_u = self.wrap_cleanup_scope(unit_id, unit_ty, &sites, span);
                    let cont_id =
                        self.unit
                            .push_inst(IirOp::Continue, label.0 as u64, term_ty, span);
                    let stmts_extra = self.unit.extra.len() as u32;
                    self.unit.extra.push(1);
                    self.unit.extra.push(scoped_u.0);
                    let blk_id = self.unit.push_inst(
                        IirOp::Block,
                        pack2(cont_id.0, stmts_extra),
                        term_ty,
                        span,
                    );
                    self.expr_map.insert(expr_id, blk_id);
                    return Ok(blk_id);
                }
            }
            ExprView::EffectResume(val) => {
                if let Some(mut sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
                    let span = self.body.span(expr_id);
                    let res_ty = self.subst_type_ref_concrete(self.body.ty(expr_id));
                    Self::sort_cleanup_sites_lifo(&mut sites);
                    let v = self.lower_expr(val)?;
                    let v_ty = self.unit.tys[v.index()];
                    let scoped_v = self.wrap_cleanup_scope(v, v_ty, &sites, span);
                    let resume_id =
                        self.unit
                            .push_inst(IirOp::EffectResume, scoped_v.0 as u64, res_ty, span);
                    self.expr_map.insert(expr_id, resume_id);
                    return Ok(resume_id);
                }
            }
            _ => {}
        }

        let inner_iir = self.lower_expr_inner(expr_id)?;

        // Inject verified cleanup/drop sites from `FnVerificationSummary::cleanup_sites`!
        let final_iir = if let Some(mut sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
            Self::sort_cleanup_sites_lifo(&mut sites);
            let span = self.body.span(expr_id);
            let result_ty = self.unit.tys[inner_iir.index()];
            self.wrap_cleanup_scope(inner_iir, result_ty, &sites, span)
        } else {
            inner_iir
        };

        self.expr_map.insert(expr_id, final_iir);
        Ok(final_iir)
    }

    fn term_has_runtime_hole(&self, term: TermId, depth: u32) -> bool {
        if depth > 12 {
            return false;
        }
        match self.fcu.pool.view(term) {
            TermData::Hole {
                sort: Sort::Runtime,
                ..
            } => true,
            TermData::Pointer(inner)
            | TermData::Optional(inner)
            | TermData::Lift(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::PureFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => {
                self.term_has_runtime_hole(inner, depth + 1)
            }
            TermData::Nominal { args, .. }
            | TermData::NormalForm { args, .. }
            | TermData::TraitObject { args, .. }
            | TermData::Tuple(args)
            | TermData::ValTuple(args)
            | TermData::ClosureContextValue(args) => args
                .into_iter()
                .any(|a| self.term_has_runtime_hole(a, depth + 1)),
            TermData::RefinedTrait { base, args, .. } => {
                self.term_has_runtime_hole(base, depth + 1)
                    || args
                        .into_iter()
                        .any(|a| self.term_has_runtime_hole(a, depth + 1))
            }
            TermData::RefinedCallback { base, .. } => self.term_has_runtime_hole(base, depth + 1),
            TermData::Record(fields) | TermData::ValRecord(fields) => fields
                .into_iter()
                .any(|(_, ft)| self.term_has_runtime_hole(ft, depth + 1)),
            TermData::Closure {
                environment,
                signature,
            } => {
                self.term_has_runtime_hole(signature, depth + 1)
                    || environment
                        .into_iter()
                        .any(|e| self.term_has_runtime_hole(e, depth + 1))
            }
            TermData::ContextualClosure { context, signature } => {
                self.term_has_runtime_hole(context, depth + 1)
                    || self.term_has_runtime_hole(signature, depth + 1)
            }
            TermData::Function { params, result } => {
                self.term_has_runtime_hole(result, depth + 1)
                    || params
                        .into_iter()
                        .any(|p| self.term_has_runtime_hole(p.ty, depth + 1))
            }
            TermData::ErrorResult { errors, result } => {
                self.term_has_runtime_hole(result, depth + 1)
                    || errors
                        .into_iter()
                        .any(|e| self.term_has_runtime_hole(e, depth + 1))
            }
            TermData::DeferredErrorResult { errors, result } => {
                self.term_has_runtime_hole(result, depth + 1)
                    || self.term_has_runtime_hole(errors, depth + 1)
            }
            TermData::Computation { result, .. } => self.term_has_runtime_hole(result, depth + 1),
            TermData::RuntimeField { base, .. } => self.term_has_runtime_hole(base, depth + 1),
            TermData::TypeCore { body, .. } => self.term_has_runtime_hole(body, depth + 1),
            TermData::ValNominal { ty, fields, .. } => {
                self.term_has_runtime_hole(ty, depth + 1)
                    || fields
                        .into_iter()
                        .any(|f| self.term_has_runtime_hole(f, depth + 1))
            }
            TermData::ValListConcat { ty, parts } => {
                self.term_has_runtime_hole(ty, depth + 1)
                    || parts
                        .into_iter()
                        .any(|p| self.term_has_runtime_hole(p, depth + 1))
            }
            TermData::ValOptional { ty, value } => {
                self.term_has_runtime_hole(ty, depth + 1)
                    || value.is_some_and(|v| self.term_has_runtime_hole(v, depth + 1))
            }
            TermData::ValError { ty, value, .. } => {
                self.term_has_runtime_hole(ty, depth + 1)
                    || self.term_has_runtime_hole(value, depth + 1)
            }
            TermData::FieldType { subject, field } => {
                self.term_has_runtime_hole(subject, depth + 1)
                    || self.term_has_runtime_hole(field, depth + 1)
            }
            TermData::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                self.term_has_runtime_hole(subject, depth + 1)
                    || self.term_has_runtime_hole(variant, depth + 1)
                    || self.term_has_runtime_hole(field, depth + 1)
            }
            TermData::AssociatedType { subject, args, .. } => {
                self.term_has_runtime_hole(subject, depth + 1)
                    || args
                        .into_iter()
                        .any(|a| self.term_has_runtime_hole(a, depth + 1))
            }
            TermData::ComptimeCall {
                ty,
                type_args,
                args,
                ..
            } => {
                self.term_has_runtime_hole(ty, depth + 1)
                    || type_args
                        .into_iter()
                        .any(|a| self.term_has_runtime_hole(a, depth + 1))
                    || args
                        .into_iter()
                        .any(|a| self.term_has_runtime_hole(a, depth + 1))
            }
            _ => false,
        }
    }

    fn extract_static_global_singleton(&self, term: TermId, depth: u32) -> Option<GlobalRuntimeId> {
        if depth > 8 {
            return None;
        }
        match self.fcu.pool.view(term) {
            TermData::RuntimeGlobal(gid) => {
                if matches!(
                    self.fcu.runtime_origins.origin(gid),
                    Some(fcu::GlobalRuntimeOrigin::StaticAddr(_))
                ) {
                    Some(gid)
                } else {
                    None
                }
            }
            TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
                .into_iter()
                .find_map(|a| self.extract_static_global_singleton(a, depth + 1)),
            TermData::Optional(inner)
            | TermData::Pointer(inner)
            | TermData::Lift(inner)
            | TermData::Computation { result: inner, .. } => {
                self.extract_static_global_singleton(inner, depth + 1)
            }
            TermData::Tuple(items) => items
                .into_iter()
                .find_map(|a| self.extract_static_global_singleton(a, depth + 1)),
            TermData::ErrorResult { errors, result } => self
                .extract_static_global_singleton(result, depth + 1)
                .or_else(|| {
                    errors
                        .into_iter()
                        .find_map(|e| self.extract_static_global_singleton(e, depth + 1))
                }),
            _ => None,
        }
    }

    fn infer_env_shape_for_type(&self, ty: TypeRef) -> RuntimeEnvShapeId {
        // TypeRef.env knows the source of each hole, but a local can
        // supply either its address or its contents. Use the nominal domains
        // to recover that distinction, including when building drop glue.
        let mut carriers = Vec::new();
        fcu::runtime_env::collect_carried_runtime_holes(self.fcu, self.tid, ty.core, &mut carriers);
        if !carriers.is_empty() {
            carriers.sort_unstable_by_key(|&(hole, _)| hole);
            let atoms = self.fcu.pool.env_atoms(ty.env);
            let slots: SmallVec<[crate::mono::RuntimeEnvSlotSpec; 4]> = carriers
                .into_iter()
                .map(|(hole, cty)| {
                    if let Some(semantic_pool::RuntimeAtomKind::Global(gid)) =
                        atoms.get(hole as usize).map(|a| a.as_entry())
                    {
                        let is_def = gid == GlobalRuntimeId(0)
                            || self.fcu.runtime_origins.origin(gid)
                                == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                            || self
                                .fcu
                                .pool
                                .global_runtime_info(gid)
                                .is_some_and(|d| d.label == "std.mem.DefaultAllocator.default");
                        if is_def {
                            crate::mono::RuntimeEnvSlotSpec::default_allocator(hole)
                        } else {
                            crate::mono::RuntimeEnvSlotSpec::global_singleton(hole, gid, cty)
                        }
                    } else {
                        crate::mono::RuntimeEnvSlotSpec::physical(&self.fcu.pool, hole, cty)
                    }
                })
                .collect();
            if slots.len() == 1 && slots[0].kind == EnvSlotDeliveryKind::DefaultAllocator {
                return RuntimeEnvShapeId::DEFAULT_ALLOCATOR;
            }
            let all_default = slots
                .iter()
                .all(|s| s.kind == EnvSlotDeliveryKind::DefaultAllocator);
            return intern_runtime_env_shape(RuntimeEnvShape {
                slots,
                eliminates_alloc_err: all_default,
                alloc_err_ty: self.shape.alloc_err_ty,
            });
        }
        if ty.env.is_empty() {
            if self.term_has_runtime_hole(ty.core, 0) {
                return RuntimeEnvShapeId::CUSTOM_ALLOCATOR_PTR;
            }
            if let Some(gid) = self.extract_static_global_singleton(ty.core, 0) {
                let mut slots = SmallVec::new();
                slots.push(crate::mono::RuntimeEnvSlotSpec::global_singleton(
                    0,
                    gid,
                    TermId::TY_PTR_VOID,
                ));
                return intern_runtime_env_shape(RuntimeEnvShape {
                    slots,
                    eliminates_alloc_err: false,
                    alloc_err_ty: None,
                });
            }
            return RuntimeEnvShapeId::EMPTY;
        }
        let shape =
            RuntimeEnvShape::from_runtime_env(&self.fcu.pool, ty.env, self.shape.alloc_err_ty);
        intern_runtime_env_shape(shape)
    }

    fn infer_callee_env_shape(&self, env_args: &[ExprId]) -> RuntimeEnvShapeId {
        if env_args.is_empty() {
            return RuntimeEnvShapeId::EMPTY;
        }
        // Filter out any env_arg that resolves to a zero-size static slot
        // (`DefaultAllocator` / `GlobalSingleton`) in the caller's specialization so
        // cross-allocator calls pass only genuine physical env slots with dense hole IDs.
        let mut slots = SmallVec::with_capacity(env_args.len());
        let mut saw_default_alloc = false;
        for &ea in env_args {
            if self.is_const_address_input(ea) {
                continue;
            }
            if let ExprView::Local(l) = self.body.expr_view(ea)
                && let Some(ep) = self.body.env_params.iter().find(|e| e.local == l)
                && let Some(slot) = self.shape.slots.iter().find(|s| s.hole_id == ep.hole_id)
            {
                if slot.kind == EnvSlotDeliveryKind::DefaultAllocator {
                    saw_default_alloc = true;
                    continue;
                }
                if slot.kind == EnvSlotDeliveryKind::GlobalSingleton {
                    continue;
                }
            }
            let carrier_ty = self.subst_term_concrete(self.body.ty(ea).core);
            let hole_id = slots.len() as u32;
            slots.push(crate::mono::RuntimeEnvSlotSpec::physical(
                &self.fcu.pool,
                hole_id,
                carrier_ty,
            ));
        }
        if slots.is_empty() {
            return if saw_default_alloc {
                RuntimeEnvShapeId::DEFAULT_ALLOCATOR
            } else {
                RuntimeEnvShapeId::EMPTY
            };
        }
        intern_runtime_env_shape(RuntimeEnvShape {
            slots,
            eliminates_alloc_err: false,
            alloc_err_ty: None,
        })
    }

    fn lower_pat_exprs(&mut self, pat: body_ir::PatId) -> Result<(), DiagId> {
        if pat.is_none() || pat.index() >= self.unit.patterns.len() {
            return Ok(());
        }
        if self.unit.pat_exprs.iter().any(|&(p, _)| p == pat) {
            return Ok(());
        }
        match self.unit.patterns.view(pat) {
            PatView::Guard { pattern, condition } => {
                self.lower_pat_exprs(pattern)?;
                if condition.is_some() {
                    let ci = self.lower_expr(condition)?;
                    self.unit.pat_exprs.push((pat, ci));
                }
            }
            PatView::Then { first, value, next } => {
                self.lower_pat_exprs(first)?;
                if value.is_some() {
                    let vi = self.lower_expr(value)?;
                    self.unit.pat_exprs.push((pat, vi));
                }
                self.lower_pat_exprs(next)?;
            }
            PatView::Binding { inner, .. }
            | PatView::Observe { inner, .. }
            | PatView::OptionalPresent(inner)
            | PatView::ErrorResult { inner, .. }
            | PatView::Remap { pattern: inner, .. } => {
                self.lower_pat_exprs(inner)?;
            }
            PatView::Tuple(fs)
            | PatView::TypeTuple(fs)
            | PatView::Variant { fields: fs, .. }
            | PatView::Record { fields: fs, .. }
            | PatView::NominalType { fields: fs, .. }
            | PatView::NormalForm { arguments: fs, .. }
            | PatView::Or(fs) => {
                let items: SmallVec<[body_ir::PatId; 8]> = fs.iter().collect();
                for p in items {
                    self.lower_pat_exprs(p)?;
                }
            }
            PatView::AnonRecord(fs) => {
                let items: SmallVec<[body_ir::PatId; 8]> = fs.iter().map(|(_, p)| p).collect();
                for p in items {
                    self.lower_pat_exprs(p)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Drain any `pending_stmt_temp_drops` accumulated while lowering `inst` into a
    /// `CLEANUP_SCOPE_SYNTHETIC_BIT` `CleanupScope` in reverse LIFO order so conditionally
    /// executed branches (`match` arms, `if` branches, short-circuit RHS, etc.) never leak
    /// uninitialized temporary drop slots to enclosing blocks (issues/0374, issues/0375).
    fn wrap_pending_temp_drops(&mut self, inst: IirId, span: SourceRange) -> IirId {
        if self.pending_stmt_temp_drops.is_empty() || inst.is_none() {
            self.pending_stmt_temp_drops.clear();
            return inst;
        }
        let drops = std::mem::take(&mut self.pending_stmt_temp_drops);
        let inst_ty = self.unit.tys[inst.index()];
        let mut drop_insts: SmallVec<[IirId; 4]> = SmallVec::with_capacity(drops.len());
        for (tmp_loc, tmp_ty) in drops.into_iter().rev() {
            drop_insts.push(self.emit_temp_local_drop(tmp_loc, tmp_ty, span));
        }
        let scope_extra = self.unit.extra.len() as u32;
        self.unit
            .extra
            .push((drop_insts.len() as u32) | CLEANUP_SCOPE_SYNTHETIC_BIT);
        for &d in &drop_insts {
            self.unit.extra.push(d.0);
        }
        self.unit.push_inst(
            IirOp::CleanupScope,
            pack2(inst.0, scope_extra),
            inst_ty,
            span,
        )
    }

    fn lower_isolated_temp_scope(
        &mut self,
        expr: ExprId,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        if expr.is_none() {
            return Ok(IirId::NONE);
        }
        let saved = std::mem::take(&mut self.pending_stmt_temp_drops);
        let res = self.lower_expr(expr);
        let wrapped = match res {
            Ok(id) => Ok(self.wrap_pending_temp_drops(id, span)),
            Err(e) => {
                self.pending_stmt_temp_drops.clear();
                Err(e)
            }
        };
        self.pending_stmt_temp_drops = saved;
        wrapped
    }

    fn lower_isolated_combined_guard(
        &mut self,
        pattern: body_ir::PatId,
        guard: ExprId,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let saved = std::mem::take(&mut self.pending_stmt_temp_drops);
        let res = self.lower_combined_guard(pattern, guard, span);
        let wrapped = match res {
            Ok(id) => Ok(self.wrap_pending_temp_drops(id, span)),
            Err(e) => {
                self.pending_stmt_temp_drops.clear();
                Err(e)
            }
        };
        self.pending_stmt_temp_drops = saved;
        wrapped
    }

    fn lower_combined_guard(
        &mut self,
        pat: body_ir::PatId,
        arm_guard: ExprId,
        _span: SourceRange,
    ) -> Result<IirId, DiagId> {
        self.lower_pat_exprs(pat)?;
        if arm_guard.is_some() {
            self.lower_expr(arm_guard)
        } else {
            Ok(IirId::NONE)
        }
    }

    fn lower_expr_inner(&mut self, expr_id: ExprId) -> Result<IirId, DiagId> {
        let span = self.body.span(expr_id);
        let raw_ty = self.body.ty(expr_id);
        let mut ty = self.subst_type_ref_concrete(raw_ty);
        let view = self.body.expr_view(expr_id);
        // Comptime code-fragment values (`CodeExpr`/`CodePattern`) are fully spliced at elaboration
        // time and carry no runtime representation; erase residual code-typed placeholders to Void.
        if matches!(
            self.fcu.pool.view(ty.core),
            TermData::CodeExpr { .. } | TermData::CodePattern { .. }
        ) {
            ty = TypeRef::from_closed(TermId::VOID);
            if matches!(
                view,
                ExprView::Unit | ExprView::QuoteExpr { .. } | ExprView::Local(_)
            ) {
                return Ok(self.unit.push_inst(IirOp::Unit, 0, ty, span));
            }
        }

        match view {
            // --- A. Literals, locals, functions & frozen values ---
            ExprView::Unit => Ok(self.unit.push_inst(IirOp::Unit, 0, ty, span)),
            ExprView::LitBool(b) => Ok(self.unit.push_inst(IirOp::LitBool, b as u64, ty, span)),
            ExprView::LitChar(c) => Ok(self.unit.push_inst(IirOp::LitChar, c as u64, ty, span)),
            ExprView::LitF16(b) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::F16,
                b as u64,
                crate::llvm_emit::f16_bits_to_f64(b),
                ty,
                span,
            ),
            ExprView::LitBf16(b) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::Bf16,
                b as u64,
                crate::llvm_emit::bf16_bits_to_f64(b),
                ty,
                span,
            ),
            ExprView::LitF32(b) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::F32,
                b as u64,
                f32::from_bits(b) as f64,
                ty,
                span,
            ),
            ExprView::LitF64(b) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::F64,
                b,
                f64::from_bits(b),
                ty,
                span,
            ),
            ExprView::LitI64(v) => {
                if let Some(fp) = Self::float_prim_of_term(&self.fcu.pool, ty.core) {
                    let s = v.to_string();
                    let bits = crate::llvm_emit::decimal_text_to_float_bits(&s, false, fp)
                        .unwrap_or_else(|| crate::llvm_emit::f64_to_float_prim_bits(fp, v as f64));
                    return Ok(self.push_float_lit_bits(fp, bits, ty, span));
                }
                Ok(self.unit.push_inst(IirOp::LitI64, v as u64, ty, span))
            }
            ExprView::LitU64(v) => {
                if let Some(fp) = Self::float_prim_of_term(&self.fcu.pool, ty.core) {
                    let s = v.to_string();
                    let bits = crate::llvm_emit::decimal_text_to_float_bits(&s, false, fp)
                        .unwrap_or_else(|| crate::llvm_emit::f64_to_float_prim_bits(fp, v as f64));
                    return Ok(self.push_float_lit_bits(fp, bits, ty, span));
                }
                Ok(self.unit.push_inst(IirOp::LitU64, v, ty, span))
            }
            ExprView::LitStr(s) => Ok(self.unit.push_inst(IirOp::LitStr, s.0 as u64, ty, span)),
            ExprView::LitSym(s) => Ok(self.unit.push_inst(IirOp::LitSym, s.0 as u64, ty, span)),
            ExprView::LitTerm(t) => {
                let concrete = self.subst_term_concrete(t);
                self.lower_const_term_value(concrete, ty, span)
            }
            ExprView::LitPendingNum {
                spelling,
                is_float,
                negative,
            } => {
                let raw = self.fcu.pool.sym_str(spelling).replace('_', "");
                let float_prim = Self::float_prim_of_term(&self.fcu.pool, ty.core);
                if is_float || float_prim.is_some() {
                    let target_fp = self.machine_float_format(ty, span)?;
                    if let Some(bits) =
                        crate::llvm_emit::decimal_text_to_float_bits(&raw, negative, target_fp)
                    {
                        return Ok(self.push_float_lit_bits(target_fp, bits, ty, span));
                    }
                } else {
                    let (raw_neg, body) = match raw.strip_prefix('-') {
                        Some(rest) => (true, rest),
                        None => (false, raw.as_str()),
                    };
                    let neg = negative ^ raw_neg;
                    let parsed_u128 = if let Some(hex) =
                        body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
                    {
                        u128::from_str_radix(hex, 16).ok()
                    } else if let Some(bin) =
                        body.strip_prefix("0b").or_else(|| body.strip_prefix("0B"))
                    {
                        u128::from_str_radix(bin, 2).ok()
                    } else if let Some(oct) =
                        body.strip_prefix("0o").or_else(|| body.strip_prefix("0O"))
                    {
                        u128::from_str_radix(oct, 8).ok()
                    } else {
                        body.parse::<u128>().ok()
                    };
                    if let Some(mag) = parsed_u128 {
                        if !neg && mag <= u64::MAX as u128 {
                            return Ok(self.unit.push_inst(IirOp::LitU64, mag as u64, ty, span));
                        }
                        if neg && mag <= (i64::MAX as u128) + 1 {
                            let signed_v = (mag as u64).wrapping_neg();
                            return Ok(self.unit.push_inst(IirOp::LitI64, signed_v, ty, span));
                        }
                        let mut bi = semantic_pool::BigIntData::from_u128(mag);
                        bi.negative = neg;
                        let ct = self.fcu.pool.intern_term(
                            self.tid,
                            &TermKey::ValIntBig {
                                negative: bi.negative,
                                limbs: &bi.limbs,
                            },
                        );
                        return Ok(self.unit.push_inst(
                            IirOp::LitConstTerm,
                            ct.0 as u64,
                            ty,
                            span,
                        ));
                    }
                }
                Err(self.emit_lower_error(
                    span,
                    format!(
                        "unresolved pending numeric literal `{}` cannot enter concrete IIR",
                        self.fcu.pool.sym_str(spelling)
                    ),
                ))
            }
            ExprView::Local(l) => {
                if let Some(&ct_val) = self.comptime_param_values.get(&l) {
                    return self.lower_const_term_value(ct_val, ty, span);
                }
                if let Some(ep) = self.body.env_params.iter().find(|e| e.local == l)
                    && let Some(entry) = self.unit.env_delivery_plan.find_by_hole(ep.hole_id)
                {
                    match entry.source {
                        EnvDeliverySource::GlobalSingleton(gid) => {
                            let term = self.fcu.pool.intern_term(self.tid, &TermKey::RuntimeGlobal(gid));
                            return self.lower_const_term_value(term, ty, span);
                        }
                        // Issue 0125 Part 3: aliased duplicate `quote` parameter shares the
                        // physical `IirEnvParam` local of the first witness.
                        EnvDeliverySource::EnvParam(pidx) => {
                            if let Some(phys_ep) = self.unit.env_params.get(pidx as usize)
                                && phys_ep.local != l
                            {
                                return Ok(self.unit.push_inst(
                                    IirOp::Local,
                                    phys_ep.local.0 as u64,
                                    ty,
                                    span,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                // Issue 0088: inherit `RuntimeEnvId` from the local slot when `ExprView::Local`
                // carries runtime holes with an empty `BodyIr` expression env.
                let raw_env_empty = self.body.ty(expr_id).env.is_empty();
                if (ty.env.is_empty() || raw_env_empty)
                    && let Some(meta) = self.unit.locals.get(l.index())
                    && !meta.ty.env.is_empty()
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    ty.env = meta.ty.env;
                }
                Ok(self.unit.push_inst(IirOp::Local, l.0 as u64, ty, span))
            }
            ExprView::Function(decl) => {
                let idx = self.register_callee(MonoKey::monomorphic(decl));
                Ok(self.unit.push_inst(IirOp::FnRef, idx as u64, ty, span))
            }
            ExprView::FunctionInstance {
                declaration,
                arguments,
            } => {
                let subst_args: SmallVec<[TermId; 4]> = self
                    .fcu
                    .pool
                    .term_slice(arguments)
                    .iter()
                    .map(|&a| self.subst_term_concrete(a))
                    .collect();
                let arg_slice = self.fcu.pool.alloc_term_slice(self.tid, &subst_args);
                let idx = self.register_callee(MonoKey::new(
                    declaration,
                    arg_slice,
                    RuntimeEnvShapeId::EMPTY,
                ));
                Ok(self.unit.push_inst(IirOp::FnRef, idx as u64, ty, span))
            }
            ExprView::TraitMethod {
                interface,
                member,
                interface_arguments,
                method_arguments,
                subject,
            } => {
                let concrete_subj = self.subst_type_ref_concrete(subject);
                let mut combined: SmallVec<[TermId; 6]> = SmallVec::new();
                combined.push(concrete_subj.core);
                for a in self.fcu.pool.term_slice(interface_arguments) {
                    combined.push(self.subst_term_concrete(a));
                }
                for a in self.fcu.pool.term_slice(method_arguments) {
                    combined.push(self.subst_term_concrete(a));
                }
                // Record trait dispatch identity in `dispatch_hasher` so distinct impls never merge!
                self.dispatch_hasher.update(b"TRAIT_METHOD");
                crate::mono::hash_decl_canonical(self.fcu, interface, &mut self.dispatch_hasher);
                crate::mono::hash_decl_canonical(self.fcu, member, &mut self.dispatch_hasher);
                for &arg in &combined {
                    crate::mono::hash_term_canonical(self.fcu, arg, &mut self.dispatch_hasher);
                }

                let arg_slice = self.fcu.pool.alloc_term_slice(self.tid, &combined);
                let env_shape = self.infer_env_shape_for_type(concrete_subj);
                let idx = self.register_callee(MonoKey::new(member, arg_slice, env_shape));
                Ok(self.unit.push_inst(IirOp::FnRef, idx as u64, ty, span))
            }
            ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                let concrete = self.subst_term_concrete(tr.core);
                self.lower_const_term_value(concrete, ty, span)
            }
            ExprView::TypeValue(_) => {
                // Pure type values erase to Unit at runtime.
                Ok(self
                    .unit
                    .push_inst(IirOp::Unit, 0, TypeRef::from_closed(TermId::VOID), span))
            }

            // --- B. Optional, Error Results & Algebraic Effects ---
            ExprView::OptionalPresent(inner) => {
                let v = self.lower_expr(inner)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::OptionalPresent, v.0 as u64, ty, span))
            }
            ExprView::OptionalAbsent => Ok(self.unit.push_inst(IirOp::OptionalAbsent, 0, ty, span)),
            ExprView::ErrorConvert { conversion, value } => {
                let v = self.lower_expr(value)?;
                // Strictly separate error transport from algebraic effect Computation wrappers.
                let ty = match self.fcu.pool.view(ty.core) {
                    TermData::Computation { result, .. } => TypeRef::new(result, ty.env),
                    _ => ty,
                };
                // Under DefaultAllocator (`eliminates_alloc_err`), a Failure wrapping `AllocErr`
                // lowers directly to `IirOp::AbortOom` (`builtin.control.runtime_abort()`)!
                if self.shape.eliminates_alloc_err && conversion == ErrorConversion::Failure {
                    let val_ty = self.unit.tys[v.index()].core;
                    if self.apply_alloc_err_policy(val_ty) == TermId::EMPTY_ROW {
                        return Ok(self.unit.push_inst(
                            IirOp::AbortOom,
                            0,
                            TypeRef::from_closed(TermId::NEVER),
                            span,
                        ));
                    }
                }
                // Under DefaultAllocator, if `Success` wraps a value whose outer ErrorResult
                // collapsed to `T`, pass `v` directly through!
                if self.shape.eliminates_alloc_err
                    && conversion == ErrorConversion::Success
                    && !matches!(
                        self.fcu.pool.view(ty.core),
                        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                    )
                {
                    return Ok(v);
                }
                Ok(self.unit.push_inst(
                    IirOp::ErrorWrap,
                    pack_sub(conversion as u8, v.0),
                    ty,
                    span,
                ))
            }
            ExprView::EffectResume(val) => {
                let v = self.lower_expr(val)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::EffectResume, v.0 as u64, ty, span))
            }
            ExprView::EffectComputation { body, effects } => {
                let b = self.lower_expr(body)?;
                let mut ops: SmallVec<[(DeclId, ExtraSlice); 2]> = SmallVec::new();
                for op in effects.iter() {
                    let args: SmallVec<[TermId; 4]> = self
                        .fcu
                        .pool
                        .term_slice(op.arguments)
                        .iter()
                        .map(|&a| self.subst_term_concrete(a))
                        .collect();
                    let slice = self.fcu.pool.alloc_term_slice(self.tid, &args);
                    ops.push((op.declaration, slice));
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(ops.len() as u32);
                for (d, s) in ops {
                    self.unit.extra.extend_from_slice(&[d.0, s.start, s.len]);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::EffectComputation, pack2(b.0, extra_idx), ty, span))
            }
            ExprView::EffectRun { computation, slots } => {
                let c = self.lower_expr(computation)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(slots.len() as u32);
                self.unit.extra.extend_from_slice(slots);
                Ok(self
                    .unit
                    .push_inst(IirOp::EffectRun, pack2(c.0, extra_idx), ty, span))
            }
            ExprView::EffectRequest {
                operation,
                abi,
                allowed_index,
                signature,
                arguments,
            } => {
                let concrete_sig = self.subst_type_ref_concrete(signature);
                let op_args_vec: SmallVec<[TermId; 4]> = self
                    .fcu
                    .pool
                    .term_slice(operation.arguments)
                    .iter()
                    .map(|&a| self.subst_term_concrete(a))
                    .collect();
                let op_args = self.fcu.pool.alloc_term_slice(self.tid, &op_args_vec);
                let mut lowered_args: SmallVec<[IirId; 4]> =
                    SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    lowered_args.push(self.lower_expr(a)?);
                }
                let hoisted = self.hoist_drop_operands_before_suspend(&mut lowered_args, span);
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[
                    operation.declaration.0,
                    op_args.start,
                    op_args.len,
                    concrete_sig.core.0,
                    concrete_sig.env.0,
                    lowered_args.len() as u32,
                ]);
                for a in lowered_args {
                    self.unit.extra.push(a.0);
                }
                let data = pack_flags24(abi as u8, allowed_index & 0x00FF_FFFF, extra_idx);
                let req_id = self.unit.push_inst(IirOp::EffectRequest, data, ty, span);
                Ok(self.wrap_with_hoisted_stmts(hoisted, req_id, ty, span))
            }
            ExprView::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                let comp = self.lower_expr(computation)?;
                let mut handler_offs: Vec<u32> = Vec::with_capacity(handlers.len());
                for hd in handlers.iter() {
                    let op_args_vec: SmallVec<[TermId; 4]> = self
                        .fcu
                        .pool
                        .term_slice(hd.operation.arguments)
                        .iter()
                        .map(|&a| self.subst_term_concrete(a))
                        .collect();
                    let op_args = self.fcu.pool.alloc_term_slice(self.tid, &op_args_vec);
                    let sig = self.subst_type_ref_concrete(hd.signature);
                    if hd.abi == body_ir::EffectAbi::DirectPassing {
                        // Issue 0034 (DP34-B): register `DropGlueRoot` for any droppable
                        // `DirectPassing` handler return type so exiting the handler without
                        // consuming the slot invokes its `Drop` glue.
                        let mut cur = sig.core;
                        for _ in 0..6 {
                            match self.fcu.pool.view(cur) {
                                TermData::Function { result, .. } => {
                                    cur = match self.fcu.pool.view(result) {
                                        TermData::Computation { result: inner, .. } => inner,
                                        _ => result,
                                    };
                                    break;
                                }
                                TermData::PureFunction(inner)
                                | TermData::UnsafeFunction(inner)
                                | TermData::ComptimeFunction(inner)
                                | TermData::AbiFunction { inner, .. }
                                | TermData::NormalFormFunction { inner, .. }
                                | TermData::TypeCore { body: inner, .. } => cur = inner,
                                _ => {
                                    cur = TermId::VOID;
                                    break;
                                }
                            }
                        }
                        if cur != TermId::VOID
                            && cur != TermId::UNIT
                            && !self.is_comptime_erased_type(cur)
                            && term_needs_drop_iir(self.fcu, cur, 0)
                        {
                            let env_shape =
                                if max_runtime_hole_index(&self.fcu.pool, cur, 0).is_some() {
                                    self.infer_env_shape_for_type(TypeRef::new(cur, sig.env))
                                } else {
                                    RuntimeEnvShapeId::EMPTY
                                };
                            self.register_drop_glue(DropGlueRoot::new(cur, env_shape));
                        }
                    }
                    // Issue 0299: register drop glue for droppable handler parameter types
                    // (both individual parameters and the combined tuple scrutinee when > 1)
                    // so wildcard/non-moving handler arms can drop moved effect arguments.
                    {
                        let mut cur = sig.core;
                        let mut param_tys: SmallVec<[TermId; 4]> = SmallVec::new();
                        for _ in 0..6 {
                            match self.fcu.pool.view(cur) {
                                TermData::Function { params, .. } => {
                                    for p in params {
                                        if p.sort == Sort::Runtime {
                                            param_tys.push(p.ty);
                                        }
                                    }
                                    break;
                                }
                                TermData::PureFunction(inner)
                                | TermData::UnsafeFunction(inner)
                                | TermData::ComptimeFunction(inner)
                                | TermData::AbiFunction { inner, .. }
                                | TermData::NormalFormFunction { inner, .. }
                                | TermData::TypeCore { body: inner, .. } => cur = inner,
                                _ => break,
                            }
                        }
                        for &pt in &param_tys {
                            if pt != TermId::VOID
                                && pt != TermId::UNIT
                                && !self.is_comptime_erased_type(pt)
                                && term_needs_drop_iir(self.fcu, pt, 0)
                            {
                                let env_shape =
                                    if max_runtime_hole_index(&self.fcu.pool, pt, 0).is_some() {
                                        self.infer_env_shape_for_type(TypeRef::new(pt, sig.env))
                                    } else {
                                        RuntimeEnvShapeId::EMPTY
                                    };
                                self.register_drop_glue(DropGlueRoot::new(pt, env_shape));
                            }
                        }
                        if param_tys.len() > 1 {
                            let tuple_ty = self
                                .fcu
                                .pool
                                .intern_term(self.tid, &TermKey::Tuple(&param_tys));
                            if term_needs_drop_iir(self.fcu, tuple_ty, 0) {
                                let env_shape = if max_runtime_hole_index(
                                    &self.fcu.pool,
                                    tuple_ty,
                                    0,
                                )
                                .is_some()
                                {
                                    self.infer_env_shape_for_type(TypeRef::new(tuple_ty, sig.env))
                                } else {
                                    RuntimeEnvShapeId::EMPTY
                                };
                                self.register_drop_glue(DropGlueRoot::new(tuple_ty, env_shape));
                            }
                        }
                    }
                    let mut lowered_arms: Vec<(body_ir::PatId, IirId, IirId)> =
                        Vec::with_capacity(hd.arm_count());
                    for arm in hd.arms() {
                        self.lower_pat_exprs(arm.pattern)?;
                        let arm_entry_stmts =
                            self.hoist_arm_entry_drop_flags(arm.pattern, arm.body, None, span);
                        let g = self.lower_isolated_temp_scope(arm.guard, span)?;
                        let mut b = self.lower_isolated_temp_scope(arm.body, span)?;
                        if !arm_entry_stmts.is_empty() {
                            let b_ty = self.unit.tys[b.index()];
                            b = self.wrap_with_hoisted_stmts(arm_entry_stmts, b, b_ty, span);
                        }
                        lowered_arms.push((arm.pattern, g, b));
                    }
                    let abi_word = (hd.abi as u32) | ((hd.is_inline as u32) << 8);
                    let off = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[
                        hd.operation.declaration.0,
                        op_args.start,
                        op_args.len,
                        abi_word,
                        hd.fallback.unwrap_or(u32::MAX),
                        sig.core.0,
                        sig.env.0,
                        lowered_arms.len() as u32,
                    ]);
                    for (pat, g, b) in lowered_arms {
                        self.unit.extra.extend_from_slice(&[pat.0, g.0, b.0]);
                    }
                    handler_offs.push(off);
                }
                let mut outer_ops: SmallVec<[(DeclId, ExtraSlice); 2]> = SmallVec::new();
                for op in outer.iter() {
                    let args_vec: SmallVec<[TermId; 4]> = self
                        .fcu
                        .pool
                        .term_slice(op.arguments)
                        .iter()
                        .map(|&a| self.subst_term_concrete(a))
                        .collect();
                    let slice = self.fcu.pool.alloc_term_slice(self.tid, &args_vec);
                    outer_ops.push((op.declaration, slice));
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(handler_offs.len() as u32);
                self.unit.extra.push(outer_ops.len() as u32);
                self.unit.extra.extend_from_slice(&handler_offs);
                for (d, s) in outer_ops {
                    self.unit.extra.extend_from_slice(&[d.0, s.start, s.len]);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::EffectHandle, pack2(comp.0, extra_idx), ty, span))
            }

            // --- C. Bindings, assignment, control flow, match & calls ---
            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                let saved_temps = std::mem::take(&mut self.pending_stmt_temp_drops);
                let mut stmts: SmallVec<[IirId; 8]> = SmallVec::with_capacity(statements.len());
                for s in statements.iter() {
                    let s_iir = self.lower_expr(s)?;
                    let s_ty = self.unit.tys[s_iir.index()];
                    let s_view = self.body.expr_view(s);
                    let is_bare_rvalue_stmt = !matches!(
                        s_view,
                        ExprView::Let { .. }
                            | ExprView::LetPattern { .. }
                            | ExprView::AssignLocal { .. }
                            | ExprView::AssignPlace { .. }
                            | ExprView::WritePtr { .. }
                            | ExprView::Discard(_)
                            | ExprView::Return(_)
                            | ExprView::Break { .. }
                            | ExprView::Continue(_)
                            | ExprView::Local(_)
                            | ExprView::Unit
                            | ExprView::Block { .. }
                            | ExprView::If { .. }
                            | ExprView::Match { .. }
                            | ExprView::Loop { .. }
                    );
                    if is_bare_rvalue_stmt
                        && !self.is_comptime_erased_type(s_ty.core)
                        && self.term_needs_drop_lower(s_ty.core)
                    {
                        let s_span = self.body.span(s);
                        let tmp = self.alloc_temp_local(s_ty);
                        let let_id = self.unit.push_inst(
                            IirOp::Let,
                            pack2(tmp.0, s_iir.0),
                            TypeRef::from_closed(TermId::VOID),
                            s_span,
                        );
                        stmts.push(let_id);
                        let drop_id = self.emit_temp_local_drop(tmp, s_ty, s_span);
                        stmts.push(drop_id);
                    } else {
                        stmts.push(s_iir);
                    }
                    if !self.pending_stmt_temp_drops.is_empty() {
                        let s_span = self.body.span(s);
                        let drops = std::mem::take(&mut self.pending_stmt_temp_drops);
                        for (tmp_loc, tmp_ty) in drops.into_iter().rev() {
                            let drop_id = self.emit_temp_local_drop(tmp_loc, tmp_ty, s_span);
                            stmts.push(drop_id);
                        }
                    }
                }
                let mut res = self.lower_expr(result)?;
                if !self.pending_stmt_temp_drops.is_empty() {
                    let drops = std::mem::take(&mut self.pending_stmt_temp_drops);
                    let res_ty = if res.is_some() {
                        self.unit.tys[res.index()]
                    } else {
                        ty
                    };
                    let mut drop_insts: SmallVec<[IirId; 4]> = SmallVec::with_capacity(drops.len());
                    for (tmp_loc, tmp_ty) in drops.into_iter().rev() {
                        drop_insts.push(self.emit_temp_local_drop(tmp_loc, tmp_ty, span));
                    }
                    let scope_extra = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .push((drop_insts.len() as u32) | CLEANUP_SCOPE_SYNTHETIC_BIT);
                    for &d in &drop_insts {
                        self.unit.extra.push(d.0);
                    }
                    res = self.unit.push_inst(
                        IirOp::CleanupScope,
                        pack2(res.0, scope_extra),
                        res_ty,
                        span,
                    );
                }
                self.pending_stmt_temp_drops = saved_temps;
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && res.is_some()
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    let res_env = self.unit.tys[res.index()].env;
                    if !res_env.is_empty() {
                        ty.env = res_env;
                    }
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(stmts.len() as u32);
                for s in stmts {
                    self.unit.extra.push(s.0);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::Block, pack2(res.0, extra_idx), ty, span))
            }
            ExprView::Let { binding, value } => {
                let v = self.lower_expr(value)?;
                let v_ty = self.unit.tys[v.index()];
                // Issue 0088 & Issue 0144: propagate runtime-dependent env (and hole-shifted
                // aggregate core type for multi-allocator tuples/closures/records) from RHS onto
                // `binding` so `DropCall` and pattern destructuring resolve exact drop envs.
                let raw_binding_env_empty = self
                    .body
                    .locals
                    .get(binding.index())
                    .is_none_or(|bl| bl.ty.env.is_empty());
                if !v_ty.env.is_empty()
                    && let Some(meta_ty) = self.unit.locals.get(binding.index()).map(|m| m.ty)
                    && (meta_ty.env.is_empty() || raw_binding_env_empty)
                    && self.term_has_runtime_hole(meta_ty.core, 0)
                {
                    self.unit.locals[binding.index()].ty.env = v_ty.env;
                    if v_ty.core != meta_ty.core
                        && matches!(
                            (
                                self.fcu.pool.view(meta_ty.core),
                                self.fcu.pool.view(v_ty.core)
                            ),
                            (TermData::Tuple(_), TermData::Tuple(_))
                                | (TermData::NormalForm { .. }, TermData::NormalForm { .. })
                                | (TermData::Closure { .. }, TermData::Closure { .. })
                                | (TermData::Record(_), TermData::Record(_))
                        )
                    {
                        self.unit.locals[binding.index()].ty.core = v_ty.core;
                    }
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::Let, pack2(binding.0, v.0), ty, span))
            }
            ExprView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let v = self.lower_expr(value)?;
                if matches!(self.body.pat_view(pattern), PatView::Wild)
                    && guard.is_none()
                    && otherwise.is_none()
                {
                    let v_ty = self.unit.tys[v.index()];
                    if !self.is_comptime_erased_type(v_ty.core)
                        && self.term_needs_drop_lower(v_ty.core)
                    {
                        let tmp = self.alloc_temp_local(v_ty);
                        let let_id = self.unit.push_inst(
                            IirOp::Let,
                            pack2(tmp.0, v.0),
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        );
                        let drop_id = self.emit_temp_local_drop(tmp, v_ty, span);
                        let unit_id = self.unit.push_inst(
                            IirOp::Unit,
                            0,
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        );
                        let blk_extra = self.unit.extra.len() as u32;
                        self.unit.extra.extend_from_slice(&[2, let_id.0, drop_id.0]);
                        return Ok(self.unit.push_inst(
                            IirOp::Block,
                            pack2(unit_id.0, blk_extra),
                            ty,
                            span,
                        ));
                    }
                }
                let v_ty = self.unit.tys[v.index()];
                if !v_ty.env.is_empty() {
                    self.propagate_pattern_env(pattern, v_ty);
                }
                let g = self.lower_isolated_combined_guard(pattern, guard, span)?;
                let mut o = self.lower_isolated_temp_scope(otherwise, span)?;
                // Issue 0113 & Issue 0160:
                // - Refutable `let pat = tmp else { ... }` on a droppable temporary must drop
                //   `tmp` when entering `otherwise`, and also on success if `pattern` does not
                //   move any non-Copy binding out of `tmp`.
                // - For ANY non-`Local` rvalue scrutinee whose matched path does NOT run whole
                //   `drop_on_ok` (all irrefutable `let (_, x2) = rvalue;` / `let (_, tag) = ...;`
                //   AND refutable moving `let (_, x2)? = opt else { ... };`), register wildcard
                //   drop glues and mark `drop_wilds = true` so `_` fields never leak or deadlock!
                let is_user_local_scrut = matches!(self.body.expr_view(value), ExprView::Local(_));
                let drop_temp_let_pat = (otherwise.is_some() || g.is_some())
                    && !is_user_local_scrut
                    && (!matches!(self.body.pat_view(pattern), PatView::Binding { .. })
                        || g.is_some())
                    && !self.is_comptime_erased_type(v_ty.core)
                    && self.term_needs_drop_lower(v_ty.core);
                let pat_moves = self.pat_moves_non_copy(pattern);
                let drop_wilds = !is_user_local_scrut && (!drop_temp_let_pat || pat_moves);
                if drop_wilds {
                    self.register_pat_wild_drop_glues(pattern, v_ty, false);
                }
                if drop_temp_let_pat {
                    self.ensure_temp_drop_glue(v_ty);
                    let tmp = self.alloc_temp_local(v_ty);
                    let let_id = self.unit.push_inst(
                        IirOp::Let,
                        pack2(tmp.0, v.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let loc_ref = self.unit.push_inst(IirOp::Local, tmp.0 as u64, v_ty, span);
                    let drop_on_else = self.emit_temp_local_drop(tmp, v_ty, span);
                    let o_ty = self.unit.tys[o.index()];
                    let o_blk_extra = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[1, drop_on_else.0]);
                    o = self.unit.push_inst(
                        IirOp::Block,
                        pack2(o.0, o_blk_extra),
                        o_ty,
                        span,
                    );
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .extend_from_slice(&[loc_ref.0, g.0, o.0, u32::from(drop_wilds)]);
                    let lp_id = self
                        .unit
                        .push_inst(IirOp::LetPattern, pack2(pattern.0, extra_idx), ty, span);
                    let mut stmts_extra: SmallVec<[u32; 4]> = SmallVec::new();
                    stmts_extra.push(let_id.0);
                    let tail = if !pat_moves {
                        stmts_extra.push(lp_id.0);
                        let drop_on_ok = self.emit_temp_local_drop(tmp, v_ty, span);
                        stmts_extra.push(drop_on_ok.0);
                        self.unit.push_inst(
                            IirOp::Unit,
                            0,
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        )
                    } else {
                        lp_id
                    };
                    let blk_extra = self.unit.extra.len() as u32;
                    self.unit.extra.push(stmts_extra.len() as u32);
                    for s in stmts_extra {
                        self.unit.extra.push(s);
                    }
                    return Ok(self
                        .unit
                        .push_inst(IirOp::Block, pack2(tail.0, blk_extra), ty, span));
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit
                    .extra
                    .extend_from_slice(&[v.0, g.0, o.0, u32::from(drop_wilds)]);
                Ok(self
                    .unit
                    .push_inst(IirOp::LetPattern, pack2(pattern.0, extra_idx), ty, span))
            }
            ExprView::AssignLocal { root, value } => {
                let v = self.lower_expr(value)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::AssignLocal, pack2(root.0, v.0), ty, span))
            }
            ExprView::AssignPlace { place, value } => {
                let v = self.lower_expr(value)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(place.root.0);
                self.unit.extra.push(place.field_count() as u32);
                for fld in place.fields() {
                    self.unit.extra.push(fld.owner.to_raw());
                    self.unit.extra.push(fld.index);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::AssignPlace, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let c = self.lower_expr(condition)?;
                // Constant-fold branches whose condition was resolved from a comptime expression
                // (e.g. `T == ArenaAllocator<>` in generic functions forwarding `comptime T: Type`,
                // or `comptime flag: bool`), while keeping literal runtime `if true / if false`
                // lowering both branches for IIR verification.
                let was_lit_bool = matches!(self.body.expr_view(condition), ExprView::LitBool(_));
                if !was_lit_bool && self.unit.ops[c.index()].0 == IirOp::LitBool as u8 {
                    let cond_val = self.unit.data[c.index()] != 0;
                    return if cond_val {
                        self.lower_expr(then_branch)
                    } else if !else_branch.is_none() {
                        self.lower_expr(else_branch)
                    } else {
                        Ok(self.unit.push_inst(IirOp::Unit, 0, ty, span))
                    };
                }
                let t = self.lower_isolated_temp_scope(then_branch, span)?;
                let e = self.lower_isolated_temp_scope(else_branch, span)?;
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    let t_env = self.unit.tys[t.index()].env;
                    if !t_env.is_empty() {
                        ty.env = t_env;
                    } else if e.is_some() {
                        let e_env = self.unit.tys[e.index()].env;
                        if !e_env.is_empty() {
                            ty.env = e_env;
                        }
                    }
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[t.0, e.0]);
                Ok(self
                    .unit
                    .push_inst(IirOp::If, pack2(c.0, extra_idx), ty, span))
            }
            ExprView::Match {
                value,
                match_plan,
                arms_raw,
            } => {
                let v = self.lower_expr(value)?;
                let v_ty = self.unit.tys[v.index()];
                let scrutinee_core = v_ty.core;
                let mut is_error_elim =
                    matches!(self.fcu.pool.view(scrutinee_core), TermData::ErrorResult { .. });
                let mut all_arms_bind_whole = true;
                let mut any_arm_moves_non_copy = false;
                let mut lowered_arms: Vec<(body_ir::PatId, IirId, IirId, bool)> = Vec::new();
                let direct_scrut_local = match self.body.expr_view(value) {
                    ExprView::Local(l) => Some(l),
                    _ => None,
                };
                for arm in ExprView::match_arms(arms_raw) {
                    if !v_ty.env.is_empty() {
                        self.propagate_pattern_env(arm.pattern, v_ty);
                    }
                    let pv = self.unit.patterns.view(arm.pattern);
                    if matches!(pv, PatView::ErrorResult { .. }) {
                        is_error_elim = true;
                    }
                    let arm_moves = self.pat_moves_non_copy(arm.pattern);
                    if !(matches!(pv, PatView::Binding { .. }) && arm_moves) {
                        all_arms_bind_whole = false;
                    }
                    if arm_moves {
                        any_arm_moves_non_copy = true;
                        self.register_pat_wild_drop_glues(arm.pattern, v_ty, false);
                    }
                    let arm_entry_stmts = self.hoist_arm_entry_drop_flags(
                        arm.pattern,
                        arm.body,
                        direct_scrut_local,
                        span,
                    );
                    let g = self.lower_isolated_combined_guard(arm.pattern, arm.guard, span)?;
                    let mut b = self.lower_isolated_temp_scope(arm.body, span)?;
                    if !arm_entry_stmts.is_empty() {
                        let b_ty = self.unit.tys[b.index()];
                        b = self.wrap_with_hoisted_stmts(arm_entry_stmts, b, b_ty, span);
                    }
                    lowered_arms.push((arm.pattern, g, b, arm_moves));
                }
                let all_arms_bind_whole = !lowered_arms.is_empty() && all_arms_bind_whole;
                let any_arm_has_guard = lowered_arms.iter().any(|(_, g, _, _)| g.is_some());
                // Issue 0113, 0164 & 0181: include `ErrorResult` (`is_error_elim`), mixed
                // whole-binding/wildcard temporary scrutinees, and guarded matches so non-moving
                // arms and guard continuation aborts drop temporary `Drop` scrutinees cleanly.
                let drop_temp_scrutinee = (!all_arms_bind_whole || any_arm_has_guard)
                    && !matches!(self.body.expr_view(value), ExprView::Local(_))
                    && !self.is_comptime_erased_type(scrutinee_core)
                    && self.term_needs_drop_lower(scrutinee_core);
                let (scrut_iir, temp_scrut) = if drop_temp_scrutinee {
                    self.ensure_temp_drop_glue(v_ty);
                    let tmp = self.alloc_temp_local(v_ty);
                    let let_id = self.unit.push_inst(
                        IirOp::Let,
                        pack2(tmp.0, v.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let loc_ref = self.unit.push_inst(IirOp::Local, tmp.0 as u64, v_ty, span);
                    (loc_ref, Some((tmp, let_id)))
                } else {
                    (v, None)
                };
                // If any arm moves a non-Copy payload out of the temporary scrutinee (e.g. `x? => ...`
                // on `?Noisy`), do NOT unconditionally drop `tmp` after the whole `Match` (which would
                // double-drop the moved value). Instead, drop `tmp` only inside arms whose pattern does
                // not move a non-Copy binding out (e.g. `null => ...` or `_ => ...`).
                let per_arm_temp_drop = drop_temp_scrutinee && any_arm_moves_non_copy;
                if per_arm_temp_drop
                    && let Some((tmp, _)) = temp_scrut
                {
                    for (_, _, b, arm_moves) in &mut lowered_arms {
                        if !*arm_moves {
                            let drop_id = self.emit_temp_local_drop(tmp, v_ty, span);
                            let scope_extra = self.unit.extra.len() as u32;
                            self.unit
                                .extra
                                .extend_from_slice(&[1 | CLEANUP_SCOPE_SYNTHETIC_BIT, drop_id.0]);
                            let b_ty = self.unit.tys[b.index()];
                            *b = self.unit.push_inst(
                                IirOp::CleanupScope,
                                pack2(b.0, scope_extra),
                                b_ty,
                                span,
                            );
                        }
                    }
                }
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    if let Some(arm_env) = lowered_arms
                        .iter()
                        .map(|(_, _, b, _)| self.unit.tys[b.index()].env)
                        .find(|e| !e.is_empty())
                    {
                        ty.env = arm_env;
                    }
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(match_plan.0);
                self.unit.extra.push(lowered_arms.len() as u32);
                for (p, g, b, _) in lowered_arms {
                    self.unit.extra.extend_from_slice(&[p.0, g.0, b.0]);
                }
                let op = if is_error_elim {
                    IirOp::ErrorElim
                } else {
                    IirOp::Match
                };
                let match_id = self
                    .unit
                    .push_inst(op, pack2(scrut_iir.0, extra_idx), ty, span);
                if let Some((tmp, let_id)) = temp_scrut {
                    let body_id = if per_arm_temp_drop {
                        match_id
                    } else {
                        let drop_id = self.emit_temp_local_drop(tmp, v_ty, span);
                        let scope_extra = self.unit.extra.len() as u32;
                        self.unit
                            .extra
                            .extend_from_slice(&[1 | CLEANUP_SCOPE_SYNTHETIC_BIT, drop_id.0]);
                        self.unit.push_inst(
                            IirOp::CleanupScope,
                            pack2(match_id.0, scope_extra),
                            ty,
                            span,
                        )
                    };
                    let blk_extra = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[1, let_id.0]);
                    Ok(self
                        .unit
                        .push_inst(IirOp::Block, pack2(body_id.0, blk_extra), ty, span))
                } else {
                    Ok(match_id)
                }
            }
            ExprView::Loop { identity, body } => {
                let b = self.lower_isolated_temp_scope(body, span)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::Loop, pack2(identity.0, b.0), ty, span))
            }
            ExprView::Break(label) => {
                Ok(self.unit.push_inst(IirOp::Break, label.0 as u64, ty, span))
            }
            ExprView::Continue(label) => {
                Ok(self
                    .unit
                    .push_inst(IirOp::Continue, label.0 as u64, ty, span))
            }
            ExprView::Return(val) => {
                if val.is_none() {
                    let unit_ty = TypeRef::from_closed(TermId::VOID);
                    let unit_id = self.unit.push_inst(IirOp::Unit, 0, unit_ty, span);
                    let checked_u = self.emit_postcondition_guards(unit_id, span)?;
                    let r_id =
                        self.unit
                            .push_inst(IirOp::Return, IirId::NONE.0 as u64, ty, span);
                    if checked_u == unit_id {
                        Ok(r_id)
                    } else {
                        let stmts_extra = self.unit.extra.len() as u32;
                        self.unit.extra.push(1);
                        self.unit.extra.push(checked_u.0);
                        Ok(self
                            .unit
                            .push_inst(IirOp::Block, pack2(r_id.0, stmts_extra), ty, span))
                    }
                } else {
                    let v = self.lower_isolated_temp_scope(val, span)?;
                    let checked_v = self.emit_postcondition_guards(v, span)?;
                    Ok(self
                        .unit
                        .push_inst(IirOp::Return, checked_v.0 as u64, ty, span))
                }
            }
            ExprView::Discard(e) => {
                let v = self.lower_expr(e)?;
                let v_ty = self.unit.tys[v.index()];
                if !matches!(self.body.expr_view(e), ExprView::Local(_))
                    && !self.is_comptime_erased_type(v_ty.core)
                    && self.term_needs_drop_lower(v_ty.core)
                {
                    let tmp = self.alloc_temp_local(v_ty);
                    let let_id = self.unit.push_inst(
                        IirOp::Let,
                        pack2(tmp.0, v.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let drop_id = self.emit_temp_local_drop(tmp, v_ty, span);
                    let unit_id = self.unit.push_inst(
                        IirOp::Unit,
                        0,
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let blk_extra = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[2, let_id.0, drop_id.0]);
                    return Ok(self.unit.push_inst(
                        IirOp::Block,
                        pack2(unit_id.0, blk_extra),
                        ty,
                        span,
                    ));
                }
                Ok(self.unit.push_inst(IirOp::Discard, v.0 as u64, ty, span))
            }
            ExprView::UnsafeScope(e) => {
                self.unsafe_depth += 1;
                let v_res = self.lower_expr(e);
                self.unsafe_depth -= 1;
                let v = v_res?;
                Ok(self
                    .unit
                    .push_inst(IirOp::UnsafeScope, v.0 as u64, ty, span))
            }
            ExprView::CallSimple { callee, arguments } => {
                let raw_args: SmallVec<[ExprId; 8]> = arguments.iter().collect();
                self.lower_call_common(expr_id, callee, &raw_args, &[], ty, span)
            }
            ExprView::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                // Keep positional alignment with `callee_param_staging`'s `ct_mask`:
                // `lower_call_common` strips `comptime` parameters and extracts their
                // concrete specialization values in exact formal-parameter order.
                let raw_args: SmallVec<[ExprId; 8]> =
                    arguments.iter().map(|a| a.value).collect();
                let raw_envs: SmallVec<[ExprId; 2]> = env_arguments.iter().collect();
                self.lower_call_common(expr_id, callee, &raw_args, &raw_envs, ty, span)
            }
            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
                // Constant-fold deferred `Type.predicates.*` (`family == DeclId(0xFFFF_FFFE)`)
                // after generic monomorphization!
                if family == DeclId(u32::MAX - 1) {
                    let sym = fcu::SymId(variant);
                    if let Some(pname) = self.fcu.pool.try_sym_str(sym) {
                        if let Some(method_name) = pname.strip_prefix("type_predicate_") {
                            let target_ty = inputs.iter().next().and_then(|inp| {
                                self.extract_comptime_arg_term(inp)
                                    .map(|t| self.subst_term_concrete(t))
                            });
                            if let Some(t) = target_ty {
                                let res = match method_name {
                                    "is_optional" => {
                                        Some(matches!(self.fcu.pool.view(t), TermData::Optional(_)))
                                    }
                                    "is_error" => Some(matches!(
                                        self.fcu.pool.view(t),
                                        TermData::ErrorResult { .. }
                                            | TermData::DeferredErrorResult { .. }
                                    )),
                                    "is_pointer" => {
                                        Some(matches!(self.fcu.pool.view(t), TermData::Pointer(_)))
                                    }
                                    "is_tuple" => Some(match self.fcu.pool.view(t) {
                                        TermData::Tuple(_) => true,
                                        TermData::NormalForm { head, .. } => {
                                            self.fcu.protocols.tuple_nf_decl == Some(head)
                                        }
                                        _ => false,
                                    }),
                                    "is_record" | "is_anonymous_record" => {
                                        Some(matches!(self.fcu.pool.view(t), TermData::Record(_)))
                                    }
                                    "has_field" => inputs.iter().nth(1).and_then(|f_inp| {
                                        let fsym =
                                            self.extract_comptime_arg_term(f_inp).and_then(|ft| {
                                                match self.fcu.pool.view(ft) {
                                                    TermData::ValSymbol(s) => Some(s),
                                                    _ => None,
                                                }
                                            })?;
                                        let fname = self.fcu.pool.try_sym_str(fsym);
                                        match self.fcu.pool.view(t) {
                                            TermData::Record(entries) => {
                                                Some(entries.into_iter().any(|(ns, _)| {
                                                    ns == fsym
                                                        || (fname.is_some()
                                                            && self.fcu.pool.try_sym_str(ns)
                                                                == fname)
                                                }))
                                            }
                                            TermData::Nominal { decl, .. } => {
                                                self.fcu.decls.nominals.get(decl.0).map(|hdr| {
                                                    self.fcu
                                                        .pool
                                                        .extra_slice(hdr.fields)
                                                        .chunks_exact(2)
                                                        .any(|chunk| {
                                                            let ns = fcu::SymId(chunk[0]);
                                                            ns == fsym
                                                                || (fname.is_some()
                                                                    && self.fcu.pool.try_sym_str(ns)
                                                                        == fname)
                                                        })
                                                })
                                            }
                                            _ => Some(false),
                                        }
                                    }),
                                    _ => self.fcu.decls.eval_nominal_predicate(method_name, self.fcu.pool.view(t)),
                                };
                                if let Some(b) = res {
                                    return Ok(self.unit.push_inst(
                                        IirOp::LitBool,
                                        b as u64,
                                        ty,
                                        span,
                                    ));
                                }
                            }
                        }
                    }
                }
                // Constant-fold compile-time `Type.*` layout queries (`family == DeclId(0)`,
                // `variant` in `101..=108`) through the single authoritative `semantic_pool::layout` kernel.
                if family == DeclId(0) && (101..=108).contains(&variant) {
                    let raw_ty_arg = inputs.iter().next().and_then(|inp| {
                        self.extract_comptime_arg_term(inp)
                            .map(|t| self.subst_term_concrete(t))
                    });
                    if let Some(target_ty) = raw_ty_arg {
                        let query = match variant {
                            101 => body_ir::TypeLayoutQuery::SizeOf,
                            102 => body_ir::TypeLayoutQuery::AlignOf,
                            103 => body_ir::TypeLayoutQuery::StrideOf,
                            104 => body_ir::TypeLayoutQuery::BitWidthOf,
                            105 => body_ir::TypeLayoutQuery::FieldOffset,
                            106 => body_ir::TypeLayoutQuery::VariantTagOffset,
                            107 => body_ir::TypeLayoutQuery::HasNiche,
                            108 => body_ir::TypeLayoutQuery::NeedsDrop,
                            _ => unreachable!(),
                        };
                        let field_expr = inputs.iter().nth(1);
                        return self.lower_type_layout_query(query, target_ty, field_expr, ty, span);
                    } else {
                        return Err(
                            self.emit_lower_error(span, "expected a concrete type for layout query")
                        );
                    }
                }
                // Lower named runtime builtin intrinsics (`BUILTIN_OP_FAMILY_ID = 0x4249_4C54`),
                // e.g. `.field_ptr'builtin`, `.field_value'builtin`, `.tuple_concat'builtin`,
                // `.construct_struct'builtin`, `.construct_enum'builtin`, `.enum_variant_field_ptr'builtin`.
                if family == DeclId(0x4249_4C54) {
                    let bname = self.fcu.pool.sym_str(fcu::SymId(variant));
                    if bname == "field_ptr" || bname == "field_value" {
                        let mut inp_it = inputs.iter();
                        if let (Some(base_e), Some(name_e)) = (inp_it.next(), inp_it.next()) {
                            let v = self.lower_expr(base_e)?;
                            let val_ty = self.unit.tys[v.index()].core;
                            let inner = match self.fcu.pool.view(val_ty) {
                                TermData::Pointer(p) => p,
                                _ => val_ty,
                            };
                            let field_sym = self.extract_comptime_arg_term(name_e).and_then(|t| {
                                match self.fcu.pool.view(t) {
                                    TermData::ValSymbol(s) => Some(s),
                                    _ => None,
                                }
                            });
                            if let Some(fsym) = field_sym {
                                if let Some((decl, fidx)) =
                                    self.find_named_field_index(inner, fsym)
                                {
                                    let extra_idx = self.unit.extra.len() as u32;
                                    self.unit.extra.extend_from_slice(&[decl.0, fidx]);
                                    let op = if bname == "field_ptr" {
                                        IirOp::PtrField
                                    } else {
                                        IirOp::Field
                                    };
                                    return Ok(self.unit.push_inst(
                                        op,
                                        pack2(v.0, extra_idx),
                                        ty,
                                        span,
                                    ));
                                } else if let TermData::Record(fields) = self.fcu.pool.view(inner) {
                                    let target_name = self.fcu.pool.try_sym_str(fsym);
                                    let found = fields.into_iter().enumerate().find(|(_, (fn_sym, _))| {
                                        *fn_sym == fsym
                                            || (target_name.is_some()
                                                && self.fcu.pool.try_sym_str(*fn_sym) == target_name)
                                    });
                                    if let Some((fidx, _)) = found {
                                        let op = if bname == "field_ptr" {
                                            IirOp::PtrAnonField
                                        } else {
                                            IirOp::AnonField
                                        };
                                        return Ok(self.unit.push_inst(
                                            op,
                                            pack2(v.0, fidx as u32),
                                            ty,
                                            span,
                                        ));
                                    }
                                }
                            }
                        }
                    } else if bname == "tuple_elem_ptr" {
                        let mut inp_it = inputs.iter();
                        if let (Some(base_e), Some(idx_e)) = (inp_it.next(), inp_it.next()) {
                            let v = self.lower_expr(base_e)?;
                            let elem_idx = self.extract_comptime_arg_term(idx_e).and_then(|t| {
                                match self.fcu.pool.view(t) {
                                    TermData::ValInt(bi) => bi.to_u64().map(|x| x as u32),
                                    _ => None,
                                }
                            });
                            if let Some(fidx) = elem_idx {
                                return Ok(self.unit.push_inst(
                                    IirOp::PtrAnonField,
                                    pack2(v.0, fidx),
                                    ty,
                                    span,
                                ));
                            }
                        }
                    } else if bname == "tuple_concat" {
                        let mut inp_it = inputs.iter();
                        if let (Some(lhs_e), Some(rhs_e)) = (inp_it.next(), inp_it.next()) {
                            let lhs_v = self.lower_expr(lhs_e)?;
                            let rhs_v = self.lower_expr(rhs_e)?;
                            let mut items = self.unpack_tuple_value(lhs_v, span);
                            items.extend(self.unpack_tuple_value(rhs_v, span));
                            let item_tys: SmallVec<[TermId; 8]> = items
                                .iter()
                                .map(|it| self.unit.tys[it.index()].core)
                                .collect();
                            let concrete_tup_ty = TypeRef::new(
                                self.fcu
                                    .pool
                                    .intern_term(self.tid, &TermKey::Tuple(&item_tys)),
                                ty.env,
                            );
                            let extra_idx = self.unit.extra.len() as u32;
                            for &it in &items {
                                self.unit.extra.push(it.0);
                            }
                            return Ok(self.unit.push_inst(
                                IirOp::Tuple,
                                pack2(items.len() as u32, extra_idx),
                                concrete_tup_ty,
                                span,
                            ));
                        }
                    } else if bname == "construct_struct" {
                        let mut inp_it = inputs.iter();
                        if let (Some(_s_e), Some(fields_e)) = (inp_it.next(), inp_it.next()) {
                            let fields_v = self.lower_expr(fields_e)?;
                            if let TermData::Nominal { decl, args } = self.fcu.pool.view(ty.core) {
                                let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
                                    return Err(self.emit_lower_error(
                                        span,
                                        "construct_struct target is not a known nominal struct",
                                    ));
                                };
                                if !matches!(
                                    hdr.kind,
                                    DeclKind::Struct | DeclKind::SyntheticStruct
                                ) {
                                    return Err(self.emit_lower_error(
                                        span,
                                        "construct_struct target must be a struct type",
                                    ));
                                }
                                self.register_nominal(ty.core);
                                let items = self.unpack_tuple_value(fields_v, span);
                                let arg_vec: Vec<TermId> = args.into_iter().collect();
                                let expected_fields: Vec<TermId> = self
                                    .fcu
                                    .pool
                                    .extra_slice(hdr.fields)
                                    .chunks_exact(2)
                                    .map(|w| self.subst_nominal_field_term(TermId(w[1]), &arg_vec))
                                    .collect();
                                if items.len() != expected_fields.len() {
                                    return Err(self.emit_lower_error(
                                        span,
                                        format!(
                                            "construct_struct field count mismatch: expected {}, got {}",
                                            expected_fields.len(),
                                            items.len()
                                        ),
                                    ));
                                }
                                for (fi, (&it, &exp_ft)) in
                                    items.iter().zip(expected_fields.iter()).enumerate()
                                {
                                    let got_ft = self.unit.tys[it.index()].core;
                                    if !self.construct_field_type_matches(got_ft, exp_ft) {
                                        return Err(self.emit_lower_error(
                                            span,
                                            format!(
                                                "construct_struct field {fi} type mismatch"
                                            ),
                                        ));
                                    }
                                }
                                let extra_idx = self.unit.extra.len() as u32;
                                self.unit.extra.push(items.len() as u32);
                                for it in items {
                                    self.unit.extra.push(it.0);
                                }
                                return Ok(self.unit.push_inst(
                                    IirOp::Record,
                                    pack2(decl.0, extra_idx),
                                    ty,
                                    span,
                                ));
                            } else {
                                return Err(self.emit_lower_error(
                                    span,
                                    "construct_struct target must be a nominal struct type",
                                ));
                            }
                        }
                    } else if bname == "construct_enum" {
                        let mut inp_it = inputs.iter();
                        if let (Some(_e_e), Some(v_e), Some(fields_e)) =
                            (inp_it.next(), inp_it.next(), inp_it.next())
                        {
                            let Some(v_idx) = self
                                .extract_comptime_arg_term(v_e)
                                .and_then(|t| match self.fcu.pool.view(t) {
                                    TermData::ValInt(bi) => {
                                        bi.to_u64().and_then(|x| u32::try_from(x).ok())
                                    }
                                    _ => None,
                                })
                            else {
                                return Err(self.emit_lower_error(
                                    span,
                                    "construct_enum variant index must be a non-negative comptime integer",
                                ));
                            };
                            let fields_v = self.lower_expr(fields_e)?;
                            if let TermData::Nominal { decl, args } = self.fcu.pool.view(ty.core) {
                                let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
                                    return Err(self.emit_lower_error(
                                        span,
                                        "construct_enum target is not a known nominal enum",
                                    ));
                                };
                                if !matches!(hdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                                    return Err(self.emit_lower_error(
                                        span,
                                        "construct_enum target must be an enum type",
                                    ));
                                }
                                let words = self.fcu.pool.extra_slice(hdr.variants);
                                let v_count = words.first().copied().unwrap_or(0);
                                if v_idx >= v_count {
                                    return Err(self.emit_lower_error(
                                        span,
                                        format!(
                                            "construct_enum variant index {v_idx} out of bounds (variant count {v_count})"
                                        ),
                                    ));
                                }
                                self.register_nominal(ty.core);
                                let items = self.unpack_tuple_value(fields_v, span);
                                let arg_vec: Vec<TermId> = args.into_iter().collect();
                                let expected_fields = crate::llvm_emit::enum_variant_field_terms(
                                    self.fcu, decl, v_idx, &arg_vec,
                                );
                                if items.len() != expected_fields.len() {
                                    return Err(self.emit_lower_error(
                                        span,
                                        format!(
                                            "construct_enum variant {v_idx} field count mismatch: expected {}, got {}",
                                            expected_fields.len(),
                                            items.len()
                                        ),
                                    ));
                                }
                                for (fi, (&it, &exp_ft)) in
                                    items.iter().zip(expected_fields.iter()).enumerate()
                                {
                                    let got_ft = self.unit.tys[it.index()].core;
                                    if !self.construct_field_type_matches(got_ft, exp_ft) {
                                        return Err(self.emit_lower_error(
                                            span,
                                            format!(
                                                "construct_enum variant {v_idx} field {fi} type mismatch"
                                            ),
                                        ));
                                    }
                                }
                                let extra_idx = self.unit.extra.len() as u32;
                                self.unit.extra.push(v_idx);
                                self.unit.extra.push(items.len() as u32);
                                for it in items {
                                    self.unit.extra.push(it.0);
                                }
                                return Ok(self.unit.push_inst(
                                    IirOp::Variant,
                                    pack2(decl.0, extra_idx),
                                    ty,
                                    span,
                                ));
                            } else {
                                return Err(self.emit_lower_error(
                                    span,
                                    "construct_enum target must be a nominal enum type",
                                ));
                            }
                        }
                    } else if bname == "enum_variant_index" {
                        if inputs.len() == 1
                            && let Some(ptr_e) = inputs.iter().next()
                        {
                            let ptr_v = self.lower_expr(ptr_e)?;
                            return Ok(self.unit.push_inst(
                                IirOp::EnumVariantIndex,
                                ptr_v.0 as u64,
                                ty,
                                span,
                            ));
                        }
                    } else if bname == "enum_variant_field_ptr" {
                        let mut inp_it = inputs.iter();
                        if let (Some(e_e), Some(ptr_e), Some(v_e), Some(f_e)) =
                            (inp_it.next(), inp_it.next(), inp_it.next(), inp_it.next())
                        {
                            let ptr_v = self.lower_expr(ptr_e)?;
                            let enum_term = self
                                .extract_comptime_arg_term(e_e)
                                .map(|t| self.subst_term_concrete(t))
                                .unwrap_or_else(|| match self.fcu.pool.view(self.unit.tys[ptr_v.index()].core) {
                                    TermData::Pointer(inner) => inner,
                                    _ => TermId::VOID,
                                });
                            let v_idx = self
                                .extract_comptime_arg_term(v_e)
                                .and_then(|t| match self.fcu.pool.view(t) {
                                    TermData::ValInt(bi) => bi.to_u64(),
                                    _ => None,
                                })
                                .unwrap_or(0);
                            let f_idx = self
                                .extract_comptime_arg_term(f_e)
                                .and_then(|t| match self.fcu.pool.view(t) {
                                    TermData::ValInt(bi) => bi.to_u64(),
                                    _ => None,
                                })
                                .unwrap_or(0);
                            let v_lit = self.unit.push_inst(
                                IirOp::LitU64,
                                v_idx,
                                TypeRef::from_closed(TermId::U64),
                                span,
                            );
                            let f_lit = self.unit.push_inst(
                                IirOp::LitU64,
                                f_idx,
                                TypeRef::from_closed(TermId::U64),
                                span,
                            );
                            let extra_idx = self.unit.extra.len() as u32;
                            self.unit.extra.extend_from_slice(&[
                                family.0,
                                variant,
                                enum_term.0,
                                3u32,
                                ptr_v.0,
                                v_lit.0,
                                f_lit.0,
                            ]);
                            let data = pack_flags24(1u8, 0, extra_idx);
                            return Ok(self.unit.push_inst(IirOp::Intrinsic, data, ty, span));
                        }
                    }
                }
                let mut lowered_inputs: SmallVec<[IirId; 4]> =
                    SmallVec::with_capacity(inputs.len());
                for inp in inputs.iter() {
                    lowered_inputs.push(self.lower_expr(inp)?);
                }
                let concrete_binding = binding.map(|mut b| {
                    b.sig_term = self.subst_term_concrete(b.sig_term);
                    b
                });
                let (flags, op_id, sig_term_raw) = match concrete_binding {
                    Some(b) => (
                        1u8 | ((b.comptime as u8) << 1) | ((b.sig_kind as u8) << 2),
                        b.operation_id & 0x00FF_FFFF,
                        b.sig_term.0,
                    ),
                    None => (0u8, 0u32, TermId::VOID.0),
                };
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[
                    family.0,
                    variant,
                    sig_term_raw,
                    lowered_inputs.len() as u32,
                ]);
                for inp in lowered_inputs {
                    self.unit.extra.push(inp.0);
                }
                let data = pack_flags24(flags, op_id, extra_idx);
                Ok(self.unit.push_inst(IirOp::Intrinsic, data, ty, span))
            }
            ExprView::DynCast {
                value,
                interface,
                interface_arguments,
                subject,
                by_pointer,
                env_arguments,
                ..
            } => {
                let v = self.lower_expr(value)?;
                let concrete_subj = self.subst_type_ref_concrete(subject);
                let iface_args_vec: SmallVec<[TermId; 4]> = self
                    .fcu
                    .pool
                    .term_slice(interface_arguments)
                    .iter()
                    .map(|&a| self.subst_term_concrete(a))
                    .collect();
                let iface_args = self.fcu.pool.alloc_term_slice(self.tid, &iface_args_vec);
                let env_shape = self.infer_env_shape_for_type(concrete_subj);
                let owns_payload = !by_pointer;
                let vtable_idx = self.register_vtable(DynVtableKey {
                    interface,
                    interface_args: iface_args,
                    subject_ty: concrete_subj.core,
                    env_shape,
                    owns_payload,
                });
                let mut env_args: SmallVec<[IirId; 2]> = SmallVec::new();
                for ea in env_arguments.iter() {
                    env_args.push(self.lower_expr(ea)?);
                }
                // Materialize runtime-dependent env arguments carried by `concrete_subj.env`
                // for contextual `%c dyn Trait` objects when HIR left `env_arguments` implicit.
                if env_args.is_empty() && !concrete_subj.env.is_empty() {
                    let atoms: SmallVec<[RuntimeAtom; 4]> = self
                        .fcu
                        .pool
                        .env_atoms(concrete_subj.env)
                        .iter()
                        .copied()
                        .collect();
                    for atom in atoms {
                        let ev = match atom.as_entry() {
                            RuntimeAtomKind::Local { slot, .. }
                                if (slot as usize) < self.unit.locals.len() =>
                            {
                                let loc = LocalIdx(slot);
                                let lty = self.unit.locals[loc.index()].ty;
                                let local_inst =
                                    self.unit.push_inst(IirOp::Local, u64::from(loc.0), lty, span);
                                if matches!(self.fcu.pool.view(lty.core), TermData::Pointer(_)) {
                                    local_inst
                                } else {
                                    let ptr_core = self
                                        .fcu
                                        .pool
                                        .intern_term(self.tid, &TermKey::Pointer(lty.core));
                                    self.unit.push_inst(
                                        IirOp::AddressOf,
                                        u64::from(local_inst.0),
                                        TypeRef::new(ptr_core, lty.env),
                                        span,
                                    )
                                }
                            }
                            RuntimeAtomKind::Bound { param_index, .. } => {
                                let ep_local = self
                                    .unit
                                    .env_params
                                    .iter()
                                    .find(|ep| ep.hole_id == u32::from(param_index))
                                    .or_else(|| self.unit.env_params.get(param_index as usize))
                                    .map(|ep| ep.local);
                                if let Some(loc) = ep_local {
                                    let lty = self.unit.locals[loc.index()].ty;
                                    let local_inst = self.unit.push_inst(
                                        IirOp::Local,
                                        u64::from(loc.0),
                                        lty,
                                        span,
                                    );
                                    if matches!(self.fcu.pool.view(lty.core), TermData::Pointer(_))
                                    {
                                        local_inst
                                    } else {
                                        let ptr_core = self
                                            .fcu
                                            .pool
                                            .intern_term(self.tid, &TermKey::Pointer(lty.core));
                                        self.unit.push_inst(
                                            IirOp::AddressOf,
                                            u64::from(local_inst.0),
                                            TypeRef::new(ptr_core, lty.env),
                                            span,
                                        )
                                    }
                                } else {
                                    self.unit.push_inst(
                                        IirOp::OptionalAbsent,
                                        0,
                                        TypeRef::from_closed(TermId::TY_PTR_U8),
                                        span,
                                    )
                                }
                            }
                            _ => self.unit.push_inst(
                                IirOp::OptionalAbsent,
                                0,
                                TypeRef::from_closed(TermId::TY_PTR_U8),
                                span,
                            ),
                        };
                        env_args.push(ev);
                    }
                }
                // Register every runtime-dispatchable trait method as a callee so `fcu_driver`
                // resolves it to the concrete `impl` method and monomorphizes it automatically.
                let vtable_methods = crate::unit::trait_vtable_methods(self.fcu, interface);
                let mut method_callees: SmallVec<[u32; 8]> =
                    SmallVec::with_capacity(vtable_methods.len());
                if !vtable_methods.is_empty() {
                    let mut combined: SmallVec<[TermId; 6]> =
                        SmallVec::with_capacity(1 + iface_args_vec.len());
                    combined.push(concrete_subj.core);
                    combined.extend_from_slice(&iface_args_vec);
                    let method_arg_slice = self.fcu.pool.alloc_term_slice(self.tid, &combined);
                    for member_decl in vtable_methods {
                        let mkey = MonoKey::new(member_decl, method_arg_slice, env_shape);
                        let callee_idx = self.register_callee(mkey);
                        method_callees.push(callee_idx);
                    }
                }
                let drop_glue_opt =
                    if owns_payload && term_needs_drop_iir(self.fcu, concrete_subj.core, 0) {
                        let dg_idx = self
                            .register_drop_glue(DropGlueRoot::new(concrete_subj.core, env_shape));
                        dg_idx + 1
                    } else {
                        0
                    };
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[
                    vtable_idx,
                    by_pointer as u32,
                    env_args.len() as u32,
                ]);
                for ea in env_args {
                    self.unit.extra.push(ea.0);
                }
                self.unit.extra.push(method_callees.len() as u32);
                for mc in method_callees {
                    self.unit.extra.push(mc);
                }
                self.unit.extra.push(drop_glue_opt);
                Ok(self
                    .unit
                    .push_inst(IirOp::DynCast, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::DynCall {
                receiver,
                interface,
                interface_arguments,
                member,
                by_value_receiver,
                arguments,
                ..
            } => {
                let recv_is_place = self.is_borrowed_place_expr(receiver);
                let recv = self.lower_expr(receiver)?;
                let recv_ty = self.unit.tys[recv.index()];
                let mut args: SmallVec<[IirId; 8]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    args.push(self.lower_expr(a.value)?);
                }
                // Issue 0156: Emit `IirOp::RuntimeCheck` guards at safe non-`verified` `DynCall`
                // sites against the trait method's executable `requires` preconditions, binding
                // non-literal arguments once so side effects are not duplicated.
                let mut guard_prep: SmallVec<[IirId; 8]> = SmallVec::new();
                let hoisted_args = self.hoist_drop_operands_before_suspend(&mut args, span);
                guard_prep.extend(hoisted_args);
                if self.body.header.safety() != Some(body_ir::SafetyLevel::Verified)
                    && self.body.header.safety() != Some(body_ir::SafetyLevel::Unsafe)
                    && self.unsafe_depth == 0
                    && !is_flow_check_elided(self.flow_elisions, expr_id.0)
                {
                    let iface_args_vec: SmallVec<[TermId; 4]> = self
                        .fcu
                        .pool
                        .term_slice(interface_arguments)
                        .iter()
                        .map(|&a| self.subst_term_concrete(a))
                        .collect();
                    let iface_args = if iface_args_vec.is_empty() {
                        ExtraSlice::EMPTY
                    } else {
                        self.fcu.pool.alloc_term_slice(self.tid, &iface_args_vec)
                    };
                    let dyn_callee_key = MonoKey::new(member, iface_args, RuntimeEnvShapeId::EMPTY);
                    self.emit_callee_precondition_guards(
                        dyn_callee_key,
                        &[],
                        true,
                        &mut args,
                        &mut guard_prep,
                        span,
                    );
                }
                if !by_value_receiver
                    && !recv_is_place
                    && crate::unit::trait_object_interface(self.fcu, recv_ty.core).is_some()
                {
                    let tmp = self.alloc_temp_local(recv_ty);
                    let let_id = self.unit.push_inst(
                        IirOp::Let,
                        pack2(tmp.0, recv.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let loc_recv =
                        self.unit
                            .push_inst(IirOp::Local, tmp.0 as u64, recv_ty, span);
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[
                        interface.0,
                        member.0,
                        by_value_receiver as u32,
                        args.len() as u32,
                    ]);
                    for a in args {
                        self.unit.extra.push(a.0);
                    }
                    let call_id = self.unit.push_inst(
                        IirOp::DynCall,
                        pack2(loc_recv.0, extra_idx),
                        ty,
                        span,
                    );
                    let guarded_call = if guard_prep.is_empty() {
                        call_id
                    } else {
                        let g_extra = self.unit.extra.len() as u32;
                        self.unit.extra.push(guard_prep.len() as u32);
                        for s in guard_prep {
                            self.unit.extra.push(s.0);
                        }
                        self.unit
                            .push_inst(IirOp::Block, pack2(call_id.0, g_extra), ty, span)
                    };
                    let drop_id = self.unit.push_inst(
                        IirOp::DropTraitObject,
                        pack2(tmp.0, interface.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let scope_extra = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .extend_from_slice(&[1 | CLEANUP_SCOPE_SYNTHETIC_BIT, drop_id.0]);
                    let scoped_call = self.unit.push_inst(
                        IirOp::CleanupScope,
                        pack2(guarded_call.0, scope_extra),
                        ty,
                        span,
                    );
                    let blk_extra = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[1, let_id.0]);
                    Ok(self.unit.push_inst(
                        IirOp::Block,
                        pack2(scoped_call.0, blk_extra),
                        ty,
                        span,
                    ))
                } else {
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[
                        interface.0,
                        member.0,
                        by_value_receiver as u32,
                        args.len() as u32,
                    ]);
                    for a in args {
                        self.unit.extra.push(a.0);
                    }
                    let call_id = self
                        .unit
                        .push_inst(IirOp::DynCall, pack2(recv.0, extra_idx), ty, span);
                    if guard_prep.is_empty() {
                        Ok(call_id)
                    } else {
                        let blk_extra = self.unit.extra.len() as u32;
                        self.unit.extra.push(guard_prep.len() as u32);
                        for s in guard_prep {
                            self.unit.extra.push(s.0);
                        }
                        Ok(self
                            .unit
                            .push_inst(IirOp::Block, pack2(call_id.0, blk_extra), ty, span))
                    }
                }
            }

            // --- D. Aggregates, fields & closures ---
            ExprView::Tuple(items) => {
                self.lower_seq_op(expr_id, IirOp::Tuple, items.iter(), ty, span)
            }
            ExprView::Array(items) => {
                self.lower_seq_op(expr_id, IirOp::Array, items.iter(), ty, span)
            }
            ExprView::AnonRecord(items) => {
                self.lower_seq_op(expr_id, IirOp::AnonRecord, items.iter(), ty, span)
            }
            ExprView::Record {
                declaration,
                fields,
            } => {
                self.register_nominal(ty.core);
                let mut lowered: SmallVec<[IirId; 4]> = SmallVec::with_capacity(fields.len());
                for f in fields.iter() {
                    lowered.push(self.lower_expr(f)?);
                }
                let hoisted = self.hoist_drop_operands_before_suspend(&mut lowered, span);
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    if let Some(env) = lowered
                        .iter()
                        .map(|f| self.unit.tys[f.index()].env)
                        .find(|e| !e.is_empty())
                    {
                        ty.env = env;
                    }
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(lowered.len() as u32);
                for f in lowered {
                    self.unit.extra.push(f.0);
                }
                let rec_id = self.unit.push_inst(
                    IirOp::Record,
                    pack2(declaration.0, extra_idx),
                    ty,
                    span,
                );
                Ok(self.wrap_with_hoisted_stmts(hoisted, rec_id, ty, span))
            }
            ExprView::VariantUnit { declaration, index } => {
                self.register_nominal(ty.core);
                Ok(self
                    .unit
                    .push_inst(IirOp::VariantUnit, pack2(declaration.0, index), ty, span))
            }
            ExprView::Variant {
                declaration,
                index,
                fields,
            } => {
                self.register_nominal(ty.core);
                if self
                    .fcu
                    .decls
                    .meta(declaration)
                    .is_some_and(|m| m.kind == DeclKind::Union)
                {
                    let val = if let Some(f0) = fields.iter().next() {
                        self.lower_expr(f0)?
                    } else {
                        self.unit
                            .push_inst(IirOp::Unit, 0, TypeRef::from_closed(TermId::VOID), span)
                    };
                    let extra_idx = self.unit.extra.len() as u32;
                    self.unit.extra.push(index);
                    self.unit.extra.push(val.0);
                    return Ok(self.unit.push_inst(
                        IirOp::UnionInit,
                        pack2(declaration.0, extra_idx),
                        ty,
                        span,
                    ));
                }
                let mut lowered: SmallVec<[IirId; 4]> = SmallVec::with_capacity(fields.len());
                for f in fields.iter() {
                    lowered.push(self.lower_expr(f)?);
                }
                let hoisted = self.hoist_drop_operands_before_suspend(&mut lowered, span);
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    if let Some(env) = lowered
                        .iter()
                        .map(|f| self.unit.tys[f.index()].env)
                        .find(|e| !e.is_empty())
                    {
                        ty.env = env;
                    }
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(index);
                self.unit.extra.push(lowered.len() as u32);
                for f in lowered {
                    self.unit.extra.push(f.0);
                }
                let var_id = self.unit.push_inst(
                    IirOp::Variant,
                    pack2(declaration.0, extra_idx),
                    ty,
                    span,
                );
                Ok(self.wrap_with_hoisted_stmts(hoisted, var_id, ty, span))
            }
            ExprView::Field { .. } | ExprView::AnonField { .. } => {
                self.lower_field_projection_chain(expr_id, ty, span)
            }
            ExprView::Closure {
                body,
                parameters,
                captures,
            } => {
                let mut lowered_caps: Vec<(LocalIdx, TypeRef, IirId)> =
                    Vec::with_capacity(captures.len());
                for c in captures.iter() {
                    let mut cap_ty = self.subst_type_ref_concrete(c.ty);
                    let init = self.lower_expr(c.initializer)?;
                    let init_env = if init.is_some() {
                        self.unit.tys[init.index()].env
                    } else {
                        self.unit
                            .locals
                            .get(c.binding.index())
                            .map_or(RuntimeEnvId::EMPTY, |l| l.ty.env)
                    };
                    if (cap_ty.env.is_empty() || c.ty.env.is_empty()) && !init_env.is_empty() {
                        cap_ty.env = init_env;
                    }
                    let raw_cap_local_empty = self
                        .body
                        .locals
                        .get(c.binding.index())
                        .is_none_or(|bl| bl.ty.env.is_empty());
                    if !cap_ty.env.is_empty()
                        && let Some(meta_ty) = self.unit.locals.get(c.binding.index()).map(|m| m.ty)
                        && (meta_ty.env.is_empty() || raw_cap_local_empty)
                        && self.term_has_runtime_hole(meta_ty.core, 0)
                    {
                        self.unit.locals[c.binding.index()].ty.env = cap_ty.env;
                    }
                    lowered_caps.push((c.binding, cap_ty, init));
                }
                // Issue 0088 Defect A & Issue 0144: merge captured runtime-dependent environments
                // with disjoint hole shifting (e.g. `|| { b1 + b2 }` with distinct allocators
                // `a1`, `a2`) onto the closure's `TypeRef` so `DropCall(closure)` frees each
                // capture into its own allocator!
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    let cap_trs: SmallVec<[TypeRef; 8]> =
                        lowered_caps.iter().map(|(_, cty, _)| *cty).collect();
                    let (shifted_caps, merged_env) = self.merge_aggregate_runtime_envs(&cap_trs);
                    if !merged_env.is_empty() {
                        if let TermData::Closure { signature, .. } = self.fcu.pool.view(ty.core) {
                            ty.core = self.fcu.pool.intern_term(
                                self.tid,
                                &TermKey::Closure {
                                    environment: &shifted_caps,
                                    signature,
                                },
                            );
                        }
                        ty.env = merged_env;
                    }
                }
                // The verifier records initial ownership at the literal.
                // Each invocation gets fresh flag storage in the lifted body.
                let mut bindings: SmallVec<[LocalIdx; 4]> = parameters.iter().collect();
                bindings.extend(captures.iter().map(|cap| cap.binding));
                let entry = self.hoist_entry_drop_flags(expr_id, &bindings, None, span);
                self.closure_depth += 1;
                let b_res = self.lower_isolated_temp_scope(body, span);
                self.closure_depth -= 1;
                let b = b_res?;
                let b = self.wrap_with_hoisted_stmts(entry, b, self.unit.tys[b.index()], span);
                let extra_idx = self.unit.extra.len() as u32;
                let is_oneshot = self.oneshot_closure_exprs.contains(&expr_id.0);
                let clen_word = (lowered_caps.len() as u32)
                    | if is_oneshot { 1u32 << 31 } else { 0 };
                self.unit.extra.push(parameters.len() as u32);
                self.unit.extra.push(clen_word);
                for p in parameters.iter() {
                    self.unit.extra.push(p.0);
                }
                for (binding, cap_ty, init) in lowered_caps {
                    self.unit
                        .extra
                        .extend_from_slice(&[binding.0, cap_ty.core.0, cap_ty.env.0, init.0]);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::Closure, pack2(b.0, extra_idx), ty, span))
            }

            // --- E. Scalar arithmetic, comparisons, logic & BitVec ---
            ExprView::IntNeg(e) => {
                let v = self.lower_expr(e)?;
                Ok(self.unit.push_inst(IirOp::IntNeg, v.0 as u64, ty, span))
            }
            ExprView::IntBinary { op, left, right } => {
                // Fold `Type == Type` and `Type != Type` at IIR specialization time (Issue 0005 #3):
                // types have no runtime representation and must never reach LLVM as `icmp` between
                // `LitConstTerm` (`i64`) and `TypeValue` (`{}` zeroinitializer).
                if matches!(op, body_ir::IntegerOp::Equal | body_ir::IntegerOp::NotEqual)
                    && (self.body.ty(left).core == TermId::TYPE
                        || self.body.ty(right).core == TermId::TYPE)
                {
                    let eq = self.compare_type_operands(left, right).ok_or_else(|| {
                        self.emit_lower_error(span, "unresolved type comparison")
                    })?;
                    let res = if op == body_ir::IntegerOp::Equal { eq } else { !eq };
                    return Ok(self.unit.push_inst(IirOp::LitBool, res as u64, ty, span));
                }
                let is_cmp_op = matches!(
                    op,
                    body_ir::IntegerOp::Equal
                        | body_ir::IntegerOp::NotEqual
                        | body_ir::IntegerOp::Less
                        | body_ir::IntegerOp::LessEqual
                        | body_ir::IntegerOp::Greater
                        | body_ir::IntegerOp::GreaterEqual
                );
                let left_ty = self.subst_type_ref_concrete(self.body.ty(left));
                let right_ty = self.subst_type_ref_concrete(self.body.ty(right));
                if is_cmp_op && left_ty.core == TermId::FLOAT && right_ty.core == TermId::FLOAT {
                    return self.lower_comptime_float_result(expr_id, ty, span);
                }
                let l_raw = self.lower_numeric_operand(left, left_ty, right_ty)?;
                let (l, l_tmp) = if is_cmp_op {
                    self.maybe_hoist_temp_drop_operand(left, l_raw, span)
                } else {
                    (l_raw, None)
                };
                let r_raw = self.lower_numeric_operand(right, right_ty, left_ty)?;
                let (r, r_tmp) = if is_cmp_op {
                    self.maybe_hoist_temp_drop_operand(right, r_raw, span)
                } else {
                    (r_raw, None)
                };
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[l.0, r.0]);
                let bin_id = self.unit.push_inst(
                    IirOp::IntBinary,
                    pack_sub(op as u8, extra_idx),
                    ty,
                    span,
                );
                Ok(self.wrap_temp_drop_pair(bin_id, l_tmp, r_tmp, ty, span))
            }
            ExprView::FloatNeg(e) => {
                let v = self.lower_expr(e)?;
                Ok(self.unit.push_inst(IirOp::FloatNeg, v.0 as u64, ty, span))
            }
            ExprView::FloatBinary { op, left, right } => {
                let l = self.lower_numeric_operand(left, self.subst_type_ref_concrete(self.body.ty(left)), ty)?;
                let r = self.lower_numeric_operand(right, self.subst_type_ref_concrete(self.body.ty(right)), ty)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[l.0, r.0]);
                Ok(self.unit.push_inst(
                    IirOp::FloatBinary,
                    pack_sub(op as u8, extra_idx),
                    ty,
                    span,
                ))
            }
            ExprView::ScalarEq(l, r) | ExprView::TemplateEq(l, r) => {
                if self.body.ty(l).core == TermId::TYPE || self.body.ty(r).core == TermId::TYPE {
                    let eq = self.compare_type_operands(l, r).ok_or_else(|| {
                        self.emit_lower_error(span, "unresolved type comparison")
                    })?;
                    return Ok(self.unit.push_inst(IirOp::LitBool, eq as u64, ty, span));
                }
                self.lower_cmp(ScalarCmpOp::Eq, l, r, ty, span)
            }
            ExprView::ScalarLt(l, r) => self.lower_cmp(ScalarCmpOp::Lt, l, r, ty, span),
            ExprView::ScalarLe(l, r) => self.lower_cmp(ScalarCmpOp::Le, l, r, ty, span),
            ExprView::ScalarGt(l, r) => self.lower_cmp(ScalarCmpOp::Gt, l, r, ty, span),
            ExprView::ScalarGe(l, r) => self.lower_cmp(ScalarCmpOp::Ge, l, r, ty, span),
            ExprView::BitEq(l, r) => {
                let lv = self.lower_expr(l)?;
                let rv = self.lower_expr(r)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::BitEq, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::Not(e) => {
                let v = self.lower_expr(e)?;
                if self.unit.ops[v.index()].0 == IirOp::LitBool as u8 {
                    let b = self.unit.data[v.index()] != 0;
                    return Ok(self.unit.push_inst(IirOp::LitBool, (!b) as u64, ty, span));
                }
                Ok(self.unit.push_inst(IirOp::Not, v.0 as u64, ty, span))
            }
            ExprView::And(l, r) => {
                let lv = self.lower_expr(l)?;
                let rv = self.lower_isolated_temp_scope(r, span)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::And, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::Or(l, r) => {
                let lv = self.lower_expr(l)?;
                let rv = self.lower_isolated_temp_scope(r, span)?;
                Ok(self.unit.push_inst(IirOp::Or, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::UnaryConv { op, operand } => {
                if matches!(
                    op,
                    body_ir::UnaryConvOp::PrimitiveConvert
                        | body_ir::UnaryConvOp::ComptimeFloatConvert
                ) && self.subst_type_ref_concrete(self.body.ty(operand)).core == TermId::FLOAT
                    && !matches!(ty.core, TermId::FLOAT | TermId::INTEGER)
                {
                    return self.lower_comptime_float_result(expr_id, ty, span);
                }
                let v = self.lower_expr(operand)?;
                if op == body_ir::UnaryConvOp::PrimitiveConvert && ty.core == TermId::STR {
                    if let Some(crate::IirInstView::LitSym(sym)) = self.unit.inst_view(v) {
                        return Ok(self.unit.push_inst(IirOp::LitStr, sym.0 as u64, ty, span));
                    }
                    if let Some(crate::IirInstView::LitConstTerm(t)) = self.unit.inst_view(v)
                        && let TermData::ValSymbol(sym) = self.fcu.pool.view(t)
                    {
                        return Ok(self.unit.push_inst(IirOp::LitStr, sym.0 as u64, ty, span));
                    }
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::UnaryConv, pack_sub(op as u8, v.0), ty, span))
            }
            ExprView::BitIndex(val, idx) => {
                let v = self.lower_expr(val)?;
                let i = self.lower_expr(idx)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::BitIndex, pack2(v.0, i.0), ty, span))
            }
            ExprView::BitConcat(l, r) => {
                let lv = self.lower_expr(l)?;
                let rv = self.lower_expr(r)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::BitConcat, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::BitSlice { value, start, end } => {
                let v = self.lower_expr(value)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[start, end]);
                Ok(self
                    .unit
                    .push_inst(IirOp::BitSlice, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::BitWindow { value, start, end } => {
                let v = self.lower_expr(value)?;
                let s = self.lower_expr(start)?;
                let e = self.lower_expr(end)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[s.0, e.0]);
                Ok(self
                    .unit
                    .push_inst(IirOp::BitWindow, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::BitAssign {
                place,
                storage_type,
                start,
                end,
                value,
            } => {
                let v = self.lower_expr(value)?;
                let st = self.subst_type_ref_concrete(storage_type);
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[
                    st.core.0,
                    st.env.0,
                    start,
                    end,
                    place.root.0,
                    place.field_count() as u32,
                ]);
                for f in place.fields() {
                    self.unit.extra.push(f.owner.to_raw());
                    self.unit.extra.push(f.index);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::BitAssign, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::BitUpdate {
                place,
                storage_type,
                selections,
                value,
            } => {
                let v = self.lower_expr(value)?;
                let st = self.subst_type_ref_concrete(storage_type);
                let mut iir_sels = Vec::new();
                for sel in selections {
                    let mapped = match sel {
                        body_ir::BitSelection::Static { start, end } => {
                            convert_bit_selection(body_ir::BitSelection::Static { start, end }, |_| {
                                IirId::NONE
                            })
                        }
                        body_ir::BitSelection::Index(e) => {
                            let idx = self.lower_expr(e)?;
                            crate::unit::IirBitSelection::Index(idx)
                        }
                        body_ir::BitSelection::Window { start, end, width } => {
                            let s = self.lower_expr(start)?;
                            let e = self.lower_expr(end)?;
                            crate::unit::IirBitSelection::Window {
                                start: s,
                                end: e,
                                width,
                            }
                        }
                    };
                    iir_sels.push(mapped);
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[
                    st.core.0,
                    st.env.0,
                    place.root.0,
                    place.field_count() as u32,
                    iir_sels.len() as u32,
                ]);
                for f in place.fields() {
                    self.unit.extra.push(f.owner.to_raw());
                    self.unit.extra.push(f.index);
                }
                encode_iir_bit_selections(&mut self.unit.extra, &iir_sels);
                Ok(self
                    .unit
                    .push_inst(IirOp::BitUpdate, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::BitWritePtr {
                pointer,
                selections,
                value,
            } => {
                let ptr = self.lower_expr(pointer)?;
                let v = self.lower_expr(value)?;
                let mut iir_sels = Vec::new();
                for sel in selections {
                    let mapped = match sel {
                        body_ir::BitSelection::Static { start, end } => {
                            crate::unit::IirBitSelection::Static { start, end }
                        }
                        body_ir::BitSelection::Index(e) => {
                            let idx = self.lower_expr(e)?;
                            crate::unit::IirBitSelection::Index(idx)
                        }
                        body_ir::BitSelection::Window { start, end, width } => {
                            let s = self.lower_expr(start)?;
                            let e = self.lower_expr(end)?;
                            crate::unit::IirBitSelection::Window {
                                start: s,
                                end: e,
                                width,
                            }
                        }
                    };
                    iir_sels.push(mapped);
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit
                    .extra
                    .extend_from_slice(&[v.0, iir_sels.len() as u32]);
                encode_iir_bit_selections(&mut self.unit.extra, &iir_sels);
                Ok(self
                    .unit
                    .push_inst(IirOp::BitWritePtr, pack2(ptr.0, extra_idx), ty, span))
            }

            // --- F. Runtime Pointers ---
            ExprView::AddressOf(e) => {
                let v = self.lower_expr(e)?;
                let v_ty = self.unit.tys[v.index()];
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && !v_ty.env.is_empty()
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    ty.env = v_ty.env;
                }
                if is_rvalue_temp_body_expr(self.body, e)
                    && !self.is_comptime_erased_type(v_ty.core)
                    && self.term_needs_drop_lower(v_ty.core)
                {
                    let tmp = self.alloc_temp_local(v_ty);
                    let let_id = self.unit.push_inst(
                        IirOp::Let,
                        pack2(tmp.0, v.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let loc_ref = self.unit.push_inst(IirOp::Local, tmp.0 as u64, v_ty, span);
                    let addr = self
                        .unit
                        .push_inst(IirOp::AddressOf, loc_ref.0 as u64, ty, span);
                    self.pending_stmt_temp_drops.push((tmp, v_ty));
                    let blk_extra = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[1, let_id.0]);
                    return Ok(self.unit.push_inst(
                        IirOp::Block,
                        pack2(addr.0, blk_extra),
                        ty,
                        span,
                    ));
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::AddressOf, v.0 as u64, ty, span))
            }
            ExprView::ConstAddress { declaration, value } => {
                let v = self.lower_expr(value)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::ConstAddr, pack2(declaration.0, v.0), ty, span))
            }
            ExprView::StaticAddress(decl) => {
                self.register_static(decl);
                Ok(self
                    .unit
                    .push_inst(IirOp::StaticAddr, decl.0 as u64, ty, span))
            }
            ExprView::ReadPtr(e) => {
                let v = self.lower_expr(e)?;
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    let v_env = self.unit.tys[v.index()].env;
                    if !v_env.is_empty() {
                        ty.env = v_env;
                    }
                }
                Ok(self.unit.push_inst(IirOp::ReadPtr, v.0 as u64, ty, span))
            }
            ExprView::WritePtr { pointer, value } => {
                let p = self.lower_expr(pointer)?;
                let v = self.lower_expr(value)?;
                let v_ty = self.unit.tys[v.index()];
                if self.unsafe_depth == 0
                    && !self.is_comptime_erased_type(v_ty.core)
                    && self.term_needs_drop_lower(v_ty.core)
                {
                    // Per `docs/resource-management/bindings.md` ("覆盖赋值"): safe dereference
                    // overwrite (`p.* = new_val`) evaluates `p` and `new_val`, drops the old
                    // value at `*p`, then writes `new_val`.
                    let p_ty = self.unit.tys[p.index()];
                    let tmp_p = self.alloc_temp_local(p_ty);
                    let tmp_v = self.alloc_temp_local(v_ty);
                    let let_p = self.unit.push_inst(
                        IirOp::Let,
                        pack2(tmp_p.0, p.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let let_v = self.unit.push_inst(
                        IirOp::Let,
                        pack2(tmp_v.0, v.0),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let p_for_drop =
                        self.unit
                            .push_inst(IirOp::Local, tmp_p.0 as u64, p_ty, span);
                    let drop_env_shape =
                        if max_runtime_hole_index(&self.fcu.pool, v_ty.core, 0).is_some() {
                            self.infer_env_shape_for_type(v_ty)
                        } else {
                            RuntimeEnvShapeId::EMPTY
                        };
                    let glue_idx =
                        self.register_drop_glue(DropGlueRoot::new(v_ty.core, drop_env_shape));
                    let drop_extra = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .extend_from_slice(&[p_for_drop.0, v_ty.core.0, glue_idx]);
                    let drop_old = self.unit.push_inst(
                        IirOp::DropCallPtr,
                        pack_sub(CleanupActionKind::InvokeDrop as u8, drop_extra),
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    let p_for_write =
                        self.unit
                            .push_inst(IirOp::Local, tmp_p.0 as u64, p_ty, span);
                    let v_for_write =
                        self.unit
                            .push_inst(IirOp::Local, tmp_v.0 as u64, v_ty, span);
                    let write_id = self.unit.push_inst(
                        IirOp::WritePtr,
                        pack2(p_for_write.0, v_for_write.0),
                        ty,
                        span,
                    );
                    let blk_extra = self.unit.extra.len() as u32;
                    self.unit
                        .extra
                        .extend_from_slice(&[3, let_p.0, let_v.0, drop_old.0]);
                    return Ok(self.unit.push_inst(
                        IirOp::Block,
                        pack2(write_id.0, blk_extra),
                        ty,
                        span,
                    ));
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::WritePtr, pack2(p.0, v.0), ty, span))
            }
            ExprView::PtrField {
                pointer,
                declaration,
                index,
            } => {
                let p = self.lower_expr(pointer)?;
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    let p_env = self.unit.tys[p.index()].env;
                    if !p_env.is_empty() {
                        ty.env = p_env;
                    }
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[declaration.0, index]);
                Ok(self
                    .unit
                    .push_inst(IirOp::PtrField, pack2(p.0, extra_idx), ty, span))
            }
            ExprView::PtrAnonField { pointer, index, .. } => {
                let p = self.lower_expr(pointer)?;
                if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
                    && self.term_has_runtime_hole(ty.core, 0)
                {
                    let p_env = self.unit.tys[p.index()].env;
                    if !p_env.is_empty() {
                        ty.env = p_env;
                    }
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::PtrAnonField, pack2(p.0, index), ty, span))
            }

            // --- I. Verification predicates & spec ops (elided zero-copy via flow_elisions!) ---
            ExprView::Predicate {
                kind, condition, ..
            } => match kind {
                PredicateKind::Check | PredicateKind::Require => {
                    let cond = self.lower_expr(condition)?;
                    if is_flow_check_elided(self.flow_elisions, expr_id.0) {
                        // Proven check elision: preserve condition side effects & evaluation order,
                        // emit zero runtime trap (`04-downstream-no-package.md` §3.1)!
                        Ok(self.unit.push_inst(
                            IirOp::Discard,
                            cond.0 as u64,
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        ))
                    } else {
                        Ok(self.unit.push_inst(
                            IirOp::RuntimeCheck,
                            cond.0 as u64,
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        ))
                    }
                }
                PredicateKind::Ensure => Ok(self.unit.push_inst(
                    IirOp::Unit,
                    0,
                    TypeRef::from_closed(TermId::VOID),
                    span,
                )),
            },
            ExprView::TypeLayout { query, operand } => {
                if query == body_ir::TypeLayoutQuery::FieldOffset {
                    let subj_term = self.extract_type_operand(operand);
                    if let TermData::ValTuple(items) = self.fcu.pool.view(subj_term)
                        && items.len() == 2
                    {
                        let field_sym = match self.fcu.pool.view(items[1]) {
                            TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                            _ => None,
                        };
                        if let Some(fsym) = field_sym {
                            let mut world = FcuLayoutWorld::new(self.fcu, self.tid);
                            let mut fuel = 100_000usize;
                            let off = compute_field_offset(&mut world, items[0], fsym, &mut fuel)
                                .map_err(|e| {
                                self.emit_lower_error(span, format!("layout query failed: {e}"))
                            })?;
                            return Ok(self.unit.push_inst(IirOp::LitU64, off, ty, span));
                        }
                    }
                    return Err(
                        self.emit_lower_error(span, "unresolved field in Type.field_offset_of")
                    );
                }
                let subj = self.extract_type_operand(operand);
                self.lower_type_layout_query(query, subj, None, ty, span)
            }
            ExprView::TypeEqual(l, r) => {
                let eq = self.compare_type_operands(l, r).ok_or_else(|| {
                    self.emit_lower_error(span, "unresolved type comparison")
                })?;
                Ok(self.unit.push_inst(IirOp::LitBool, eq as u64, ty, span))
            }
            ExprView::NamedField { value, name } => {
                let raw_val_ty = self.subst_type_ref_concrete(self.body.ty(value)).core;
                if matches!(self.fcu.pool.view(raw_val_ty), TermData::Pointer(_)) {
                    let v = self.lower_expr(value)?;
                    let val_ty = self.unit.tys[v.index()].core;
                    let inner = match self.fcu.pool.view(val_ty) {
                        TermData::Pointer(p) => p,
                        _ => val_ty,
                    };
                    if let Some((decl, fidx)) = self.find_named_field_index(inner, name) {
                        if ty.env.is_empty() && self.term_has_runtime_hole(ty.core, 0) {
                            let v_env = self.unit.tys[v.index()].env;
                            if !v_env.is_empty() {
                                ty.env = v_env;
                            }
                        }
                        let extra_idx = self.unit.extra.len() as u32;
                        self.unit.extra.extend_from_slice(&[decl.0, fidx]);
                        Ok(self
                            .unit
                            .push_inst(IirOp::PtrField, pack2(v.0, extra_idx), ty, span))
                    } else {
                        Ok(self.unit.push_inst(IirOp::Unit, 0, ty, span))
                    }
                } else {
                    self.lower_field_projection_chain(expr_id, ty, span)
                }
            }
            ExprView::AssertReachability { value, .. } => self.lower_expr(value),
            ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(_, _)
            | ExprView::MemSeparated(_, _)
            | ExprView::MemSubView(_, _)
            | ExprView::QuoteExpr { .. } => Ok(self.unit.push_inst(
                IirOp::Unit,
                0,
                TypeRef::from_closed(TermId::VOID),
                span,
            )),

            // --- Comptime-only / unreduced ops that MUST NOT survive into runtime IIR ---
            other => Err(self.emit_lower_error(
                span,
                format!(
                    "unreduced comptime/staged expression {:?} cannot be lowered into concrete runtime IIR",
                    other
                ),
            )),
        }
    }

    fn lower_type_layout_query(
        &mut self,
        query: body_ir::TypeLayoutQuery,
        target_ty: TermId,
        field_expr: Option<ExprId>,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        if target_ty == TermId::ANY_TYPE
            || matches!(
                self.fcu.pool.view(target_ty),
                TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. }
            )
        {
            return Err(self.emit_lower_error(span, "unresolved layout subject"));
        }
        let mut world = FcuLayoutWorld::new(self.fcu, self.tid);
        let mut fuel = 100_000usize;
        match query {
            body_ir::TypeLayoutQuery::SizeOf => {
                let layout = compute_layout(&mut world, target_ty, &mut fuel).map_err(|e| {
                    self.emit_lower_error(span, format!("layout query failed: {e}"))
                })?;
                Ok(self.unit.push_inst(IirOp::LitU64, layout.size, ty, span))
            }
            body_ir::TypeLayoutQuery::AlignOf => {
                let layout = compute_layout(&mut world, target_ty, &mut fuel).map_err(|e| {
                    self.emit_lower_error(span, format!("layout query failed: {e}"))
                })?;
                Ok(self
                    .unit
                    .push_inst(IirOp::LitU64, layout.align.max(1), ty, span))
            }
            body_ir::TypeLayoutQuery::StrideOf => {
                let stride = compute_stride(&mut world, target_ty, &mut fuel).map_err(|e| {
                    self.emit_lower_error(span, format!("layout query failed: {e}"))
                })?;
                Ok(self.unit.push_inst(IirOp::LitU64, stride, ty, span))
            }
            body_ir::TypeLayoutQuery::BitWidthOf => {
                let bits = compute_bit_width(&mut world, target_ty, &mut fuel).map_err(|e| {
                    self.emit_lower_error(span, format!("layout query failed: {e}"))
                })?;
                Ok(self.unit.push_inst(IirOp::LitU64, bits, ty, span))
            }
            body_ir::TypeLayoutQuery::FieldOffset => {
                let field_sym = field_expr.and_then(|f_inp| match self.body.expr_view(f_inp) {
                    ExprView::LitSym(s) => Some(s),
                    ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                        match self.fcu.pool.view(tr.core) {
                            TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                            _ => None,
                        }
                    }
                    ExprView::LitTerm(t) => match self.fcu.pool.view(t) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => Some(s),
                        _ => None,
                    },
                    _ => None,
                });
                let Some(fsym) = field_sym else {
                    return Err(
                        self.emit_lower_error(span, "unresolved field in Type.field_offset_of")
                    );
                };
                let offset =
                    compute_field_offset(&mut world, target_ty, fsym, &mut fuel).map_err(|e| {
                        self.emit_lower_error(span, format!("layout query failed: {e}"))
                    })?;
                Ok(self.unit.push_inst(IirOp::LitU64, offset, ty, span))
            }
            body_ir::TypeLayoutQuery::VariantTagOffset => {
                let _ = compute_layout(&mut world, target_ty, &mut fuel).map_err(|e| {
                    self.emit_lower_error(span, format!("layout query failed: {e}"))
                })?;
                if matches!(self.fcu.pool.view(ty.core), TermData::Optional(_)) {
                    let zero = self.unit.push_inst(
                        IirOp::LitU64,
                        0,
                        TypeRef::from_closed(TermId::USIZE),
                        span,
                    );
                    Ok(self
                        .unit
                        .push_inst(IirOp::OptionalPresent, zero.0 as u64, ty, span))
                } else {
                    Ok(self.unit.push_inst(IirOp::LitU64, 0, ty, span))
                }
            }
            body_ir::TypeLayoutQuery::HasNiche => {
                let has_niche =
                    compute_has_niche(&mut world, target_ty, &mut fuel).map_err(|e| {
                        self.emit_lower_error(span, format!("layout query failed: {e}"))
                    })?;
                Ok(self
                    .unit
                    .push_inst(IirOp::LitBool, has_niche as u64, ty, span))
            }
            body_ir::TypeLayoutQuery::NeedsDrop => {
                let needs = compute_needs_drop(&mut world, target_ty, &mut fuel).map_err(|e| {
                    self.emit_lower_error(span, format!("layout query failed: {e}"))
                })?;
                Ok(self.unit.push_inst(IirOp::LitBool, needs as u64, ty, span))
            }
        }
    }

    fn find_alloc_err_term(&self) -> Option<TermId> {
        let count = self.fcu.decls.decl_count();
        let has_builtins = fcu_has_registered_builtin_packages(self.fcu);
        for raw in 0..count {
            let d = DeclId(raw);
            if let Some(meta) = self.fcu.decls.meta(d)
                && matches!(meta.kind, fcu::DeclKind::Enum | fcu::DeclKind::Struct)
                && (!has_builtins || is_builtin_package(self.fcu, meta.pkg))
                && matches!(
                    self.fcu.cold_meta.decl_path(d).as_deref(),
                    Some("std.AllocErr" | "std.mem.AllocErr" | "builtin.AllocErr")
                )
            {
                return Some(
                    self.fcu
                        .pool
                        .intern_term(self.tid, &TermKey::Nominal { decl: d, args: &[] }),
                );
            }
        }
        None
    }

    fn infer_return_ty_from_returns(&self, root: IirId) -> Option<TypeRef> {
        use crate::unit::IirInstView;
        let mut stack: SmallVec<[IirId; 32]> = SmallVec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        stack.push(root);
        while let Some(id) = stack.pop() {
            if !id.is_some() || !seen.insert(id) {
                continue;
            }
            let Some(view) = self.unit.inst_view(id) else {
                continue;
            };
            match view {
                IirInstView::Return(v) => {
                    if v.is_some() {
                        let vt = self.unit.tys[v.index()];
                        if !matches!(vt.core, TermId::VOID | TermId::NEVER | TermId::ANY_TYPE)
                            && !self.term_has_pending_comptime(vt.core)
                        {
                            return Some(vt);
                        }
                    }
                }
                IirInstView::Block { stmts, result } => {
                    stack.push(result);
                    for s in stmts {
                        stack.push(s);
                    }
                }
                IirInstView::If {
                    cond,
                    then_br,
                    else_br,
                } => {
                    stack.push(cond);
                    stack.push(then_br);
                    stack.push(else_br);
                }
                IirInstView::Match { value, arms, .. }
                | IirInstView::ErrorElim { value, arms, .. } => {
                    stack.push(value);
                    for arm in arms {
                        stack.push(arm.guard);
                        stack.push(arm.body);
                    }
                }
                IirInstView::Loop { body, .. }
                | IirInstView::UnsafeScope(body)
                | IirInstView::Discard(body)
                | IirInstView::EffectComputation { body, .. } => {
                    stack.push(body);
                }
                IirInstView::CleanupScope { body, .. } => {
                    stack.push(body);
                }
                IirInstView::EffectHandle {
                    computation,
                    handlers,
                    ..
                } => {
                    stack.push(computation);
                    for h in handlers {
                        for arm in h.arms {
                            stack.push(arm.guard);
                            stack.push(arm.body);
                        }
                    }
                }
                IirInstView::Let { value, .. }
                | IirInstView::LetPattern { value, .. }
                | IirInstView::AssignLocal { value, .. } => {
                    stack.push(value);
                }
                IirInstView::Closure { .. } => {}
                _ => {}
            }
        }
        None
    }

    fn concrete_sig_return_type(&self) -> Option<TermId> {
        let sig = self.fcu.decls.sigs.get(self.key.decl.0)?;
        let mut cur = sig.sig;
        for _ in 0..4 {
            match self.fcu.pool.view(cur) {
                TermData::PureFunction(inner)
                | TermData::UnsafeFunction(inner)
                | TermData::ComptimeFunction(inner)
                | TermData::AbiFunction { inner, .. }
                | TermData::NormalFormFunction { inner, .. } => cur = inner,
                TermData::Function { result, .. } => {
                    let clause_args: &[TermId] =
                        self.type_args.get(self.clause_arg_offset..).unwrap_or(&[]);
                    let shifted = if clause_args.is_empty() {
                        result
                    } else {
                        subst_term(&self.fcu.pool, self.tid, result, 1, clause_args)
                    };
                    let sub = self.subst_term_concrete(shifted);
                    if sub != TermId::ANY_TYPE && !self.term_has_pending_comptime(sub) {
                        return Some(sub);
                    }
                    return None;
                }
                _ => break,
            }
        }
        None
    }

    fn callee_param_staging(
        &self,
        callee_decl: DeclId,
    ) -> (usize, SmallVec<[bool; 8]>, SmallVec<[bool; 8]>) {
        let Some(sig) = self.fcu.decls.sigs.get(callee_decl.0) else {
            return (0, SmallVec::new(), SmallVec::new());
        };
        let clause_count = self.fcu.pool.extra_slice(sig.type_params).len() / 4;
        let mut cur = sig.sig;
        for _ in 0..4 {
            match self.fcu.pool.view(cur) {
                TermData::PureFunction(inner)
                | TermData::UnsafeFunction(inner)
                | TermData::ComptimeFunction(inner)
                | TermData::AbiFunction { inner, .. }
                | TermData::NormalFormFunction { inner, .. } => cur = inner,
                TermData::Function { params, .. } => {
                    let mut ct_mask = SmallVec::with_capacity(params.len());
                    let mut dep_ty_mask = SmallVec::with_capacity(params.len());
                    for p in params {
                        let is_ct = p.sort != Sort::Runtime;
                        let is_dep_ty = !is_ct
                            && (p.ty == TermId::ANY_TYPE
                                || matches!(
                                    self.fcu.pool.view(p.ty),
                                    TermData::ComptimeCall { .. }
                                ));
                        ct_mask.push(is_ct);
                        dep_ty_mask.push(is_dep_ty);
                    }
                    return (clause_count, ct_mask, dep_ty_mask);
                }
                _ => break,
            }
        }
        (clause_count, SmallVec::new(), SmallVec::new())
    }

    fn extract_comptime_arg_term(&self, expr: ExprId) -> Option<TermId> {
        let pool = &self.fcu.pool;
        match self.body.expr_view(expr) {
            ExprView::LitStr(s) => Some(pool.intern_term(self.tid, &TermKey::ValString(s))),
            ExprView::LitSym(s) => Some(pool.intern_term(self.tid, &TermKey::ValSymbol(s))),
            ExprView::LitBool(b) => Some(pool.intern_term(self.tid, &TermKey::ValBool(b))),
            ExprView::LitChar(c) => Some(pool.intern_term(self.tid, &TermKey::ValChar(c))),
            ExprView::LitU64(u) => {
                let bi = semantic_pool::BigIntData::from_u128(u as u128);
                if let Some(i32_v) = bi.to_i32() {
                    Some(pool.intern_term(self.tid, &TermKey::ValIntI32(i32_v)))
                } else {
                    Some(pool.intern_term(
                        self.tid,
                        &TermKey::ValIntBig {
                            negative: bi.negative,
                            limbs: &bi.limbs,
                        },
                    ))
                }
            }
            ExprView::LitI64(i) => {
                let bi = semantic_pool::BigIntData::from_i128(i as i128);
                if let Some(i32_v) = bi.to_i32() {
                    Some(pool.intern_term(self.tid, &TermKey::ValIntI32(i32_v)))
                } else {
                    Some(pool.intern_term(
                        self.tid,
                        &TermKey::ValIntBig {
                            negative: bi.negative,
                            limbs: &bi.limbs,
                        },
                    ))
                }
            }
            ExprView::LitTerm(t) => Some(self.subst_term_concrete(t)),
            ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) | ExprView::TypeValue(tr) => {
                Some(self.subst_term_concrete(tr.core))
            }
            ExprView::Intrinsic {
                family,
                variant,
                inputs,
                ..
            } if family == DeclId(0) && variant == 109 => inputs
                .iter()
                .next()
                .map(|inp| self.subst_term_concrete(self.body.ty(inp).core)),
            ExprView::Local(l) => self.resolve_comptime_local_term(l),
            _ => self.eval_comptime_arg_via_vm(expr),
        }
    }

    fn resolve_comptime_local_term(&self, l: LocalIdx) -> Option<TermId> {
        if let Some(&ct_val) = self.comptime_param_values.get(&l) {
            return Some(self.subst_term_concrete(ct_val));
        }
        // Fallback: if `l` is a `COMPTIME_REF` param not in `comptime_param_values`,
        // forward its bound comptime value from `self.type_args`.
        let param_count = (self.body.header.param_count as usize).min(self.body.locals.len());
        if l.index() < param_count
            && self.body.locals[l.index()]
                .flags
                .contains(LocalFlags::COMPTIME_REF)
        {
            let ct_ord_idx = self.body.locals[..l.index()]
                .iter()
                .filter(|loc| loc.flags.contains(LocalFlags::COMPTIME_REF))
                .count();
            let caller_clauses = self
                .fcu
                .decls
                .sigs
                .get(self.key.decl.0)
                .map_or(0, |s| self.fcu.pool.extra_slice(s.type_params).len() / 4);
            return self
                .type_args
                .get(caller_clauses + ct_ord_idx)
                .copied()
                .map(|t| self.subst_term_concrete(t));
        }
        None
    }

    /// Evaluate any general comptime argument expression in `self.body` through the
    /// unified [`comptime_vm::ComptimeVm`] (Tier-0 for the sub-expression, auto-tier for
    /// called `pure comptime fn`s), injecting the active instantiation's comptime parameter
    /// bindings and generic type arguments into the VM frame.
    fn eval_comptime_arg_via_vm(&self, expr: ExprId) -> Option<TermId> {
        let mut sub_body = self.body.to_owned();
        sub_body.root = expr;
        // Enclosing runtime function contracts belong to the full function, not this sub-expression.
        sub_body.contracts.preconditions = body_ir::SmallRange::EMPTY;
        sub_body.contracts.postconditions = body_ir::SmallRange::EMPTY;
        sub_body.contracts.entry_snapshots.clear();

        if !self.type_args.is_empty() || !self.comptime_param_values.is_empty() {
            for core in &mut sub_body.tys.cores {
                if core.0 >= 64 {
                    *core = self.subst_term_concrete(*core);
                }
            }
            for loc in &mut sub_body.locals {
                if loc.ty.core.0 >= 64 {
                    loc.ty.core = self.subst_term_concrete(loc.ty.core);
                }
            }
        }

        let local_count = sub_body.locals.len();
        let mut args = vec![comptime_vm::VmVal::UNINIT; local_count];
        for i in 0..local_count {
            if let Some(ct_val) = self.resolve_comptime_local_term(LocalIdx(i as u32)) {
                args[i] = comptime_vm::VmVal::term(ct_val);
            }
        }

        let owner_unit = AnalUnit::fn_body(self.key.decl);
        let (pkg, file, module) = self
            .fcu
            .decls
            .meta(self.key.decl)
            .map(|m| (m.pkg, m.file, m.module))
            .unwrap_or((PackageId(0), FileId(0), ModuleId(0)));
        let mut host = IirComptimeHost::new(self.fcu, self.tid);
        let mut staged_synth = comptime_vm::StagedSynthDefs::new(owner_unit, pkg, file, module);
        let mut vm_diags = Vec::new();
        let mut vm = comptime_vm::ComptimeVm::new(
            &mut host,
            owner_unit,
            comptime_vm::VmBudget::default(),
            &mut staged_synth,
            &mut vm_diags,
        );
        if !self.type_args.is_empty() {
            vm.push_call_type_args(self.key.decl, self.type_args.iter().copied().collect());
        }
        let body_arc = std::sync::Arc::new(sub_body);
        let term = vm.eval_body_tier0(&body_arc, &args).ok()?;
        Some(self.subst_term_concrete(term))
    }

    fn infer_missing_clause_args(
        &self,
        decl: DeclId,
        callee_clause_count: usize,
        args: &[IirId],
        clauses: &mut SmallVec<[TermId; 6]>,
    ) {
        if !clauses
            .iter()
            .take(callee_clause_count)
            .any(|&t| t == TermId::ANY_TYPE)
        {
            return;
        }
        let Some(sig_data) = self.fcu.decls.sigs.get(decl.0) else {
            return;
        };
        let mut cur = sig_data.sig;
        let param_tys: SmallVec<[TermId; 8]> = loop {
            match self.fcu.pool.view(cur) {
                TermData::PureFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::ComptimeFunction(i)
                | TermData::AbiFunction { inner: i, .. }
                | TermData::NormalFormFunction { inner: i, .. } => cur = i,
                TermData::Function { params, .. } => {
                    break params
                        .iter()
                        .filter(|p| p.sort == Sort::Runtime)
                        .map(|p| p.ty)
                        .collect();
                }
                _ => break SmallVec::new(),
            }
        };
        // Map `Rigid` clause params to positional indices using the callee's signature param names
        // when available (e.g. `impl Vec<u8, .A = A, .allocator = alloc>`).
        let clause_param_names: SmallVec<[fcu::OptSymId; 6]> = self
            .fcu
            .pool
            .extra_slice(sig_data.type_params)
            .chunks_exact(4)
            .map(|c| fcu::OptSymId(c[3]))
            .collect();
        fn match_template(
            fcu: &fcu::Fcu,
            tid: ThreadId,
            template: TermId,
            concrete: TermId,
            limit: usize,
            clause_names: &[fcu::OptSymId],
            out: &mut [TermId],
        ) {
            if concrete == TermId::ANY_TYPE {
                return;
            }
            let pool = &fcu.pool;
            // Value arguments evaluated from effectful expressions carry a `Computation` wrapper;
            // unwrap it unless the parameter template explicitly matches a `Computation`.
            let concrete = if !matches!(pool.view(template), TermData::Computation { .. }) {
                let mut cur = concrete;
                while let TermData::Computation { result, .. } = pool.view(cur) {
                    cur = result;
                }
                cur
            } else {
                concrete
            };
            match (pool.view(template), pool.view(concrete)) {
                (
                    TermData::Bound {
                        depth: 0 | 1,
                        index,
                        ..
                    },
                    _,
                ) => {
                    let i = index as usize;
                    if i < limit && i < out.len() && out[i] == TermId::ANY_TYPE {
                        out[i] = concrete;
                    }
                }
                (TermData::Rigid { decl, .. }, _) => {
                    if let Some(meta) = fcu.decls.meta(decl) {
                        if let Some(i) =
                            clause_names.iter().position(|n| n.get() == Some(meta.name))
                        {
                            if i < limit && i < out.len() && out[i] == TermId::ANY_TYPE {
                                out[i] = concrete;
                            }
                        }
                    }
                }
                (TermData::Pointer(t_in), TermData::Pointer(c_in))
                | (TermData::Optional(t_in), TermData::Optional(c_in)) => {
                    match_template(fcu, tid, t_in, c_in, limit, clause_names, out);
                }
                (
                    TermData::ErrorResult {
                        errors: t_errs,
                        result: t_ok,
                    },
                    TermData::ErrorResult {
                        errors: c_errs,
                        result: c_ok,
                    },
                ) => {
                    if t_errs.len() == c_errs.len() {
                        for (te, ce) in t_errs.into_iter().zip(c_errs.into_iter()) {
                            match_template(fcu, tid, te, ce, limit, clause_names, out);
                        }
                    }
                    match_template(fcu, tid, t_ok, c_ok, limit, clause_names, out);
                }
                (
                    TermData::ErrorResult { result: t_ok, .. }
                    | TermData::DeferredErrorResult { result: t_ok, .. },
                    TermData::ErrorResult { result: c_ok, .. }
                    | TermData::DeferredErrorResult { result: c_ok, .. },
                ) => {
                    match_template(fcu, tid, t_ok, c_ok, limit, clause_names, out);
                }
                (
                    TermData::ErrorResult { result: t_ok, .. }
                    | TermData::DeferredErrorResult { result: t_ok, .. },
                    _,
                ) => {
                    match_template(fcu, tid, t_ok, concrete, limit, clause_names, out);
                }
                (
                    TermData::Computation { result: t_res, .. },
                    TermData::Computation { result: c_res, .. },
                ) => {
                    match_template(fcu, tid, t_res, c_res, limit, clause_names, out);
                }
                (TermData::Computation { result: t_res, .. }, _) => {
                    match_template(fcu, tid, t_res, concrete, limit, clause_names, out);
                }
                (TermData::Tuple(t_elems), TermData::Tuple(c_elems))
                    if t_elems.len() == c_elems.len() =>
                {
                    for (te, ce) in t_elems.into_iter().zip(c_elems.into_iter()) {
                        match_template(fcu, tid, te, ce, limit, clause_names, out);
                    }
                }
                (
                    TermData::NormalForm {
                        head: th,
                        args: targs,
                        ..
                    },
                    TermData::NormalForm {
                        head: ch,
                        args: cargs,
                        ..
                    },
                ) if th == ch => {
                    for (ta, ca) in targs.into_iter().zip(cargs.into_iter()) {
                        match_template(fcu, tid, ta, ca, limit, clause_names, out);
                    }
                }
                (
                    TermData::Nominal {
                        decl: td,
                        args: targs,
                    },
                    TermData::Nominal {
                        decl: cd,
                        args: cargs,
                    },
                ) if td == cd => {
                    for (ta, ca) in targs.into_iter().zip(cargs.into_iter()) {
                        match_template(fcu, tid, ta, ca, limit, clause_names, out);
                    }
                }
                (
                    TermData::ContextualClosure {
                        context: t_ctx,
                        signature: t_sig,
                    },
                    TermData::ContextualClosure {
                        context: c_ctx,
                        signature: c_sig,
                    },
                ) => {
                    match_template(fcu, tid, t_ctx, c_ctx, limit, clause_names, out);
                    match_template(fcu, tid, t_sig, c_sig, limit, clause_names, out);
                }
                (
                    TermData::ContextualClosure {
                        context: t_ctx,
                        signature: t_sig,
                    },
                    TermData::Closure {
                        environment,
                        signature: c_sig,
                    },
                ) => {
                    let env_vec: SmallVec<[TermId; 4]> = environment.into_iter().collect();
                    let c_ctx = pool.intern_term(tid, &TermKey::ClosureContextValue(&env_vec));
                    match_template(fcu, tid, t_ctx, c_ctx, limit, clause_names, out);
                    match_template(fcu, tid, t_sig, c_sig, limit, clause_names, out);
                }
                (
                    TermData::ContextualClosure {
                        context: t_ctx,
                        signature: t_sig,
                    },
                    TermData::TraitObject { .. },
                ) => {
                    let empty_ctx = pool.intern_term(tid, &TermKey::ClosureContextValue(&[]));
                    match_template(fcu, tid, t_ctx, empty_ctx, limit, clause_names, out);
                    match_template(fcu, tid, t_sig, concrete, limit, clause_names, out);
                }
                (
                    TermData::ContextualClosure {
                        context: t_ctx,
                        signature: t_sig,
                    },
                    TermData::Pointer(_),
                ) if pool.borrowed_dyn_target(concrete).is_some() => {
                    let empty_ctx = pool.intern_term(tid, &TermKey::ClosureContextValue(&[]));
                    match_template(fcu, tid, t_ctx, empty_ctx, limit, clause_names, out);
                    match_template(fcu, tid, t_sig, concrete, limit, clause_names, out);
                }
                (
                    TermData::TraitObject {
                        interface: ti,
                        args: targs,
                    },
                    TermData::TraitObject {
                        interface: ci,
                        args: cargs,
                    },
                ) if ti == ci => {
                    for (ta, ca) in targs.into_iter().zip(cargs.into_iter()) {
                        match_template(fcu, tid, ta, ca, limit, clause_names, out);
                    }
                }
                _ => {}
            }
        }
        for (pt, &arg_iir) in param_tys.iter().zip(args.iter()) {
            let arg_ty = self.unit.tys[arg_iir.index()].core;
            match_template(
                self.fcu,
                self.tid,
                *pt,
                arg_ty,
                callee_clause_count,
                &clause_param_names,
                clauses.as_mut_slice(),
            );
        }
    }

    fn lower_call_common(
        &mut self,
        call_expr_id: ExprId,
        callee_expr: ExprId,
        raw_args: &[ExprId],
        raw_env_args: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let callee_decl_opt = match self.body.expr_view(callee_expr) {
            ExprView::Function(decl) => Some(decl),
            ExprView::FunctionInstance { declaration, .. } => Some(declaration),
            ExprView::TraitMethod { member, .. } => Some(member),
            _ => None,
        };
        let (callee_clause_count, ct_mask, dep_ty_mask) = callee_decl_opt
            .map(|d| self.callee_param_staging(d))
            .unwrap_or((0, SmallVec::new(), SmallVec::new()));

        let mut args: SmallVec<[IirId; 8]> = SmallVec::with_capacity(raw_args.len());
        let mut ct_arg_vals: SmallVec<[TermId; 4]> = SmallVec::new();
        for (i, &a) in raw_args.iter().enumerate() {
            if ct_mask.get(i).copied().unwrap_or(false) {
                let ct_term = self
                    .extract_comptime_arg_term(a)
                    .map(|t| self.subst_term_concrete(t))
                    .unwrap_or(TermId::ANY_TYPE);
                ct_arg_vals.push(ct_term);
                continue;
            }
            if callee_decl_opt.is_none() {
                let a_ty = self.subst_term_concrete(self.body.ty(a).core);
                if self.is_comptime_erased_type(a_ty) {
                    continue;
                }
            }
            let arg_iir = self.lower_expr(a)?;
            if dep_ty_mask.get(i).copied().unwrap_or(false) {
                ct_arg_vals.push(self.unit.tys[arg_iir.index()].core);
            }
            args.push(arg_iir);
        }

        let mut callee_env_shape = self.infer_callee_env_shape(raw_env_args);
        let cs_idx = self
            .callsite_by_expr
            .get(&call_expr_id.0)
            .copied()
            .unwrap_or(u32::MAX);

        // Try direct monomorphized callee resolution first!
        let direct_mono = match self.body.expr_view(callee_expr) {
            ExprView::Function(decl) => {
                let mut combined: SmallVec<[TermId; 6]> = SmallVec::new();
                if callee_clause_count > 0 {
                    combined.resize(callee_clause_count, TermId::ANY_TYPE);
                    self.infer_missing_clause_args(decl, callee_clause_count, &args, &mut combined);
                }
                if !ct_arg_vals.is_empty() {
                    combined.extend_from_slice(&ct_arg_vals);
                }
                let arg_slice = if combined.is_empty() {
                    ExtraSlice::EMPTY
                } else {
                    self.fcu.pool.alloc_term_slice(self.tid, &combined)
                };
                Some(MonoKey::new(decl, arg_slice, callee_env_shape))
            }
            ExprView::FunctionInstance {
                declaration,
                arguments,
            } => {
                let mut subst_args: SmallVec<[TermId; 6]> = self
                    .fcu
                    .pool
                    .term_slice(arguments)
                    .iter()
                    .map(|&a| self.subst_callee_arg_concrete(a, raw_env_args))
                    .collect();
                if callee_clause_count > 0 {
                    if subst_args.len() < callee_clause_count {
                        subst_args.resize(callee_clause_count, TermId::ANY_TYPE);
                    }
                    self.infer_missing_clause_args(
                        declaration,
                        callee_clause_count,
                        &args,
                        &mut subst_args,
                    );
                }
                if !ct_arg_vals.is_empty() {
                    subst_args.extend_from_slice(&ct_arg_vals);
                }
                // If all runtime (`quote`) arguments (including nested inside nominal type args
                // such as `UserRecord<ArenaAllocator, Hole(0, Runtime)>`) are `DefaultAllocator`
                // with no runtime `Hole`, the callee takes zero physical env pointer args!
                let has_default_alloc = subst_args.iter().any(|&a| {
                    matches!(
                        self.fcu.pool.view(a),
                        TermData::RuntimeGlobal(gid)
                            if gid == GlobalRuntimeId(0)
                                || self.fcu.runtime_origins.origin(gid)
                                    == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                                || self
                                    .fcu
                                    .pool
                                    .global_runtime_info(gid)
                                    .is_some_and(|d| d.label == "std.mem.DefaultAllocator.default")
                    )
                });
                let has_runtime_hole = subst_args.iter().any(|&a| self.term_has_runtime_hole(a, 0));
                if has_default_alloc && !has_runtime_hole {
                    callee_env_shape = RuntimeEnvShapeId::DEFAULT_ALLOCATOR;
                } else if !has_runtime_hole
                    && let Some(gid) = subst_args
                        .iter()
                        .find_map(|&a| self.extract_static_global_singleton(a, 0))
                {
                    let mut slots = SmallVec::new();
                    slots.push(crate::mono::RuntimeEnvSlotSpec::global_singleton(
                        0,
                        gid,
                        TermId::TY_PTR_VOID,
                    ));
                    callee_env_shape = intern_runtime_env_shape(RuntimeEnvShape {
                        slots,
                        eliminates_alloc_err: false,
                        alloc_err_ty: None,
                    });
                }
                let arg_slice = self.fcu.pool.alloc_term_slice(self.tid, &subst_args);
                Some(MonoKey::new(declaration, arg_slice, callee_env_shape))
            }
            ExprView::TraitMethod {
                interface,
                member,
                interface_arguments,
                method_arguments,
                subject,
            } => {
                let concrete_subj = self.subst_type_ref_concrete(subject);
                let mut combined: SmallVec<[TermId; 6]> = SmallVec::new();
                combined.push(concrete_subj.core);
                for a in self.fcu.pool.term_slice(interface_arguments) {
                    combined.push(self.subst_callee_arg_concrete(a, raw_env_args));
                }
                for a in self.fcu.pool.term_slice(method_arguments) {
                    combined.push(self.subst_callee_arg_concrete(a, raw_env_args));
                }
                if !ct_arg_vals.is_empty() {
                    combined.extend_from_slice(&ct_arg_vals);
                }
                let has_runtime_hole = combined.iter().any(|&a| self.term_has_runtime_hole(a, 0));
                if !has_runtime_hole
                    && let Some(gid) = combined
                        .iter()
                        .find_map(|&a| self.extract_static_global_singleton(a, 0))
                {
                    let mut slots = SmallVec::new();
                    slots.push(crate::mono::RuntimeEnvSlotSpec::global_singleton(
                        0,
                        gid,
                        TermId::TY_PTR_VOID,
                    ));
                    callee_env_shape = intern_runtime_env_shape(RuntimeEnvShape {
                        slots,
                        eliminates_alloc_err: false,
                        alloc_err_ty: None,
                    });
                }
                self.dispatch_hasher.update(b"TRAIT_CALL");
                crate::mono::hash_decl_canonical(self.fcu, interface, &mut self.dispatch_hasher);
                crate::mono::hash_decl_canonical(self.fcu, member, &mut self.dispatch_hasher);
                for &arg in &combined {
                    crate::mono::hash_term_canonical(self.fcu, arg, &mut self.dispatch_hasher);
                }
                let arg_slice = self.fcu.pool.alloc_term_slice(self.tid, &combined);
                Some(MonoKey::new(member, arg_slice, callee_env_shape))
            }
            _ => None,
        };

        let mut direct_mono = direct_mono;
        let mut effective_env_args: SmallVec<[ExprId; 2]> = raw_env_args.iter().copied().collect();
        // Issue 0125 Part 3: When `fcu_elab` passes `AddressOf(local)` for a bare carried runtime
        // hole whose callee `quote` parameter expects a by-value carrier (e.g. `quote x: lift i32`),
        // unwrap `AddressOf(inner)` so the physical env slot matches the callee's carrier type.
        if let Some(ref mut key) = direct_mono
            && !effective_env_args.is_empty()
            && callee_env_shape != RuntimeEnvShapeId::DEFAULT_ALLOCATOR
            && let Some(sig) = self.fcu.decls.sigs.get(key.decl.0)
            && !sig.type_params.is_empty()
        {
            let inputs = self.fcu.pool.term_slice(key.type_args);
            let tp_words = self.fcu.pool.extra_slice(sig.type_params);
            let mut unwrapped_any = false;
            for (slot_i, ea) in effective_env_args.iter_mut().enumerate() {
                let ExprView::AddressOf(inner) = self.body.expr_view(*ea) else {
                    continue;
                };
                let inner_ty = self.subst_term_concrete(self.body.ty(inner).core);
                let expected_carrier = tp_words
                    .chunks_exact(4)
                    .enumerate()
                    .find_map(|(arg_i, param)| {
                        if param[0] != Sort::Runtime as u32 {
                            return None;
                        }
                        let matches_slot = inputs.get(arg_i).is_some_and(|&a| {
                            matches!(
                                self.fcu.pool.view(a),
                                TermData::Hole {
                                    index,
                                    sort: Sort::Runtime
                                } if usize::from(index) == slot_i
                            )
                        });
                        if !matches_slot {
                            return None;
                        }
                        let domain = semantic_pool::subst_term(
                            &self.fcu.pool,
                            self.tid,
                            TermId(param[1]),
                            0,
                            &inputs,
                        );
                        Some(fcu::runtime_env::quote_carrier(self.fcu, domain))
                    })
                    .or_else(|| {
                        tp_words
                            .chunks_exact(4)
                            .filter(|param| param[0] == Sort::Runtime as u32)
                            .nth(slot_i)
                            .map(|param| {
                                let domain = semantic_pool::subst_term(
                                    &self.fcu.pool,
                                    self.tid,
                                    TermId(param[1]),
                                    0,
                                    &inputs,
                                );
                                fcu::runtime_env::quote_carrier(self.fcu, domain)
                            })
                    });
                if let Some(exp) = expected_carrier
                    && !matches!(self.fcu.pool.view(exp), TermData::Pointer(_))
                    && exp == inner_ty
                {
                    *ea = inner;
                    unwrapped_any = true;
                }
            }
            if unwrapped_any {
                callee_env_shape = self.infer_callee_env_shape(&effective_env_args);
                key.env_shape = callee_env_shape;
            }
        }

        let mut env_args: SmallVec<[IirId; 2]> = SmallVec::new();
        // Zero-size DefaultAllocator / GlobalSingleton env args are omitted from physical call arguments!
        let callee_takes_phys_env = {
            let shape = resolve_runtime_env_shape(callee_env_shape);
            shape.slots.is_empty()
                || shape.slots.iter().any(|s| {
                    matches!(
                        s.kind,
                        EnvSlotDeliveryKind::RuntimePointer | EnvSlotDeliveryKind::RuntimeValue
                    )
                })
        };
        if callee_env_shape != RuntimeEnvShapeId::DEFAULT_ALLOCATOR && callee_takes_phys_env {
            for &ea in &effective_env_args {
                if self.is_zero_size_static_env_expr(ea) {
                    continue;
                }
                env_args.push(self.lower_expr(ea)?);
            }
        }

        // A mounted generic body or runtime-dependent method call (e.g. `v.get()` after
        // destructuring a tuple `(b, 1)` in `main`, Issue 0088 Defect B) can carry runtime holes
        // in `key.type_args` even when `raw_env_args` is empty. Forward the physical env slots
        // from either enclosing `unit.env_params` OR argument `TypeRef.env` locals in ABI order!
        let direct_mono = if let Some(mut key) = direct_mono
            && callee_takes_phys_env
            && env_args.is_empty()
        {
            let inputs = self.fcu.pool.term_slice(key.type_args);
            let mut holes = Vec::new();
            for &arg in &inputs {
                fcu::runtime_env::collect_carried_runtime_holes(
                    self.fcu, self.tid, arg, &mut holes,
                );
            }
            holes.sort_unstable_by_key(|&(hole, _)| hole);
            let mut forwarded: SmallVec<[(u32, Option<TermId>); 4]> =
                holes.into_iter().map(|(h, cty)| (h, Some(cty))).collect();
            let sig_tp = self
                .fcu
                .decls
                .sigs
                .get(key.decl.0)
                .map(|s| s.type_params)
                .unwrap_or(ExtraSlice::EMPTY);
            let sig_tp_words = self.fcu.pool.extra_slice(sig_tp);
            for (arg_i, &arg) in inputs.iter().enumerate() {
                if let TermData::Hole {
                    index,
                    sort: Sort::Runtime,
                } = self.fcu.pool.view(arg)
                {
                    let h = u32::from(index);
                    let carrier_opt = sig_tp_words.chunks_exact(4).nth(arg_i).and_then(|param| {
                        (param[0] == Sort::Runtime as u32).then(|| {
                            let domain = semantic_pool::subst_term(
                                &self.fcu.pool,
                                self.tid,
                                TermId(param[1]),
                                0,
                                &inputs,
                            );
                            fcu::runtime_env::quote_carrier(self.fcu, domain)
                        })
                    });
                    if let Some((_, existing)) = forwarded.iter_mut().find(|(eh, _)| *eh == h) {
                        if existing.is_none() {
                            *existing = carrier_opt;
                        }
                    } else {
                        forwarded.push((h, carrier_opt));
                    }
                }
            }
            // A generic declaration without concrete clause arguments can
            // inherit a single unambiguous enclosing runtime parameter.
            if forwarded.is_empty()
                && self.unit.env_params.len() == 1
                && self.fcu.decls.sigs.get(key.decl.0).is_some_and(|sig| {
                    self.fcu
                        .pool
                        .extra_slice(sig.type_params)
                        .chunks_exact(4)
                        .enumerate()
                        .any(|(i, c)| {
                            c[0] == Sort::Runtime as u32
                                && inputs.get(i).is_none_or(|&a| a == TermId::ANY_TYPE)
                        })
                })
            {
                forwarded.push((self.unit.env_params[0].hole_id, None));
            }
            let arg_env = args
                .iter()
                .map(|a| self.unit.tys[a.index()].env)
                .find(|e| !e.is_empty())
                .unwrap_or(RuntimeEnvId::EMPTY);
            let arg_atoms = self.fcu.pool.env_atoms(arg_env);
            let mut shape = RuntimeEnvShape::empty();
            for &(hole, carried_ty_opt) in &forwarded {
                // Open bodies number logical holes independently of the ABI.
                // Several holes can share a witness, and static arguments have
                // no physical parameter. Use the same binding as the body.
                let delivery = self.unit.env_delivery_plan.find_by_hole(hole);
                if let Some(EnvDeliverySource::EnvParam(index)) = delivery.map(|d| d.source)
                    && let Some(ep) = self.unit.env_params.get(usize::from(index)).copied()
                {
                    shape.slots.push(crate::mono::RuntimeEnvSlotSpec::physical(
                        &self.fcu.pool,
                        hole,
                        ep.ty.core,
                    ));
                    env_args.push(self.unit.push_inst(
                        IirOp::Local,
                        ep.local.0 as u64,
                        ep.ty,
                        span,
                    ));
                } else if let Some(semantic_pool::RuntimeAtomKind::Local {
                    slot: loc_slot, ..
                }) = arg_atoms.get(hole as usize).map(|a| a.as_entry())
                {
                    let src_loc = LocalIdx(loc_slot);
                    let src_ty = self
                        .unit
                        .locals
                        .get(src_loc.index())
                        .map_or(TypeRef::from_closed(TermId::TY_PTR_VOID), |l| l.ty);
                    let want_ptr = carried_ty_opt.map_or(true, |ct| {
                        matches!(self.fcu.pool.view(ct), TermData::Pointer(_))
                    });
                    let loc_inst =
                        self.unit
                            .push_inst(IirOp::Local, src_loc.0 as u64, src_ty, span);
                    let (ea_inst, carrier_ty) = if want_ptr
                        && !matches!(self.fcu.pool.view(src_ty.core), TermData::Pointer(_))
                    {
                        let ptr_ty = self
                            .fcu
                            .pool
                            .intern_term(self.tid, &TermKey::Pointer(src_ty.core));
                        let addr = self.unit.push_inst(
                            IirOp::AddressOf,
                            loc_inst.0 as u64,
                            TypeRef::from_closed(ptr_ty),
                            span,
                        );
                        (addr, ptr_ty)
                    } else {
                        (loc_inst, src_ty.core)
                    };
                    shape.slots.push(crate::mono::RuntimeEnvSlotSpec::physical(
                        &self.fcu.pool,
                        hole,
                        carrier_ty,
                    ));
                    env_args.push(ea_inst);
                } else if let Some(semantic_pool::RuntimeAtomKind::Global(gid)) =
                    arg_atoms.get(hole as usize).map(|a| a.as_entry())
                {
                    let is_def = gid == GlobalRuntimeId(0)
                        || self.fcu.runtime_origins.origin(gid)
                            == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                        || self
                            .fcu
                            .pool
                            .global_runtime_info(gid)
                            .is_some_and(|d| d.label == "std.mem.DefaultAllocator.default");
                    if is_def {
                        shape
                            .slots
                            .push(crate::mono::RuntimeEnvSlotSpec::default_allocator(hole));
                    } else {
                        shape
                            .slots
                            .push(crate::mono::RuntimeEnvSlotSpec::global_singleton(
                                hole,
                                gid,
                                TermId::TY_PTR_VOID,
                            ));
                    }
                } else if !self.unit.env_params.is_empty() {
                    return Err(self.emit_lower_error(
                        span,
                        format!("cannot forward runtime environment hole {hole} to the callee"),
                    ));
                }
            }
            if !shape.slots.is_empty() {
                if shape.slots.len() == 1
                    && shape.slots[0].kind == EnvSlotDeliveryKind::DefaultAllocator
                    && env_args.is_empty()
                {
                    key.env_shape = RuntimeEnvShapeId::DEFAULT_ALLOCATOR;
                } else {
                    shape.eliminates_alloc_err = shape
                        .slots
                        .iter()
                        .all(|s| s.kind == EnvSlotDeliveryKind::DefaultAllocator);
                    key.env_shape = intern_runtime_env_shape(shape);
                }
            }
            Some(key)
        } else {
            direct_mono
        };

        if let Some(callee_key) = direct_mono {
            // Refine unresolved contextual trait-object return types (e.g. `relay_reading`
            // returning `%c dyn Trait` where `c` was just inferred by `match_template`).
            let call_ty = if matches!(
                self.fcu.pool.view(ty.core),
                TermData::ContextualClosure { context, .. }
                    if context == TermId::ANY_TYPE
                        || matches!(self.fcu.pool.view(context), TermData::Bound { .. })
            ) && let Some(sig_data) = self.fcu.decls.sigs.get(callee_key.decl.0)
            {
                let mut fn_ty = sig_data.sig;
                for _ in 0..4 {
                    match self.fcu.pool.view(fn_ty) {
                        TermData::PureFunction(inner)
                        | TermData::UnsafeFunction(inner)
                        | TermData::AbiFunction { inner, .. } => fn_ty = inner,
                        _ => break,
                    }
                }
                if let TermData::Function { result, .. } = self.fcu.pool.view(fn_ty) {
                    let c_args: SmallVec<[TermId; 4]> = self
                        .fcu
                        .pool
                        .term_slice(callee_key.type_args)
                        .iter()
                        .copied()
                        .collect();
                    if !c_args.is_empty() {
                        let r1 = subst_term(&self.fcu.pool, self.tid, result, 1, &c_args);
                        let refined = subst_term(&self.fcu.pool, self.tid, r1, 0, &c_args);
                        let refined = self.normalize_field_types(refined, 0);
                        TypeRef::new(refined, ty.env)
                    } else {
                        ty
                    }
                } else {
                    ty
                }
            } else {
                ty
            };
            // Issue 0159: If a `quote`-parameterized call returns a type carrying runtime holes
            // (e.g. `Tuple<Box<..., a1>, Box<..., a2>>` or `!AllocErr Tuple<...>`) and `call_ty.env`
            // is empty, derive the call-return `RuntimeEnvId` directly from `effective_env_args`.
            let call_ty = if call_ty.env.is_empty()
                && !effective_env_args.is_empty()
                && max_runtime_hole_index(&self.fcu.pool, call_ty.core, 0).is_some()
            {
                let mut ret_atoms: SmallVec<[RuntimeAtom; 4]> =
                    SmallVec::with_capacity(effective_env_args.len());
                for &ea in &effective_env_args {
                    let atom = match self.body.expr_view(ea) {
                        ExprView::Local(loc) => RuntimeAtom::local(self.body.header.decl.0, loc.0),
                        ExprView::AddressOf(inner) => match self.body.expr_view(inner) {
                            ExprView::Local(loc) => {
                                RuntimeAtom::local(self.body.header.decl.0, loc.0)
                            }
                            _ => RuntimeAtom::global(GlobalRuntimeId(0)),
                        },
                        _ => RuntimeAtom::global(GlobalRuntimeId(0)),
                    };
                    ret_atoms.push(atom);
                }
                let env_id = self.fcu.pool.intern_env(self.tid, &ret_atoms);
                TypeRef::new(call_ty.core, env_id)
            } else {
                call_ty
            };
            let callee_idx = self.register_callee(callee_key);
            let mut guard_prep: SmallVec<[IirId; 8]> = SmallVec::new();
            let mut final_args = args;
            let hoisted_args = self.hoist_drop_operands_before_suspend(&mut final_args, span);
            guard_prep.extend(hoisted_args);
            if self.body.header.safety() != Some(body_ir::SafetyLevel::Verified)
                && self.body.header.safety() != Some(body_ir::SafetyLevel::Unsafe)
                && self.unsafe_depth == 0
                && !is_flow_check_elided(self.flow_elisions, call_expr_id.0)
            {
                self.emit_callee_precondition_guards(
                    callee_key,
                    &ct_mask,
                    false,
                    &mut final_args,
                    &mut guard_prep,
                    span,
                );
            }
            let extra_idx = self.unit.extra.len() as u32;
            self.unit.extra.extend_from_slice(&[
                final_args.len() as u32,
                env_args.len() as u32,
                cs_idx,
            ]);
            for a in final_args {
                self.unit.extra.push(a.0);
            }
            for e in env_args {
                self.unit.extra.push(e.0);
            }
            let call_inst = self.unit.push_inst(
                IirOp::CallDirect,
                pack2(callee_idx, extra_idx),
                call_ty,
                span,
            );
            if guard_prep.is_empty() {
                Ok(call_inst)
            } else {
                let blk_extra = self.unit.extra.len() as u32;
                self.unit.extra.push(guard_prep.len() as u32);
                for s in guard_prep {
                    self.unit.extra.push(s.0);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::Block, pack2(call_inst.0, blk_extra), call_ty, span))
            }
        } else {
            let mut all_ops: SmallVec<[IirId; 8]> = SmallVec::with_capacity(1 + args.len());
            all_ops.push(self.lower_expr(callee_expr)?);
            all_ops.extend(args);
            let hoisted = self.hoist_drop_operands_before_suspend(&mut all_ops, span);
            let callee_iir = all_ops[0];
            let hoisted_args = &all_ops[1..];
            let extra_idx = self.unit.extra.len() as u32;
            self.unit.extra.extend_from_slice(&[
                hoisted_args.len() as u32,
                env_args.len() as u32,
                cs_idx,
            ]);
            for &a in hoisted_args {
                self.unit.extra.push(a.0);
            }
            for e in env_args {
                self.unit.extra.push(e.0);
            }
            let call_id = self.unit.push_inst(
                IirOp::CallIndirect,
                pack2(callee_iir.0, extra_idx),
                ty,
                span,
            );
            Ok(self.wrap_with_hoisted_stmts(hoisted, call_id, ty, span))
        }
    }

    fn lower_seq_op(
        &mut self,
        expr_id: ExprId,
        op: IirOp,
        items: impl Iterator<Item = ExprId>,
        mut ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let mut lowered: SmallVec<[IirId; 4]> = SmallVec::new();
        for it in items {
            lowered.push(self.lower_expr(it)?);
        }
        let hoisted = self.hoist_drop_operands_before_suspend(&mut lowered, span);
        if (ty.env.is_empty() || self.body.ty(expr_id).env.is_empty())
            && self.term_has_runtime_hole(ty.core, 0)
        {
            let elem_trs: SmallVec<[TypeRef; 8]> =
                lowered.iter().map(|it| self.unit.tys[it.index()]).collect();
            let (shifted_cores, merged_env) = self.merge_aggregate_runtime_envs(&elem_trs);
            if !merged_env.is_empty() {
                match (op, self.fcu.pool.view(ty.core)) {
                    (IirOp::Tuple, TermData::Tuple(_)) => {
                        ty.core = self
                            .fcu
                            .pool
                            .intern_term(self.tid, &TermKey::Tuple(&shifted_cores));
                    }
                    (IirOp::AnonRecord, TermData::Record(fields))
                        if fields.len() == shifted_cores.len() =>
                    {
                        let rebuilt: SmallVec<[(SymId, TermId); 8]> = fields
                            .into_iter()
                            .zip(shifted_cores.iter().copied())
                            .map(|((name, _), ft)| (name, ft))
                            .collect();
                        ty.core = self
                            .fcu
                            .pool
                            .intern_term(self.tid, &TermKey::Record(&rebuilt));
                    }
                    _ => {}
                }
                ty.env = merged_env;
            }
        }
        let extra_idx = self.unit.extra.len() as u32;
        for it in &lowered {
            self.unit.extra.push(it.0);
        }
        let seq_id = self
            .unit
            .push_inst(op, pack2(lowered.len() as u32, extra_idx), ty, span);
        Ok(self.wrap_with_hoisted_stmts(hoisted, seq_id, ty, span))
    }

    fn resolve_impl_trait_member(&self) -> Option<DeclId> {
        let meta = self.fcu.decls.meta(self.key.decl)?;
        let parent_decl = meta.parent.get()?;
        let impl_hdr = self.fcu.decls.impls.get(parent_decl.0)?;
        let trait_hdr = self.fcu.decls.traits.get(impl_hdr.trait_decl.0)?;
        for &raw_m in self.fcu.pool.extra_slice(trait_hdr.members) {
            let tm = DeclId(raw_m);
            if self.fcu.decls.meta(tm).is_some_and(|m| m.name == meta.name) {
                return Some(tm);
            }
        }
        None
    }

    fn is_executable_postcond(&self, body: BodyIrRef<'_>, expr: ExprId, depth: u32) -> bool {
        if depth > 24 || expr.is_none() || expr.index() >= body.node_count() {
            return false;
        }
        if body.ops[expr.index()].is_spec_op() {
            return false;
        }
        match body.expr_view(expr) {
            ExprView::Predicate { condition, .. } => {
                self.is_executable_postcond(body, condition, depth + 1)
            }
            ExprView::Local(l) => body.locals.get(l.index()).is_some_and(|m| {
                !self.is_comptime_erased_type(self.subst_term_concrete(m.ty.core))
            }),
            ExprView::Function(d)
            | ExprView::FunctionInstance { declaration: d, .. }
            | ExprView::TraitMethod { member: d, .. } => self
                .fcu
                .decls
                .meta(d)
                .is_none_or(|m| !m.flags.contains(DeclFlags::IS_SPEC)),
            ExprView::Unit
            | ExprView::LitBool(_)
            | ExprView::LitChar(_)
            | ExprView::LitF16(_)
            | ExprView::LitBf16(_)
            | ExprView::LitF32(_)
            | ExprView::LitF64(_)
            | ExprView::LitI64(_)
            | ExprView::LitU64(_)
            | ExprView::LitStr(_)
            | ExprView::LitSym(_)
            | ExprView::LitTerm(_)
            | ExprView::LitPendingNum { .. }
            | ExprView::OptionalAbsent
            | ExprView::VariantUnit { .. } => true,
            ExprView::IntNeg(e)
            | ExprView::FloatNeg(e)
            | ExprView::Not(e)
            | ExprView::ReadPtr(e)
            | ExprView::AddressOf(e)
            | ExprView::OptionalPresent(e)
            | ExprView::Field { value: e, .. }
            | ExprView::AnonField { value: e, .. }
            | ExprView::NamedField { value: e, .. }
            | ExprView::PtrField { pointer: e, .. }
            | ExprView::PtrAnonField { pointer: e, .. }
            | ExprView::UnaryConv { operand: e, .. } => {
                self.is_executable_postcond(body, e, depth + 1)
            }
            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::BitEq(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right) => {
                self.is_executable_postcond(body, left, depth + 1)
                    && self.is_executable_postcond(body, right, depth + 1)
            }
            ExprView::CallSimple { callee, arguments } => {
                self.is_executable_postcond(body, callee, depth + 1)
                    && arguments
                        .iter()
                        .all(|a| self.is_executable_postcond(body, a, depth + 1))
            }
            ExprView::Call {
                callee, arguments, ..
            } => {
                self.is_executable_postcond(body, callee, depth + 1)
                    && arguments
                        .iter()
                        .all(|a| self.is_executable_postcond(body, a.value, depth + 1))
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.is_executable_postcond(body, condition, depth + 1)
                    && self.is_executable_postcond(body, then_branch, depth + 1)
                    && (else_branch.is_none()
                        || self.is_executable_postcond(body, else_branch, depth + 1))
            }
            ExprView::Block { statements, result } => {
                statements
                    .iter()
                    .all(|s| self.is_executable_postcond(body, s, depth + 1))
                    && (result.is_none() || self.is_executable_postcond(body, result, depth + 1))
            }
            _ => false,
        }
    }

    fn collect_post_referenced_locals(
        body: BodyIrRef<'_>,
        expr: ExprId,
        out: &mut SmallVec<[LocalIdx; 4]>,
        depth: u32,
    ) {
        if depth > 24 || expr.is_none() || expr.index() >= body.node_count() {
            return;
        }
        match body.expr_view(expr) {
            ExprView::Local(l) => {
                if !out.contains(&l) {
                    out.push(l);
                }
            }
            ExprView::Predicate { condition: e, .. }
            | ExprView::IntNeg(e)
            | ExprView::FloatNeg(e)
            | ExprView::Not(e)
            | ExprView::ReadPtr(e)
            | ExprView::AddressOf(e)
            | ExprView::OptionalPresent(e)
            | ExprView::Field { value: e, .. }
            | ExprView::AnonField { value: e, .. }
            | ExprView::NamedField { value: e, .. }
            | ExprView::PtrField { pointer: e, .. }
            | ExprView::PtrAnonField { pointer: e, .. }
            | ExprView::UnaryConv { operand: e, .. } => {
                Self::collect_post_referenced_locals(body, e, out, depth + 1);
            }
            ExprView::IntBinary { left, right, .. }
            | ExprView::FloatBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::BitEq(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right) => {
                Self::collect_post_referenced_locals(body, left, out, depth + 1);
                Self::collect_post_referenced_locals(body, right, out, depth + 1);
            }
            ExprView::CallSimple { callee, arguments } => {
                Self::collect_post_referenced_locals(body, callee, out, depth + 1);
                for a in arguments.iter() {
                    Self::collect_post_referenced_locals(body, a, out, depth + 1);
                }
            }
            ExprView::Call {
                callee, arguments, ..
            } => {
                Self::collect_post_referenced_locals(body, callee, out, depth + 1);
                for a in arguments.iter() {
                    Self::collect_post_referenced_locals(body, a.value, out, depth + 1);
                }
            }
            ExprView::If {
                condition,
                then_branch,
                else_branch,
            } => {
                Self::collect_post_referenced_locals(body, condition, out, depth + 1);
                Self::collect_post_referenced_locals(body, then_branch, out, depth + 1);
                Self::collect_post_referenced_locals(body, else_branch, out, depth + 1);
            }
            ExprView::Block { statements, result } => {
                for s in statements.iter() {
                    Self::collect_post_referenced_locals(body, s, out, depth + 1);
                }
                Self::collect_post_referenced_locals(body, result, out, depth + 1);
            }
            _ => {}
        }
    }

    /// Issue 0184 (`docs/resource-management/contracts-and-verification.md:62`,
    /// `docs/program-verification/safety.md:55-61`):
    /// Enforce unproven executable `ensures` postconditions (both own and inherited trait
    /// postconditions) at runtime on `safe` functions and methods before returning `ret_val`,
    /// binding `ret_val` once into `result_local` so side effects and `Drop` ownership are
    /// preserved. Skips `verified` / `unsafe` functions and statically-proven (`NO_TRAP_OR_UNWIND`
    /// or `flow_elisions`) postconditions with zero overhead.
    fn emit_postcondition_guards(
        &mut self,
        ret_val: IirId,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        if self.closure_depth > 0
            || self.in_postcond_check
            || self.body.header.safety() == Some(body_ir::SafetyLevel::Verified)
            || self.body.header.safety() == Some(body_ir::SafetyLevel::Unsafe)
            || self
                .summary
                .flags
                .contains(fcu::VerifyFlags::NO_TRAP_OR_UNWIND)
        {
            return Ok(ret_val);
        }

        let own_posts: SmallVec<[ExprId; 4]> = self
            .body
            .contracts
            .postconditions_slice(self.body.extra)
            .iter()
            .filter(|&p| !is_flow_check_elided(self.flow_elisions, p.0))
            .collect();

        let tm_body_arc = self
            .resolve_impl_trait_member()
            .filter(|&tm| tm != self.key.decl)
            .and_then(|tm| {
                let bh = self.fcu.decls.bodies.get(tm.0);
                if bh.is_live() {
                    self.fcu.body_store.get(bh)
                } else {
                    None
                }
            });
        let tm_posts: SmallVec<[ExprId; 4]> = tm_body_arc
            .as_ref()
            .map(|arc| {
                let tb = (**arc).as_ref();
                tb.contracts.postconditions_slice(tb.extra).iter().collect()
            })
            .unwrap_or_default();

        if own_posts.is_empty() && tm_posts.is_empty() {
            return Ok(ret_val);
        }

        let exec_own: SmallVec<[ExprId; 4]> = own_posts
            .iter()
            .copied()
            .filter(|&p| self.is_executable_postcond(self.body, p, 0))
            .collect();

        if exec_own.is_empty() && tm_posts.is_empty() {
            return Ok(ret_val);
        }

        let ret_ty = if ret_val.is_some() {
            self.unit.tys[ret_val.index()]
        } else {
            TypeRef::from_closed(TermId::VOID)
        };
        let is_void_ret = ret_val.is_none()
            || ret_ty.core == TermId::VOID
            || self.is_comptime_erased_type(ret_ty.core);

        if !exec_own.is_empty() {
            for entry in self.body.contracts.entry_snapshots {
                if let Some(&constant) = self.comptime_param_values.get(&entry.param) {
                    self.comptime_param_values.insert(entry.snapshot, constant);
                } else if self.unit.params.iter().any(|p| p.local == entry.param)
                    && !self.entry_values.contains(&(entry.param, entry.snapshot))
                {
                    self.entry_values.push((entry.param, entry.snapshot));
                }
            }
        }

        // Identify the return-value binding local (`res`) to bind `ret_val` into once.
        let param_count = (self.body.header.param_count as usize).min(self.body.locals.len());
        let mut res_loc: Option<LocalIdx> = None;
        if !is_void_ret {
            if self.body.header.result_local.is_some()
                && self.body.header.result_local.index() < self.unit.locals.len()
            {
                res_loc = Some(self.body.header.result_local);
            } else {
                for &p in &exec_own {
                    let mut refs = SmallVec::new();
                    Self::collect_post_referenced_locals(self.body, p, &mut refs, 0);
                    for loc in refs {
                        if loc.index() >= param_count
                            && !self
                                .body
                                .contracts
                                .entry_snapshots
                                .iter()
                                .any(|s| s.snapshot == loc)
                            && loc.index() < self.body.locals.len()
                            && !self.body.locals[loc.index()]
                                .flags
                                .intersects(LocalFlags::MUTABLE | LocalFlags::ENTRY_OBSERVATION)
                        {
                            res_loc = Some(loc);
                            break;
                        }
                    }
                    if res_loc.is_some() {
                        break;
                    }
                }
            }
        }
        let bound_res_loc = if is_void_ret {
            None
        } else {
            let loc = res_loc.unwrap_or_else(|| self.alloc_temp_local(ret_ty));
            if self.unit.locals[loc.index()].ty.core == TermId::ANY_TYPE
                || (self.unit.locals[loc.index()].ty.env.is_empty() && !ret_ty.env.is_empty())
            {
                self.unit.locals[loc.index()].ty = ret_ty;
            }
            Some(loc)
        };

        let mut stmts: SmallVec<[IirId; 8]> = SmallVec::new();
        if let Some(loc) = bound_res_loc {
            let let_id = self.unit.push_inst(
                IirOp::Let,
                pack2(loc.0, ret_val.0),
                TypeRef::from_closed(TermId::VOID),
                span,
            );
            stmts.push(let_id);
        } else if ret_val.is_some() {
            stmts.push(ret_val);
        }

        let mut checks_emitted = 0usize;
        self.in_postcond_check = true;
        let check_res: Result<(), DiagId> = (|| {
            for &post in &exec_own {
                let mut cond_expr = post;
                while let ExprView::Predicate { condition, .. } = self.body.expr_view(cond_expr) {
                    cond_expr = condition;
                }
                // Temporarily swap `expr_map` so lowering `post` at multiple `return` sites
                // produces fresh, locally-dominating IIR instructions per return path.
                let saved_map = std::mem::take(&mut self.expr_map);
                let lowered = self.lower_expr(cond_expr);
                self.expr_map = saved_map;
                let cond = lowered?;
                if self.unit.tys[cond.index()].core == TermId::BOOL {
                    if self.unit.ops[cond.index()].0 == IirOp::LitBool as u8
                        && self.unit.data[cond.index()] != 0
                    {
                        continue;
                    }
                    let chk = self.unit.push_inst(
                        IirOp::RuntimeCheck,
                        cond.0 as u64,
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    stmts.push(chk);
                    checks_emitted += 1;
                }
            }

            // Inherited trait postconditions (Liskov behavioral subtyping when `impl` omits or
            // weakens `ensures` declared on the trait method).
            if let Some(ref arc) = tm_body_arc
                && !tm_posts.is_empty()
            {
                let tm_body = (**arc).as_ref();
                // A trait default body's entry loads belong to that body.
                // Never rebind them to the overriding method's return value.
                if tm_body
                    .locals
                    .iter()
                    .any(|l| l.flags.contains(LocalFlags::ENTRY_OBSERVATION))
                {
                    return Err(self.emit_lower_error(
                        span,
                        "cannot yet import an entry load from a trait default body's postcondition",
                    ));
                }
                let tm_param_count =
                    (tm_body.header.param_count as usize).min(tm_body.locals.len());
                let mut arg_refs: SmallVec<[IirId; 8]> = SmallVec::new();
                let mut bound_locals: SmallVec<[Option<LocalIdx>; 8]> = SmallVec::new();
                let mut param_to_arg: SmallVec<[Option<usize>; 8]> =
                    SmallVec::from_elem(None, tm_body.locals.len());
                let mut rt_idx = 0usize;
                for i in 0..tm_param_count {
                    let tloc = tm_body.locals[i];
                    if tloc.flags.contains(LocalFlags::COMPTIME_REF)
                        || tloc.flags.contains(LocalFlags::ENV_PARAM)
                        || self.is_comptime_erased_type(tloc.ty.core)
                    {
                        continue;
                    }
                    if let Some((up_local, up_ty)) =
                        self.unit.params.get(rt_idx).map(|up| (up.local, up.ty))
                    {
                        let slot = arg_refs.len();
                        let lref =
                            self.unit
                                .push_inst(IirOp::Local, up_local.0 as u64, up_ty, span);
                        arg_refs.push(lref);
                        bound_locals.push(Some(up_local));
                        param_to_arg[i] = Some(slot);
                        rt_idx += 1;
                    }
                }
                for entry in tm_body.contracts.entry_snapshots {
                    let Some(param_slot) = param_to_arg[entry.param.index()] else {
                        continue;
                    };
                    let Some(param) = bound_locals[param_slot] else {
                        continue;
                    };
                    let ty = self.unit.locals[param.index()].ty;
                    let snapshot = if let Some(&(_, loc)) =
                        self.entry_values.iter().find(|(p, _)| *p == param)
                    {
                        loc
                    } else {
                        let loc = self.alloc_temp_local(ty);
                        self.entry_values.push((param, loc));
                        loc
                    };
                    param_to_arg[entry.snapshot.index()] = Some(arg_refs.len());
                    arg_refs.push(
                        self.unit
                            .push_inst(IirOp::Local, snapshot.0 as u64, ty, span),
                    );
                    bound_locals.push(Some(snapshot));
                }
                if let Some(rloc) = bound_res_loc {
                    let res_slot = arg_refs.len();
                    let rref = self
                        .unit
                        .push_inst(IirOp::Local, rloc.0 as u64, ret_ty, span);
                    arg_refs.push(rref);
                    bound_locals.push(Some(rloc));
                    if tm_body.header.result_local.is_some()
                        && tm_body.header.result_local.index() < param_to_arg.len()
                    {
                        param_to_arg[tm_body.header.result_local.index()] = Some(res_slot);
                    }
                    for &tp in &tm_posts {
                        let mut refs = SmallVec::new();
                        Self::collect_post_referenced_locals(tm_body, tp, &mut refs, 0);
                        for loc in refs {
                            if loc.index() >= tm_param_count
                                && loc.index() < param_to_arg.len()
                                && param_to_arg[loc.index()].is_none()
                                && !tm_body.locals[loc.index()]
                                    .flags
                                    .contains(LocalFlags::MUTABLE)
                            {
                                param_to_arg[loc.index()] = Some(res_slot);
                            }
                        }
                    }
                }
                let ta_copy = self.type_args.clone();
                for &tp in &tm_posts {
                    if !self.is_executable_callee_precond(tm_body, tp, &param_to_arg, 0) {
                        continue;
                    }
                    if let Some(cond) = self.lower_callee_precond_expr(
                        tm_body,
                        tp,
                        &param_to_arg,
                        &arg_refs,
                        &bound_locals,
                        &ta_copy,
                        span,
                        0,
                    ) && self.unit.tys[cond.index()].core == TermId::BOOL
                    {
                        if self.unit.ops[cond.index()].0 == IirOp::LitBool as u8
                            && self.unit.data[cond.index()] != 0
                        {
                            continue;
                        }
                        let chk = self.unit.push_inst(
                            IirOp::RuntimeCheck,
                            cond.0 as u64,
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        );
                        stmts.push(chk);
                        checks_emitted += 1;
                    }
                }
            }
            Ok(())
        })();
        self.in_postcond_check = false;
        check_res?;

        if checks_emitted == 0 {
            return Ok(ret_val);
        }
        let final_val = if let Some(loc) = bound_res_loc {
            self.unit
                .push_inst(IirOp::Local, loc.0 as u64, ret_ty, span)
        } else {
            self.unit
                .push_inst(IirOp::Unit, 0, TypeRef::from_closed(TermId::VOID), span)
        };
        let extra_idx = self.unit.extra.len() as u32;
        self.unit.extra.push(stmts.len() as u32);
        for s in stmts {
            self.unit.extra.push(s.0);
        }
        Ok(self
            .unit
            .push_inst(IirOp::Block, pack2(final_val.0, extra_idx), ret_ty, span))
    }

    /// Issue 0140 (`docs/program-verification/safety.md:71-75`,
    /// `docs/resource-management/contracts-and-verification.md:62`):
    /// Emit `IirOp::RuntimeCheck` guards at non-`verified` safe call sites for executable
    /// runtime `requires` preconditions declared on the callee, binding call arguments into
    /// temporaries once so side effects are preserved and constant-folding statically true
    /// predicates (e.g. `count_up_invariant(7i32)`) to zero overhead.
    fn emit_callee_precondition_guards(
        &mut self,
        callee_key: MonoKey,
        ct_mask: &[bool],
        skip_first_runtime_param: bool,
        args: &mut SmallVec<[IirId; 8]>,
        guard_prep: &mut SmallVec<[IirId; 8]>,
        span: SourceRange,
    ) {
        let body_handle = self.fcu.decls.bodies.get(callee_key.decl.0);
        if !body_handle.is_live() {
            return;
        }
        let Some(callee_body_arc) = self.fcu.body_store.get(body_handle) else {
            return;
        };
        let callee_body = (*callee_body_arc).as_ref();
        let preconds: SmallVec<[ExprId; 4]> = callee_body
            .contracts
            .preconditions_slice(callee_body.extra)
            .iter()
            .collect();
        if preconds.is_empty() {
            return;
        }
        let param_count = (callee_body.header.param_count as usize).min(callee_body.locals.len());
        let mut param_to_arg: SmallVec<[Option<usize>; 8]> = SmallVec::with_capacity(param_count);
        let mut rt_idx = 0usize;
        let mut skipped_self = false;
        for i in 0..param_count {
            let loc = callee_body.locals[i];
            let is_ct = ct_mask.get(i).copied().unwrap_or(false)
                || loc.flags.contains(LocalFlags::COMPTIME_REF)
                || loc.flags.contains(LocalFlags::ENV_PARAM)
                || self.is_comptime_erased_type(loc.ty.core);
            if is_ct {
                param_to_arg.push(None);
            } else if skip_first_runtime_param && !skipped_self {
                skipped_self = true;
                param_to_arg.push(None);
            } else if rt_idx < args.len() {
                param_to_arg.push(Some(rt_idx));
                rt_idx += 1;
            } else {
                param_to_arg.push(None);
            }
        }
        let callee_type_args: SmallVec<[TermId; 8]> = self
            .fcu
            .pool
            .term_slice(callee_key.type_args)
            .iter()
            .copied()
            .collect();

        // Dry-run check: only materialize argument temps if at least one precondition is a pure
        // executable runtime boolean expression that does not statically fold to `true`.
        let mut exec_preconds: SmallVec<[ExprId; 4]> = SmallVec::new();
        for &pre in &preconds {
            if self.is_executable_callee_precond(callee_body, pre, &param_to_arg, 0) {
                if self.const_eval_callee_precond_bool(callee_body, pre, &param_to_arg, args, 0)
                    == Some(true)
                {
                    continue;
                }
                exec_preconds.push(pre);
            }
        }
        if exec_preconds.is_empty() {
            return;
        }

        // Bind every non-literal argument into a temp local once to preserve left-to-right
        // single evaluation before running precondition checks and passing to `CallDirect`.
        let mut arg_refs: SmallVec<[IirId; 8]> = SmallVec::with_capacity(args.len());
        let mut bound_locals: SmallVec<[Option<LocalIdx>; 8]> = SmallVec::with_capacity(args.len());
        for &a in args.iter() {
            let is_pure_lit = matches!(
                self.unit.inst_view(a),
                Some(
                    IirInstView::LitBool(_)
                        | IirInstView::LitChar(_)
                        | IirInstView::LitI64(_)
                        | IirInstView::LitU64(_)
                )
            );
            if is_pure_lit {
                arg_refs.push(a);
                bound_locals.push(None);
            } else {
                let a_ty = self.unit.tys[a.index()];
                let tmp = self.alloc_temp_local(a_ty);
                let let_id = self.unit.push_inst(
                    IirOp::Let,
                    pack2(tmp.0, a.0),
                    TypeRef::from_closed(TermId::VOID),
                    span,
                );
                guard_prep.push(let_id);
                let loc_id = self.unit.push_inst(IirOp::Local, tmp.0 as u64, a_ty, span);
                arg_refs.push(loc_id);
                bound_locals.push(Some(tmp));
            }
        }

        let mut checks_emitted = 0usize;
        for pre in exec_preconds {
            if let Some(cond) = self.lower_callee_precond_expr(
                callee_body,
                pre,
                &param_to_arg,
                &arg_refs,
                &bound_locals,
                &callee_type_args,
                span,
                0,
            ) {
                if self.unit.tys[cond.index()].core == TermId::BOOL {
                    if self.unit.ops[cond.index()].0 == IirOp::LitBool as u8
                        && self.unit.data[cond.index()] != 0
                    {
                        continue;
                    }
                    let chk = self.unit.push_inst(
                        IirOp::RuntimeCheck,
                        cond.0 as u64,
                        TypeRef::from_closed(TermId::VOID),
                        span,
                    );
                    guard_prep.push(chk);
                    checks_emitted += 1;
                }
            }
        }

        if checks_emitted == 0 {
            guard_prep.clear();
            return;
        }
        // Pass fresh `IirOp::Local(tmp)` reads to `CallDirect` so arguments are not re-evaluated.
        for (i, slot) in bound_locals.iter().enumerate() {
            if let Some(tmp) = *slot {
                let tmp_ty = self.unit.locals[tmp.index()].ty;
                args[i] = self
                    .unit
                    .push_inst(IirOp::Local, tmp.0 as u64, tmp_ty, span);
            }
        }
    }

    fn is_executable_callee_precond(
        &self,
        callee_body: BodyIrRef<'_>,
        expr: ExprId,
        param_to_arg: &[Option<usize>],
        depth: u32,
    ) -> bool {
        if depth > 24 || expr.is_none() || expr.index() >= callee_body.node_count() {
            return false;
        }
        match callee_body.expr_view(expr) {
            ExprView::Predicate { condition, .. } => {
                self.is_executable_callee_precond(callee_body, condition, param_to_arg, depth + 1)
            }
            ExprView::Local(l) => param_to_arg.get(l.index()).copied().flatten().is_some(),
            ExprView::LitBool(_)
            | ExprView::LitChar(_)
            | ExprView::LitI64(_)
            | ExprView::LitU64(_) => true,
            ExprView::IntNeg(e) | ExprView::Not(e) | ExprView::ReadPtr(e) => {
                self.is_executable_callee_precond(callee_body, e, param_to_arg, depth + 1)
            }
            ExprView::UnaryConv { operand, .. } => {
                self.is_executable_callee_precond(callee_body, operand, param_to_arg, depth + 1)
            }
            ExprView::IntBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right) => {
                self.is_executable_callee_precond(callee_body, left, param_to_arg, depth + 1)
                    && self.is_executable_callee_precond(
                        callee_body,
                        right,
                        param_to_arg,
                        depth + 1,
                    )
            }
            ExprView::Field { value, .. }
            | ExprView::AnonField { value, .. }
            | ExprView::PtrField { pointer: value, .. }
            | ExprView::PtrAnonField { pointer: value, .. } => {
                self.is_executable_callee_precond(callee_body, value, param_to_arg, depth + 1)
            }
            _ => false,
        }
    }

    fn const_eval_callee_precond_int(
        &self,
        callee_body: BodyIrRef<'_>,
        expr: ExprId,
        param_to_arg: &[Option<usize>],
        args: &[IirId],
        depth: u32,
    ) -> Option<(i128, bool)> {
        if depth > 24 || expr.is_none() || expr.index() >= callee_body.node_count() {
            return None;
        }
        let is_unsigned = |t: TermId| {
            matches!(
                self.fcu.pool.view(t),
                TermData::Primitive(
                    semantic_pool::Primitive::U8
                        | semantic_pool::Primitive::U16
                        | semantic_pool::Primitive::U32
                        | semantic_pool::Primitive::U64
                        | semantic_pool::Primitive::U128
                        | semantic_pool::Primitive::Usize
                )
            )
        };
        match callee_body.expr_view(expr) {
            ExprView::LitI64(v) => Some((i128::from(v), false)),
            ExprView::LitU64(v) => Some((i128::from(v), true)),
            ExprView::IntNeg(e) => {
                let (v, u) = self.const_eval_callee_precond_int(
                    callee_body,
                    e,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                if u { None } else { Some((-v, false)) }
            }
            ExprView::Local(l) => {
                let arg_i = param_to_arg.get(l.index()).copied().flatten()?;
                let a = *args.get(arg_i)?;
                let a_ty = self.unit.tys[a.index()].core;
                match self.unit.inst_view(a)? {
                    IirInstView::LitI64(v) => Some((i128::from(v), is_unsigned(a_ty))),
                    IirInstView::LitU64(v) => Some((i128::from(v), true)),
                    _ => None,
                }
            }
            ExprView::IntBinary { op, left, right } => {
                let (lv, lu) = self.const_eval_callee_precond_int(
                    callee_body,
                    left,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let (rv, ru) = self.const_eval_callee_precond_int(
                    callee_body,
                    right,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let u = lu || ru;
                match op {
                    body_ir::IntegerOp::Add | body_ir::IntegerOp::WrappingAdd => {
                        Some((lv.checked_add(rv)?, u))
                    }
                    body_ir::IntegerOp::Subtract | body_ir::IntegerOp::WrappingSubtract => {
                        Some((lv.checked_sub(rv)?, u))
                    }
                    body_ir::IntegerOp::Multiply | body_ir::IntegerOp::WrappingMultiply => {
                        Some((lv.checked_mul(rv)?, u))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn const_eval_callee_precond_bool(
        &self,
        callee_body: BodyIrRef<'_>,
        expr: ExprId,
        param_to_arg: &[Option<usize>],
        args: &[IirId],
        depth: u32,
    ) -> Option<bool> {
        if depth > 24 || expr.is_none() || expr.index() >= callee_body.node_count() {
            return None;
        }
        match callee_body.expr_view(expr) {
            ExprView::Predicate { condition, .. } => self.const_eval_callee_precond_bool(
                callee_body,
                condition,
                param_to_arg,
                args,
                depth + 1,
            ),
            ExprView::LitBool(b) => Some(b),
            ExprView::Local(l) => {
                let arg_i = param_to_arg.get(l.index()).copied().flatten()?;
                let a = *args.get(arg_i)?;
                match self.unit.inst_view(a)? {
                    IirInstView::LitBool(b) => Some(b),
                    _ => None,
                }
            }
            ExprView::Not(e) => Some(!self.const_eval_callee_precond_bool(
                callee_body,
                e,
                param_to_arg,
                args,
                depth + 1,
            )?),
            ExprView::And(l, r) => {
                let lv = self.const_eval_callee_precond_bool(
                    callee_body,
                    l,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                if !lv {
                    return Some(false);
                }
                self.const_eval_callee_precond_bool(callee_body, r, param_to_arg, args, depth + 1)
            }
            ExprView::Or(l, r) => {
                let lv = self.const_eval_callee_precond_bool(
                    callee_body,
                    l,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                if lv {
                    return Some(true);
                }
                self.const_eval_callee_precond_bool(callee_body, r, param_to_arg, args, depth + 1)
            }
            ExprView::ScalarEq(l, r) => {
                let (lv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    l,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let (rv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    r,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                Some(lv == rv)
            }
            ExprView::ScalarLt(l, r) => {
                let (lv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    l,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let (rv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    r,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                Some(lv < rv)
            }
            ExprView::ScalarLe(l, r) => {
                let (lv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    l,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let (rv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    r,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                Some(lv <= rv)
            }
            ExprView::ScalarGt(l, r) => {
                let (lv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    l,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let (rv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    r,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                Some(lv > rv)
            }
            ExprView::ScalarGe(l, r) => {
                let (lv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    l,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let (rv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    r,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                Some(lv >= rv)
            }
            ExprView::IntBinary { op, left, right } => {
                let (lv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    left,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                let (rv, _) = self.const_eval_callee_precond_int(
                    callee_body,
                    right,
                    param_to_arg,
                    args,
                    depth + 1,
                )?;
                match op {
                    body_ir::IntegerOp::Equal => Some(lv == rv),
                    body_ir::IntegerOp::NotEqual => Some(lv != rv),
                    body_ir::IntegerOp::Less => Some(lv < rv),
                    body_ir::IntegerOp::LessEqual => Some(lv <= rv),
                    body_ir::IntegerOp::Greater => Some(lv > rv),
                    body_ir::IntegerOp::GreaterEqual => Some(lv >= rv),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_callee_precond_expr(
        &mut self,
        callee_body: BodyIrRef<'_>,
        expr: ExprId,
        param_to_arg: &[Option<usize>],
        arg_refs: &[IirId],
        bound_locals: &[Option<LocalIdx>],
        callee_type_args: &[TermId],
        span: SourceRange,
        depth: u32,
    ) -> Option<IirId> {
        if depth > 24 || expr.is_none() || expr.index() >= callee_body.node_count() {
            return None;
        }
        let subst_callee_ty = |this: &Self, raw: TermId| -> TermId {
            let t = if callee_type_args.is_empty() {
                raw
            } else {
                let t1 = subst_term(&this.fcu.pool, this.tid, raw, 1, callee_type_args);
                subst_term(&this.fcu.pool, this.tid, t1, 0, callee_type_args)
            };
            this.subst_term_concrete(t)
        };
        let ty = TypeRef::from_closed(subst_callee_ty(self, callee_body.ty(expr).core));
        match callee_body.expr_view(expr) {
            ExprView::Predicate { condition, .. } => self.lower_callee_precond_expr(
                callee_body,
                condition,
                param_to_arg,
                arg_refs,
                bound_locals,
                callee_type_args,
                span,
                depth + 1,
            ),
            ExprView::Local(l) => {
                let arg_i = param_to_arg.get(l.index()).copied().flatten()?;
                if let Some(tmp) = bound_locals.get(arg_i).copied().flatten() {
                    let tmp_ty = self.unit.locals[tmp.index()].ty;
                    Some(
                        self.unit
                            .push_inst(IirOp::Local, tmp.0 as u64, tmp_ty, span),
                    )
                } else {
                    arg_refs.get(arg_i).copied()
                }
            }
            ExprView::LitBool(b) => Some(self.unit.push_inst(IirOp::LitBool, b as u64, ty, span)),
            ExprView::LitChar(c) => Some(self.unit.push_inst(IirOp::LitChar, c as u64, ty, span)),
            ExprView::LitI64(v) => Some(self.unit.push_inst(IirOp::LitI64, v as u64, ty, span)),
            ExprView::LitU64(v) => Some(self.unit.push_inst(IirOp::LitU64, v, ty, span)),
            ExprView::IntNeg(e) => {
                let v = self.lower_callee_precond_expr(
                    callee_body,
                    e,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(self.unit.push_inst(IirOp::IntNeg, v.0 as u64, ty, span))
            }
            ExprView::Not(e) => {
                let v = self.lower_callee_precond_expr(
                    callee_body,
                    e,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(self.unit.push_inst(IirOp::Not, v.0 as u64, ty, span))
            }
            ExprView::ReadPtr(e) => {
                let v = self.lower_callee_precond_expr(
                    callee_body,
                    e,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(self.unit.push_inst(IirOp::ReadPtr, v.0 as u64, ty, span))
            }
            ExprView::UnaryConv { op, operand } => {
                let v = self.lower_callee_precond_expr(
                    callee_body,
                    operand,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(
                    self.unit
                        .push_inst(IirOp::UnaryConv, pack_sub(op as u8, v.0), ty, span),
                )
            }
            ExprView::And(l, r) => {
                let lv = self.lower_callee_precond_expr(
                    callee_body,
                    l,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let rv = self.lower_callee_precond_expr(
                    callee_body,
                    r,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(self.unit.push_inst(IirOp::And, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::Or(l, r) => {
                let lv = self.lower_callee_precond_expr(
                    callee_body,
                    l,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let rv = self.lower_callee_precond_expr(
                    callee_body,
                    r,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(self.unit.push_inst(IirOp::Or, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::IntBinary { op, left, right } => {
                let lv = self.lower_callee_precond_expr(
                    callee_body,
                    left,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let rv = self.lower_callee_precond_expr(
                    callee_body,
                    right,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[lv.0, rv.0]);
                Some(
                    self.unit
                        .push_inst(IirOp::IntBinary, pack_sub(op as u8, extra_idx), ty, span),
                )
            }
            ExprView::ScalarEq(l, r)
            | ExprView::ScalarLt(l, r)
            | ExprView::ScalarLe(l, r)
            | ExprView::ScalarGt(l, r)
            | ExprView::ScalarGe(l, r) => {
                let cmp = match callee_body.expr_view(expr) {
                    ExprView::ScalarEq(..) => ScalarCmpOp::Eq,
                    ExprView::ScalarLt(..) => ScalarCmpOp::Lt,
                    ExprView::ScalarLe(..) => ScalarCmpOp::Le,
                    ExprView::ScalarGt(..) => ScalarCmpOp::Gt,
                    _ => ScalarCmpOp::Ge,
                };
                let lv = self.lower_callee_precond_expr(
                    callee_body,
                    l,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let rv = self.lower_callee_precond_expr(
                    callee_body,
                    r,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[lv.0, rv.0]);
                Some(self.unit.push_inst(
                    IirOp::ScalarCmp,
                    pack_sub(cmp as u8, extra_idx),
                    ty,
                    span,
                ))
            }
            ExprView::Field {
                value,
                declaration,
                index,
            } => {
                let v = self.lower_callee_precond_expr(
                    callee_body,
                    value,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[declaration.0, index]);
                Some(
                    self.unit
                        .push_inst(IirOp::Field, pack2(v.0, extra_idx), ty, span),
                )
            }
            ExprView::AnonField { value, index, .. } => {
                let v = self.lower_callee_precond_expr(
                    callee_body,
                    value,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(
                    self.unit
                        .push_inst(IirOp::AnonField, pack2(v.0, index), ty, span),
                )
            }
            ExprView::PtrField {
                pointer,
                declaration,
                index,
            } => {
                let p = self.lower_callee_precond_expr(
                    callee_body,
                    pointer,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[declaration.0, index]);
                Some(
                    self.unit
                        .push_inst(IirOp::PtrField, pack2(p.0, extra_idx), ty, span),
                )
            }
            ExprView::PtrAnonField { pointer, index, .. } => {
                let p = self.lower_callee_precond_expr(
                    callee_body,
                    pointer,
                    param_to_arg,
                    arg_refs,
                    bound_locals,
                    callee_type_args,
                    span,
                    depth + 1,
                )?;
                Some(
                    self.unit
                        .push_inst(IirOp::PtrAnonField, pack2(p.0, index), ty, span),
                )
            }
            _ => None,
        }
    }

    fn subst_nominal_field_term(&self, raw: TermId, args: &[TermId]) -> TermId {
        if args.is_empty() {
            raw
        } else {
            semantic_pool::subst_term(&self.fcu.pool, self.tid, raw, 0, args)
        }
    }

    fn peel_value_wrapper_term(&self, mut t: TermId) -> TermId {
        for _ in 0..8 {
            match self.fcu.pool.view(t) {
                TermData::Lift(inner)
                | TermData::DeferredErrorResult { result: inner, .. }
                | TermData::Computation { result: inner, .. } => t = inner,
                TermData::ErrorResult { errors, result } if errors.is_empty() => t = result,
                _ => break,
            }
        }
        t
    }

    fn construct_field_type_matches(&self, got: TermId, expected: TermId) -> bool {
        let g = self.peel_value_wrapper_term(got);
        let e = self.peel_value_wrapper_term(expected);
        g == e
    }

    fn maybe_hoist_temp_drop_operand(
        &mut self,
        expr_id: ExprId,
        val_iir: IirId,
        span: SourceRange,
    ) -> (IirId, Option<(LocalIdx, TypeRef, IirId)>) {
        if !is_rvalue_temp_body_expr(self.body, expr_id)
            || matches!(self.body.expr_view(expr_id), ExprView::OptionalAbsent)
        {
            return (val_iir, None);
        }
        let v_ty = self.unit.tys[val_iir.index()];
        if self.is_comptime_erased_type(v_ty.core) || !self.term_needs_drop_lower(v_ty.core) {
            return (val_iir, None);
        }
        self.ensure_temp_drop_glue(v_ty);
        let tmp = self.alloc_temp_local(v_ty);
        let let_id = self.unit.push_inst(
            IirOp::Let,
            pack2(tmp.0, val_iir.0),
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        let loc_ref = self.unit.push_inst(IirOp::Local, tmp.0 as u64, v_ty, span);
        (loc_ref, Some((tmp, v_ty, let_id)))
    }

    fn wrap_temp_drop_pair(
        &mut self,
        mut inner: IirId,
        l_tmp: Option<(LocalIdx, TypeRef, IirId)>,
        r_tmp: Option<(LocalIdx, TypeRef, IirId)>,
        ty: TypeRef,
        span: SourceRange,
    ) -> IirId {
        if let Some((rtmp, rty, rlet)) = r_tmp {
            let rdrop = self.emit_temp_local_drop(rtmp, rty, span);
            let scope_extra = self.unit.extra.len() as u32;
            self.unit
                .extra
                .extend_from_slice(&[1 | CLEANUP_SCOPE_SYNTHETIC_BIT, rdrop.0]);
            let rscope =
                self.unit
                    .push_inst(IirOp::CleanupScope, pack2(inner.0, scope_extra), ty, span);
            let blk_extra = self.unit.extra.len() as u32;
            self.unit.extra.extend_from_slice(&[1, rlet.0]);
            inner = self
                .unit
                .push_inst(IirOp::Block, pack2(rscope.0, blk_extra), ty, span);
        }
        if let Some((ltmp, lty, llet)) = l_tmp {
            let ldrop = self.emit_temp_local_drop(ltmp, lty, span);
            let scope_extra = self.unit.extra.len() as u32;
            self.unit
                .extra
                .extend_from_slice(&[1 | CLEANUP_SCOPE_SYNTHETIC_BIT, ldrop.0]);
            let lscope =
                self.unit
                    .push_inst(IirOp::CleanupScope, pack2(inner.0, scope_extra), ty, span);
            let blk_extra = self.unit.extra.len() as u32;
            self.unit.extra.extend_from_slice(&[1, llet.0]);
            inner = self
                .unit
                .push_inst(IirOp::Block, pack2(lscope.0, blk_extra), ty, span);
        }
        inner
    }

    fn lower_cmp(
        &mut self,
        cmp: ScalarCmpOp,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let l_raw = self.lower_expr(left)?;
        let (l, l_tmp) = self.maybe_hoist_temp_drop_operand(left, l_raw, span);
        let r_raw = self.lower_expr(right)?;
        let (r, r_tmp) = self.maybe_hoist_temp_drop_operand(right, r_raw, span);
        let extra_idx = self.unit.extra.len() as u32;
        self.unit.extra.extend_from_slice(&[l.0, r.0]);
        let cmp_id =
            self.unit
                .push_inst(IirOp::ScalarCmp, pack_sub(cmp as u8, extra_idx), ty, span);
        Ok(self.wrap_temp_drop_pair(cmp_id, l_tmp, r_tmp, ty, span))
    }

    fn float_prim_of_term(pool: &SemanticPool, term: TermId) -> Option<semantic_pool::Primitive> {
        match pool.view(term) {
            TermData::Primitive(
                p @ (semantic_pool::Primitive::F16
                | semantic_pool::Primitive::Bf16
                | semantic_pool::Primitive::F32
                | semantic_pool::Primitive::F64),
            ) => Some(p),
            _ => None,
        }
    }

    fn push_float_lit_bits(
        &mut self,
        prim: semantic_pool::Primitive,
        bits: u64,
        ty: TypeRef,
        span: SourceRange,
    ) -> IirId {
        match prim {
            semantic_pool::Primitive::F16 => {
                self.unit.push_inst(IirOp::LitF16, bits & 0xFFFF, ty, span)
            }
            semantic_pool::Primitive::Bf16 => {
                self.unit.push_inst(IirOp::LitBf16, bits & 0xFFFF, ty, span)
            }
            semantic_pool::Primitive::F32 => {
                self.unit
                    .push_inst(IirOp::LitF32, bits & 0xFFFF_FFFF, ty, span)
            }
            _ => self.unit.push_inst(IirOp::LitF64, bits, ty, span),
        }
    }

    // Preserve runtime evaluation of a machine operand. Only a comptime operand
    // can adopt the machine format of the other side of the operation.
    fn lower_numeric_operand(
        &mut self,
        expr: ExprId,
        source: TypeRef,
        target: TypeRef,
    ) -> Result<IirId, DiagId> {
        if source.core == TermId::FLOAT
            && Self::float_prim_of_term(&self.fcu.pool, target.core).is_some()
        {
            return self.lower_comptime_float_result(expr, target, self.body.span(expr));
        }
        self.lower_expr(expr)
    }

    fn machine_float_format(
        &self,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<semantic_pool::Primitive, DiagId> {
        Self::float_prim_of_term(&self.fcu.pool, ty.core).ok_or_else(|| {
            self.emit_lower_error(span, "floating-point literal requires a machine float type")
        })
    }

    // An abstract Float has no runtime layout. Evaluate the enclosing comparison
    // or conversion in the instantiated frame, before lowering either operand.
    // In particular rounding each operand to f64 first can change the result.
    fn lower_comptime_float_result(
        &mut self,
        expr: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let term = self.eval_comptime_arg_via_vm(expr).ok_or_else(|| {
            self.emit_lower_error(span, "cannot evaluate comptime Float expression")
        })?;
        self.lower_const_term_value(term, ty, span)
    }

    fn push_float_lit_from_f64_or_direct(
        &mut self,
        src_prim: semantic_pool::Primitive,
        raw_bits: u64,
        as_f64: f64,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let target_prim = self.machine_float_format(ty, span)?;
        let bits = if target_prim == src_prim {
            raw_bits
        } else {
            crate::llvm_emit::f64_to_float_prim_bits(target_prim, as_f64)
        };
        Ok(self.push_float_lit_bits(target_prim, bits, ty, span))
    }

    fn lower_const_term_value(
        &mut self,
        concrete: TermId,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        // Issue 0292: Lower constant `ErrorResult` values (both explicit `ValError` and bare
        // success constants) via `IirOp::ErrorWrap` so the exact target error row & tag layout
        // are always preserved.
        if let TermData::ErrorResult { errors, result } = self.fcu.pool.view(ty.core)
            && !errors.is_empty()
        {
            match self.fcu.pool.view(concrete) {
                TermData::ValError {
                    label: None, value, ..
                } => {
                    let iv =
                        self.lower_const_term_value(value, TypeRef::new(result, ty.env), span)?;
                    return Ok(self.unit.push_inst(
                        IirOp::ErrorWrap,
                        pack_sub(body_ir::ErrorConversion::Success as u8, iv.0),
                        ty,
                        span,
                    ));
                }
                TermData::ValError {
                    label: Some(err_ty),
                    value,
                    ..
                } => {
                    let iv =
                        self.lower_const_term_value(value, TypeRef::new(err_ty, ty.env), span)?;
                    return Ok(self.unit.push_inst(
                        IirOp::ErrorWrap,
                        pack_sub(body_ir::ErrorConversion::Failure as u8, iv.0),
                        ty,
                        span,
                    ));
                }
                _ => {
                    let iv =
                        self.lower_const_term_value(concrete, TypeRef::new(result, ty.env), span)?;
                    return Ok(self.unit.push_inst(
                        IirOp::ErrorWrap,
                        pack_sub(body_ir::ErrorConversion::Success as u8, iv.0),
                        ty,
                        span,
                    ));
                }
            }
        }
        match self.fcu.pool.view(concrete) {
            TermData::ValUnit => Ok(self.unit.push_inst(IirOp::Unit, 0, ty, span)),
            TermData::ValBool(b) => Ok(self.unit.push_inst(IirOp::LitBool, b as u64, ty, span)),
            TermData::ValChar(c) => Ok(self.unit.push_inst(IirOp::LitChar, c as u64, ty, span)),
            TermData::ValInt(bi) => {
                if let Some(fp) = Self::float_prim_of_term(&self.fcu.pool, ty.core) {
                    let bits = crate::llvm_emit::bigint_to_float_bits(&bi, fp);
                    return Ok(self.push_float_lit_bits(fp, bits, ty, span));
                }
                let is_wide = bi.limbs.len() > 2
                    || matches!(
                        self.fcu.pool.view(ty.core),
                        TermData::Primitive(
                            semantic_pool::Primitive::I128 | semantic_pool::Primitive::U128,
                        )
                    );
                if is_wide {
                    return Ok(self.unit.push_inst(
                        IirOp::LitConstTerm,
                        concrete.0 as u64,
                        ty,
                        span,
                    ));
                }
                let lo = bi.limbs.first().copied().unwrap_or(0) as u64;
                let hi = bi.limbs.get(1).copied().unwrap_or(0) as u64;
                let mag = lo | (hi << 32);
                if bi.negative {
                    Ok(self
                        .unit
                        .push_inst(IirOp::LitI64, mag.wrapping_neg(), ty, span))
                } else {
                    Ok(self.unit.push_inst(IirOp::LitU64, mag, ty, span))
                }
            }
            TermData::ValDecimal(dec) => {
                let fp = self.machine_float_format(ty, span)?;
                let bits = crate::llvm_emit::decimal_data_to_float_bits(self.fcu, &dec, fp);
                Ok(self.push_float_lit_bits(fp, bits, ty, span))
            }
            TermData::ValFloat16(bits) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::F16,
                bits as u64,
                crate::llvm_emit::f16_bits_to_f64(bits),
                ty,
                span,
            ),
            TermData::ValBFloat16(bits) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::Bf16,
                bits as u64,
                crate::llvm_emit::bf16_bits_to_f64(bits),
                ty,
                span,
            ),
            TermData::ValFloat32(bits) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::F32,
                bits as u64,
                f32::from_bits(bits) as f64,
                ty,
                span,
            ),
            TermData::ValFloat64(bits) => self.push_float_lit_from_f64_or_direct(
                semantic_pool::Primitive::F64,
                bits,
                f64::from_bits(bits),
                ty,
                span,
            ),
            TermData::ValString(s) => Ok(self.unit.push_inst(IirOp::LitStr, s.0 as u64, ty, span)),
            TermData::ValSymbol(s) => Ok(self.unit.push_inst(IirOp::LitSym, s.0 as u64, ty, span)),
            TermData::ValOptional { value: None, .. } => {
                Ok(self.unit.push_inst(IirOp::OptionalAbsent, 0, ty, span))
            }
            TermData::ValOptional {
                value: Some(inner), ..
            } => {
                let inner_ty = match self.fcu.pool.view(ty.core) {
                    TermData::Optional(it) => TypeRef::new(it, ty.env),
                    _ => ty,
                };
                let iv = self.lower_const_term_value(inner, inner_ty, span)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::OptionalPresent, iv.0 as u64, ty, span))
            }
            TermData::ValNominal {
                ty: nom_ty,
                variant: Some(vidx),
                fields,
            } if fields.is_empty() => {
                let decl = match self.fcu.pool.view(nom_ty) {
                    TermData::Nominal { decl, .. } => decl,
                    _ => DeclId(0),
                };
                Ok(self
                    .unit
                    .push_inst(IirOp::VariantUnit, pack2(decl.0, vidx), ty, span))
            }
            TermData::RuntimeGlobal(gid) => {
                if let Some(
                    fcu::GlobalRuntimeOrigin::StaticAddr(static_decl)
                    | fcu::GlobalRuntimeOrigin::ConstAddr {
                        decl: static_decl, ..
                    },
                ) = self.fcu.runtime_origins.origin(gid)
                {
                    self.register_static(static_decl);
                    Ok(self
                        .unit
                        .push_inst(IirOp::StaticAddr, static_decl.0 as u64, ty, span))
                } else {
                    Ok(self
                        .unit
                        .push_inst(IirOp::LitConstTerm, concrete.0 as u64, ty, span))
                }
            }
            TermData::Hole {
                index,
                sort: Sort::Runtime,
            } => {
                // Live runtime `quote` parameter (`alloc`): load directly from the physical `env_param`!
                if let Some(ep) = self
                    .unit
                    .env_params
                    .iter()
                    .find(|ep| ep.hole_id == index as u32)
                    .or_else(|| self.unit.env_params.get(index as usize))
                    .copied()
                {
                    Ok(self
                        .unit
                        .push_inst(IirOp::Local, ep.local.0 as u64, ep.ty, span))
                } else {
                    Ok(self.unit.push_inst(IirOp::Unit, 0, ty, span))
                }
            }
            _ => Ok(self
                .unit
                .push_inst(IirOp::LitConstTerm, concrete.0 as u64, ty, span)),
        }
    }

    /// Holes are local to each operand's environment. Resolve both
    /// operands in a common alpha scope before comparing their cores.
    fn compare_type_operands(&self, left: ExprId, right: ExprId) -> Option<bool> {
        let operand = |expr| {
            let ty = match self.body.expr_view(expr) {
                ExprView::TypeValue(tr)
                | ExprView::ComptimeValue(tr)
                | ExprView::StagedValue(tr) => tr,
                _ => TypeRef::from_closed(self.extract_comptime_arg_term(expr)?),
            };
            Some(self.subst_type_ref_concrete(ty))
        };
        let lhs = operand(left)?;
        let rhs = operand(right)?;
        let mut scope = semantic_pool::OpenInstanceCanonicalizer::new(&self.fcu.pool, self.tid);
        Some(scope.canon_type_ref(lhs) == scope.canon_type_ref(rhs))
    }

    fn extract_type_operand(&self, expr: ExprId) -> TermId {
        if let Some(ct) = self.extract_comptime_arg_term(expr) {
            return self.subst_term_concrete(ct);
        }
        match self.body.expr_view(expr) {
            ExprView::TypeValue(tr) | ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                self.subst_term_concrete(tr.core)
            }
            ExprView::LitTerm(t) => self.subst_term_concrete(t),
            _ => self.subst_term_concrete(self.body.ty(expr).core),
        }
    }

    fn find_named_field_index(&self, ty: TermId, name: fcu::SymId) -> Option<(DeclId, u32)> {
        if let TermData::Nominal { decl, .. } = self.fcu.pool.view(ty) {
            if let Some(hdr) = self.fcu.decls.nominals.get(decl.0) {
                let words = self.fcu.pool.extra_slice(hdr.fields);
                for (idx, chunk) in words.chunks_exact(2).enumerate() {
                    if chunk[0] == name.0 {
                        return Some((decl, idx as u32));
                    }
                }
            }
        }
        None
    }

    fn unpack_tuple_value(&mut self, tup_v: IirId, span: SourceRange) -> SmallVec<[IirId; 8]> {
        let tup_tr = self.unit.tys[tup_v.index()];
        let elem_terms: SmallVec<[TermId; 8]> = match self.fcu.pool.view(tup_tr.core) {
            TermData::Primitive(semantic_pool::Primitive::Void) => SmallVec::new(),
            TermData::Tuple(ts) => ts.into_iter().collect(),
            TermData::NormalForm { head, args, .. }
                if classify_builtin_nf_head(self.fcu, head) == Some(BuiltinNfLayoutKind::Tuple) =>
            {
                let mut out = SmallVec::new();
                if args.len() == 1 {
                    flatten_tuple_list_arg(&self.fcu.pool, args[0], &mut out, 0);
                } else {
                    out.extend(args.into_iter());
                }
                out
            }
            _ => return SmallVec::new(),
        };
        let mut out = SmallVec::with_capacity(elem_terms.len());
        for (i, et) in elem_terms.into_iter().enumerate() {
            let field_ty = TypeRef::new(et, tup_tr.env);
            out.push(self.unit.push_inst(
                IirOp::AnonField,
                pack2(tup_v.0, i as u32),
                field_ty,
                span,
            ));
        }
        out
    }
}

fn reduce_struct_field_type(
    fcu: &Fcu,
    tid: ThreadId,
    struct_ty: TermId,
    sym_term: TermId,
) -> Option<TermId> {
    let TermData::ValSymbol(fsym) = fcu.pool.view(sym_term) else {
        return None;
    };
    let TermData::Nominal { decl, args } = fcu.pool.view(struct_ty) else {
        return None;
    };
    let args_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
    let hdr = fcu.decls.nominals.get(decl.0)?;
    let words = fcu.pool.extra_slice(hdr.fields);
    for chunk in words.chunks_exact(2) {
        if fcu::SymId(chunk[0]) == fsym {
            let mut fty = TermId(chunk[1]);
            if !args_vec.is_empty() {
                fty = subst_term(&fcu.pool, tid, fty, 0, &args_vec);
            }
            return Some(fty);
        }
    }
    None
}

fn reduce_variant_field_type(
    fcu: &Fcu,
    tid: ThreadId,
    enum_ty: TermId,
    v_term: TermId,
    f_term: TermId,
) -> Option<TermId> {
    let v_idx = match fcu.pool.view(v_term) {
        TermData::ValInt(bi) => bi.to_u64()? as usize,
        _ => return None,
    };
    let f_idx = match fcu.pool.view(f_term) {
        TermData::ValInt(bi) => bi.to_u64()? as usize,
        _ => return None,
    };
    let TermData::Nominal { decl, args } = fcu.pool.view(enum_ty) else {
        return None;
    };
    let args_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
    let hdr = fcu.decls.nominals.get(decl.0)?;
    let words = fcu.pool.extra_slice(hdr.variants);
    if words.is_empty() {
        return None;
    }
    let count = words[0] as usize;
    let mut cursor = 1usize;
    for vi in 0..count {
        if cursor + 3 > words.len() {
            break;
        }
        let field_count = words[cursor + 2] as usize;
        cursor += 3;
        if vi == v_idx {
            if f_idx < field_count && cursor + f_idx * 2 + 1 < words.len() {
                let mut fty = TermId(words[cursor + f_idx * 2 + 1]);
                if !args_vec.is_empty() {
                    fty = subst_term(&fcu.pool, tid, fty, 0, &args_vec);
                }
                return Some(fty);
            }
            return None;
        }
        cursor += field_count * 2;
    }
    None
}

fn flatten_tuple_list_arg(
    pool: &semantic_pool::SemanticPool,
    arg: TermId,
    out: &mut SmallVec<[TermId; 8]>,
    depth: u32,
) {
    if depth > 16 {
        return;
    }
    match pool.view(arg) {
        TermData::ValTuple(es) | TermData::Tuple(es) => {
            out.extend(es.into_iter());
        }
        TermData::ValNominal { fields, .. } => {
            for f in fields {
                out.push(f);
            }
        }
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                flatten_tuple_list_arg(pool, p, out, depth + 1);
            }
        }
        _ => out.push(arg),
    }
}

fn match_impl_subject_pattern(
    pool: &semantic_pool::SemanticPool,
    pat: TermId,
    concrete: TermId,
    bindings: &mut SmallVec<[TermId; 8]>,
) -> bool {
    if pat == concrete {
        return true;
    }
    match pool.view(pat) {
        TermData::Bound {
            depth: 0, index, ..
        } => {
            let idx = index as usize;
            if bindings.len() <= idx {
                bindings.resize(idx + 1, TermId::ANY_TYPE);
            }
            if bindings[idx] == TermId::ANY_TYPE || bindings[idx] == concrete {
                bindings[idx] = concrete;
                true
            } else {
                false
            }
        }
        TermData::Nominal {
            decl: pd,
            args: pargs,
        } => {
            let TermData::Nominal {
                decl: cd,
                args: cargs,
            } = pool.view(concrete)
            else {
                return false;
            };
            if pd != cd || pargs.len() != cargs.len() {
                return false;
            }
            pargs
                .into_iter()
                .zip(cargs.into_iter())
                .all(|(p, c)| match_impl_subject_pattern(pool, p, c, bindings))
        }
        TermData::NormalForm {
            head: ph,
            args: pargs,
            ..
        } => {
            let TermData::NormalForm {
                head: ch,
                args: cargs,
                ..
            } = pool.view(concrete)
            else {
                return false;
            };
            if ph != ch || pargs.len() != cargs.len() {
                return false;
            }
            pargs
                .into_iter()
                .zip(cargs.into_iter())
                .all(|(p, c)| match_impl_subject_pattern(pool, p, c, bindings))
        }
        TermData::Pointer(pi) => {
            let TermData::Pointer(ci) = pool.view(concrete) else {
                return false;
            };
            match_impl_subject_pattern(pool, pi, ci, bindings)
        }
        TermData::Optional(pi) => {
            let TermData::Optional(ci) = pool.view(concrete) else {
                return false;
            };
            match_impl_subject_pattern(pool, pi, ci, bindings)
        }
        TermData::Tuple(ps) => {
            let TermData::Tuple(cs) = pool.view(concrete) else {
                return false;
            };
            if ps.len() != cs.len() {
                return false;
            }
            ps.into_iter()
                .zip(cs.into_iter())
                .all(|(p, c)| match_impl_subject_pattern(pool, p, c, bindings))
        }
        _ => false,
    }
}

pub(crate) fn collect_runtime_hole_indices(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    out: &mut SmallVec<[u16; 4]>,
    depth: u32,
) {
    if depth > 16 || term.is_preinterned() {
        return;
    }
    match pool.view(term) {
        TermData::Hole {
            index,
            sort: Sort::Runtime,
        } => {
            if !out.contains(&index) {
                out.push(index);
            }
        }
        TermData::Pointer(t)
        | TermData::Optional(t)
        | TermData::Lift(t)
        | TermData::PureFunction(t)
        | TermData::UnsafeFunction(t)
        | TermData::ComptimeFunction(t)
        | TermData::AbiFunction { inner: t, .. }
        | TermData::NormalFormFunction { inner: t, .. } => {
            collect_runtime_hole_indices(pool, t, out, depth + 1);
        }
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. }
        | TermData::AssociatedType { args, .. }
        | TermData::ComptimeCall { args, .. } => {
            for a in args {
                collect_runtime_hole_indices(pool, a, out, depth + 1);
            }
        }
        TermData::Tuple(ts) | TermData::ValTuple(ts) | TermData::ClosureContextValue(ts) => {
            for t in ts {
                collect_runtime_hole_indices(pool, t, out, depth + 1);
            }
        }
        TermData::Record(fields) | TermData::ValRecord(fields) => {
            for (_, t) in fields {
                collect_runtime_hole_indices(pool, t, out, depth + 1);
            }
        }
        TermData::ValNominal { ty, fields, .. } => {
            collect_runtime_hole_indices(pool, ty, out, depth + 1);
            for f in fields {
                collect_runtime_hole_indices(pool, f, out, depth + 1);
            }
        }
        TermData::ValListConcat { ty, parts } => {
            collect_runtime_hole_indices(pool, ty, out, depth + 1);
            for p in parts {
                collect_runtime_hole_indices(pool, p, out, depth + 1);
            }
        }
        TermData::ErrorResult { errors, result } => {
            for e in errors {
                collect_runtime_hole_indices(pool, e, out, depth + 1);
            }
            collect_runtime_hole_indices(pool, result, out, depth + 1);
        }
        TermData::DeferredErrorResult { errors, result } => {
            collect_runtime_hole_indices(pool, errors, out, depth + 1);
            collect_runtime_hole_indices(pool, result, out, depth + 1);
        }
        TermData::Computation { result, .. } => {
            collect_runtime_hole_indices(pool, result, out, depth + 1);
        }
        TermData::Function { params, result } => {
            for p in params {
                collect_runtime_hole_indices(pool, p.ty, out, depth + 1);
            }
            collect_runtime_hole_indices(pool, result, out, depth + 1);
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            for c in environment {
                collect_runtime_hole_indices(pool, c, out, depth + 1);
            }
            collect_runtime_hole_indices(pool, signature, out, depth + 1);
        }
        TermData::ContextualClosure { context, signature } => {
            collect_runtime_hole_indices(pool, context, out, depth + 1);
            collect_runtime_hole_indices(pool, signature, out, depth + 1);
        }
        TermData::RefinedTrait { base, args, .. } => {
            collect_runtime_hole_indices(pool, base, out, depth + 1);
            for a in args {
                collect_runtime_hole_indices(pool, a, out, depth + 1);
            }
        }
        TermData::RefinedCallback { base, .. } => {
            collect_runtime_hole_indices(pool, base, out, depth + 1);
        }
        TermData::ValOptional { ty, value } => {
            collect_runtime_hole_indices(pool, ty, out, depth + 1);
            if let Some(v) = value {
                collect_runtime_hole_indices(pool, v, out, depth + 1);
            }
        }
        TermData::ValError { ty, label, value } => {
            collect_runtime_hole_indices(pool, ty, out, depth + 1);
            if let Some(l) = label {
                collect_runtime_hole_indices(pool, l, out, depth + 1);
            }
            collect_runtime_hole_indices(pool, value, out, depth + 1);
        }
        _ => {}
    }
}

/// Issue 0159: Share the complete `collect_runtime_hole_indices` traversal (including
/// `ValNominal`/`ValListConcat` inside `Tuple<...>` normal-form types and `Record`/`ValOptional`/
/// `ValError`) so `DropGlueRoot.env_shape` and `subst_type_ref_concrete` never miss runtime holes.
fn max_runtime_hole_index(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    depth: u32,
) -> Option<u16> {
    let mut holes: SmallVec<[u16; 4]> = SmallVec::new();
    collect_runtime_hole_indices(pool, term, &mut holes, depth);
    holes.into_iter().max()
}

fn is_rvalue_temp_body_expr(body: BodyIrRef<'_>, expr: ExprId) -> bool {
    if expr.is_none() || expr.index() >= body.node_count() {
        return false;
    }
    match body.expr_view(expr) {
        ExprView::Local(_)
        | ExprView::StaticAddress(_)
        | ExprView::ConstAddress { .. }
        | ExprView::ReadPtr(_)
        | ExprView::PtrField { .. }
        | ExprView::PtrAnonField { .. }
        | ExprView::AddressOf(_) => false,
        ExprView::Field { value, .. }
        | ExprView::AnonField { value, .. }
        | ExprView::NamedField { value, .. }
        | ExprView::AssertReachability { value, .. } => is_rvalue_temp_body_expr(body, value),
        _ => true,
    }
}

#[derive(Clone, Copy)]
enum DropTermBinding<'a> {
    Closed(TermId),
    InEnv(TermId, &'a [DropTermBinding<'a>]),
}

fn drop_binding_term_and_env<'a>(b: DropTermBinding<'a>) -> (TermId, &'a [DropTermBinding<'a>]) {
    match b {
        DropTermBinding::Closed(t) => (t, &[]),
        DropTermBinding::InEnv(t, env) => (t, env),
    }
}

fn drop_binding_child<'a>(t: TermId, env: &'a [DropTermBinding<'a>]) -> DropTermBinding<'a> {
    if env.is_empty() {
        DropTermBinding::Closed(t)
    } else {
        DropTermBinding::InEnv(t, env)
    }
}

fn flatten_drop_env_for_trait(fcu: &Fcu, env: &[DropTermBinding<'_>]) -> SmallVec<[TermId; 8]> {
    env.iter()
        .map(|&b| {
            let mut cur = b;
            for _ in 0..16 {
                let (t, e) = drop_binding_term_and_env(cur);
                if let TermData::Bound { index, .. } = fcu.pool.view(t) {
                    if let Some(&next) = e.get(index as usize) {
                        cur = next;
                        continue;
                    }
                }
                return t;
            }
            drop_binding_term_and_env(cur).0
        })
        .collect()
}

/// Issue 0157: Zero-interning recursive `Bound`-substituting `needs_drop` check used when no
/// worker `ThreadId` is available (e.g. during parallel LLVM emission).
pub(crate) fn term_needs_drop_iir(fcu: &Fcu, ty: TermId, depth: usize) -> bool {
    term_needs_drop_iir_binding(fcu, DropTermBinding::Closed(ty), depth)
}

fn term_needs_drop_iir_binding(fcu: &Fcu, binding: DropTermBinding<'_>, depth: usize) -> bool {
    if depth > 24 {
        return false;
    }
    let (ty, env) = drop_binding_term_and_env(binding);
    if ty == TermId::VOID || ty == TermId::NEVER || ty == TermId::ANY_TYPE {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Bound { index, .. } => {
            if let Some(&resolved) = env.get(index as usize) {
                term_needs_drop_iir_binding(fcu, resolved, depth + 1)
            } else {
                false
            }
        }
        TermData::Primitive(semantic_pool::Primitive::Continuation)
        | TermData::TraitObject { .. } => true,
        TermData::Nominal { decl, args } => {
            if let Some(drop_tr) = fcu.protocols.drop_trait {
                let has_drop = if env.is_empty() {
                    fcu.type_satisfies_trait_impl(drop_tr, ty)
                } else {
                    let flat_env = flatten_drop_env_for_trait(fcu, env);
                    fcu.type_satisfies_trait_impl_with_env(drop_tr, ty, &flat_env)
                };
                if has_drop {
                    return true;
                }
            }
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                let child_env: SmallVec<[DropTermBinding<'_>; 8]> = args
                    .into_iter()
                    .map(|a| {
                        if let TermData::Bound { index, .. } = fcu.pool.view(a) {
                            env.get(index as usize)
                                .copied()
                                .unwrap_or(DropTermBinding::Closed(a))
                        } else {
                            drop_binding_child(a, env)
                        }
                    })
                    .collect();
                match hdr.kind {
                    DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype => {
                        let words = fcu.pool.extra_slice(hdr.fields);
                        for chunk in words.chunks_exact(2) {
                            let raw_ft = TermId(chunk[1]);
                            if raw_ft != ty
                                && term_needs_drop_iir_binding(
                                    fcu,
                                    drop_binding_child(raw_ft, &child_env),
                                    depth + 1,
                                )
                            {
                                return true;
                            }
                        }
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => {
                        let words = fcu.pool.extra_slice(hdr.variants);
                        if !words.is_empty() {
                            let vcount = words[0] as usize;
                            let mut cursor = 1usize;
                            for _ in 0..vcount {
                                if cursor + 3 > words.len() {
                                    break;
                                }
                                let fcount = words[cursor + 2] as usize;
                                cursor += 3;
                                for _ in 0..fcount {
                                    if cursor + 2 > words.len() {
                                        break;
                                    }
                                    let raw_ft = TermId(words[cursor + 1]);
                                    cursor += 2;
                                    if raw_ft != ty
                                        && term_needs_drop_iir_binding(
                                            fcu,
                                            drop_binding_child(raw_ft, &child_env),
                                            depth + 1,
                                        )
                                    {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        TermData::Tuple(elems) => elems
            .into_iter()
            .any(|e| term_needs_drop_iir_binding(fcu, drop_binding_child(e, env), depth + 1)),
        TermData::Record(fields) => fields.into_iter().any(|(_, ft)| {
            term_needs_drop_iir_binding(fcu, drop_binding_child(ft, env), depth + 1)
        }),
        TermData::Optional(inner) => {
            term_needs_drop_iir_binding(fcu, drop_binding_child(inner, env), depth + 1)
        }
        TermData::ErrorResult { errors, result } => {
            term_needs_drop_iir_binding(fcu, drop_binding_child(result, env), depth + 1)
                || errors.into_iter().any(|e| {
                    term_needs_drop_iir_binding(fcu, drop_binding_child(e, env), depth + 1)
                })
        }
        TermData::Closure { environment, .. } => environment
            .into_iter()
            .any(|e| term_needs_drop_iir_binding(fcu, drop_binding_child(e, env), depth + 1)),
        TermData::ContextualClosure { signature, context } => {
            matches!(fcu.pool.view(signature), TermData::TraitObject { .. })
                || match fcu.pool.view(context) {
                    TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => {
                        elems.into_iter().any(|e| {
                            term_needs_drop_iir_binding(fcu, drop_binding_child(e, env), depth + 1)
                        })
                    }
                    _ => false,
                }
        }
        TermData::NormalForm { head, args, .. } => {
            let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            match classify_builtin_nf_head(fcu, head) {
                Some(
                    BuiltinNfLayoutKind::ManuallyDropStorage
                    | BuiltinNfLayoutKind::MaybeUninitStorage
                    | BuiltinNfLayoutKind::SimdStorage
                    | BuiltinNfLayoutKind::List,
                ) => false,
                Some(BuiltinNfLayoutKind::Array) => {
                    let len = arg_vec
                        .get(1)
                        .and_then(|&t| {
                            let resolved_len = match fcu.pool.view(t) {
                                TermData::Bound { index, .. } => env
                                    .get(index as usize)
                                    .map(|&b| drop_binding_term_and_env(b).0)
                                    .unwrap_or(t),
                                _ => t,
                            };
                            match fcu.pool.view(resolved_len) {
                                TermData::ValInt(bi) => bi.to_u64(),
                                _ => None,
                            }
                        })
                        .unwrap_or(0);
                    len > 0
                        && arg_vec.first().is_some_and(|&elem| {
                            term_needs_drop_iir_binding(
                                fcu,
                                drop_binding_child(elem, env),
                                depth + 1,
                            )
                        })
                }
                Some(BuiltinNfLayoutKind::Tuple) => {
                    let mut elems = SmallVec::<[TermId; 8]>::new();
                    for a in arg_vec {
                        collect_tuple_nf_elems_iir(fcu, a, &mut elems, 0);
                    }
                    elems.into_iter().any(|e| {
                        term_needs_drop_iir_binding(fcu, drop_binding_child(e, env), depth + 1)
                    })
                }
                None => false,
            }
        }
        _ => false,
    }
}

/// Issue 0157: Exact recursive `subst_term`-backed `needs_drop` check for IIR lowering.
pub(crate) fn term_needs_drop_iir_with_tid(
    fcu: &Fcu,
    tid: ThreadId,
    ty: TermId,
    depth: usize,
) -> bool {
    if depth > 24 || ty == TermId::VOID || ty == TermId::NEVER || ty == TermId::ANY_TYPE {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(semantic_pool::Primitive::Continuation)
        | TermData::TraitObject { .. } => true,
        TermData::Nominal { decl, args } => {
            if let Some(drop_tr) = fcu.protocols.drop_trait {
                if fcu.type_satisfies_trait_impl(drop_tr, ty) {
                    return true;
                }
            }
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                let resolve = |raw_ft: TermId| -> TermId {
                    if arg_vec.is_empty() {
                        raw_ft
                    } else {
                        subst_term(&fcu.pool, tid, raw_ft, 0, &arg_vec)
                    }
                };
                match hdr.kind {
                    DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype => {
                        let words = fcu.pool.extra_slice(hdr.fields);
                        for chunk in words.chunks_exact(2) {
                            let ft = resolve(TermId(chunk[1]));
                            if ft != ty && term_needs_drop_iir_with_tid(fcu, tid, ft, depth + 1) {
                                return true;
                            }
                        }
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => {
                        let words = fcu.pool.extra_slice(hdr.variants);
                        if !words.is_empty() {
                            let vcount = words[0] as usize;
                            let mut cursor = 1usize;
                            for _ in 0..vcount {
                                if cursor + 3 > words.len() {
                                    break;
                                }
                                let fcount = words[cursor + 2] as usize;
                                cursor += 3;
                                for _ in 0..fcount {
                                    if cursor + 2 > words.len() {
                                        break;
                                    }
                                    let ft = resolve(TermId(words[cursor + 1]));
                                    cursor += 2;
                                    if ft != ty
                                        && term_needs_drop_iir_with_tid(fcu, tid, ft, depth + 1)
                                    {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        TermData::Tuple(elems) => elems
            .into_iter()
            .any(|e| term_needs_drop_iir_with_tid(fcu, tid, e, depth + 1)),
        TermData::Record(fields) => fields
            .into_iter()
            .any(|(_, ft)| term_needs_drop_iir_with_tid(fcu, tid, ft, depth + 1)),
        TermData::Optional(inner) => term_needs_drop_iir_with_tid(fcu, tid, inner, depth + 1),
        TermData::ErrorResult { errors, result } => {
            term_needs_drop_iir_with_tid(fcu, tid, result, depth + 1)
                || errors
                    .into_iter()
                    .any(|e| term_needs_drop_iir_with_tid(fcu, tid, e, depth + 1))
        }
        TermData::Closure { environment, .. } => environment
            .into_iter()
            .any(|e| term_needs_drop_iir_with_tid(fcu, tid, e, depth + 1)),
        TermData::ContextualClosure { signature, context } => {
            matches!(fcu.pool.view(signature), TermData::TraitObject { .. })
                || match fcu.pool.view(context) {
                    TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => elems
                        .into_iter()
                        .any(|e| term_needs_drop_iir_with_tid(fcu, tid, e, depth + 1)),
                    _ => false,
                }
        }
        TermData::NormalForm { head, args, .. } => {
            let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            match classify_builtin_nf_head(fcu, head) {
                Some(
                    BuiltinNfLayoutKind::ManuallyDropStorage
                    | BuiltinNfLayoutKind::MaybeUninitStorage
                    | BuiltinNfLayoutKind::SimdStorage
                    | BuiltinNfLayoutKind::List,
                ) => false,
                Some(BuiltinNfLayoutKind::Array) => {
                    let len = arg_vec
                        .get(1)
                        .and_then(|&t| match fcu.pool.view(t) {
                            TermData::ValInt(bi) => bi.to_u64(),
                            _ => None,
                        })
                        .unwrap_or(0);
                    len > 0
                        && arg_vec.first().is_some_and(|&elem| {
                            term_needs_drop_iir_with_tid(fcu, tid, elem, depth + 1)
                        })
                }
                Some(BuiltinNfLayoutKind::Tuple) => {
                    let mut elems = SmallVec::<[TermId; 8]>::new();
                    for a in arg_vec {
                        collect_tuple_nf_elems_iir(fcu, a, &mut elems, 0);
                    }
                    elems
                        .into_iter()
                        .any(|e| term_needs_drop_iir_with_tid(fcu, tid, e, depth + 1))
                }
                None => false,
            }
        }
        _ => false,
    }
}

fn collect_tuple_nf_elems_iir(
    fcu: &Fcu,
    term: TermId,
    out: &mut SmallVec<[TermId; 8]>,
    depth: usize,
) {
    if depth > 16 {
        out.push(term);
        return;
    }
    match fcu.pool.view(term) {
        TermData::ValTuple(es) | TermData::Tuple(es) => {
            for e in es {
                out.push(e);
            }
        }
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                collect_tuple_nf_elems_iir(fcu, p, out, depth + 1);
            }
        }
        TermData::ValNominal { fields, .. } => {
            for f in fields {
                collect_tuple_nf_elems_iir(fcu, f, out, depth + 1);
            }
        }
        _ => out.push(term),
    }
}
