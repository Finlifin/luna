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
use rustc_hash::FxHashMap;
use semantic_pool::{
    RuntimeAtom, RuntimeAtomKind, SemanticPool, TermData, TermKey, compose_env, subst_holes,
    subst_rigids, subst_term,
};
use smallvec::SmallVec;

use crate::mono::{
    DropGlueRoot, DynVtableKey, EnvSlotDeliveryKind, MonoKey, RuntimeEnvShape, RuntimeEnvShapeId,
    compute_physical_codegen_key, hash_term_structural, intern_runtime_env_shape,
    mangle_physical_symbol, resolve_runtime_env_shape,
};
use crate::unit::{
    AffineParamDisposition, BehaviorAttributes, CleanupActionKind, EnvDeliverySource,
    FunctionLinkAttrs, IirEnvParam, IirId, IirLocalMeta, IirOp, IirParam, IirUnit,
    LoweredCleanupSite, PointerParamAttrs, RuntimeEnvDeliveryEntry, RuntimeEnvDeliveryPlan,
    ScalarCmpOp, SummaryCleanupSite, convert_bit_selection, decode_callsite_behaviors,
    decode_cleanup_plan, decode_param_contracts, encode_iir_bit_selections, is_flow_check_elided,
};
use crate::verify::verify_iir_unit_and_emit;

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
    rigid_type_params: SmallVec<[DeclId; 4]>,

    // Summary extras
    flow_elisions: &'a [u32],
    cleanup_by_expr: FxHashMap<u32, SmallVec<[SummaryCleanupSite; 2]>>,
    declared_drop_roots: Vec<TermId>,
    callsite_by_expr: FxHashMap<u32, u32>,

    // Lowering state
    expr_map: FxHashMap<ExprId, IirId>,
    dispatch_hasher: Sha256,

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

        let rigid_type_params: SmallVec<[DeclId; 4]> = fcu
            .decls
            .sigs
            .get(key.decl.0)
            .map(|sig| {
                fcu.pool
                    .extra_slice(sig.type_params)
                    .iter()
                    .copied()
                    .map(DeclId)
                    .collect()
            })
            .unwrap_or_default();

        let flow_elisions = fcu.summaries.extra_slice(summary.flow_elisions);
        let decoded_plan = decode_cleanup_plan(fcu.summaries.extra_slice(summary.cleanup_sites));
        let mut cleanup_by_expr: FxHashMap<u32, SmallVec<[SummaryCleanupSite; 2]>> =
            FxHashMap::default();
        for site in decoded_plan.sites {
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
            match_plans: Vec::with_capacity(body.match_plans.len()),
            root: IirId::NONE,
            callees: Vec::new(),
            drop_glues: Vec::new(),
            vtables: Vec::new(),
            nominals: Vec::new(),
            statics: Vec::new(),
        };

        let mut dispatch_hasher = Sha256::new();
        dispatch_hasher.update(b"FLURRY_DISPATCH_HASH_V1");

        Self {
            fcu,
            tid,
            key,
            shape,
            body,
            summary,
            type_args,
            rigid_type_params,
            flow_elisions,
            cleanup_by_expr,
            declared_drop_roots,
            callsite_by_expr,
            expr_map: FxHashMap::default(),
            dispatch_hasher,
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
        let param_contracts =
            decode_param_contracts(self.fcu.summaries.extra_slice(self.summary.param_contracts));

        // 1. Substitute all locals (preserving dense LocalIdx indexing).
        for loc in self.body.locals {
            let ty = self.subst_type_ref_concrete(loc.ty);
            self.unit.locals.push(IirLocalMeta {
                ty,
                name: loc.name,
                flags: loc.flags,
                scope_depth: loc.scope_depth,
            });
        }

        // 2. Build concrete runtime params (erasing comptime-only params).
        let param_count = (self.body.header.param_count as usize).min(self.unit.locals.len());
        for i in 0..param_count {
            let loc = self.unit.locals[i];
            if loc.flags.contains(LocalFlags::COMPTIME_REF)
                || self.is_comptime_erased_type(loc.ty.core)
            {
                continue;
            }
            let (mut ptr_attrs, disposition) = param_contracts
                .params
                .get(i)
                .copied()
                .unwrap_or((PointerParamAttrs::empty(), AffineParamDisposition::Copy));
            // Promote any `separated(a, b)` participant to `NOALIAS` if pointer-typed.
            let p_idx = self.unit.params.len() as u16;
            if matches!(self.fcu.pool.view(loc.ty.core), TermData::Pointer(_))
                && self
                    .unit
                    .separated_params
                    .iter()
                    .any(|&(a, b)| a == p_idx || b == p_idx)
            {
                ptr_attrs |= PointerParamAttrs::NOALIAS;
            }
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

        // 4. Lower error_row and effect_row (strictly separate, applying DefaultAllocator zero-AllocErr!).
        let raw_error_row = self.subst_term_concrete(self.summary.error_row);
        self.unit.error_row = self.apply_alloc_err_policy(raw_error_row);
        self.unit.effect_row = self.subst_term_concrete(self.summary.effect_row);

        // 5. Lower patterns & match_plans (substituting concrete types).
        self.lower_patterns_and_match_plans();

        // 6. Lower expression DAG rooted at `body.root`.
        if self.body.root.is_some() {
            let root_iir = self.lower_expr(self.body.root)?;
            self.unit.root = root_iir;
            self.unit.return_ty = self.unit.tys[root_iir.index()];
        } else {
            self.unit.return_ty = TypeRef::from_closed(TermId::VOID);
        }

        // 6b. Register any explicit `DropGlue(TermId)` roots published by `fcu_verify`.
        let roots = std::mem::take(&mut self.declared_drop_roots);
        for raw_ty in roots {
            let concrete_ty = self.subst_term_concrete(raw_ty);
            let env_shape = self.infer_env_shape_for_type(TypeRef::from_closed(concrete_ty));
            self.register_drop_glue(DropGlueRoot::new(concrete_ty, env_shape));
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
        self.unit.physical_key = pkey;
        self.unit.symbol = mangle_physical_symbol(self.fcu, &pkey);
        self.unit.recompute_hashes(self.fcu);

        Ok(self.unit.clone())
    }

    fn build_env_delivery_plan(&mut self) {
        // First map declared `body.env_params` against `self.shape.slots`.
        for (i, ep) in self.body.env_params.iter().enumerate() {
            let slot_spec = self
                .shape
                .slots
                .iter()
                .find(|s| s.hole_id == ep.hole_id)
                .or_else(|| self.shape.slots.get(i))
                .copied();

            let ty = self.subst_type_ref_concrete(ep.ty);
            let delivery_kind = slot_spec
                .map(|s| s.kind)
                .unwrap_or(EnvSlotDeliveryKind::RuntimePointer);
            let global_id = slot_spec.and_then(|s| s.global_id);

            let source = match delivery_kind {
                EnvSlotDeliveryKind::DefaultAllocator => {
                    self.unit.env_delivery_plan.eliminates_alloc_err = true;
                    EnvDeliverySource::DefaultAllocatorZeroSize
                }
                EnvSlotDeliveryKind::GlobalSingleton => {
                    EnvDeliverySource::GlobalSingleton(global_id.unwrap_or(GlobalRuntimeId(0)))
                }
                EnvSlotDeliveryKind::RuntimePointer | EnvSlotDeliveryKind::RuntimeValue => {
                    let env_param_idx = self.unit.env_params.len() as u16;
                    self.unit.env_params.push(IirEnvParam {
                        decl: ep.decl,
                        hole_id: ep.hole_id,
                        local: ep.local,
                        ty,
                        delivery_kind,
                        global_id: None,
                    });
                    EnvDeliverySource::EnvParam(env_param_idx)
                }
                EnvSlotDeliveryKind::FieldDerived => {
                    let s = slot_spec.expect("field derived slot spec");
                    EnvDeliverySource::FieldOf {
                        base_entry: s.base_slot,
                        field_index: s.field_index,
                    }
                }
            };

            self.unit
                .env_delivery_plan
                .entries
                .push(RuntimeEnvDeliveryEntry {
                    hole_id: ep.hole_id,
                    carrier_ty: ty.core,
                    source,
                });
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

    fn lower_patterns_and_match_plans(&mut self) {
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
                self.unit.match_plans.push(mp);
            }
        }
    }

    // ── Type & Environment Substitution Helpers ──────────────────────────────

    fn is_comptime_erased_type(&self, term: TermId) -> bool {
        match self.fcu.pool.view(term) {
            TermData::Primitive(p) => p.is_comptime_only(),
            TermData::DomainMarker(_) => true,
            _ => false,
        }
    }

    fn subst_type_ref_concrete(&self, ty: TypeRef) -> TypeRef {
        let core = self.subst_term_concrete(ty.core);
        let env = self.subst_runtime_env(ty.env);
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

    fn subst_term_concrete(&self, term: TermId) -> TermId {
        let pool = &self.fcu.pool;
        let tid = self.tid;

        // 1. Substitute de Bruijn `Bound { depth: 0, index }` with `type_args`.
        let t1 = if self.type_args.is_empty() {
            term
        } else {
            subst_term(pool, tid, term, 0, &self.type_args)
        };

        // 2. Substitute canonical `Hole { index, sort }`.
        let t2 = subst_holes(pool, tid, t1, &mut |idx, sort| match sort {
            Sort::Type | Sort::ComptimeValue => self.type_args.get(idx as usize).copied(),
            Sort::Runtime => {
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
                    // RuntimePointer/RuntimeValue holes live in `TypeRef.env`; if a runtime carrier
                    // type is explicitly substituted into a nominal type arg, use its concrete carrier.
                    EnvSlotDeliveryKind::RuntimePointer
                    | EnvSlotDeliveryKind::RuntimeValue
                    | EnvSlotDeliveryKind::FieldDerived => Some(slot.carrier_ty),
                }
            }
        });

        // 3. Substitute `Rigid { decl, .. }` from signature's `type_params`.
        let t3 = if self.rigid_type_params.is_empty() || self.type_args.is_empty() {
            t2
        } else {
            subst_rigids(pool, tid, t2, &mut |decl, _sort| {
                self.rigid_type_params
                    .iter()
                    .position(|&d| d == decl)
                    .and_then(|pos| self.type_args.get(pos).copied())
            })
        };

        // 4. Apply DefaultAllocator zero-AllocErr reduction on concrete error types.
        self.apply_alloc_err_policy(t3)
    }

    fn apply_alloc_err_policy(&self, term: TermId) -> TermId {
        if !self.shape.eliminates_alloc_err {
            return term;
        }
        let pool: &SemanticPool = &self.fcu.pool;
        let tid = self.tid;
        let alloc_err = self.shape.alloc_err_ty;

        let is_alloc_err = |e: TermId| -> bool {
            if let Some(ae) = alloc_err {
                if e == ae || pool.stable_hash(e) == pool.stable_hash(ae) {
                    return true;
                }
            }
            if let TermData::Nominal { decl, .. } = pool.view(e) {
                if let Some(path) = self.fcu.cold_meta.decl_path(decl) {
                    if path.ends_with("AllocErr") {
                        return true;
                    }
                }
                if let Some(meta) = self.fcu.decls.meta(decl) {
                    if pool.sym_str(meta.name) == "AllocErr" {
                        return true;
                    }
                }
            }
            false
        };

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
        let pool = &self.fcu.pool;
        let h = pool.stable_hash(root.ty);
        for (i, existing) in self.unit.drop_glues.iter().enumerate() {
            if existing.env_shape == root.env_shape && pool.stable_hash(existing.ty) == h {
                return i as u32;
            }
        }
        // Dropping a concrete type distinguishes physical codegen if destructors differ!
        self.dispatch_hasher.update(b"DROP");
        hash_term_structural(pool, root.ty, &mut self.dispatch_hasher);
        let idx = self.unit.drop_glues.len() as u32;
        self.unit.drop_glues.push(root);
        idx
    }

    fn register_vtable(&mut self, vt: DynVtableKey) -> u32 {
        let pool = &self.fcu.pool;
        let subj_h = pool.stable_hash(vt.subject_ty);
        for (i, existing) in self.unit.vtables.iter().enumerate() {
            if existing.interface == vt.interface
                && existing.env_shape == vt.env_shape
                && pool.stable_hash(existing.subject_ty) == subj_h
            {
                return i as u32;
            }
        }
        self.dispatch_hasher.update(b"VTABLE");
        self.dispatch_hasher.update_u32(vt.interface.0);
        hash_term_structural(pool, vt.subject_ty, &mut self.dispatch_hasher);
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

    // ── Expression Lowering ──────────────────────────────────────────────────

    fn lower_expr(&mut self, expr_id: ExprId) -> Result<IirId, DiagId> {
        if expr_id.is_none() {
            return Ok(IirId::NONE);
        }
        if let Some(&mapped) = self.expr_map.get(&expr_id) {
            return Ok(mapped);
        }

        let inner_iir = self.lower_expr_inner(expr_id)?;

        // Inject verified cleanup/drop sites from `FnVerificationSummary::cleanup_sites`!
        let final_iir = if let Some(sites) = self.cleanup_by_expr.get(&expr_id.0).cloned() {
            let span = self.body.span(expr_id);
            let result_ty = self.unit.tys[inner_iir.index()];
            let mut drop_insts: SmallVec<[IirId; 4]> = SmallVec::with_capacity(sites.len());
            let mut pending_records: SmallVec<
                [(IirId, CleanupActionKind, LocalIdx, OptTermId, Option<u32>); 4],
            > = SmallVec::with_capacity(sites.len());

            for site in sites {
                match site.action {
                    CleanupActionKind::DropTraitObject => {
                        let iface = DeclId(site.payload);
                        let drop_id = self.unit.push_inst(
                            IirOp::DropTraitObject,
                            pack2(site.local.0, iface.0),
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        );
                        drop_insts.push(drop_id);
                        pending_records.push((
                            drop_id,
                            site.action,
                            site.local,
                            OptTermId::NONE,
                            None,
                        ));
                    }
                    CleanupActionKind::InvokeDrop
                    | CleanupActionKind::ConditionalDrop
                    | CleanupActionKind::SetDropFlag
                    | CleanupActionKind::ClearDropFlag
                    | CleanupActionKind::DropPartialField
                    | CleanupActionKind::ScopeExitDrop
                    | CleanupActionKind::Release
                    | CleanupActionKind::SwitchVariant => {
                        let drop_ty = self.subst_term_concrete(TermId(site.payload));
                        let drop_env_shape = self.infer_env_shape_for_type(
                            self.unit
                                .locals
                                .get(site.local.index())
                                .map_or(TypeRef::from_closed(drop_ty), |l| l.ty),
                        );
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
                        drop_insts.push(drop_id);
                        pending_records.push((
                            drop_id,
                            site.action,
                            site.local,
                            OptTermId::some(drop_ty),
                            Some(glue_idx),
                        ));
                    }
                }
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
        } else {
            inner_iir
        };

        self.expr_map.insert(expr_id, final_iir);
        Ok(final_iir)
    }

    fn infer_env_shape_for_type(&self, ty: TypeRef) -> RuntimeEnvShapeId {
        if ty.env.is_empty() {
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
        // Inspect if caller is delivering DefaultAllocator or custom runtime pointer(s).
        if env_args.len() == 1 {
            if let ExprView::Local(l) = self.body.expr_view(env_args[0]) {
                if let Some(ep) = self.body.env_params.iter().find(|e| e.local == l) {
                    if let Some(slot) = self.shape.slots.iter().find(|s| s.hole_id == ep.hole_id) {
                        if slot.kind == EnvSlotDeliveryKind::DefaultAllocator {
                            return RuntimeEnvShapeId::DEFAULT_ALLOCATOR;
                        }
                    }
                }
            }
            return RuntimeEnvShapeId::CUSTOM_ALLOCATOR_PTR;
        }
        let mut slots = SmallVec::with_capacity(env_args.len());
        for (i, &ea) in env_args.iter().enumerate() {
            let carrier_ty = self.subst_term_concrete(self.body.ty(ea).core);
            slots.push(crate::mono::RuntimeEnvSlotSpec::custom_allocator_ptr(
                i as u32, i as u64, carrier_ty,
            ));
        }
        intern_runtime_env_shape(RuntimeEnvShape {
            slots,
            eliminates_alloc_err: false,
            alloc_err_ty: None,
        })
    }

    fn lower_expr_inner(&mut self, expr_id: ExprId) -> Result<IirId, DiagId> {
        let span = self.body.span(expr_id);
        let raw_ty = self.body.ty(expr_id);
        let ty = self.subst_type_ref_concrete(raw_ty);
        let view = self.body.expr_view(expr_id);

        match view {
            // --- A. Literals, locals, functions & frozen values ---
            ExprView::Unit => Ok(self.unit.push_inst(IirOp::Unit, 0, ty, span)),
            ExprView::LitBool(b) => Ok(self.unit.push_inst(IirOp::LitBool, b as u64, ty, span)),
            ExprView::LitChar(c) => Ok(self.unit.push_inst(IirOp::LitChar, c as u64, ty, span)),
            ExprView::LitF16(b) => Ok(self.unit.push_inst(IirOp::LitF16, b as u64, ty, span)),
            ExprView::LitBf16(b) => Ok(self.unit.push_inst(IirOp::LitBf16, b as u64, ty, span)),
            ExprView::LitF32(b) => Ok(self.unit.push_inst(IirOp::LitF32, b as u64, ty, span)),
            ExprView::LitF64(b) => Ok(self.unit.push_inst(IirOp::LitF64, b, ty, span)),
            ExprView::LitI64(v) => Ok(self.unit.push_inst(IirOp::LitI64, v as u64, ty, span)),
            ExprView::LitU64(v) => Ok(self.unit.push_inst(IirOp::LitU64, v, ty, span)),
            ExprView::LitStr(s) => Ok(self.unit.push_inst(IirOp::LitStr, s.0 as u64, ty, span)),
            ExprView::LitSym(s) => Ok(self.unit.push_inst(IirOp::LitSym, s.0 as u64, ty, span)),
            ExprView::LitTerm(t) => {
                let concrete = self.subst_term_concrete(t);
                Ok(self
                    .unit
                    .push_inst(IirOp::LitConstTerm, concrete.0 as u64, ty, span))
            }
            ExprView::LitPendingNum { spelling, .. } => Err(self.emit_lower_error(
                span,
                format!(
                    "unresolved pending numeric literal `{}` cannot enter concrete IIR",
                    self.fcu.pool.sym_str(spelling)
                ),
            )),
            ExprView::Local(l) => Ok(self.unit.push_inst(IirOp::Local, l.0 as u64, ty, span)),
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
                self.dispatch_hasher.update_u32(interface.0);
                self.dispatch_hasher.update_u32(member.0);
                hash_term_structural(&self.fcu.pool, concrete_subj.core, &mut self.dispatch_hasher);

                let arg_slice = self.fcu.pool.alloc_term_slice(self.tid, &combined);
                let env_shape = self.infer_env_shape_for_type(concrete_subj);
                let idx = self.register_callee(MonoKey::new(member, arg_slice, env_shape));
                Ok(self.unit.push_inst(IirOp::FnRef, idx as u64, ty, span))
            }
            ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr) => {
                let concrete = self.subst_term_concrete(tr.core);
                Ok(self
                    .unit
                    .push_inst(IirOp::LitConstTerm, concrete.0 as u64, ty, span))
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
                Ok(self.unit.push_inst(IirOp::EffectRequest, data, ty, span))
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
                    let mut lowered_arms: Vec<(body_ir::PatId, IirId, IirId)> =
                        Vec::with_capacity(hd.arm_count());
                    for arm in hd.arms() {
                        let g = self.lower_expr(arm.guard)?;
                        let b = self.lower_expr(arm.body)?;
                        lowered_arms.push((arm.pattern, g, b));
                    }
                    let off = self.unit.extra.len() as u32;
                    self.unit.extra.extend_from_slice(&[
                        hd.operation.declaration.0,
                        op_args.start,
                        op_args.len,
                        hd.abi as u32,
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
                let mut stmts: SmallVec<[IirId; 8]> = SmallVec::with_capacity(statements.len());
                for s in statements.iter() {
                    stmts.push(self.lower_expr(s)?);
                }
                let res = self.lower_expr(result)?;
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
                let g = self.lower_expr(guard)?;
                let o = self.lower_expr(otherwise)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[v.0, g.0, o.0]);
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
                let t = self.lower_expr(then_branch)?;
                let e = self.lower_expr(else_branch)?;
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
                let scrutinee_core = self.unit.tys[v.index()].core;
                let mut is_error_elim =
                    matches!(self.fcu.pool.view(scrutinee_core), TermData::ErrorResult { .. });
                let mut lowered_arms: Vec<(body_ir::PatId, IirId, IirId)> = Vec::new();
                for arm in ExprView::match_arms(arms_raw) {
                    if matches!(self.unit.patterns.view(arm.pattern), PatView::ErrorResult { .. }) {
                        is_error_elim = true;
                    }
                    let g = self.lower_expr(arm.guard)?;
                    let b = self.lower_expr(arm.body)?;
                    lowered_arms.push((arm.pattern, g, b));
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(match_plan.0);
                self.unit.extra.push(lowered_arms.len() as u32);
                for (p, g, b) in lowered_arms {
                    self.unit.extra.extend_from_slice(&[p.0, g.0, b.0]);
                }
                let op = if is_error_elim {
                    IirOp::ErrorElim
                } else {
                    IirOp::Match
                };
                Ok(self.unit.push_inst(op, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::Loop { identity, body } => {
                let b = self.lower_expr(body)?;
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
                let v = self.lower_expr(val)?;
                Ok(self.unit.push_inst(IirOp::Return, v.0 as u64, ty, span))
            }
            ExprView::Discard(e) => {
                let v = self.lower_expr(e)?;
                Ok(self.unit.push_inst(IirOp::Discard, v.0 as u64, ty, span))
            }
            ExprView::UnsafeScope(e) => {
                let v = self.lower_expr(e)?;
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
                let raw_args: SmallVec<[ExprId; 8]> = arguments
                    .iter()
                    .filter(|a| {
                        let a_ty = self.subst_term_concrete(self.body.ty(a.value).core);
                        !self.is_comptime_erased_type(a_ty)
                    })
                    .map(|a| a.value)
                    .collect();
                let raw_envs: SmallVec<[ExprId; 2]> = env_arguments.iter().collect();
                self.lower_call_common(expr_id, callee, &raw_args, &raw_envs, ty, span)
            }
            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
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
                let vtable_idx = self.register_vtable(DynVtableKey {
                    interface,
                    interface_args: iface_args,
                    subject_ty: concrete_subj.core,
                    env_shape,
                });
                let mut env_args: SmallVec<[IirId; 2]> = SmallVec::new();
                for ea in env_arguments.iter() {
                    env_args.push(self.lower_expr(ea)?);
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[
                    vtable_idx,
                    by_pointer as u32,
                    env_args.len() as u32,
                ]);
                for ea in env_args {
                    self.unit.extra.push(ea.0);
                }
                Ok(self
                    .unit
                    .push_inst(IirOp::DynCast, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::DynCall {
                receiver,
                interface,
                member,
                by_value_receiver,
                arguments,
                ..
            } => {
                let recv = self.lower_expr(receiver)?;
                let mut args: SmallVec<[IirId; 8]> = SmallVec::with_capacity(arguments.len());
                for a in arguments.iter() {
                    args.push(self.lower_expr(a.value)?);
                }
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
                Ok(self
                    .unit
                    .push_inst(IirOp::DynCall, pack2(recv.0, extra_idx), ty, span))
            }

            // --- D. Aggregates, fields & closures ---
            ExprView::Tuple(items) => self.lower_seq_op(IirOp::Tuple, items.iter(), ty, span),
            ExprView::Array(items) => self.lower_seq_op(IirOp::Array, items.iter(), ty, span),
            ExprView::AnonRecord(items) => {
                self.lower_seq_op(IirOp::AnonRecord, items.iter(), ty, span)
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
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(lowered.len() as u32);
                for f in lowered {
                    self.unit.extra.push(f.0);
                }
                Ok(self.unit.push_inst(
                    IirOp::Record,
                    pack2(declaration.0, extra_idx),
                    ty,
                    span,
                ))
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
                let mut lowered: SmallVec<[IirId; 4]> = SmallVec::with_capacity(fields.len());
                for f in fields.iter() {
                    lowered.push(self.lower_expr(f)?);
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(index);
                self.unit.extra.push(lowered.len() as u32);
                for f in lowered {
                    self.unit.extra.push(f.0);
                }
                Ok(self.unit.push_inst(
                    IirOp::Variant,
                    pack2(declaration.0, extra_idx),
                    ty,
                    span,
                ))
            }
            ExprView::Field {
                value,
                declaration,
                index,
            } => {
                let v = self.lower_expr(value)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[declaration.0, index]);
                Ok(self
                    .unit
                    .push_inst(IirOp::Field, pack2(v.0, extra_idx), ty, span))
            }
            ExprView::AnonField { value, index, .. } => {
                let v = self.lower_expr(value)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::AnonField, pack2(v.0, index), ty, span))
            }
            ExprView::Closure {
                body,
                parameters,
                captures,
            } => {
                let b = self.lower_expr(body)?;
                let mut lowered_caps: Vec<(LocalIdx, TypeRef, IirId)> =
                    Vec::with_capacity(captures.len());
                for c in captures.iter() {
                    let cap_ty = self.subst_type_ref_concrete(c.ty);
                    let init = self.lower_expr(c.initializer)?;
                    lowered_caps.push((c.binding, cap_ty, init));
                }
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.push(parameters.len() as u32);
                self.unit.extra.push(lowered_caps.len() as u32);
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
                let l = self.lower_expr(left)?;
                let r = self.lower_expr(right)?;
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[l.0, r.0]);
                Ok(self.unit.push_inst(
                    IirOp::IntBinary,
                    pack_sub(op as u8, extra_idx),
                    ty,
                    span,
                ))
            }
            ExprView::FloatNeg(e) => {
                let v = self.lower_expr(e)?;
                Ok(self.unit.push_inst(IirOp::FloatNeg, v.0 as u64, ty, span))
            }
            ExprView::FloatBinary { op, left, right } => {
                let l = self.lower_expr(left)?;
                let r = self.lower_expr(right)?;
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
                Ok(self.unit.push_inst(IirOp::Not, v.0 as u64, ty, span))
            }
            ExprView::And(l, r) => {
                let lv = self.lower_expr(l)?;
                let rv = self.lower_expr(r)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::And, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::Or(l, r) => {
                let lv = self.lower_expr(l)?;
                let rv = self.lower_expr(r)?;
                Ok(self.unit.push_inst(IirOp::Or, pack2(lv.0, rv.0), ty, span))
            }
            ExprView::UnaryConv { op, operand } => {
                let v = self.lower_expr(operand)?;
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
                Ok(self.unit.push_inst(IirOp::ReadPtr, v.0 as u64, ty, span))
            }
            ExprView::WritePtr { pointer, value } => {
                let p = self.lower_expr(pointer)?;
                let v = self.lower_expr(value)?;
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
                let extra_idx = self.unit.extra.len() as u32;
                self.unit.extra.extend_from_slice(&[declaration.0, index]);
                Ok(self
                    .unit
                    .push_inst(IirOp::PtrField, pack2(p.0, extra_idx), ty, span))
            }
            ExprView::PtrAnonField { pointer, index, .. } => {
                let p = self.lower_expr(pointer)?;
                Ok(self
                    .unit
                    .push_inst(IirOp::PtrAnonField, pack2(p.0, index), ty, span))
            }

            // --- I. Verification predicates & spec ops (elided zero-copy via flow_elisions!) ---
            ExprView::Predicate {
                kind, condition, ..
            } => match kind {
                PredicateKind::Check => {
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
                PredicateKind::Require | PredicateKind::Ensure => Ok(self.unit.push_inst(
                    IirOp::Unit,
                    0,
                    TypeRef::from_closed(TermId::VOID),
                    span,
                )),
            },
            ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(_, _)
            | ExprView::MemSeparated(_, _)
            | ExprView::AssertReachability { .. } => Ok(self.unit.push_inst(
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
                    std::mem::discriminant(&other)
                ),
            )),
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
        let mut args: SmallVec<[IirId; 8]> = SmallVec::with_capacity(raw_args.len());
        for &a in raw_args {
            args.push(self.lower_expr(a)?);
        }

        let callee_env_shape = self.infer_callee_env_shape(raw_env_args);
        let mut env_args: SmallVec<[IirId; 2]> = SmallVec::new();
        // Zero-size DefaultAllocator env args are omitted from physical call arguments!
        if callee_env_shape != RuntimeEnvShapeId::DEFAULT_ALLOCATOR {
            for &ea in raw_env_args {
                env_args.push(self.lower_expr(ea)?);
            }
        }

        let cs_idx = self
            .callsite_by_expr
            .get(&call_expr_id.0)
            .copied()
            .unwrap_or(u32::MAX);

        // Try direct monomorphized callee resolution first!
        let direct_mono = match self.body.expr_view(callee_expr) {
            ExprView::Function(decl) => {
                Some(MonoKey::new(decl, ExtraSlice::EMPTY, callee_env_shape))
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
                    combined.push(self.subst_term_concrete(a));
                }
                for a in self.fcu.pool.term_slice(method_arguments) {
                    combined.push(self.subst_term_concrete(a));
                }
                self.dispatch_hasher.update(b"TRAIT_CALL");
                self.dispatch_hasher.update_u32(interface.0);
                self.dispatch_hasher.update_u32(member.0);
                hash_term_structural(
                    &self.fcu.pool,
                    concrete_subj.core,
                    &mut self.dispatch_hasher,
                );
                let arg_slice = self.fcu.pool.alloc_term_slice(self.tid, &combined);
                Some(MonoKey::new(member, arg_slice, callee_env_shape))
            }
            _ => None,
        };

        if let Some(callee_key) = direct_mono {
            let callee_idx = self.register_callee(callee_key);
            let extra_idx = self.unit.extra.len() as u32;
            self.unit
                .extra
                .extend_from_slice(&[args.len() as u32, env_args.len() as u32, cs_idx]);
            for a in args {
                self.unit.extra.push(a.0);
            }
            for e in env_args {
                self.unit.extra.push(e.0);
            }
            Ok(self
                .unit
                .push_inst(IirOp::CallDirect, pack2(callee_idx, extra_idx), ty, span))
        } else {
            let callee_iir = self.lower_expr(callee_expr)?;
            let extra_idx = self.unit.extra.len() as u32;
            self.unit
                .extra
                .extend_from_slice(&[args.len() as u32, env_args.len() as u32, cs_idx]);
            for a in args {
                self.unit.extra.push(a.0);
            }
            for e in env_args {
                self.unit.extra.push(e.0);
            }
            Ok(self.unit.push_inst(
                IirOp::CallIndirect,
                pack2(callee_iir.0, extra_idx),
                ty,
                span,
            ))
        }
    }

    fn lower_seq_op(
        &mut self,
        op: IirOp,
        items: impl Iterator<Item = ExprId>,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let mut lowered: SmallVec<[IirId; 4]> = SmallVec::new();
        for it in items {
            lowered.push(self.lower_expr(it)?);
        }
        let extra_idx = self.unit.extra.len() as u32;
        for it in &lowered {
            self.unit.extra.push(it.0);
        }
        Ok(self
            .unit
            .push_inst(op, pack2(lowered.len() as u32, extra_idx), ty, span))
    }

    fn lower_cmp(
        &mut self,
        cmp: ScalarCmpOp,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> Result<IirId, DiagId> {
        let l = self.lower_expr(left)?;
        let r = self.lower_expr(right)?;
        let extra_idx = self.unit.extra.len() as u32;
        self.unit.extra.extend_from_slice(&[l.0, r.0]);
        Ok(self
            .unit
            .push_inst(IirOp::ScalarCmp, pack_sub(cmp as u8, extra_idx), ty, span))
    }
}
