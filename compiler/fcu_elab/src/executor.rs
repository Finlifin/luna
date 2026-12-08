//! Unified single-flight [`FcuElabExecutor`] implementing [`fcu::UnitExecutor`] across ALL 24
//! `AnalUnitKind`s (`02-fcu-and-concurrency.md` §4.1).
//!
//! Identical execution path for `threads = 1` and `threads = N`:
//! - Lazy per-file HIR decode directly from `Fcu::hir` (`FileHirBacking::InMemory`) with ZERO
//!   whole-world `hir::Package` merging.
//! - Direct `comptime_vm::ComptimeVm` + `FcuComptimeHost` evaluation for `ConstVal`,
//!   `ComptimeBlock`, and type-computing `comptime fn`s (ZERO `prepare_required_root`, ZERO
//!   miniature `nir::Package`!).
//! - Direct `fcu_verify::verify_unit` invocation for `FnVerify` with streaming `BodyIr` drop in
//!   `check_mode`!

use std::sync::{Arc, RwLock};

use body_ir::{
    AnalUnitId, BodyFlags, BodyIr, BodyIrBuilder, CompactOutcomeCase, ContractBoundary, ExprId,
    FunctionPhase, ReachabilityEntry, SafetyLevel,
};
use comptime_vm::{
    ComptimeServices, ComptimeVm, FcuComptimeHost, StagedSynthDefs, VmBudget, VmVal,
};
use fcu::{
    AnalUnit, AnalUnitKind, BodyIrHandle, BucketId, ConstValData, DeclFlags, DeclId, Dependee,
    DiagId, ElabError, ElabResult, Fcu, FileHirBacking, FileId, GlobalRuntimeOrigin, ModuleId,
    OpenInstanceId, OptSymId, PackageId, PerThread, Severity, StaticData, TermId, TypeRef,
    UnitExecutor, VerifyKey,
};
use fcu_ptc::FcuPtcWorld;
use fcu_tyres::{
    Budget as TyBudget, CoherenceConflict, FcuPtcAdapter, check_bucket_coherence,
    decode_param_decls,
};
use fcu_verify::{VerifyBodyProvider, VerifyOptions, verify_unit};
use rustc_hash::FxHashMap;
use semantic_pool::{GlobalRuntimeDescriptor, NormalFormRole, TermData, TermKey};

use crate::cmtt_elab::elaborate_generator_unit;
use crate::exprs::{elaborate_body_in_unit, elaborate_expr};
use crate::hir_repr::{
    OwnedClauseConstraintKind, OwnedExprId, OwnedExprKind, OwnedFileHir, OwnedItem, OwnedItemKind,
    decode_owned_file_hir,
};
use crate::nominals::{elaborate_nominal_header, elaborate_nominal_layout};
use crate::open_fn::elaborate_open_instance;
use crate::sigs::{
    TypeEvalScope, elaborate_alias_def, elaborate_decl_sig, elaborate_impl_bucket,
    elaborate_impl_header, elaborate_module_exports, elaborate_open_def,
    elaborate_package_attributes, elaborate_trait_assoc, elaborate_trait_header, eval_type_expr,
};
use crate::unit_elab::UnitElab;

/// Production single-flight elaborator + comptime VM + verifier driver implementing [`UnitExecutor`].
pub struct FcuElabExecutor {
    pub check_mode: bool,
    pub comptime_services: ComptimeServices,
    decoded_files: RwLock<FxHashMap<FileId, Arc<OwnedFileHir>>>,
    open_instance_bodies: RwLock<FxHashMap<OpenInstanceId, BodyIrHandle>>,
}

impl Default for FcuElabExecutor {
    fn default() -> Self {
        Self::new(false)
    }
}

impl FcuElabExecutor {
    pub fn new(check_mode: bool) -> Self {
        Self {
            check_mode,
            comptime_services: ComptimeServices::new(),
            decoded_files: RwLock::new(FxHashMap::default()),
            open_instance_bodies: RwLock::new(FxHashMap::default()),
        }
    }

    /// Register a `NormalFormRole` (e.g. `Tuple`, `List`, `Array`) for layout/reflection queries
    /// without special-casing names inside `SemanticPool` or elaboration.
    pub fn register_normal_form_role(&self, head: DeclId, role: NormalFormRole) {
        self.comptime_services.register_normal_form_role(head, role);
    }

    /// Record the [`BodyIrHandle`] produced for an [`OpenInstanceId`].
    pub fn record_open_instance_body(&self, id: OpenInstanceId, handle: BodyIrHandle) {
        self.open_instance_bodies
            .write()
            .expect("open_instance_bodies lock poisoned")
            .insert(id, handle);
    }

    /// Lookup the [`BodyIrHandle`] produced for an [`OpenInstanceId`].
    pub fn open_instance_body(&self, id: OpenInstanceId) -> Option<BodyIrHandle> {
        self.open_instance_bodies
            .read()
            .expect("open_instance_bodies lock poisoned")
            .get(&id)
            .copied()
    }

    /// Lazily decode (once per `FileId`) and cache the immutable [`OwnedFileHir`] from `fcu.hir`.
    pub fn load_file_hir(&self, fcu: &Fcu, file_id: FileId) -> Option<Arc<OwnedFileHir>> {
        if let Some(cached) = self
            .decoded_files
            .read()
            .expect("decoded_files lock poisoned")
            .get(&file_id)
        {
            return Some(Arc::clone(cached));
        }
        let file_hir = fcu.hir.file(file_id)?;
        let decoded = match &file_hir.backing {
            FileHirBacking::InMemory { raw_payload, .. } => {
                if raw_payload.is_empty() {
                    return None;
                }
                Arc::new(decode_owned_file_hir(raw_payload).ok()?)
            }
            FileHirBacking::MappedFlimg { .. } => return None,
        };
        let mut cache = self
            .decoded_files
            .write()
            .expect("decoded_files lock poisoned");
        let entry = cache.entry(file_id).or_insert_with(|| Arc::clone(&decoded));
        Some(Arc::clone(entry))
    }

    /// Load the `(OwnedFileHir, OwnedItem)` pair for `decl` in O(1) after per-file decode.
    pub fn load_decl_hir(&self, fcu: &Fcu, decl: DeclId) -> Option<(Arc<OwnedFileHir>, OwnedItem)> {
        let meta = fcu.decls.meta(decl)?;
        let file = self.load_file_hir(fcu, meta.file)?;
        let item = file.item_for_decl(decl)?.clone();
        Some((file, item))
    }

    /// Clear cached decoded file HIR after an incremental edit replaces `file_id`.
    pub fn invalidate_file_cache(&self, file_id: FileId) {
        self.decoded_files
            .write()
            .expect("decoded_files lock poisoned")
            .remove(&file_id);
    }

    /// Invoke a `comptime fn` directly via `comptime_vm::ComptimeVm` + `FcuComptimeHost`
    /// (ZERO `prepare_required_root`, ZERO miniature `nir::Package`!).
    pub fn eval_comptime_call(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        args: &[VmVal],
    ) -> ElabResult<TermId> {
        let unit = pt.active_unit;
        let meta = pt.fcu.decls.meta(decl).copied();
        let pkg = meta.map_or(PackageId(0), |m| m.pkg);
        let file = meta.map_or(FileId(0), |m| m.file);
        let module = meta.map_or(ModuleId(0), |m| m.module);

        let mut staged = StagedSynthDefs::new(unit, pkg, file, module);
        let mut diags = Vec::new();
        let res = {
            let mut host = FcuComptimeHost::with_services(pt, self, &self.comptime_services);
            let mut vm = ComptimeVm::new(
                &mut host,
                unit,
                VmBudget::default(),
                &mut staged,
                &mut diags,
            );
            vm.call_decl(decl, args)
        };
        match res {
            Ok(term) => {
                let _ = staged.commit_to_fcu(pt.fcu, pt.tid);
                Ok(term)
            }
            Err(vm_err) => {
                let diag = pt.fcu.diags.emit(
                    unit,
                    file,
                    fcu::SourceSpan::DUMMY,
                    Severity::Error,
                    Some(2502),
                    format!("comptime call to decl {} failed: {vm_err}", decl.0),
                );
                Err(ElabError::Failed(diag))
            }
        }
    }
}

impl UnitExecutor for FcuElabExecutor {
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        match unit.kind {
            AnalUnitKind::PackageAttributes => {
                elaborate_package_attributes(self, pt, PackageId(unit.id as u16))
            }
            AnalUnitKind::ModuleExports => elaborate_module_exports(self, pt, ModuleId(unit.id)),
            AnalUnitKind::DeclSig => elaborate_decl_sig(self, pt, DeclId(unit.id)),
            AnalUnitKind::NominalHeader => elaborate_nominal_header(self, pt, DeclId(unit.id)),
            AnalUnitKind::NominalLayout => elaborate_nominal_layout(self, pt, DeclId(unit.id)),
            AnalUnitKind::AliasDef => elaborate_alias_def(self, pt, DeclId(unit.id)),
            AnalUnitKind::TraitHeader => elaborate_trait_header(self, pt, DeclId(unit.id)),
            AnalUnitKind::TraitAssoc => elaborate_trait_assoc(self, pt, DeclId(unit.id)),
            AnalUnitKind::ImplHeader => elaborate_impl_header(self, pt, DeclId(unit.id)),
            AnalUnitKind::ImplBucket => {
                let bucket_id = BucketId(unit.id);
                let out = elaborate_impl_bucket(self, pt, bucket_id)?;
                // Verify coherence over the newly populated bucket via `fcu_tyres::check_bucket_coherence`.
                if let Some(key) = pt.fcu.impl_index.bucket_key(bucket_id) {
                    let impls = pt.fcu.impl_index.lookup_bucket(key.trait_id, key.head);
                    if impls.len() > 1 {
                        let ptc_stack = fcu_ptc::LocalPtcStack::new();
                        let mut world = FcuPtcWorld::new(pt.fcu);
                        let mut adapter = FcuPtcAdapter::new(&ptc_stack, &mut world, pt.tid);
                        let mut budget = TyBudget::default();
                        let report = check_bucket_coherence(
                            pt.fcu,
                            pt.tid,
                            &impls,
                            &mut adapter,
                            &mut budget,
                        );
                        if let Some(conflict) = report.conflicts.first() {
                            let target_decl = match conflict {
                                CoherenceConflict::Overlap { impl_a, .. } => Some(*impl_a),
                                CoherenceConflict::Ownership { impl_decl, .. } => Some(*impl_decl),
                                CoherenceConflict::BudgetExhausted => None,
                            };
                            let file = target_decl
                                .and_then(|d| pt.fcu.decls.meta(d))
                                .map_or(FileId(0), |m| m.file);
                            let diag = pt.fcu.diags.emit(
                                unit,
                                file,
                                fcu::SourceSpan::DUMMY,
                                Severity::Error,
                                Some(2601),
                                format!("{conflict}"),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                }
                Ok(out)
            }
            AnalUnitKind::ConstVal => self.elaborate_const_val(pt, DeclId(unit.id)),
            AnalUnitKind::StaticDecl => self.elaborate_static_decl(pt, DeclId(unit.id)),
            AnalUnitKind::FnDefault | AnalUnitKind::TypeDefault | AnalUnitKind::FieldDefault => {
                Ok(unit.id)
            }
            AnalUnitKind::OpenDef => elaborate_open_def(self, pt, DeclId(unit.id)),
            AnalUnitKind::CodeGenerator
            | AnalUnitKind::PatternGenerator
            | AnalUnitKind::DataConsumer => elaborate_generator_unit(self, pt, DeclId(unit.id)),
            AnalUnitKind::ComptimeBlock => self.elaborate_comptime_block_unit(pt, DeclId(unit.id)),
            AnalUnitKind::FnBody => self.elaborate_fn_body(pt, DeclId(unit.id)),
            AnalUnitKind::OpenInstance => {
                elaborate_open_instance(self, pt, OpenInstanceId(unit.id))
            }
            AnalUnitKind::FnVerify => {
                let Some(key) = VerifyKey::from_anal_unit(unit) else {
                    return Err(ElabError::MissingData(unit));
                };
                let provider = ElabVerifyProvider { exec: self };
                match verify_unit(pt, key, &provider) {
                    Ok(summary_id) => {
                        if let VerifyKey::Decl(d) = key {
                            if let Some(summary) = pt.fcu.summaries.get(summary_id) {
                                pt.fcu.deps.set_fingerprint(
                                    Dependee::FnSummary(d),
                                    u128::from_le_bytes(summary.summary_hash),
                                );
                            }
                        }
                        Ok(summary_id.0)
                    }
                    Err(diag) => Err(ElabError::Failed(diag)),
                }
            }
            AnalUnitKind::CodegenUnit => Ok(unit.id),
        }
    }
}

impl FcuElabExecutor {
    /// Elaborate `AnalUnit::ConstVal(decl)` by emitting a flat SoA `BodyIr` for the initializer
    /// and executing it directly on `comptime_vm::ComptimeVm` + `FcuComptimeHost`!
    fn elaborate_const_val(&self, pt: &mut PerThread<'_>, decl: DeclId) -> ElabResult<u32> {
        if pt.fcu.decls.consts.get(decl.0).is_some() {
            return Ok(decl.0);
        }
        let unit = AnalUnit::const_val(decl);
        let Some((file, item)) = self.load_decl_hir(pt.fcu, decl) else {
            return Err(ElabError::MissingData(unit));
        };
        let OwnedItemKind::Const { ty, init } = &item.kind else {
            return Err(ElabError::MissingData(unit));
        };

        let scope = TypeEvalScope::new();
        let declared_ty = eval_type_expr(self, pt, &file, *ty, &scope)?;

        // Fast path for builtin concentrated bindings (`const Tuple = .Tuple'builtin`).
        if let crate::hir_repr::OwnedExprKind::Builtin(bname) = &file.expr(*init).kind {
            let val = if let Some(prim) = crate::ingest::builtin_name_to_primitive(bname) {
                pt.fcu.pool.intern_term(pt.tid, &TermKey::Primitive(prim))
            } else {
                pt.fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::ValFunction { decl, args: &[] })
            };
            let cv = ConstValData {
                ty: declared_ty,
                val,
            };
            pt.fcu.decls.consts.publish(decl.0, cv);
            pt.fcu.deps.set_fingerprint(
                Dependee::ConstVal(decl),
                fingerprint_const(&pt.fcu.pool, cv),
            );
            return Ok(decl.0);
        }

        // Elaborate initializer into a self-contained comptime `BodyIr` inside stack-local `UnitElab`.
        let inf_bump = semantic_pool::BumpArena::new();
        let (ct_body, mut staged_synth) = {
            let mut elab = UnitElab::new(
                pt,
                &inf_bump,
                unit,
                decl,
                file.pkg,
                file.file_id,
                file.module,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Private,
                UnitElab::to_range(item.span),
            );
            let (root_e, _) = elaborate_expr(
                self,
                &mut elab,
                &file,
                *init,
                Some(TypeRef::from_closed(declared_ty)),
            )?;
            elab.flush_warnings();
            let staged = std::mem::replace(
                &mut elab.staged_synth,
                StagedSynthDefs::new(unit, file.pkg, file.file_id, file.module),
            );
            (Arc::new(elab.body.finish(root_e)), staged)
        };

        // Evaluate DIRECTLY on `comptime_vm::ComptimeVm` + `FcuComptimeHost` (ZERO `nir::Package`!).
        let frozen_val = {
            let mut host = FcuComptimeHost::with_services(pt, self, &self.comptime_services);
            let mut diags = Vec::new();
            let mut vm = ComptimeVm::new(
                &mut host,
                unit,
                VmBudget::default(),
                &mut staged_synth,
                &mut diags,
            );
            match vm.eval_body(&ct_body, &[]) {
                Ok(term) => term,
                Err(vm_err) => {
                    let diag = pt.fcu.diags.emit(
                        unit,
                        file.file_id,
                        item.span,
                        Severity::Error,
                        Some(2503),
                        format!("const evaluation failed for `{}`: {vm_err}", item.name),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
        };

        let _ = staged_synth.commit_to_fcu(pt.fcu, pt.tid);
        let cv = ConstValData {
            ty: declared_ty,
            val: frozen_val,
        };
        pt.fcu.decls.consts.publish(decl.0, cv);
        pt.fcu.deps.set_fingerprint(
            Dependee::ConstVal(decl),
            fingerprint_const(&pt.fcu.pool, cv),
        );
        Ok(decl.0)
    }

    fn elaborate_static_decl(&self, pt: &mut PerThread<'_>, decl: DeclId) -> ElabResult<u32> {
        if pt.fcu.decls.statics.get(decl.0).is_some() {
            return Ok(decl.0);
        }
        let unit = AnalUnit::static_decl(decl);
        let Some((file, item)) = self.load_decl_hir(pt.fcu, decl) else {
            return Err(ElabError::MissingData(unit));
        };
        let OwnedItemKind::Static { ty, init } = &item.kind else {
            return Err(ElabError::MissingData(unit));
        };
        let scope = TypeEvalScope::new();
        let static_ty = eval_type_expr(self, pt, &file, *ty, &scope)?;

        // Register canonical global runtime origin for `&STATIC`.
        let _gid = pt
            .fcu
            .runtime_origins
            .get_or_intern(GlobalRuntimeOrigin::StaticAddr(decl));
        let digest =
            flurry_hash::Sha256::digest(format!("static:{}:{}", decl.0, item.name).as_bytes());
        let _ = pt
            .fcu
            .pool
            .register_global_runtime(GlobalRuntimeDescriptor {
                owner: decl,
                field_path: Vec::new(),
                digest,
                label: item.name.clone(),
            });

        let init_val = if let Some(init_expr) = init {
            let inf_bump = semantic_pool::BumpArena::new();
            let (ct_body, mut staged) = {
                let mut elab = UnitElab::new(
                    pt,
                    &inf_bump,
                    unit,
                    decl,
                    file.pkg,
                    file.file_id,
                    file.module,
                    FunctionPhase::Comptime,
                    SafetyLevel::Safe,
                    ContractBoundary::Private,
                    UnitElab::to_range(item.span),
                );
                let (root, _) = elaborate_expr(
                    self,
                    &mut elab,
                    &file,
                    *init_expr,
                    Some(TypeRef::from_closed(static_ty)),
                )?;
                let staged = std::mem::replace(
                    &mut elab.staged_synth,
                    StagedSynthDefs::new(unit, file.pkg, file.file_id, file.module),
                );
                (Arc::new(elab.body.finish(root)), staged)
            };
            let mut host = FcuComptimeHost::with_services(pt, self, &self.comptime_services);
            let mut diags = Vec::new();
            let mut vm = ComptimeVm::new(
                &mut host,
                unit,
                VmBudget::default(),
                &mut staged,
                &mut diags,
            );
            vm.eval_body(&ct_body, &[]).unwrap_or(TermId::VAL_UNIT)
        } else {
            TermId::VAL_UNIT
        };

        let volatile = pt
            .fcu
            .decls
            .meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::VOLATILE));
        pt.fcu.decls.statics.publish(
            decl.0,
            StaticData {
                ty: static_ty,
                init: init_val,
                is_mut: false,
                volatile,
            },
        );
        Ok(decl.0)
    }

    fn elaborate_comptime_block_unit(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
    ) -> ElabResult<u32> {
        let unit = AnalUnit::comptime_block(decl);
        let Some((file, item)) = self.load_decl_hir(pt.fcu, decl) else {
            return Ok(decl.0);
        };
        let OwnedItemKind::ComptimeBlock(body_id) = &item.kind else {
            return Ok(decl.0);
        };
        let inf_bump = semantic_pool::BumpArena::new();
        let (ct_body, mut staged) = {
            let mut elab = UnitElab::new(
                pt,
                &inf_bump,
                unit,
                decl,
                file.pkg,
                file.file_id,
                file.module,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Private,
                UnitElab::to_range(item.span),
            );
            let root = elaborate_body_in_unit(self, &mut elab, &file, *body_id)?;
            elab.flush_warnings();
            let staged = std::mem::replace(
                &mut elab.staged_synth,
                StagedSynthDefs::new(unit, file.pkg, file.file_id, file.module),
            );
            (Arc::new(elab.body.finish(root)), staged)
        };
        let mut host = FcuComptimeHost::with_services(pt, self, &self.comptime_services);
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            unit,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        if let Err(vm_err) = vm.eval_body(&ct_body, &[]) {
            let diag = pt.fcu.diags.emit(
                unit,
                file.file_id,
                item.span,
                Severity::Error,
                Some(2504),
                format!("comptime block failed: {vm_err}"),
            );
            return Err(ElabError::Failed(diag));
        }
        let _ = staged.commit_to_fcu(pt.fcu, pt.tid);
        Ok(decl.0)
    }

    /// Elaborate `AnalUnit::FnBody(decl)` inside a stack-local [`UnitElab<'pt>`], emitting
    /// a flat SoA [`BodyIr`] into `Fcu::body_store` and publishing its handle in `Fcu::decls.bodies`.
    fn elaborate_fn_body(&self, pt: &mut PerThread<'_>, decl: DeclId) -> ElabResult<u32> {
        let existing = pt.fcu.decls.bodies.get(decl.0);
        if existing.is_live() {
            return Ok(existing.0);
        }

        let unit = AnalUnit::fn_body(decl);
        let sig_data = *pt.ensure_decl_sig(decl, self)?;
        let meta = pt.fcu.decls.meta(decl).copied();

        let Some((file, item)) = self.load_decl_hir(pt.fcu, decl) else {
            return Ok(BodyIrHandle::NONE.0);
        };

        let (fn_sig, body_id) = match &item.kind {
            OwnedItemKind::Fn(s, b) | OwnedItemKind::Case(s, b) => (s, *b),
            OwnedItemKind::FnDeclaration(_) => return Ok(BodyIrHandle::NONE.0),
            _ => return Ok(BodyIrHandle::NONE.0),
        };

        if body_id.is_none() {
            return Ok(BodyIrHandle::NONE.0);
        }

        let phase = if fn_sig.modifiers.is_normal_form_head {
            FunctionPhase::NormalForm
        } else if fn_sig.modifiers.is_comptime {
            FunctionPhase::Comptime
        } else {
            FunctionPhase::Runtime
        };
        let safety = if fn_sig.modifiers.is_unsafe {
            SafetyLevel::Unsafe
        } else if fn_sig.modifiers.is_spec {
            SafetyLevel::Spec
        } else if fn_sig.modifiers.is_verified {
            SafetyLevel::Verified
        } else {
            SafetyLevel::Safe
        };
        let boundary = meta.map_or(ContractBoundary::Private, |m| match m.boundary {
            fcu::ContractBoundary::Private => ContractBoundary::Private,
            fcu::ContractBoundary::Public => ContractBoundary::Public,
            fcu::ContractBoundary::CaseDef => ContractBoundary::CaseDef,
            fcu::ContractBoundary::TraitMethod => ContractBoundary::TraitMethod,
        });

        let type_param_decls = decode_param_decls(&pt.fcu.pool, sig_data.type_params);
        let (param_tys, ret_ty) = unpack_fn_sig_types(&pt.fcu.pool, sig_data.sig);

        let inf_bump = semantic_pool::BumpArena::new();
        let mut elab = UnitElab::new(
            pt,
            &inf_bump,
            unit,
            decl,
            file.pkg,
            file.file_id,
            file.module,
            phase,
            safety,
            boundary,
            UnitElab::to_range(item.span),
        );

        if fn_sig.modifiers.is_pure {
            elab.body.header.flags |= BodyFlags::PURE;
        }
        if fn_sig.modifiers.is_inline {
            elab.body.header.flags |= BodyFlags::INLINE | BodyFlags::TRANSPARENT_BODY;
        }
        if meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_TRANSPARENT)) {
            elab.body.header.flags |= BodyFlags::TRANSPARENT_BODY;
        }

        // Bind clause parameters as definition-side `Rigid` terms (NEVER solved!).
        let mut rigid_terms = Vec::with_capacity(fn_sig.clause_params.len());
        for (idx, cp) in fn_sig.clause_params.iter().enumerate() {
            let pd = type_param_decls
                .get(idx)
                .copied()
                .unwrap_or(fcu_tyres::ParamDecl::ty());
            let rigid = elab.pool().intern_term(
                elab.tid(),
                &TermKey::Rigid {
                    decl: DeclId(decl.0.wrapping_mul(1024).wrapping_add(idx as u32 + 1)),
                    sort: pd.sort,
                },
            );
            let sym = elab.intern_sym(&cp.name);
            elab.clause_scope.push((sym, cp.def_id, rigid, pd.domain));
            rigid_terms.push(rigid);
        }

        // Allocate function parameters synchronized across `LocalTable` and `BodyIrBuilder`,
        // instantiating `Bound(0, i)` clause vars to their definition-side `Rigid` terms.
        let owned_body = file.body(body_id);
        for (idx, bp) in owned_body.params.iter().enumerate() {
            let raw_pty = param_tys.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
            let pty = if rigid_terms.is_empty() {
                raw_pty
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), raw_pty, 0, &rigid_terms)
            };
            let name_sym = elab.intern_sym(&bp.name);
            let _ = elab.alloc_param(
                TypeRef::from_closed(pty),
                false,
                bp.local_id,
                OptSymId::some(name_sym),
            );
        }

        let inst_ret_ty = if rigid_terms.is_empty() {
            ret_ty
        } else {
            semantic_pool::subst_term(elab.pool(), elab.tid(), ret_ty, 0, &rigid_terms)
        };
        elab.expected_return_ty = Some(TypeRef::from_closed(inst_ret_ty));

        // Elaborate return `&r T` reachability targets into `BodyContracts::result_reachability`.
        if let Some(ret_expr) = fn_sig.return_ty {
            let reach_targets = collect_return_reachability_targets(&file, ret_expr);
            if !reach_targets.is_empty() {
                let mut entries = Vec::with_capacity(reach_targets.len());
                for (target_expr, target_span) in reach_targets {
                    if let Ok((view, _)) = elaborate_expr(self, &mut elab, &file, target_expr, None)
                    {
                        entries.push(ReachabilityEntry {
                            view,
                            source: UnitElab::to_range(target_span),
                        });
                    }
                }
                if !entries.is_empty() {
                    elab.body.set_result_reachability(&entries);
                }
            }
        }

        // Elaborate `requires` / `ensures` / `decreases` / `outcomes` contracts into `BodyIr`.
        let mut pre_exprs = Vec::new();
        let mut post_exprs = Vec::new();
        let mut dec_exprs = Vec::new();
        for c in &fn_sig.clause_constraints {
            match &c.kind {
                OwnedClauseConstraintKind::Requires(e) => {
                    if let Ok((ir, _)) = elaborate_expr(self, &mut elab, &file, *e, None) {
                        pre_exprs.push(ir);
                    }
                }
                OwnedClauseConstraintKind::Ensures(e) => {
                    if let Ok((ir, _)) = elaborate_expr(self, &mut elab, &file, *e, None) {
                        post_exprs.push(ir);
                    }
                }
                OwnedClauseConstraintKind::Decreases(e) => {
                    if let Ok((ir, _)) = elaborate_expr(self, &mut elab, &file, *e, None) {
                        dec_exprs.push(ir);
                    }
                }
                OwnedClauseConstraintKind::OutcomeUnconditional(e) => {
                    if let Ok((ir, _)) = elaborate_expr(self, &mut elab, &file, *e, None) {
                        elab.body
                            .set_outcomes_unconditional(ir, UnitElab::to_range(c.span));
                    }
                }
                OwnedClauseConstraintKind::OutcomeCases(cases) => {
                    let mut compact = Vec::with_capacity(cases.len());
                    for oc in cases {
                        let cond = match oc.condition {
                            Some(ce) => elaborate_expr(self, &mut elab, &file, ce, None)
                                .map_or(ExprId::NONE, |(id, _)| id),
                            None => ExprId::NONE,
                        };
                        if let Ok((eff, _)) =
                            elaborate_expr(self, &mut elab, &file, oc.effect, None)
                        {
                            let label = oc
                                .label
                                .as_deref()
                                .map(|l| elab.intern_sym(l))
                                .map_or(OptSymId::NONE, OptSymId::some);
                            compact.push(CompactOutcomeCase {
                                label,
                                condition: cond,
                                effect: eff,
                                source: UnitElab::to_range(oc.span),
                            });
                        }
                    }
                    if !compact.is_empty() {
                        elab.body
                            .set_outcomes_conditional(compact, UnitElab::to_range(c.span));
                    }
                }
            }
        }
        if !pre_exprs.is_empty() {
            elab.body.set_preconditions(&pre_exprs);
        }
        if !post_exprs.is_empty() {
            elab.body.set_postconditions(&post_exprs);
        }
        if !dec_exprs.is_empty() {
            elab.body.set_decreases(&dec_exprs);
        }

        let root_expr = elaborate_body_in_unit(self, &mut elab, &file, body_id)?;
        elab.flush_warnings();
        let _synth_commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.pt.tid);

        let body_ir = Arc::new(elab.body.finish(root_expr));
        let handle = elab.pt.fcu.body_store.insert(body_ir);
        elab.pt.fcu.decls.bodies.set(decl.0, handle);
        Ok(handle.0)
    }
}

/// [`fcu_verify::VerifyBodyProvider`] wired directly to [`FcuElabExecutor`] so `FnVerify`
/// demand-drives `FnBody`/`OpenInstance` via single-flight and drops opaque `BodyIr`s
/// immediately in `check_mode`!
struct ElabVerifyProvider<'a> {
    exec: &'a FcuElabExecutor,
}

impl VerifyBodyProvider for ElabVerifyProvider<'_> {
    fn body_for(
        &self,
        pt: &mut PerThread<'_>,
        key: VerifyKey,
    ) -> Result<Option<Arc<BodyIr>>, DiagId> {
        let handle = match key {
            VerifyKey::Decl(d) => {
                let h = pt.fcu.decls.bodies.get(d.0);
                if h.is_live() {
                    h
                } else if h == BodyIrHandle::DROPPED {
                    return Ok(None);
                } else {
                    // Demand-elaborate `FnBody(d)` via single-flight!
                    match pt.ensure_fn_body(d, self.exec) {
                        Ok(h2) => h2,
                        Err(ElabError::Failed(diag)) => return Err(diag),
                        Err(_) => return Ok(None),
                    }
                }
            }
            VerifyKey::Instance(id) => {
                if let Some(h) = self.exec.open_instance_body(id) {
                    h
                } else {
                    match pt.ensure_open_instance(id, self.exec) {
                        Ok(h2) => h2,
                        Err(ElabError::Failed(diag)) => return Err(diag),
                        Err(_) => return Ok(None),
                    }
                }
            }
            VerifyKey::DropGlue(_) => return Ok(None),
        };
        Ok(pt.fcu.body_store.get(handle))
    }

    fn body_handle(&self, fcu: &Fcu, key: VerifyKey) -> Option<BodyIrHandle> {
        match key {
            VerifyKey::Decl(d) => {
                let h = fcu.decls.bodies.get(d.0);
                h.is_live().then_some(h)
            }
            VerifyKey::Instance(id) => self.exec.open_instance_body(id).filter(|h| h.is_live()),
            VerifyKey::DropGlue(_) => None,
        }
    }

    fn options(&self) -> VerifyOptions {
        VerifyOptions {
            check_mode: self.exec.check_mode,
            ..VerifyOptions::default()
        }
    }

    fn resolve_decl_sig(&self, pt: &mut PerThread<'_>, decl: DeclId) -> Option<fcu::DeclSigData> {
        pt.ensure_decl_sig(decl, self.exec).ok().copied()
    }

    fn instance_body_handle(&self, _fcu: &Fcu, id: OpenInstanceId) -> Option<BodyIrHandle> {
        self.exec.open_instance_body(id)
    }
}

fn collect_return_reachability_targets(
    file: &OwnedFileHir,
    mut expr: OwnedExprId,
) -> Vec<(OwnedExprId, fcu::SourceSpan)> {
    let mut out = Vec::new();
    for _ in 0..8 {
        if expr.is_none() {
            break;
        }
        let node = file.expr(expr);
        match &node.kind {
            OwnedExprKind::ReachabilityQualifiedType { targets, inner } => {
                for &t in targets {
                    out.push((t, file.expr(t).span));
                }
                expr = *inner;
            }
            OwnedExprKind::ErrorQualifiedType(_, res)
            | OwnedExprKind::EffectQualifiedType(_, res) => {
                expr = *res;
            }
            _ => break,
        }
    }
    out
}

fn unpack_fn_sig_types(pool: &semantic_pool::SemanticPool, sig: TermId) -> (Vec<TermId>, TermId) {
    let mut cur = sig;
    loop {
        match pool.view(cur) {
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            TermData::Function { params, result } => {
                return (params.iter().map(|p| p.ty).collect(), result);
            }
            _ => return (Vec::new(), cur),
        }
    }
}

fn fingerprint_const(pool: &semantic_pool::SemanticPool, cv: ConstValData) -> u128 {
    let mut h = flurry_hash::Sha256::new();
    h.update(b"fcu-const-val-v1:");
    h.update(&pool.stable_hash(cv.ty).to_le_bytes());
    h.update(&pool.stable_hash(cv.val).to_le_bytes());
    let d = h.finalize();
    u128::from_le_bytes([
        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9], d[10], d[11], d[12], d[13],
        d[14], d[15],
    ])
}

/// Silence unused import if `BodyIrBuilder` / `AnalUnitId` are referenced via helpers.
const _: Option<(AnalUnitId, BodyIrBuilder)> = None;
