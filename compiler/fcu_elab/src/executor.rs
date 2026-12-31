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

use smallvec::SmallVec;

use body_ir::{
    AnalUnitId, BodyFlags, BodyIr, BodyIrBuilder, CompactOutcomeCase, ContractBoundary, ExprId,
    FunctionPhase, ReachabilityEntry, SafetyLevel,
};
use comptime_vm::{
    ComptimeServices, ComptimeVm, FcuComptimeHost, StagedSynthDefs, VmBudget, VmVal,
};
use fcu::runtime_env::collect_carried_runtime_holes;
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
use crate::exprs::{elaborate_body_in_unit, elaborate_expr, elaborate_predicate};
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

/// Keep arm ownership identical for the standalone body and the dispatch body.
fn case_arm_of(fcu: &Fcu, head: &OwnedItem, arm: &OwnedItem) -> bool {
    let (OwnedItemKind::FnDeclaration(sig), OwnedItemKind::Fn(branch, body)) =
        (&head.kind, &arm.kind)
    else {
        return false;
    };
    head.name == arm.name
        && head.parent_decl == arm.parent_decl
        && sig.params.len() == branch.params.len()
        && !body.is_none()
        && branch
            .params
            .iter()
            .any(|p| matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Case(_)))
        && fcu.decls.meta(head.decl_id).is_some_and(|h| {
            h.flags.contains(DeclFlags::HAS_CASE_BODY)
                && fcu
                    .decls
                    .meta(arm.decl_id)
                    .is_some_and(|a| a.module == h.module && a.file == h.file)
        })
}

type GradualReturn = Result<Option<TypeRef>, (TermId, TermId)>;

#[derive(Clone, Copy)]
struct OpenInstanceOutput {
    body: BodyIrHandle,
    // A call may need this after verification has released its body.
    // Preserve the complete result, including incompatible return types.
    inference: Option<GradualReturn>,
}

/// Production single-flight elaborator + comptime VM + verifier driver implementing [`UnitExecutor`].
pub struct FcuElabExecutor {
    pub check_mode: bool,
    pub comptime_services: ComptimeServices,
    pending_nf_roles: RwLock<Vec<(DeclId, NormalFormRole)>>,
    decoded_files: RwLock<FxHashMap<FileId, Arc<OwnedFileHir>>>,
    flimg_pkg_indices: RwLock<FxHashMap<PackageId, Option<Arc<crate::flimg_codec::FlimgHirIndex>>>>,
    flimg_decoded_files: RwLock<FxHashMap<(PackageId, u32), Arc<OwnedFileHir>>>,
    open_instances: RwLock<FxHashMap<OpenInstanceId, OpenInstanceOutput>>,
    stream_instances: bool,
    pending_called_derives: RwLock<Vec<(DeclId, Vec<TermId>)>>,
    specialized_spec_bodies:
        RwLock<FxHashMap<(DeclId, SmallVec<[TermId; 4]>), Option<Arc<BodyIr>>>>,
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
            pending_nf_roles: RwLock::new(Vec::new()),
            decoded_files: RwLock::new(FxHashMap::default()),
            flimg_pkg_indices: RwLock::new(FxHashMap::default()),
            flimg_decoded_files: RwLock::new(FxHashMap::default()),
            open_instances: RwLock::new(FxHashMap::default()),
            stream_instances: false,
            pending_called_derives: RwLock::new(Vec::new()),
            specialized_spec_bodies: RwLock::new(FxHashMap::default()),
        }
    }

    /// Batch compilation lowers concrete monomorphizations independently.
    /// It never exposes arbitrary open bodies for subsequent inspection.
    /// Only the instance verifier and gradual result inference need them.
    pub fn for_batch_compilation(check_mode: bool) -> Self {
        Self {
            stream_instances: true,
            ..Self::new(check_mode)
        }
    }

    pub(crate) fn record_called_derive(&self, decl: DeclId, args: Vec<TermId>) {
        self.pending_called_derives
            .write()
            .expect("pending_called_derives lock poisoned")
            .push((decl, args));
    }

    pub(crate) fn take_pending_called_derives(&self) -> Vec<(DeclId, Vec<TermId>)> {
        std::mem::take(
            &mut *self
                .pending_called_derives
                .write()
                .expect("pending_called_derives lock poisoned"),
        )
    }

    /// Queue a layout-only `NormalFormRole` candidate (e.g. `Tuple`, `List`, `Array`).
    ///
    /// Actual publication into `comptime_services` is filtered by [`Self::sync_builtin_nf_roles`]
    /// against `Fcu` declaration metadata so user-defined types named `Tuple` or `List` NEVER
    /// receive builtin layout roles or special routing (`AGENTS.md` §5).
    pub fn register_normal_form_role(&self, head: DeclId, role: NormalFormRole) {
        self.pending_nf_roles
            .write()
            .expect("pending_nf_roles lock poisoned")
            .push((head, role));
    }

    /// Publish queued `NormalFormRole` entries strictly for canonical builtin normal-form
    /// declarations (rejecting user declarations that happen to share names like `Tuple` or `List`).
    pub fn sync_builtin_nf_roles(&self, fcu: &Fcu) {
        if self
            .pending_nf_roles
            .read()
            .expect("pending_nf_roles lock poisoned")
            .is_empty()
        {
            return;
        }
        let pending: Vec<(DeclId, NormalFormRole)> = {
            let mut guard = self
                .pending_nf_roles
                .write()
                .expect("pending_nf_roles lock poisoned");
            std::mem::take(&mut *guard)
        };
        let has_sysroot = !fcu.protocols.builtin_implementation_packages.is_empty();
        for (head, role) in pending {
            let Some(meta) = fcu.decls.meta(head) else {
                continue;
            };
            if !matches!(
                meta.kind,
                fcu::DeclKind::Const | fcu::DeclKind::NormalFormHead
            ) {
                continue;
            }
            let allowed = if !has_sysroot {
                true
            } else {
                match role {
                    NormalFormRole::Tuple => fcu.protocols.tuple_nf_decl == Some(head),
                    NormalFormRole::List => fcu.protocols.list_nf_decl == Some(head),
                    NormalFormRole::Pointer => fcu.protocols.pointer_nf_decl == Some(head),
                    NormalFormRole::Optional => fcu.protocols.optional_nf_decl == Some(head),
                    NormalFormRole::ErrorQualified => {
                        fcu.protocols.error_qualified_nf_decl == Some(head)
                    }
                    NormalFormRole::Array
                    | NormalFormRole::MaybeUninitStorage
                    | NormalFormRole::ManuallyDropStorage
                    | NormalFormRole::SimdVector => fcu
                        .protocols
                        .builtin_implementation_packages
                        .contains(&meta.pkg),
                    NormalFormRole::Other => true,
                }
            };
            if allowed {
                self.comptime_services.register_normal_form_role(head, role);
            }
        }
    }

    fn record_instance(&self, id: OpenInstanceId, output: OpenInstanceOutput) {
        self.open_instances
            .write()
            .expect("open_instances lock poisoned")
            .insert(id, output);
    }

    pub fn record_open_instance_body(&self, id: OpenInstanceId, handle: BodyIrHandle) {
        self.record_instance(
            id,
            OpenInstanceOutput {
                body: handle,
                inference: None,
            },
        );
    }

    pub(crate) fn publish_open_instance(
        &self,
        fcu: &Fcu,
        id: OpenInstanceId,
        key: &semantic_pool::OpenInstanceKey,
        body: BodyIr,
    ) -> BodyIrHandle {
        let inference = self
            .stream_instances
            .then(|| crate::exprs::infer_open_instance_return_ty(fcu, &body));
        // Use the same criterion as the verifier's instance wave. Never
        // replace an unverified staged body with an interface summary.
        let body = if self.stream_instances && !key.has_staged_ordinary_input(&fcu.pool) {
            BodyIrHandle::DROPPED
        } else {
            fcu.body_store.insert(Arc::new(body))
        };
        self.record_instance(id, OpenInstanceOutput { body, inference });
        body
    }

    fn instance_output(&self, id: OpenInstanceId) -> Option<OpenInstanceOutput> {
        self.open_instances
            .read()
            .expect("open_instances lock poisoned")
            .get(&id)
            .copied()
    }

    pub fn open_instance_body(&self, id: OpenInstanceId) -> Option<BodyIrHandle> {
        self.instance_output(id).map(|out| out.body)
    }

    pub(crate) fn open_instance_return(
        &self,
        fcu: &Fcu,
        id: OpenInstanceId,
    ) -> Option<GradualReturn> {
        let output = self.instance_output(id)?;
        output.inference.or_else(|| {
            let body = fcu.body_store.get(output.body)?;
            Some(crate::exprs::infer_open_instance_return_ty(fcu, &body))
        })
    }

    /// Return an already-decoded [`OwnedFileHir`] for `file_id` if present in the executor cache
    /// (zero-work reuse during `.flimg` export).
    pub fn cached_file_hir(&self, file_id: FileId) -> Option<Arc<OwnedFileHir>> {
        self.decoded_files
            .read()
            .expect("decoded_files lock poisoned")
            .get(&file_id)
            .cloned()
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

    /// Load the immutable `Arc<OwnedFileHir>` containing `decl` in O(1) after per-file decode,
    /// transparently demand-paging ONLY the single embedded `OwnedFileHir` owning `decl` from a
    /// mounted `FHF2` `.flimg` image when needed (never decoding unrelated files in the package!).
    pub fn load_decl_file_hir(&self, fcu: &Fcu, decl: DeclId) -> Option<Arc<OwnedFileHir>> {
        let meta = fcu.decls.meta(decl)?;
        if let Some(file) = self.load_file_hir(fcu, meta.file) {
            return Some(file);
        }
        // Demand-page ONLY the single file containing `decl` from mounted `FHF2` `.flimg`!
        let file_hir = fcu.hir.file(meta.file)?;
        if let FileHirBacking::MappedFlimg { flimg, .. } = &file_hir.backing {
            let pkg_index = {
                let r = self
                    .flimg_pkg_indices
                    .read()
                    .expect("flimg_pkg_indices lock poisoned");
                r.get(&meta.pkg).cloned()
            };
            let pkg_index = match pkg_index {
                Some(idx_opt) => idx_opt?,
                None => {
                    let loaded = crate::flimg_codec::load_flimg_hir_index(flimg).map(Arc::new);
                    let mut w = self
                        .flimg_pkg_indices
                        .write()
                        .expect("flimg_pkg_indices lock poisoned");
                    let entry = w.entry(meta.pkg).or_insert_with(|| loaded.clone());
                    entry.clone()?
                }
            };
            let &file_idx = pkg_index.decl_to_file_idx.get(&decl)?;
            if let Some(cached) = self
                .flimg_decoded_files
                .read()
                .expect("flimg_decoded_files lock poisoned")
                .get(&(meta.pkg, file_idx))
            {
                return Some(Arc::clone(cached));
            }
            let decoded = crate::flimg_codec::load_single_hir_file_from_flimg(
                fcu, meta.pkg, flimg, meta.file, file_idx,
            )?;
            let mut w = self
                .flimg_decoded_files
                .write()
                .expect("flimg_decoded_files lock poisoned");
            let entry = w
                .entry((meta.pkg, file_idx))
                .or_insert_with(|| Arc::clone(&decoded));
            return Some(Arc::clone(entry));
        }
        None
    }

    /// Borrow `(&Arc<OwnedFileHir>, &OwnedItem)` for `decl` without cloning [`OwnedItem`].
    #[inline]
    pub fn with_decl_hir<R>(
        &self,
        fcu: &Fcu,
        decl: DeclId,
        f: impl FnOnce(&Arc<OwnedFileHir>, &OwnedItem) -> R,
    ) -> Option<R> {
        let file = self.load_decl_file_hir(fcu, decl)?;
        let item = file.item_for_decl(decl)?;
        Some(f(&file, item))
    }

    /// Load the `(OwnedFileHir, OwnedItem)` pair for `decl` in O(1) after per-file decode,
    /// transparently demand-paging ONLY the single file containing `decl` from mounted `.flimg`
    /// images carrying `FLIMG_FLAG_HAS_BODIES`.
    pub fn load_decl_hir(&self, fcu: &Fcu, decl: DeclId) -> Option<(Arc<OwnedFileHir>, OwnedItem)> {
        let file = self.load_decl_file_hir(fcu, decl)?;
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
        let fallback_span = self
            .load_decl_hir(pt.fcu, decl)
            .map_or(fcu::SourceSpan::DUMMY, |(_, item)| item.span);
        let first_err =
            crate::unit_elab::flush_vm_diagnostics(pt.fcu, unit, file, fallback_span, diags);
        match res {
            Ok(term) => {
                let commit = staged.commit_to_fcu(pt.fcu, pt.tid);
                let committed_term = if commit.staged_to_committed.is_empty() {
                    term
                } else {
                    remap_staged_decls_in_term(
                        &pt.fcu.pool,
                        pt.tid,
                        term,
                        &commit.staged_to_committed,
                    )
                };
                Ok(committed_term)
            }
            Err(vm_err) => {
                if let Some(id) = first_err
                    && matches!(vm_err, comptime_vm::VmError::CompileError(_))
                {
                    return Err(ElabError::Failed(id));
                }
                let decl_name = crate::type_display::format_decl_name(pt.fcu, decl);
                let err_msg = crate::type_display::format_vm_error(pt.fcu, &vm_err);
                let diag = pt.fcu.diags.emit(
                    unit,
                    file,
                    fallback_span,
                    Severity::Error,
                    Some(2502),
                    format!("comptime call to `{decl_name}` failed: {err_msg}"),
                );
                Err(ElabError::Failed(diag))
            }
        }
    }

    /// Evaluate an already-specialized `comptime fn` `BodyIr` on `ComptimeVm` and commit
    /// any synthesized definitions into `Fcu`.
    pub fn eval_comptime_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        body: &Arc<body_ir::BodyIr>,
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
            vm.eval_body(body, args)
        };
        let fallback_span = self
            .load_decl_hir(pt.fcu, decl)
            .map_or(fcu::SourceSpan::DUMMY, |(_, item)| item.span);
        let first_err =
            crate::unit_elab::flush_vm_diagnostics(pt.fcu, unit, file, fallback_span, diags);
        match res {
            Ok(term) => {
                let commit = staged.commit_to_fcu(pt.fcu, pt.tid);
                let committed_term = if commit.staged_to_committed.is_empty() {
                    term
                } else {
                    remap_staged_decls_in_term(
                        &pt.fcu.pool,
                        pt.tid,
                        term,
                        &commit.staged_to_committed,
                    )
                };
                Ok(committed_term)
            }
            Err(vm_err) => {
                if let Some(id) = first_err
                    && matches!(vm_err, comptime_vm::VmError::CompileError(_))
                {
                    return Err(ElabError::Failed(id));
                }
                let decl_name = crate::type_display::format_decl_name(pt.fcu, decl);
                let err_msg = crate::type_display::format_vm_error(pt.fcu, &vm_err);
                let diag = pt.fcu.diags.emit(
                    unit,
                    file,
                    fallback_span,
                    Severity::Error,
                    Some(2502),
                    format!("comptime call to `{decl_name}` failed: {err_msg}"),
                );
                Err(ElabError::Failed(diag))
            }
        }
    }
}

impl UnitExecutor for FcuElabExecutor {
    fn elaborate_specialized_comptime_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        type_args: &[TermId],
    ) -> ElabResult<Option<Arc<body_ir::BodyIr>>> {
        self.elaborate_specialized_fn_body(pt, decl, type_args, false)
    }

    fn form_nominal_type(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        inputs: &[fcu::NominalInput],
    ) -> Result<TermId, String> {
        crate::sigs::form_nominal_type(self, pt, decl, inputs)
    }

    fn normalize_term(&self, pt: &mut PerThread<'_>, term: TermId) -> TermId {
        let ne = crate::sigs::normalize_assoc_field_type(self, pt, term);
        crate::sigs::normalize_deferred_error_result(self, pt, ne)
    }

    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        self.sync_builtin_nf_roles(pt.fcu);
        match unit.kind {
            AnalUnitKind::PackageAttributes => {
                elaborate_package_attributes(self, pt, PackageId(unit.id as u16))
            }
            AnalUnitKind::ModuleExports => elaborate_module_exports(self, pt, ModuleId(unit.id)),
            AnalUnitKind::DeclAttributes => {
                crate::attributes::evaluate_decl(self, pt, DeclId(unit.id))
            }
            AnalUnitKind::DeclSig => {
                let id = elaborate_decl_sig(self, pt, DeclId(unit.id))?;
                crate::cmtt_elab::validate_cmtt_types_in_decl_sig(pt, DeclId(unit.id))?;
                Ok(id)
            }
            AnalUnitKind::NominalHeader => elaborate_nominal_header(self, pt, DeclId(unit.id)),
            AnalUnitKind::NominalLayout => elaborate_nominal_layout(self, pt, DeclId(unit.id)),
            AnalUnitKind::AliasDef => {
                let id = elaborate_alias_def(self, pt, DeclId(unit.id))?;
                crate::cmtt_elab::validate_cmtt_types_in_alias(pt, DeclId(unit.id))?;
                Ok(id)
            }
            AnalUnitKind::TraitHeader => elaborate_trait_header(self, pt, DeclId(unit.id)),
            AnalUnitKind::TraitAssoc => elaborate_trait_assoc(self, pt, DeclId(unit.id)),
            AnalUnitKind::ImplHeader => {
                let id = elaborate_impl_header(self, pt, DeclId(unit.id))?;
                self.validate_trait_impl_extra_members(pt, DeclId(unit.id))?;
                Ok(id)
            }
            AnalUnitKind::ImplBucket => {
                let bucket_id = BucketId(unit.id);
                let out = elaborate_impl_bucket(self, pt, bucket_id)?;
                // Verify coherence over the newly populated bucket via `fcu_tyres::check_bucket_coherence`.
                if let Some(key) = pt.fcu.impl_index.bucket_key(bucket_id) {
                    let mut impls = pt.fcu.impl_index.lookup_bucket(key.trait_id, key.head);
                    impls.extend(
                        pt.fcu
                            .impl_index
                            .lookup_negative_bucket(key.trait_id, key.head),
                    );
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
        let (declared_ty, init) = match &item.kind {
            OwnedItemKind::Const { ty, init } => (
                eval_type_expr(self, pt, &file, *ty, &TypeEvalScope::new())?,
                init,
            ),
            OwnedItemKind::Associated(assoc) => (
                pt.ensure_decl_sig(decl, self)?.sig,
                assoc.default.as_ref().ok_or(ElabError::MissingData(unit))?,
            ),
            _ => return Err(ElabError::MissingData(unit)),
        };

        // Fast path for builtin concentrated bindings (`const Tuple = .Tuple'builtin`,
        // `const mode = .build_mode'builtin`, `const target = .build_target'builtin`,
        // `const features = .build_features'builtin`,
        // `const package_metadata = .build_package_metadata'builtin`).
        //
        // Proposal 0019 §5: NEVER freeze project-specific `build.*` values into the shared
        // `build` sysroot image! All four contextual bindings store their package-independent
        // builtin sentinel and resolve dynamically against the defining package's `BuildInstance`.
        if matches!(item.kind, OwnedItemKind::Const { .. })
            && let crate::hir_repr::OwnedExprKind::Builtin(bname) = &file.expr(*init).kind
        {
            let builtin_pkgs = &pt.fcu.protocols.builtin_implementation_packages;
            if bname == "official_entry"
                && (!builtin_pkgs.contains(&file.pkg)
                    || item.is_public
                    || !pt
                        .fcu
                        .packages
                        .package_name(file.pkg)
                        .is_some_and(|name| pt.fcu.pool.sym_str(name) == "attrs"))
            {
                return Err(crate::sigs::sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    file.expr(*init).span,
                    "official_entry is a package-local binding of the attrs sysroot package",
                ));
            }
            if !builtin_pkgs.is_empty() && !builtin_pkgs.contains(&file.pkg) {
                return Err(crate::sigs::sig_error(
                    pt.fcu,
                    unit,
                    file.file_id,
                    file.expr(*init).span,
                    format!(
                        "direct `.{bname}'builtin` bindings are restricted to builtin packages"
                    ),
                ));
            }
            let val = if bname == "Any" {
                TermId::ANY_TYPE
            } else if bname == "Type" {
                TermId::TYPE
            } else if let Some(prim) = crate::ingest::builtin_name_to_primitive(bname) {
                pt.fcu.pool.intern_term(pt.tid, &TermKey::Primitive(prim))
            } else if let Some(attr_id) = fcu::BuiltinAttrId::from_builtin_sym(bname) {
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::ValBuiltinAttr {
                        id: attr_id,
                        payload: TermId::UNIT,
                    },
                )
            } else {
                let bsym = pt.fcu.pool.intern_sym(pt.tid, bname);
                let bsym_term = pt.fcu.pool.intern_term(pt.tid, &TermKey::ValSymbol(bsym));
                pt.fcu.pool.intern_term(
                    pt.tid,
                    &TermKey::ValFunction {
                        decl,
                        args: &[bsym_term],
                    },
                )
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

        // Fast path for runtime global singleton pointer constants (`pub const default: *Alloc = GLOBAL.ref;`).
        if matches!(item.kind, OwnedItemKind::Const { .. })
            && matches!(pt.fcu.pool.view(declared_ty), TermData::Pointer(_))
            && let OwnedExprKind::Ref(place) = file.expr(*init).kind
        {
            let is_default_alloc = item.name == "default"
                && pt
                    .fcu
                    .decls
                    .meta(decl)
                    .and_then(|m| m.parent.get())
                    .and_then(|p| pt.fcu.decls.meta(p))
                    .is_some_and(|pm| {
                        let pname = pt.fcu.pool.sym_str(pm.name);
                        pname == "DefaultAllocator" || pname == "SystemAllocator"
                    });
            let origin = if is_default_alloc {
                fcu::GlobalRuntimeOrigin::DefaultAllocator
            } else {
                // A pointer binding names its referent, not an extra object
                // containing a pointer. Aliases of one object must agree.
                let span = file.expr(place).span;
                let invalid = "expected an addressable constant or static";
                let target = crate::sigs::resolve_expr_to_decl(pt, &file, place)
                    .or_else(|| {
                        let OwnedExprKind::UnresolvedIdent(name) = &file.expr(place).kind else {
                            return None;
                        };
                        file.items
                            .iter()
                            .find(|member| {
                                member.parent_decl == item.parent_decl && &member.name == name
                            })
                            .map(|member| member.decl_id)
                    })
                    .ok_or_else(|| {
                        crate::sigs::sig_error(pt.fcu, unit, file.file_id, span, invalid)
                    })?;
                let (origin, ty) = match pt.fcu.decls.meta(target).map(|m| m.kind) {
                    Some(fcu::DeclKind::Static) => (
                        GlobalRuntimeOrigin::StaticAddr(target),
                        pt.ensure_static_decl(target, self)?.ty,
                    ),
                    Some(fcu::DeclKind::Const | fcu::DeclKind::AssocConst) => (
                        GlobalRuntimeOrigin::ConstAddr {
                            decl: target,
                            ty: declared_ty,
                        },
                        pt.ensure_const_val(target, self)?.ty,
                    ),
                    _ => {
                        return Err(crate::sigs::sig_error(
                            pt.fcu,
                            unit,
                            file.file_id,
                            span,
                            invalid,
                        ));
                    }
                };
                if pt.fcu.pool.intern_term(pt.tid, &TermKey::Pointer(ty)) != declared_ty {
                    return Err(crate::sigs::sig_error(
                        pt.fcu,
                        unit,
                        file.file_id,
                        span,
                        "global address does not match the declared pointer type",
                    ));
                }
                origin
            };
            let gid = pt.fcu.runtime_origins.get_or_intern(origin);
            let val = pt
                .fcu
                .pool
                .intern_term(pt.tid, &TermKey::RuntimeGlobal(gid));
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
        let decl_module = pt.fcu.decls.meta(decl).map_or(file.module, |m| m.module);
        let inf_bump = semantic_pool::BumpArena::new();
        let (ct_body, init_ty, mut staged_synth) = {
            let mut elab = UnitElab::new(
                pt,
                &inf_bump,
                unit,
                decl,
                file.pkg,
                file.file_id,
                decl_module,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Private,
                UnitElab::to_range(item.span),
            );
            let exp_ty =
                (declared_ty != TermId::ANY_TYPE).then(|| TypeRef::from_closed(declared_ty));
            let (root_e, init_ty) = elaborate_expr(self, &mut elab, &file, *init, exp_ty)?;
            let _ = elab.drive_comptime_continuations(self);
            if let Some(diag) = elab.had_body_error {
                return Err(ElabError::Failed(diag));
            }
            if matches!(item.kind, OwnedItemKind::Associated(_))
                && let Some(expected) = exp_ty
            {
                crate::exprs::unify_expected(&mut elab, init_ty, expected, file.expr(*init).span)?;
            }
            elab.validate_and_emit_freeze_boundary()?;
            elab.flush_warnings();
            let staged = std::mem::replace(
                &mut elab.staged_synth,
                StagedSynthDefs::new(unit, file.pkg, file.file_id, decl_module),
            );
            (Arc::new(elab.body.finish(root_e)), init_ty, staged)
        };

        // Evaluate DIRECTLY on `comptime_vm::ComptimeVm` + `FcuComptimeHost` (ZERO `nir::Package`!).
        let eval_res = {
            let mut host = FcuComptimeHost::with_services(pt, self, &self.comptime_services);
            let mut diags = Vec::new();
            let res = {
                let mut vm = ComptimeVm::new(
                    &mut host,
                    unit,
                    VmBudget::default(),
                    &mut staged_synth,
                    &mut diags,
                );
                vm.eval_body(&ct_body, &[])
            };
            (res, diags)
        };
        let first_err = crate::unit_elab::flush_vm_diagnostics(
            pt.fcu,
            unit,
            file.file_id,
            item.span,
            eval_res.1,
        );
        let frozen_val = match eval_res.0 {
            Ok(term) => term,
            Err(vm_err) => {
                if let Some(id) = first_err
                    && matches!(vm_err, comptime_vm::VmError::CompileError(_))
                {
                    return Err(ElabError::Failed(id));
                }
                let err_msg = crate::type_display::format_vm_error(pt.fcu, &vm_err);
                let diag = pt.fcu.diags.emit(
                    unit,
                    file.file_id,
                    item.span,
                    Severity::Error,
                    Some(2503),
                    format!("const evaluation failed for `{}`: {err_msg}", item.name),
                );
                return Err(ElabError::Failed(diag));
            }
        };

        let commit = staged_synth.commit_to_fcu(pt.fcu, pt.tid);
        let frozen_val = if commit.staged_to_committed.is_empty() {
            frozen_val
        } else {
            remap_staged_decls_in_term(
                &pt.fcu.pool,
                pt.tid,
                frozen_val,
                &commit.staged_to_committed,
            )
        };
        let resolved_ty = if declared_ty != TermId::ANY_TYPE {
            declared_ty
        } else if init_ty.core != TermId::ANY_TYPE {
            init_ty.core
        } else {
            match pt.fcu.pool.view(frozen_val) {
                TermData::ValBool(_) => TermId::BOOL,
                TermData::ValChar(_) => TermId::CHAR,
                TermData::ValString(_) => TermId::STR,
                TermData::ValSymbol(_) => TermId::SYMBOL,
                TermData::ValUnit => TermId::VOID,
                TermData::ValFloat16(_) => TermId::F16,
                TermData::ValBFloat16(_) => TermId::BF16,
                TermData::ValFloat32(_) => TermId::F32,
                TermData::ValFloat64(_) => TermId::F64,
                TermData::ValInt(_) => TermId::INTEGER,
                TermData::ValDecimal(_) => TermId::FLOAT,
                _ => declared_ty,
            }
        };
        let cv = ConstValData {
            ty: resolved_ty,
            val: frozen_val,
        };
        if resolved_ty != TermId::ANY_TYPE {
            pt.ensure_protocol_impl_headers_for_term(resolved_ty, self);
            if crate::sigs::is_type_linear(pt.fcu, resolved_ty, 0) {
                let ty_str = crate::type_display::format_term(pt.fcu, resolved_ty);
                let diag = pt.fcu.diags.emit(
                    unit,
                    file.file_id,
                    item.span,
                    Severity::Error,
                    Some(7404),
                    format!(
                        "`const` declaration `{}` cannot have `Linear` type `{ty_str}`",
                        item.name
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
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
        let OwnedItemKind::Static {
            ty,
            init,
            is_mut: explicit_var,
        } = &item.kind
        else {
            return Err(ElabError::MissingData(unit));
        };
        let scope = TypeEvalScope::new();
        let static_ty = eval_type_expr(self, pt, &file, *ty, &scope)?;
        if static_ty != TermId::ANY_TYPE {
            pt.ensure_protocol_impl_headers_for_term(static_ty, self);
            if crate::sigs::is_type_linear(pt.fcu, static_ty, 0) {
                let ty_str = crate::type_display::format_term(pt.fcu, static_ty);
                let diag = pt.fcu.diags.emit(
                    unit,
                    file.file_id,
                    item.span,
                    Severity::Error,
                    Some(7404),
                    format!(
                        "`static` declaration `{}` cannot have `Linear` type `{ty_str}`",
                        item.name
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }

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

        let decl_module = pt.fcu.decls.meta(decl).map_or(file.module, |m| m.module);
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
                    decl_module,
                    FunctionPhase::Comptime,
                    SafetyLevel::Safe,
                    ContractBoundary::Private,
                    UnitElab::to_range(item.span),
                );
                let expected = TypeRef::from_closed(static_ty);
                let (root, actual) =
                    elaborate_expr(self, &mut elab, &file, *init_expr, Some(expected))?;
                let _ = elab.drive_comptime_continuations(self);
                if let Some(diag) = elab.had_body_error {
                    return Err(ElabError::Failed(diag));
                }
                let span = file.expr(*init_expr).span;
                let (root, actual) = crate::exprs::coerce_to_expected_wrapper(
                    &mut elab,
                    root,
                    actual,
                    Some(expected),
                    UnitElab::to_range(span),
                );
                crate::exprs::unify_expected(&mut elab, actual, expected, span)?;
                elab.validate_and_emit_freeze_boundary()?;
                let staged = std::mem::replace(
                    &mut elab.staged_synth,
                    StagedSynthDefs::new(unit, file.pkg, file.file_id, decl_module),
                );
                (Arc::new(elab.body.finish(root)), staged)
            };
            let init_span = file.expr(*init_expr).span;
            let mut diags = Vec::new();
            let eval_res = {
                let mut host = FcuComptimeHost::with_services(pt, self, &self.comptime_services);
                let mut vm = ComptimeVm::new(
                    &mut host,
                    unit,
                    VmBudget::default(),
                    &mut staged,
                    &mut diags,
                );
                vm.eval_body(&ct_body, &[])
            };
            let first_err = crate::unit_elab::flush_vm_diagnostics(
                pt.fcu,
                unit,
                file.file_id,
                init_span,
                diags,
            );
            let value = eval_res.map_err(|err| {
                if let Some(id) = first_err
                    && matches!(err, comptime_vm::VmError::CompileError(_))
                {
                    return ElabError::Failed(id);
                }
                let message = crate::type_display::format_vm_error(pt.fcu, &err);
                ElabError::Failed(pt.fcu.diags.emit(
                    unit,
                    file.file_id,
                    init_span,
                    Severity::Error,
                    Some(2503),
                    format!(
                        "static initialization failed for `{}`: {message}",
                        item.name
                    ),
                ))
            })?;
            let committed = staged.commit_to_fcu(pt.fcu, pt.tid);
            if committed.staged_to_committed.is_empty() {
                value
            } else {
                remap_staged_decls_in_term(
                    &pt.fcu.pool,
                    pt.tid,
                    value,
                    &committed.staged_to_committed,
                )
            }
        } else {
            // `TermId::ANY_TYPE` marks a `static` declared without an initializer (`static S: T;`).
            TermId::ANY_TYPE
        };

        crate::attributes::ensure(self, pt, &file, decl)?;
        let flags = pt.fcu.decls.checked_flags(decl);
        let volatile = flags.contains(DeclFlags::VOLATILE);
        let is_c_abi = flags.contains(DeclFlags::C_ABI);
        let is_mut = *explicit_var || init.is_none() || volatile || is_c_abi;

        // DR-0016 (`docs/resource-management/bindings.md:45`): default immutable `static`
        // declarations (`static id: T = init`) are safely shareable across threads and MUST
        // satisfy `T :- std.sync.Sync`. Non-`Sync` globals require `static var` with `unsafe`
        // access (or wrapping in a `Sync` synchronization primitive like `Atomic*`/`Mutex`).
        if !is_mut
            && static_ty != TermId::ANY_TYPE
            && let Some(sync_tr) = pt.fcu.protocols.sync_trait
        {
            let empty_overlay = fcu_tyres::LocalImplOverlay::new();
            let empty_named = fcu_tyres::MountedNamedImpls::new();
            let qctx = fcu_tyres::ImplQueryContext::new(&empty_overlay, &empty_named)
                .with_caller_pkg(file.pkg);
            let empty_caps = fcu_tyres::CapabilityEnv::new();
            let ptc_stack = fcu_ptc::LocalPtcStack::new();
            let mut vis = smallvec::SmallVec::new();
            if !crate::pipeline::type_satisfies_send_or_sync(
                pt,
                self,
                &qctx,
                &empty_caps,
                &ptc_stack,
                sync_tr,
                fcu_tyres::QueryPhase::Runtime,
                static_ty,
                &mut vis,
                0,
            ) {
                let ty_str = crate::type_display::format_term(pt.fcu, static_ty);
                let diag = pt.fcu.diags.emit(
                    unit,
                    file.file_id,
                    item.span,
                    Severity::Error,
                    Some(2237),
                    format!(
                        "immutable `static` `{}` of type `{ty_str}` requires `{ty_str} :- Sync`; implement `Sync` or declare `static var` with `unsafe` access",
                        item.name
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }

        pt.fcu.decls.statics.publish(
            decl.0,
            StaticData {
                ty: static_ty,
                init: init_val,
                is_mut,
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
        let decl_module = pt.fcu.decls.meta(decl).map_or(file.module, |m| m.module);
        let inf_bump = semantic_pool::BumpArena::new();
        let (ct_body, mut staged) = {
            let mut elab = UnitElab::new(
                pt,
                &inf_bump,
                unit,
                decl,
                file.pkg,
                file.file_id,
                decl_module,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Private,
                UnitElab::to_range(item.span),
            );
            let root = elaborate_body_in_unit(self, &mut elab, &file, *body_id)?;
            let _ = elab.drive_comptime_continuations(self);
            elab.validate_and_emit_freeze_boundary()?;
            elab.flush_warnings();
            let staged = std::mem::replace(
                &mut elab.staged_synth,
                StagedSynthDefs::new(unit, file.pkg, file.file_id, decl_module),
            );
            (Arc::new(elab.body.finish(root)), staged)
        };
        let mut diags = Vec::new();
        let eval_res = {
            let mut host = FcuComptimeHost::with_services(pt, self, &self.comptime_services);
            let mut vm = ComptimeVm::new(
                &mut host,
                unit,
                VmBudget::default(),
                &mut staged,
                &mut diags,
            );
            vm.eval_body(&ct_body, &[])
        };
        let first_err =
            crate::unit_elab::flush_vm_diagnostics(pt.fcu, unit, file.file_id, item.span, diags);
        if let Err(vm_err) = eval_res {
            if let Some(id) = first_err
                && matches!(vm_err, comptime_vm::VmError::CompileError(_))
            {
                return Err(ElabError::Failed(id));
            }
            let err_msg = crate::type_display::format_vm_error(pt.fcu, &vm_err);
            let diag = pt.fcu.diags.emit(
                unit,
                file.file_id,
                item.span,
                Severity::Error,
                Some(2504),
                format!("comptime block failed: {err_msg}"),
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

        // The generated body can itself invoke a builder. Release the read
        // guard before entering elaboration, which may need the write lock.
        let synth_method = pt.fcu.decls.synth_methods.read().get(&decl).cloned();
        if let Some(sm) = synth_method {
            return self.elaborate_synth_method_body(pt, decl, unit, meta.as_ref(), &sm);
        }

        let Some((file, item)) = self.load_decl_hir(pt.fcu, decl) else {
            return Ok(BodyIrHandle::NONE.0);
        };

        if let OwnedItemKind::TestTemplateInstance {
            template,
            ports,
            body: inst_body,
            span,
        } = &item.kind
        {
            return self.elaborate_test_template_instance_body(
                pt, decl, unit, &file, *template, ports, *inst_body, *span,
            );
        }

        let mut _tmpl_file_holder: Option<Arc<OwnedFileHir>> = None;
        let (fn_sig, body_id): (&crate::hir_repr::OwnedFnSig, crate::hir_repr::OwnedBodyId) =
            match &item.kind {
                OwnedItemKind::Fn(s, b) => {
                    if s.params
                        .iter()
                        .any(|p| matches!(p.ty.kind, crate::hir_repr::OwnedTyParamKind::Case(_)))
                    {
                        let has_decl_head = file
                            .items
                            .iter()
                            .any(|other| case_arm_of(pt.fcu, other, &item));
                        if has_decl_head {
                            return Ok(BodyIrHandle::NONE.0);
                        }
                    }
                    (s, *b)
                }
                OwnedItemKind::Case(s, b) => (s, *b),
                OwnedItemKind::FunctionTemplateInstance { template, body, .. } => {
                    let head_expr = match &file.expr(*template).kind {
                        crate::hir_repr::OwnedExprKind::NFApplication(h, _) => *h,
                        _ => *template,
                    };
                    let Some(tmpl_decl) = crate::sigs::resolve_expr_to_decl(pt, &file, head_expr)
                    else {
                        return Ok(BodyIrHandle::NONE.0);
                    };
                    let Some((tf, ti)) = self.load_decl_hir(pt.fcu, tmpl_decl) else {
                        return Ok(BodyIrHandle::NONE.0);
                    };
                    _tmpl_file_holder = Some(tf);
                    let tf_ref = _tmpl_file_holder.as_ref().unwrap();
                    let tidx = tf_ref.decl_to_item.get(&tmpl_decl).copied().unwrap_or(0) as usize;
                    let s = match &tf_ref.items[tidx].kind {
                        OwnedItemKind::Fn(s, _) | OwnedItemKind::FnDeclaration(s) => s,
                        _ => {
                            let _ = ti;
                            return Ok(BodyIrHandle::NONE.0);
                        }
                    };
                    (s, *body)
                }
                OwnedItemKind::FnDeclaration(fn_sig) => {
                    if meta.is_some_and(|m| m.flags.contains(DeclFlags::HAS_CASE_BODY)) {
                        return self.elaborate_case_arm_fn_declaration_body(
                            pt,
                            decl,
                            unit,
                            &file,
                            &item,
                            fn_sig,
                            meta.as_ref(),
                            sig_data,
                        );
                    }
                    let has_contract_pred = fn_sig.clause_constraints.iter().any(|c| {
                        matches!(
                            c.kind,
                            OwnedClauseConstraintKind::Requires(_)
                                | OwnedClauseConstraintKind::Ensures(_)
                                | OwnedClauseConstraintKind::Decreases(_)
                                | OwnedClauseConstraintKind::OutcomeUnconditional(_)
                                | OwnedClauseConstraintKind::OutcomeCases(_)
                        )
                    }) || fn_sig.params.iter().any(|p| {
                        let mut vr = Vec::new();
                        crate::sigs::collect_param_value_refinements(self, pt, &file, p, &mut vr);
                        !vr.is_empty()
                    }) || fn_sig.return_ty.is_some_and(|rt| {
                        let mut vr = Vec::new();
                        crate::sigs::collect_type_value_refinements(self, pt, &file, rt, &mut vr);
                        !vr.is_empty()
                    });
                    if fn_sig.modifiers.is_spec || !has_contract_pred {
                        return Ok(BodyIrHandle::NONE.0);
                    }
                    (fn_sig, crate::hir_repr::OwnedBodyId::NONE)
                }
                _ => return Ok(BodyIrHandle::NONE.0),
            };

        let has_contract_pred = fn_sig.clause_constraints.iter().any(|c| {
            matches!(
                c.kind,
                OwnedClauseConstraintKind::Requires(_)
                    | OwnedClauseConstraintKind::Ensures(_)
                    | OwnedClauseConstraintKind::Decreases(_)
                    | OwnedClauseConstraintKind::OutcomeUnconditional(_)
                    | OwnedClauseConstraintKind::OutcomeCases(_)
            )
        }) || fn_sig.params.iter().any(|p| {
            let mut vr = Vec::new();
            crate::sigs::collect_param_value_refinements(self, pt, &file, p, &mut vr);
            !vr.is_empty()
        }) || fn_sig.return_ty.is_some_and(|rt| {
            let mut vr = Vec::new();
            crate::sigs::collect_type_value_refinements(self, pt, &file, rt, &mut vr);
            !vr.is_empty()
        });
        if body_id.is_none() && (fn_sig.modifiers.is_spec || !has_contract_pred) {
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

        let decl_module = meta.map_or(file.module, |m| m.module);
        let inf_bump = semantic_pool::BumpArena::new();
        let mut elab = UnitElab::new(
            pt,
            &inf_bump,
            unit,
            decl,
            file.pkg,
            file.file_id,
            decl_module,
            phase,
            safety,
            boundary,
            UnitElab::to_range(item.span),
        );

        if fn_sig.modifiers.is_spec {
            elab.modal.insert(crate::undo::UnitModalFlags::IN_SPEC);
        }
        if fn_sig.modifiers.is_pure {
            elab.body.header.flags |= BodyFlags::PURE;
        }
        if fn_sig.modifiers.is_inline {
            elab.body.header.flags |= BodyFlags::INLINE | BodyFlags::TRANSPARENT_BODY;
        }
        if meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_TRANSPARENT)) {
            elab.body.header.flags |= BodyFlags::TRANSPARENT_BODY;
        }
        if fn_sig.modifiers.is_test_template || fn_sig.modifiers.is_function_template {
            elab.modal
                .insert(crate::undo::UnitModalFlags::ALLOW_OPEN_DEFER);
        }

        // Collect enclosing declaration parameters first (matching
        // `elaborate_decl_sig` order: `[parent_clauses..., fn_clauses...]`), then bind all
        // clause params as definition-side `Rigid` terms (NEVER solved!).
        let parent_decl_opt = meta.and_then(|m| m.parent.get());
        let parent_item = parent_decl_opt
            .and_then(|p| file.decl_to_item.get(&p))
            .map(|&pidx| &file.items[pidx as usize]);
        let parent_clauses = parent_item
            .map(|pi| pi.member_clause_params())
            .unwrap_or_default();

        let parent_is_deriver = parent_item
            .is_some_and(|pi| matches!(pi.kind, OwnedItemKind::Deriver { .. }))
            || parent_decl_opt
                .and_then(|p| elab.pt.fcu.decls.meta(p))
                .is_some_and(|pm| pm.kind == fcu::DeclKind::CodeGenerator);
        let self_offset = usize::from(parent_is_deriver);
        let (parent_open, parent_fixed) = if let Some(pdecl) = parent_decl_opt {
            crate::sigs::collect_effective_clauses_for_decl(
                elab.pt.fcu,
                pdecl,
                parent_clauses,
                &type_param_decls,
                self_offset,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let (fn_open, fn_fixed) = crate::sigs::collect_effective_clauses_for_decl(
            elab.pt.fcu,
            decl,
            &fn_sig.clause_params,
            &type_param_decls,
            self_offset + parent_open.len(),
        );
        let total_clauses = self_offset + parent_open.len() + fn_open.len();
        let mut rigid_terms = Vec::with_capacity(total_clauses);
        if parent_is_deriver {
            let parent_decl = parent_decl_opt.unwrap_or(decl);
            let self_rigid = elab.pool().intern_term(
                elab.tid(),
                &TermKey::Rigid {
                    decl: parent_decl,
                    sort: fcu::Sort::Type,
                },
            );
            let self_sym = elab.intern_sym("Self");
            elab.clause_scope
                .push((self_sym, None, self_rigid, TermId::TYPE));
            rigid_terms.push(self_rigid);
        }
        for (raw_idx, oc) in parent_open.iter().chain(fn_open.iter()).enumerate() {
            let idx = self_offset + raw_idx;
            let pd = type_param_decls
                .get(idx)
                .copied()
                .unwrap_or(fcu_tyres::ParamDecl::ty());
            let rigid = elab.pool().intern_term(
                elab.tid(),
                &TermKey::Rigid {
                    decl: fcu::runtime_env::clause_rigid(decl, idx),
                    sort: pd.sort,
                },
            );
            let sym = elab.intern_sym(&oc.name);
            let inst_dom = if rigid_terms.is_empty() {
                pd.domain
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), pd.domain, 0, &rigid_terms)
            };
            elab.clause_scope.push((sym, oc.def_id, rigid, inst_dom));
            elab.rigid_param_spans.push((rigid, sym, oc.span));
            rigid_terms.push(rigid);
        }
        for fc in parent_fixed.iter().chain(fn_fixed.iter()) {
            let inst_term = if rigid_terms.is_empty() {
                fc.term
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), fc.term, 0, &rigid_terms)
            };
            let inst_dom = if rigid_terms.is_empty() {
                fc.domain
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), fc.domain, 0, &rigid_terms)
            };
            let sym = elab.intern_sym(&fc.name);
            elab.clause_scope
                .push((sym, fc.def_id, inst_term, inst_dom));
        }

        // Allocate function parameters synchronized across `LocalTable` and `BodyIrBuilder`,
        // instantiating `Bound(1, i)` clause vars (inside the opened `Function` binder) to their
        // definition-side `Rigid` terms.
        let param_entries: smallvec::SmallVec<[(&str, u32); 8]> =
            if let OwnedItemKind::FunctionTemplateInstance { parameters, .. } = &item.kind {
                parameters
                    .iter()
                    .map(|(n, lid)| (n.as_str(), *lid))
                    .collect()
            } else if body_id.is_none() {
                fn_sig
                    .params
                    .iter()
                    .map(|fp| (fp.name.as_str(), fp.local_id))
                    .collect()
            } else {
                file.body(body_id)
                    .params
                    .iter()
                    .map(|bp| (bp.name.as_str(), bp.local_id))
                    .collect()
            };
        // For free `comptime fn`s whose inputs are clause parameters (e.g. `pub comptime fn SoaTuple() -> Type where ...Ts: meta.List<Type>`),
        // expose each clause parameter as a `BodyIr` `Param` local so `ComptimeVm` binds call arguments directly.
        if phase == FunctionPhase::Comptime
            && parent_clauses.is_empty()
            && param_entries.is_empty()
            && !fn_sig.clause_params.is_empty()
        {
            for (idx, cp) in fn_sig.clause_params.iter().enumerate() {
                let pd = type_param_decls
                    .get(idx)
                    .copied()
                    .unwrap_or(fcu_tyres::ParamDecl::ty());
                let dom_ty = if rigid_terms.is_empty() {
                    pd.domain
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), pd.domain, 0, &rigid_terms)
                };
                let sym = elab.intern_sym(&cp.name);
                let _ = elab.alloc_param(
                    TypeRef::from_closed(dom_ty),
                    true,
                    cp.local_id,
                    OptSymId::some(sym),
                );
            }
        }
        let mut dep_param_rigids: smallvec::SmallVec<[TermId; 8]> =
            smallvec::SmallVec::with_capacity(param_entries.len());
        let mut has_dep_rigid = false;
        for (idx, &(param_name, param_local_id)) in param_entries.iter().enumerate() {
            let raw_pty = param_tys.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
            let mut pty = if rigid_terms.is_empty() {
                raw_pty
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), raw_pty, 1, &rigid_terms)
            };
            if has_dep_rigid {
                pty = semantic_pool::subst_term(elab.pool(), elab.tid(), pty, 0, &dep_param_rigids);
            }
            let name_sym = elab.intern_sym(param_name);
            let is_ct_param = fn_sig.params.get(idx).is_some_and(|fp| fp.ty.is_comptime());
            let loc = elab.alloc_param(
                TypeRef::from_closed(pty),
                is_ct_param,
                param_local_id,
                OptSymId::some(name_sym),
            );
            if is_ct_param {
                if let Some(slot) = elab.locals.get_mut(loc) {
                    slot.flags |= crate::locals::LocalSlotFlags::COMPTIME;
                }
                let dep_rigid = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Rigid {
                        decl: DeclId(decl.0.wrapping_mul(1024).wrapping_add(512 + loc.0)),
                        sort: if pty == TermId::TYPE {
                            semantic_pool::Sort::Type
                        } else {
                            semantic_pool::Sort::ComptimeValue
                        },
                    },
                );
                elab.locals.extra_mut(loc).dep_rigid = Some(dep_rigid);
                elab.clause_scope.push((name_sym, None, dep_rigid, pty));
                dep_param_rigids.push(dep_rigid);
                has_dep_rigid = true;
            } else {
                let keep_bound = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Bound {
                        depth: 0,
                        index: idx as u32,
                        sort: semantic_pool::Sort::Runtime,
                    },
                );
                dep_param_rigids.push(keep_bound);
            }
        }

        // Type-check runtime/comptime parameter default expressions at definition time
        // so invalid stage mixing (e.g. `inline if runtime_param`) or type mismatches in
        // optional parameter defaults are caught even if the function has no local callers.
        if !matches!(
            phase,
            body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm
        ) {
            for (idx, fp) in fn_sig.params.iter().enumerate() {
                if let crate::hir_repr::OwnedTyParamKind::Optional(_, _, def_expr) = &fp.ty.kind {
                    if !def_expr.is_none() {
                        // Omitted arguments must obey the same stage boundary as
                        // explicit arguments, even when all local calls override them.
                        if fp.ty.is_comptime()
                            && crate::exprs::expr_uses_runtime_local(&elab, &file, *def_expr)
                        {
                            return Err(ElabError::Failed(elab.emit_error(
                                file.expr(*def_expr).span,
                                Some(2268),
                                "comptime parameter default reads a runtime value",
                            )));
                        }
                        let raw_pty = param_tys.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
                        let pty = if rigid_terms.is_empty() {
                            raw_pty
                        } else {
                            semantic_pool::subst_term(
                                elab.pool(),
                                elab.tid(),
                                raw_pty,
                                1,
                                &rigid_terms,
                            )
                        };
                        let exp = if pty == TermId::ANY_TYPE {
                            None
                        } else {
                            Some(TypeRef::from_closed(pty))
                        };
                        let (def_e, def_ty) =
                            crate::exprs::elaborate_expr(self, &mut elab, &file, *def_expr, exp)?;
                        if let Some(exp_tr) = exp
                            && exp_tr.core != TermId::ANY_TYPE
                            && def_ty.core != TermId::ANY_TYPE
                            && def_ty.core != TermId::NEVER
                            && !matches!(
                                elab.pool().view(exp_tr.core),
                                TermData::Rigid { .. } | TermData::Bound { .. }
                            )
                            && !matches!(
                                elab.pool().view(def_ty.core),
                                TermData::Primitive(semantic_pool::Primitive::Integer)
                            )
                        {
                            let def_span = file.expr(*def_expr).span;
                            let def_range = crate::unit_elab::UnitElab::to_range(def_span);
                            let (_, cty) = crate::exprs::coerce_to_expected_wrapper(
                                &mut elab,
                                def_e,
                                def_ty,
                                Some(exp_tr),
                                def_range,
                            );
                            crate::exprs::unify_expected(&mut elab, cty, exp_tr, def_span)?;
                        }
                        check_default_supplier_termination(self, &mut elab, &file, *def_expr)?;
                    }
                }
            }
        }

        // If this function is nested inside a parameterized `derive fn` (`pub derive fn foo(.max_depth: usize = 64usize)`),
        // bind the enclosing deriver's compile-time configuration parameters as read-only locals!
        if let Some(pi) = parent_item {
            if let OwnedItemKind::Deriver { params, .. } = &pi.kind {
                let mut scope = crate::sigs::TypeEvalScope::new();
                for &(csym, cdid, term, dom) in &elab.clause_scope {
                    let cname = elab.pool().sym_str(csym).to_string();
                    let sort = elab.pool().sort(term);
                    scope.params.push((cname, cdid, term, dom, sort));
                }
                for dp in params {
                    let dty_expr = match &dp.ty.kind {
                        crate::hir_repr::OwnedTyParamKind::Positional(e)
                        | crate::hir_repr::OwnedTyParamKind::PositionalDependencyCatched(_, e)
                        | crate::hir_repr::OwnedTyParamKind::Optional(_, e, _)
                        | crate::hir_repr::OwnedTyParamKind::Variadic(_, e) => Some(*e),
                        _ => None,
                    };
                    let dty = dty_expr
                        .and_then(|e| {
                            crate::sigs::eval_type_expr(self, elab.pt, &file, e, &scope).ok()
                        })
                        .unwrap_or(TermId::ANY_TYPE);
                    let name_sym = elab.intern_sym(&dp.name);
                    let hir_id = if elab.locals.lookup_hir(dp.local_id).is_none() {
                        dp.local_id
                    } else {
                        crate::locals::NO_HIR_LOCAL
                    };
                    let _ = elab.alloc_local(
                        TypeRef::from_closed(dty),
                        crate::locals::LocalSlotFlags::IMMUTABLE
                            | crate::locals::LocalSlotFlags::COMPTIME
                            | crate::locals::LocalSlotFlags::ENV_PARAM,
                        hir_id,
                        OptSymId::some(name_sym),
                    );
                }
            }
        }

        let mut inst_ret_ty = if rigid_terms.is_empty() {
            ret_ty
        } else {
            semantic_pool::subst_term(elab.pool(), elab.tid(), ret_ty, 1, &rigid_terms)
        };
        if has_dep_rigid {
            inst_ret_ty = semantic_pool::subst_term(
                elab.pool(),
                elab.tid(),
                inst_ret_ty,
                0,
                &dep_param_rigids,
            );
        }
        elab.expected_return_ty = Some(TypeRef::from_closed(inst_ret_ty));

        // Reject comptime-only types (`Type`, `Integer`, `meta.*`, comptime-only structs/newtypes)
        // in ordinary runtime function value parameters or return types (skipping `spec fn`).
        if phase == FunctionPhase::Runtime
            && !fn_sig.modifiers.is_spec
            && !elab
                .modal
                .contains(crate::undo::UnitModalFlags::ALLOW_OPEN_DEFER)
        {
            for (idx, fp) in fn_sig.params.iter().enumerate() {
                if fp.ty.is_comptime() {
                    continue;
                }
                let pty = param_tys.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
                let pty = if rigid_terms.is_empty() {
                    pty
                } else {
                    semantic_pool::subst_term(elab.pool(), elab.tid(), pty, 1, &rigid_terms)
                };
                if pty != TermId::ANY_TYPE
                    && crate::exprs::is_comptime_only_term_ensured(self, elab.pt, pty)
                {
                    let ty_disp = crate::type_display::format_term(elab.pt.fcu, pty);
                    let diag = elab.emit_error(
                        fp.span,
                        Some(2268),
                        format!(
                            "runtime function parameter cannot have comptime-only type `{ty_disp}`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
            if inst_ret_ty != TermId::ANY_TYPE
                && crate::exprs::is_comptime_only_term_ensured(self, elab.pt, inst_ret_ty)
            {
                let ty_disp = crate::type_display::format_term(elab.pt.fcu, inst_ret_ty);
                let diag = elab.emit_error(
                    item.span,
                    Some(2268),
                    format!("runtime function cannot return comptime-only type `{ty_disp}`"),
                );
                return Err(ElabError::Failed(diag));
            }
        }

        // Seed `elab.ptc` with signature-level `requires T == U` / `T != U` type equalities
        // and `elab.capabilities` with `requires T :- Trait` / `requires A :- Trait` bounds
        // (covering both `where` clause params and regular `comptime` params via `clause_scope`).
        if !sig_data.capabilities.is_empty() {
            let mut cap_rigids: smallvec::SmallVec<[TermId; 8]> =
                rigid_terms.iter().copied().collect();
            if has_dep_rigid {
                cap_rigids.extend_from_slice(&dep_param_rigids);
            }
            let caps = fcu_tyres::decode_clauses(elab.pool(), sig_data.capabilities);
            for cap in caps {
                match cap {
                    fcu_tyres::ClauseItem::TypeEq {
                        left: lhs,
                        right: rhs,
                    } => {
                        let l = if cap_rigids.is_empty() {
                            lhs
                        } else {
                            semantic_pool::subst_term(elab.pool(), elab.tid(), lhs, 0, &cap_rigids)
                        };
                        let r = if cap_rigids.is_empty() {
                            rhs
                        } else {
                            semantic_pool::subst_term(elab.pool(), elab.tid(), rhs, 0, &cap_rigids)
                        };
                        elab.ptc.assume(fcu_ptc::Formula::type_eq(
                            TypeRef::from_closed(l),
                            TypeRef::from_closed(r),
                        ));
                    }
                    fcu_tyres::ClauseItem::TypeNeq {
                        left: lhs,
                        right: rhs,
                    } => {
                        let l = if cap_rigids.is_empty() {
                            lhs
                        } else {
                            semantic_pool::subst_term(elab.pool(), elab.tid(), lhs, 0, &cap_rigids)
                        };
                        let r = if cap_rigids.is_empty() {
                            rhs
                        } else {
                            semantic_pool::subst_term(elab.pool(), elab.tid(), rhs, 0, &cap_rigids)
                        };
                        elab.ptc.assume(fcu_ptc::Formula::type_neq(
                            TypeRef::from_closed(l),
                            TypeRef::from_closed(r),
                        ));
                    }
                    fcu_tyres::ClauseItem::TraitBound {
                        subject,
                        trait_id,
                        trait_args,
                    } => {
                        let s = if cap_rigids.is_empty() {
                            subject
                        } else {
                            semantic_pool::subst_term(
                                elab.pool(),
                                elab.tid(),
                                subject,
                                0,
                                &cap_rigids,
                            )
                        };
                        let targs: smallvec::SmallVec<[TermId; 4]> = trait_args
                            .into_iter()
                            .map(|a| {
                                if cap_rigids.is_empty() {
                                    a
                                } else {
                                    semantic_pool::subst_term(
                                        elab.pool(),
                                        elab.tid(),
                                        a,
                                        0,
                                        &cap_rigids,
                                    )
                                }
                            })
                            .collect();
                        let qphase =
                            if matches!(phase, FunctionPhase::Comptime | FunctionPhase::NormalForm)
                            {
                                fcu_tyres::QueryPhase::Comptime
                            } else {
                                fcu_tyres::QueryPhase::Runtime
                            };
                        let raw_targs: smallvec::SmallVec<[u32; 4]> =
                            targs.iter().map(|t| t.0).collect();
                        let args_slice = if raw_targs.is_empty() {
                            fcu::ExtraSlice::EMPTY
                        } else {
                            elab.pool().alloc_extra(elab.tid(), &raw_targs)
                        };
                        elab.ptc.assume_trait(s, trait_id, args_slice);
                        elab.capabilities.push(fcu_tyres::TraitGoal::new(
                            TypeRef::from_closed(s),
                            trait_id,
                            targs,
                            qphase,
                        ));
                    }
                    fcu_tyres::ClauseItem::NotTraitBound {
                        subject,
                        trait_id,
                        trait_args,
                    } => {
                        let s = if cap_rigids.is_empty() {
                            subject
                        } else {
                            semantic_pool::subst_term(
                                elab.pool(),
                                elab.tid(),
                                subject,
                                0,
                                &cap_rigids,
                            )
                        };
                        let raw_targs: smallvec::SmallVec<[u32; 4]> = trait_args
                            .into_iter()
                            .map(|a| {
                                if cap_rigids.is_empty() {
                                    a.0
                                } else {
                                    semantic_pool::subst_term(
                                        elab.pool(),
                                        elab.tid(),
                                        a,
                                        0,
                                        &cap_rigids,
                                    )
                                    .0
                                }
                            })
                            .collect();
                        let args_slice = if raw_targs.is_empty() {
                            fcu::ExtraSlice::EMPTY
                        } else {
                            elab.pool().alloc_extra(elab.tid(), &raw_targs)
                        };
                        elab.ptc.assume(fcu_ptc::Formula::Not(Box::new(
                            fcu_ptc::Formula::has_trait(s, trait_id, args_slice),
                        )));
                    }
                    fcu_tyres::ClauseItem::TypePred {
                        pred,
                        subject,
                        expected,
                    } => {
                        let s = if cap_rigids.is_empty() {
                            subject
                        } else {
                            semantic_pool::subst_term(
                                elab.pool(),
                                elab.tid(),
                                subject,
                                0,
                                &cap_rigids,
                            )
                        };
                        let pname = elab.pool().sym_str(pred);
                        if let Some(kind) = crate::ptc_bridge::predicate_name_to_type_kind(pname) {
                            let base = fcu_ptc::Formula::has_kind(s, kind);
                            elab.ptc.assume(if expected {
                                base
                            } else {
                                fcu_ptc::Formula::Not(Box::new(base))
                            });
                        } else if pname == "is_not_sized" {
                            let base = fcu_ptc::Formula::not_sized(s);
                            elab.ptc.assume(if expected {
                                base
                            } else {
                                fcu_ptc::Formula::Not(Box::new(base))
                            });
                        }
                    }
                    fcu_tyres::ClauseItem::ComptimePred { expr, expected } => {
                        let e = if cap_rigids.is_empty() {
                            expr
                        } else {
                            semantic_pool::subst_term(elab.pool(), elab.tid(), expr, 0, &cap_rigids)
                        };
                        let rhs = if expected {
                            TermId::VAL_TRUE
                        } else {
                            TermId::VAL_FALSE
                        };
                        elab.ptc.assume(fcu_ptc::Formula::term_eq(e, rhs));
                    }
                    _ => {}
                }
            }
        }
        // Seed `elab.ptc` from HIR `requires` predicates on both the enclosing impl/trait/deriver
        // and the function itself (e.g. `requires Type.predicates.is_tuple(Tup)` -> `HasKind(Tup, Tuple)`).
        let parent_constraints: &[crate::hir_repr::OwnedClauseConstraint] = parent_item
            .map(|pi| match &pi.kind {
                OwnedItemKind::Impl(imp) => imp.clause_constraints.as_slice(),
                OwnedItemKind::Trait(tr) => tr.clause_constraints.as_slice(),
                OwnedItemKind::Deriver {
                    clause_constraints, ..
                } => clause_constraints.as_slice(),
                _ => &[],
            })
            .unwrap_or(&[]);
        for cc in parent_constraints
            .iter()
            .chain(fn_sig.clause_constraints.iter())
        {
            if let crate::hir_repr::OwnedClauseConstraintKind::Requires(req_expr) = cc.kind {
                crate::exprs::apply_occurrence_refinement(self, &mut elab, &file, req_expr, true);
            }
        }
        // Seed enclosing trait / impl self capability into `elab.capabilities`.
        let enclosing_parent = elab.pt.fcu.decls.meta(decl).and_then(|m| m.parent.get());
        if let Some(pdecl) = enclosing_parent
            && let Some(pmeta) = elab.pt.fcu.decls.meta(pdecl)
        {
            let qphase = if matches!(phase, FunctionPhase::Comptime | FunctionPhase::NormalForm) {
                fcu_tyres::QueryPhase::Comptime
            } else {
                fcu_tyres::QueryPhase::Runtime
            };
            if pmeta.kind == fcu::DeclKind::Trait {
                let self_rigid = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Rigid {
                        decl: pdecl,
                        sort: fcu::Sort::Type,
                    },
                );
                let trait_arg_rigids: smallvec::SmallVec<[TermId; 4]> = rigid_terms
                    .iter()
                    .skip(self_offset)
                    .take(parent_clauses.len())
                    .copied()
                    .collect();
                elab.capabilities.push(fcu_tyres::TraitGoal::new(
                    TypeRef::from_closed(self_rigid),
                    pdecl,
                    trait_arg_rigids,
                    qphase,
                ));
            } else if pmeta.kind == fcu::DeclKind::CodeGenerator {
                let self_rigid = elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Rigid {
                        decl: pdecl,
                        sort: fcu::Sort::Type,
                    },
                );
                if let Some(pi) = parent_item
                    && let OwnedItemKind::Deriver { trait_ref, .. } = &pi.kind
                {
                    let mut scope = crate::sigs::TypeEvalScope::new();
                    scope.self_ty = Some(self_rigid);
                    for &(csym, cdid, term, dom) in &elab.clause_scope {
                        let cname = elab.pool().sym_str(csym).to_string();
                        let sort = elab.pool().sort(term);
                        scope.params.push((cname, cdid, term, dom, sort));
                    }
                    if let Ok(Some((iface, targs))) = crate::sigs::eval_trait_application(
                        self, elab.pt, &file, *trait_ref, &scope,
                    ) {
                        let ta4: smallvec::SmallVec<[TermId; 4]> = targs.into_iter().collect();
                        elab.capabilities.push(fcu_tyres::TraitGoal::new(
                            TypeRef::from_closed(self_rigid),
                            iface,
                            ta4,
                            qphase,
                        ));
                    }
                }
            } else if pmeta.kind == fcu::DeclKind::Impl
                && let Ok(ihdr) = elab.pt.ensure_impl_header(pdecl, self).copied()
            {
                let subj = if rigid_terms.is_empty() {
                    ihdr.subject
                } else {
                    semantic_pool::subst_term(
                        elab.pool(),
                        elab.tid(),
                        ihdr.subject,
                        0,
                        &rigid_terms,
                    )
                };
                let impl_clauses = fcu_tyres::decode_clauses(elab.pool(), ihdr.clauses);
                let mut impl_trait_args_for_assoc: smallvec::SmallVec<[TermId; 4]> =
                    smallvec::SmallVec::new();
                if ihdr.trait_decl != DeclId(u32::MAX) {
                    let impl_trait_args: smallvec::SmallVec<[TermId; 4]> = impl_clauses
                        .iter()
                        .filter_map(|ic| match ic {
                            fcu_tyres::ClauseItem::TraitArg(a) => {
                                if rigid_terms.is_empty() {
                                    Some(*a)
                                } else {
                                    Some(semantic_pool::subst_term(
                                        elab.pool(),
                                        elab.tid(),
                                        *a,
                                        0,
                                        &rigid_terms,
                                    ))
                                }
                            }
                            _ => None,
                        })
                        .collect();
                    impl_trait_args_for_assoc = impl_trait_args.clone();
                    let raw_targs: smallvec::SmallVec<[u32; 4]> =
                        impl_trait_args.iter().map(|t| t.0).collect();
                    let args_slice = if raw_targs.is_empty() {
                        fcu::ExtraSlice::EMPTY
                    } else {
                        elab.pool().alloc_extra(elab.tid(), &raw_targs)
                    };
                    elab.ptc.assume_trait(subj, ihdr.trait_decl, args_slice);
                    elab.capabilities.push(fcu_tyres::TraitGoal::new(
                        TypeRef::from_closed(subj),
                        ihdr.trait_decl,
                        impl_trait_args,
                        qphase,
                    ));
                }
                // Seed `elab.ptc` with the enclosing impl's own associated type definitions
                // (`assoc Name: Type = Rhs` -> `Self.'Name == Rhs` and `Self.as(Trait).Name == Rhs`)
                // so methods inside parametric impls can prove equalities like
                // `Source.'Err == Target.as(TryFrom<Source>).Err` without symbolic wildcards.
                let impl_assoc_decls =
                    fcu_tyres::decode_decl_slice(elab.pool(), ihdr.assoc_recipes);
                let trait_members: smallvec::SmallVec<[DeclId; 8]> = if ihdr.trait_decl
                    != DeclId(u32::MAX)
                    && let Ok(thdr) = elab.pt.ensure_trait_header(ihdr.trait_decl, self)
                {
                    fcu_tyres::decode_decl_slice(elab.pool(), thdr.members)
                } else {
                    smallvec::SmallVec::new()
                };
                for ad in impl_assoc_decls {
                    let Some(ameta) = elab.pt.fcu.decls.meta(ad) else {
                        continue;
                    };
                    if ameta.kind != fcu::DeclKind::AssocType {
                        continue;
                    }
                    if let Ok(rec) = elab.pt.ensure_trait_assoc(ad, self).copied()
                        && let Some(eq_raw) = rec.equation_term.get()
                        && eq_raw != TermId::ANY_TYPE
                    {
                        let eq_rhs = if rigid_terms.is_empty() {
                            eq_raw
                        } else {
                            semantic_pool::subst_term(
                                elab.pool(),
                                elab.tid(),
                                eq_raw,
                                0,
                                &rigid_terms,
                            )
                        };
                        let name_sym_term = elab
                            .pool()
                            .intern_term(elab.tid(), &TermKey::ValSymbol(ameta.name));
                        let field_lhs = elab.pool().intern_term(
                            elab.tid(),
                            &TermKey::FieldType {
                                subject: subj,
                                field: name_sym_term,
                            },
                        );
                        elab.ptc.assume(fcu_ptc::Formula::type_eq(
                            TypeRef::from_closed(field_lhs),
                            TypeRef::from_closed(eq_rhs),
                        ));
                        if let Some(&tm_decl) = trait_members.iter().find(|&&md| {
                            elab.pt.fcu.decls.meta(md).is_some_and(|mm| {
                                mm.kind == fcu::DeclKind::AssocType && mm.name == ameta.name
                            })
                        }) {
                            let assoc_lhs = elab.pool().intern_term(
                                elab.tid(),
                                &TermKey::AssociatedType {
                                    subject: subj,
                                    interface: ihdr.trait_decl,
                                    member: tm_decl,
                                    args: &impl_trait_args_for_assoc,
                                },
                            );
                            elab.ptc.assume(fcu_ptc::Formula::type_eq(
                                TypeRef::from_closed(assoc_lhs),
                                TypeRef::from_closed(eq_rhs),
                            ));
                        }
                    }
                }
                for ic in impl_clauses {
                    match ic {
                        fcu_tyres::ClauseItem::TypeEq {
                            left: lhs,
                            right: rhs,
                        } => {
                            let l = if rigid_terms.is_empty() {
                                lhs
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    lhs,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            let r = if rigid_terms.is_empty() {
                                rhs
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    rhs,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            elab.ptc.assume(fcu_ptc::Formula::type_eq(
                                TypeRef::from_closed(l),
                                TypeRef::from_closed(r),
                            ));
                        }
                        fcu_tyres::ClauseItem::TypeNeq {
                            left: lhs,
                            right: rhs,
                        } => {
                            let l = if rigid_terms.is_empty() {
                                lhs
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    lhs,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            let r = if rigid_terms.is_empty() {
                                rhs
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    rhs,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            elab.ptc.assume(fcu_ptc::Formula::type_neq(
                                TypeRef::from_closed(l),
                                TypeRef::from_closed(r),
                            ));
                        }
                        fcu_tyres::ClauseItem::TraitBound {
                            subject: cs,
                            trait_id: ct,
                            trait_args: ca,
                        } => {
                            let s = if rigid_terms.is_empty() {
                                cs
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    cs,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            let targs: smallvec::SmallVec<[TermId; 4]> = ca
                                .into_iter()
                                .map(|a| {
                                    if rigid_terms.is_empty() {
                                        a
                                    } else {
                                        semantic_pool::subst_term(
                                            elab.pool(),
                                            elab.tid(),
                                            a,
                                            0,
                                            &rigid_terms,
                                        )
                                    }
                                })
                                .collect();
                            let raw_targs: smallvec::SmallVec<[u32; 4]> =
                                targs.iter().map(|t| t.0).collect();
                            let args_slice = if raw_targs.is_empty() {
                                fcu::ExtraSlice::EMPTY
                            } else {
                                elab.pool().alloc_extra(elab.tid(), &raw_targs)
                            };
                            elab.ptc.assume_trait(s, ct, args_slice);
                            elab.capabilities.push(fcu_tyres::TraitGoal::new(
                                TypeRef::from_closed(s),
                                ct,
                                targs,
                                qphase,
                            ));
                        }
                        fcu_tyres::ClauseItem::NotTraitBound {
                            subject: cs,
                            trait_id: ct,
                            trait_args: ca,
                        } => {
                            let s = if rigid_terms.is_empty() {
                                cs
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    cs,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            let raw_targs: smallvec::SmallVec<[u32; 4]> = ca
                                .into_iter()
                                .map(|a| {
                                    if rigid_terms.is_empty() {
                                        a.0
                                    } else {
                                        semantic_pool::subst_term(
                                            elab.pool(),
                                            elab.tid(),
                                            a,
                                            0,
                                            &rigid_terms,
                                        )
                                        .0
                                    }
                                })
                                .collect();
                            let args_slice = if raw_targs.is_empty() {
                                fcu::ExtraSlice::EMPTY
                            } else {
                                elab.pool().alloc_extra(elab.tid(), &raw_targs)
                            };
                            elab.ptc.assume(fcu_ptc::Formula::Not(Box::new(
                                fcu_ptc::Formula::has_trait(s, ct, args_slice),
                            )));
                        }
                        fcu_tyres::ClauseItem::TypePred {
                            pred,
                            subject,
                            expected,
                        } => {
                            let s = if rigid_terms.is_empty() {
                                subject
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    subject,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            let pname = elab.pool().sym_str(pred);
                            if let Some(kind) =
                                crate::ptc_bridge::predicate_name_to_type_kind(pname)
                            {
                                let base = fcu_ptc::Formula::has_kind(s, kind);
                                elab.ptc.assume(if expected {
                                    base
                                } else {
                                    fcu_ptc::Formula::Not(Box::new(base))
                                });
                            } else if pname == "is_not_sized" {
                                let base = fcu_ptc::Formula::not_sized(s);
                                elab.ptc.assume(if expected {
                                    base
                                } else {
                                    fcu_ptc::Formula::Not(Box::new(base))
                                });
                            }
                        }
                        fcu_tyres::ClauseItem::ComptimePred { expr, expected } => {
                            let e = if rigid_terms.is_empty() {
                                expr
                            } else {
                                semantic_pool::subst_term(
                                    elab.pool(),
                                    elab.tid(),
                                    expr,
                                    0,
                                    &rigid_terms,
                                )
                            };
                            let rhs = if expected {
                                TermId::VAL_TRUE
                            } else {
                                TermId::VAL_FALSE
                            };
                            elab.ptc.assume(fcu_ptc::Formula::term_eq(e, rhs));
                        }
                        _ => {}
                    }
                }
            }
        }

        self.elaborate_fn_contracts(
            &mut elab,
            &file,
            fn_sig,
            TypeRef::from_closed(inst_ret_ty),
            body_id,
            true,
        )?;

        let root_expr = if body_id.is_none() {
            ExprId::NONE
        } else {
            elaborate_body_in_unit(self, &mut elab, &file, body_id)?
        };
        if let Some(first_diag) = elab.had_body_error {
            elab.flush_warnings();
            return Err(ElabError::Failed(first_diag));
        }
        let _ = elab.drive_comptime_continuations(self);
        elab.validate_and_emit_freeze_boundary()?;
        elab.flush_warnings();
        let body_ir = elab.body.finish(root_expr);
        crate::comptime_purity::check(self, elab.pt, file.file_id, &body_ir, fn_sig)?;
        self.check_spec_and_contract_purity(elab.pt, file.file_id, &body_ir, fn_sig)?;
        let _synth_commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.pt.tid);
        if let Some(requirement) = file.context_requirement(item.owner_raw) {
            let _ = requirement.set(body_ir.ops.iter().enumerate().any(|(i, op)| {
                if *op != body_ir::RawOp::INTRINSIC {
                    return false;
                }
                let body_ir::ExprView::Intrinsic { variant, .. } =
                    body_ir.expr_view(ExprId(i as u32))
                else {
                    return false;
                };
                elab.pt
                    .fcu
                    .pool
                    .try_sym_str(fcu::SymId(variant))
                    .is_some_and(fcu_iir::unit::intrinsic_requires_exec_ctx)
            }));
        }
        // Ghost requirements live in typed predicate nodes, outside the
        // executable precondition list. Even a bodyless interface can
        // require several independent regions of one parameter pair.
        if body_id.is_none()
            && !body_ir.header.flags.contains(BodyFlags::HAS_SPEC_OPS)
            && body_ir.contracts.preconditions.is_empty()
            && body_ir.contracts.postconditions.is_empty()
            && body_ir.contracts.decreases.is_empty()
            && body_ir.contracts.outcomes.is_none()
            && body_ir.contracts.result_reachability.is_empty()
        {
            return Ok(BodyIrHandle::NONE.0);
        }
        let body_ir = Arc::new(body_ir);
        let handle = elab.pt.fcu.body_store.insert(body_ir);
        elab.pt.fcu.decls.bodies.set(decl.0, handle);
        Ok(handle.0)
    }

    /// Parse, lower, and elaborate a comptime-synthesized method body (`meta.ImplBuilder.publish`).
    fn elaborate_synth_method_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        unit: AnalUnit,
        meta: Option<&fcu::DeclMeta>,
        sm: &fcu::SynthMethodData,
    ) -> ElabResult<u32> {
        let wrapped_src = format!("fn __synth_body() {{\n{}\n}}\n", sm.body_source);
        let source_map = std::sync::Arc::new(rustc_span::SourceMap::new(
            rustc_span::source_map::FilePathMapping::empty(),
        ));
        let sf = source_map.new_source_file(
            rustc_span::FileName::Custom(format!("<synth_method_{}>", decl.0)),
            wrapped_src.clone(),
        );
        let diag = diagnostic::DiagnosticContext::new_silent(&source_map);
        let (tokens, symbols, lex_errors) =
            lex::lex(sf.src.as_deref().unwrap_or(&wrapped_src), sf.start_pos);
        if !lex_errors.is_empty() {
            let d = pt.fcu.diags.emit(
                unit,
                sm.scope_file,
                fcu::SourceSpan::DUMMY,
                Severity::Error,
                Some(2510),
                format!("failed to lex synthesized method body: {lex_errors:?}"),
            );
            return Err(ElabError::Failed(d));
        }
        let mut parser = parse::parser::Parser::new(&source_map, tokens, symbols, sf.start_pos);
        if !parser.parse(&diag) || diag.has_errors() {
            let d = pt.fcu.diags.emit(
                unit,
                sm.scope_file,
                fcu::SourceSpan::DUMMY,
                Severity::Error,
                Some(2510),
                "failed to parse synthesized method body",
            );
            return Err(ElabError::Failed(d));
        }
        let parsed_ast = parser.finalize();
        let mut vfs = vfs::Vfs::new("__synth", std::path::PathBuf::from("."));
        let fid = vfs.add_file(std::path::PathBuf::from("__synth_method.fl"), sf);
        vfs.selected_root = Some(fid);
        vfs.set_ast(fid, parsed_ast);
        let mut vfs_refs = vec![(0u32, &mut vfs)];
        let resolved = match resolve::build_package_set_with_preludes(
            &source_map,
            &diag,
            &mut vfs_refs,
            &[],
            None,
            &[],
        ) {
            Ok(r) => r,
            Err(e) => {
                let d = pt.fcu.diags.emit(
                    unit,
                    sm.scope_file,
                    fcu::SourceSpan::DUMMY,
                    Severity::Error,
                    Some(2510),
                    format!("failed to resolve synthesized method body: {e:?}"),
                );
                return Err(ElabError::Failed(d));
            }
        };
        let Some(&file_scope) = resolved.tree.file_scopes.get(&fid) else {
            return Ok(BodyIrHandle::NONE.0);
        };
        let Some(ast_ref) = vfs.get_ast(fid) else {
            return Ok(BodyIrHandle::NONE.0);
        };
        let sm_ref = &source_map;
        let diag_ref = &diag;
        let tree_ref = &resolved.tree;
        let hir_box = hir::HirPackageBox::new(|arena| {
            let mut hir_pkg = hir::Package::new();
            let mut resolver = resolve::Resolver::new(tree_ref);
            ast_lowering::lower_to_hir(
                ast_ref,
                fid,
                arena,
                sm_ref,
                diag_ref,
                &mut hir_pkg,
                &mut resolver,
                file_scope,
            );
            hir_pkg
        });
        let pkg_hir = hir_box.package();
        let ordered_owners: Vec<(hir::OwnerId, DeclId, Option<DeclId>)> =
            pkg_hir.owners().map(|(ow, _)| (ow, decl, None)).collect();
        let empty_defs = FxHashMap::default();
        let owned_file = std::sync::Arc::new(crate::hir_repr::FileHirLowerer::lower(
            sm.scope_file,
            sm.scope_pkg,
            sm.scope_module,
            format!("<synth_method_{}>", decl.0),
            pkg_hir,
            &ordered_owners,
            &empty_defs,
        ));
        let Some(body_id) = owned_file.items.iter().find_map(|it| match &it.kind {
            OwnedItemKind::Fn(_, b) => Some(*b),
            _ => None,
        }) else {
            return Ok(BodyIrHandle::NONE.0);
        };

        let is_unsafe = meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_UNSAFE));
        let is_inline = meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_INLINE));
        let is_comptime = meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_COMPTIME));
        let safety = if is_unsafe {
            SafetyLevel::Unsafe
        } else {
            SafetyLevel::Safe
        };
        let inf_bump = semantic_pool::BumpArena::new();
        let mut elab = UnitElab::new(
            pt,
            &inf_bump,
            unit,
            decl,
            sm.scope_pkg,
            sm.scope_file,
            sm.scope_module,
            if is_comptime {
                FunctionPhase::Comptime
            } else {
                FunctionPhase::Runtime
            },
            safety,
            if meta.is_some_and(|m| m.boundary == fcu::ContractBoundary::Public) {
                ContractBoundary::Public
            } else {
                ContractBoundary::Private
            },
            UnitElab::to_range(fcu::SourceSpan::DUMMY),
        );
        if is_inline {
            elab.body.header.flags |= BodyFlags::INLINE | BodyFlags::TRANSPARENT_BODY;
        }
        elab.expected_return_ty = Some(TypeRef::from_closed(sm.return_type));
        let self_cap_sym = elab.intern_sym("Self");
        elab.clause_scope
            .push((self_cap_sym, None, sm.target_ty, TermId::TYPE));
        for &(pname, pterm) in &[
            ("bool", TermId::BOOL),
            ("char", TermId::CHAR),
            ("str", TermId::STR),
            ("void", TermId::VOID),
            ("u8", TermId::U8),
            ("u16", TermId::U16),
            ("u32", TermId::U32),
            ("u64", TermId::U64),
            ("u128", TermId::U128),
            ("usize", TermId::USIZE),
            ("i8", TermId::I8),
            ("i16", TermId::I16),
            ("i32", TermId::I32),
            ("i64", TermId::I64),
            ("i128", TermId::I128),
            ("isize", TermId::ISIZE),
            ("f32", TermId::F32),
            ("f64", TermId::F64),
            ("Type", TermId::TYPE),
            ("Symbol", TermId::SYMBOL),
            ("Integer", TermId::INTEGER),
        ] {
            let psym = elab.intern_sym(pname);
            elab.clause_scope.push((psym, None, pterm, TermId::TYPE));
        }
        for &(bsym, bty) in &sm.type_bindings {
            elab.clause_scope.push((bsym, None, bty, TermId::TYPE));
        }
        for &(psym, pty) in &sm.params {
            let _ = elab.alloc_param(
                TypeRef::from_closed(pty),
                is_comptime,
                crate::locals::NO_HIR_LOCAL,
                OptSymId::some(psym),
            );
        }

        let root_expr = elaborate_body_in_unit(self, &mut elab, &owned_file, body_id)?;
        if let Some(first_diag) = elab.had_body_error {
            elab.flush_warnings();
            return Err(ElabError::Failed(first_diag));
        }
        let _ = elab.drive_comptime_continuations(self);
        elab.validate_and_emit_freeze_boundary()?;
        elab.flush_warnings();
        let _synth_commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.pt.tid);

        let body_ir = Arc::new(elab.body.finish(root_expr));
        let handle = elab.pt.fcu.body_store.insert(body_ir);
        elab.pt.fcu.decls.bodies.set(decl.0, handle);
        Ok(handle.0)
    }

    /// Parse, lower, and elaborate an inline expression string (used for `ParamSpec.default_source`
    /// on comptime-synthesized methods).
    pub(crate) fn elaborate_synth_default_expr(
        &self,
        elab: &mut UnitElab<'_, '_, '_>,
        default_source: &str,
        scope_file: fcu::FileId,
        scope_pkg: fcu::PackageId,
        scope_module: fcu::ModuleId,
        expected: Option<TypeRef>,
    ) -> ElabResult<(body_ir::ExprId, TypeRef)> {
        let wrapped_src = format!("fn __synth_default() {{\n{default_source}\n}}\n");
        let source_map = std::sync::Arc::new(rustc_span::SourceMap::new(
            rustc_span::source_map::FilePathMapping::empty(),
        ));
        let sf = source_map.new_source_file(
            rustc_span::FileName::Custom("<synth_default>".to_string()),
            wrapped_src.clone(),
        );
        let diag = diagnostic::DiagnosticContext::new_silent(&source_map);
        let (tokens, symbols, lex_errors) =
            lex::lex(sf.src.as_deref().unwrap_or(&wrapped_src), sf.start_pos);
        if !lex_errors.is_empty() {
            let d = elab.emit_error(
                fcu::SourceSpan::DUMMY,
                Some(2510),
                format!("failed to lex synthesized parameter default: {lex_errors:?}"),
            );
            return Err(ElabError::Failed(d));
        }
        let mut parser = parse::parser::Parser::new(&source_map, tokens, symbols, sf.start_pos);
        if !parser.parse(&diag) || diag.has_errors() {
            let d = elab.emit_error(
                fcu::SourceSpan::DUMMY,
                Some(2510),
                "failed to parse synthesized parameter default",
            );
            return Err(ElabError::Failed(d));
        }
        let parsed_ast = parser.finalize();
        let mut vfs = vfs::Vfs::new("__synth_def", std::path::PathBuf::from("."));
        let fid = vfs.add_file(std::path::PathBuf::from("__synth_default.fl"), sf);
        vfs.selected_root = Some(fid);
        vfs.set_ast(fid, parsed_ast);
        let mut vfs_refs = vec![(0u32, &mut vfs)];
        let resolved = resolve::build_package_set_with_preludes(
            &source_map,
            &diag,
            &mut vfs_refs,
            &[],
            None,
            &[],
        )
        .map_err(|e| {
            let d = elab.emit_error(
                fcu::SourceSpan::DUMMY,
                Some(2510),
                format!("failed to resolve synthesized parameter default: {e:?}"),
            );
            ElabError::Failed(d)
        })?;
        let Some(&file_scope) = resolved.tree.file_scopes.get(&fid) else {
            return Err(ElabError::TransitiveFail);
        };
        let Some(ast_ref) = vfs.get_ast(fid) else {
            return Err(ElabError::TransitiveFail);
        };
        let sm_ref = &source_map;
        let diag_ref = &diag;
        let tree_ref = &resolved.tree;
        let hir_box = hir::HirPackageBox::new(|arena| {
            let mut hir_pkg = hir::Package::new();
            let mut resolver = resolve::Resolver::new(tree_ref);
            ast_lowering::lower_to_hir(
                ast_ref,
                fid,
                arena,
                sm_ref,
                diag_ref,
                &mut hir_pkg,
                &mut resolver,
                file_scope,
            );
            hir_pkg
        });
        let pkg_hir = hir_box.package();
        let ordered_owners: Vec<(hir::OwnerId, DeclId, Option<DeclId>)> = pkg_hir
            .owners()
            .map(|(ow, _)| (ow, DeclId(0), None))
            .collect();
        let empty_defs = FxHashMap::default();
        let owned_file = std::sync::Arc::new(crate::hir_repr::FileHirLowerer::lower(
            scope_file,
            scope_pkg,
            scope_module,
            "<synth_default>".to_string(),
            pkg_hir,
            &ordered_owners,
            &empty_defs,
        ));
        let Some(body_id) = owned_file.items.iter().find_map(|it| match &it.kind {
            OwnedItemKind::Fn(_, b) => Some(*b),
            _ => None,
        }) else {
            return Err(ElabError::TransitiveFail);
        };
        let mut root_expr = owned_file.body(body_id).value;
        if let crate::hir_repr::OwnedExprKind::Block(blk) = &owned_file.expr(root_expr).kind
            && blk.stmts.is_empty()
            && let Some(tail) = blk.expr
        {
            root_expr = tail;
        }
        crate::exprs::elaborate_expr(self, elab, &owned_file, root_expr, expected)
    }

    #[allow(clippy::too_many_arguments)]
    fn elaborate_case_arm_fn_declaration_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        unit: AnalUnit,
        file: &Arc<OwnedFileHir>,
        item: &crate::hir_repr::OwnedItem,
        fn_sig: &crate::hir_repr::OwnedFnSig,
        meta: Option<&fcu::DeclMeta>,
        sig_data: fcu::DeclSigData,
    ) -> ElabResult<u32> {
        let case_arms: Vec<_> = file
            .items
            .iter()
            .filter(|other| case_arm_of(pt.fcu, item, other))
            .filter_map(|other| match &other.kind {
                OwnedItemKind::Fn(sig, body) => Some((sig, *body, other.span)),
                _ => None,
            })
            .collect();
        if case_arms.is_empty() {
            return Err(crate::sigs::sig_error(
                pt.fcu,
                unit,
                file.file_id,
                item.span,
                "pattern function has no matching case definitions",
            ));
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

        let (param_tys, ret_ty) = unpack_fn_sig_types(&pt.fcu.pool, sig_data.sig);
        let decl_module = meta.map_or(file.module, |m| m.module);
        let inf_bump = semantic_pool::BumpArena::new();
        let mut elab = UnitElab::new(
            pt,
            &inf_bump,
            unit,
            decl,
            file.pkg,
            file.file_id,
            decl_module,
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

        let mut param_locals = Vec::with_capacity(fn_sig.params.len());
        let mut param_refs = Vec::with_capacity(fn_sig.params.len());
        for (idx, fp) in fn_sig.params.iter().enumerate() {
            let pty = param_tys.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
            let sym = elab.intern_sym(&fp.name);
            let loc = elab.alloc_param(
                TypeRef::from_closed(pty),
                false,
                fp.local_id,
                OptSymId::some(sym),
            );
            param_locals.push((loc, TypeRef::from_closed(pty)));
        }

        let ret_tr = TypeRef::from_closed(ret_ty);
        elab.expected_return_ty = Some(ret_tr);
        let range = UnitElab::to_range(item.span);

        let (scrut_e, scrut_ty) = if param_locals.len() == 1 {
            let (loc, ty) = param_locals[0];
            (elab.body.emit_local(loc, ty, range), ty)
        } else {
            let mut tup_elem_tys = smallvec::SmallVec::<[TermId; 4]>::new();
            for &(loc, ty) in &param_locals {
                param_refs.push(elab.body.emit_local(loc, ty, range));
                tup_elem_tys.push(ty.core);
            }
            let tup_core = elab
                .pool()
                .intern_term(elab.tid(), &TermKey::Tuple(&tup_elem_tys));
            let tup_ty = TypeRef::from_closed(tup_core);
            (elab.body.emit_tuple(&param_refs, tup_ty, range), tup_ty)
        };

        let mut match_arms = Vec::with_capacity(case_arms.len());
        let mut pa_arms = Vec::with_capacity(case_arms.len());
        let mut arm_spans = Vec::with_capacity(case_arms.len());
        let mut all_structural_exact = true;
        let mut view_collector = crate::patterns::MatchViewCollector::default();
        for (arm_idx, (arm_sig, arm_body, arm_span)) in case_arms.into_iter().enumerate() {
            arm_spans.push(arm_span);
            let arm_range = UnitElab::to_range(arm_span);
            elab.locals.push_scope();
            let saved_collector = elab.match_view_collector.replace(view_collector);
            let arm_pat_res: ElabResult<(body_ir::PatId, pattern_automata::Pattern, bool)> =
                if param_locals.len() == 1 {
                    let (_, pty) = param_locals[0];
                    match arm_sig.params[0].ty.kind {
                        crate::hir_repr::OwnedTyParamKind::Case(pat_id) => {
                            crate::patterns::elaborate_pattern(
                                self, &mut elab, file, pat_id, pty, false,
                            )
                            .map(|el| (el.pat_id, el.pa_pat, el.structural_exact))
                        }
                        _ => {
                            let sym = elab.intern_sym(&arm_sig.params[0].name);
                            let loc = elab.alloc_local(
                                pty,
                                crate::locals::LocalSlotFlags::IMMUTABLE,
                                arm_sig.params[0].local_id,
                                OptSymId::some(sym),
                            );
                            let w = elab.body.pat_wild(arm_range);
                            let pa_p = if !arm_sig.params[0].name.is_empty()
                                && arm_sig.params[0].name != "_"
                            {
                                pattern_automata::Pattern::bind_as(
                                    arm_sig.params[0].name.clone(),
                                    pattern_automata::Pattern::Wild,
                                )
                            } else {
                                pattern_automata::Pattern::Wild
                            };
                            Ok((elab.body.pat_binding(loc, w, arm_range), pa_p, true))
                        }
                    }
                } else {
                    let mut sub_pats = smallvec::SmallVec::<[body_ir::PatId; 4]>::new();
                    let mut sub_pa = Vec::with_capacity(param_locals.len());
                    let mut tuple_exact = true;
                    let mut err_out = None;
                    for (pi, arm_p) in arm_sig.params.iter().enumerate() {
                        let (_, pty) = param_locals[pi];
                        match arm_p.ty.kind {
                            crate::hir_repr::OwnedTyParamKind::Case(pat_id) => {
                                if let Some(c) = elab.match_view_collector.as_mut() {
                                    c.cur_steps
                                        .push(pattern_automata::PlaceStep::TupleField(pi));
                                }
                                let r = crate::patterns::elaborate_pattern(
                                    self, &mut elab, file, pat_id, pty, false,
                                );
                                if let Some(c) = elab.match_view_collector.as_mut() {
                                    c.cur_steps.pop();
                                }
                                match r {
                                    Ok(el) => {
                                        tuple_exact &= el.structural_exact;
                                        sub_pats.push(el.pat_id);
                                        sub_pa.push(el.pa_pat);
                                    }
                                    Err(e) => {
                                        err_out = Some(e);
                                        break;
                                    }
                                }
                            }
                            _ => {
                                let sym = elab.intern_sym(&arm_p.name);
                                let loc = elab.alloc_local(
                                    pty,
                                    crate::locals::LocalSlotFlags::IMMUTABLE,
                                    arm_p.local_id,
                                    OptSymId::some(sym),
                                );
                                let w = elab.body.pat_wild(arm_range);
                                sub_pats.push(elab.body.pat_binding(loc, w, arm_range));
                                let pa_p = if !arm_p.name.is_empty() && arm_p.name != "_" {
                                    pattern_automata::Pattern::bind_as(
                                        arm_p.name.clone(),
                                        pattern_automata::Pattern::Wild,
                                    )
                                } else {
                                    pattern_automata::Pattern::Wild
                                };
                                sub_pa.push(pa_p);
                            }
                        }
                    }
                    if let Some(e) = err_out {
                        Err(e)
                    } else {
                        Ok((
                            elab.body.pat_tuple(&sub_pats, arm_range),
                            pattern_automata::Pattern::Tuple(sub_pa),
                            tuple_exact,
                        ))
                    }
                };
            view_collector = elab.match_view_collector.take().unwrap_or_default();
            elab.match_view_collector = saved_collector;
            let (arm_pat, pa_pat, arm_exact) = arm_pat_res?;
            all_structural_exact &= arm_exact;
            let arm_val_expr = file.body(arm_body).value;
            let (body_e, body_ty) =
                elaborate_expr(self, &mut elab, file, arm_val_expr, Some(ret_tr))?;
            let (body_e, _) = crate::exprs::coerce_to_expected_wrapper(
                &mut elab,
                body_e,
                body_ty,
                Some(ret_tr),
                arm_range,
            );
            elab.locals.pop_scope();
            match_arms.push(body_ir::MatchArmRef {
                pattern: arm_pat,
                guard: body_ir::ExprId::NONE,
                body: body_e,
            });
            let pa_bindings = match pa_pat.validate_binders() {
                Ok(b) => b,
                Err(_) => {
                    all_structural_exact = false;
                    Default::default()
                }
            };
            pa_arms.push(pattern_automata::MatchArm {
                arm_index: arm_idx,
                pattern: pa_pat,
                has_guard: false,
                bindings: pa_bindings,
            });
        }

        let match_plan = crate::patterns::compile_case_fn_match_plan(
            self,
            &mut elab,
            scrut_ty,
            pa_arms,
            &arm_spans,
            item.span,
            all_structural_exact,
            Some(view_collector),
        );
        let root_expr = elab
            .body
            .emit_match(scrut_e, match_plan, &match_arms, ret_tr, range);
        if let Some(first_diag) = elab.had_body_error {
            elab.flush_warnings();
            return Err(ElabError::Failed(first_diag));
        }
        let _ = elab.drive_comptime_continuations(self);
        elab.validate_and_emit_freeze_boundary()?;
        elab.flush_warnings();
        let body_ir = Arc::new(elab.body.finish(root_expr));
        crate::comptime_purity::check(self, elab.pt, file.file_id, &body_ir, fn_sig)?;
        let _synth_commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.pt.tid);
        let handle = elab.pt.fcu.body_store.insert(body_ir);
        Ok(handle.0)
    }

    fn elaborate_test_template_instance_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        unit: AnalUnit,
        inst_file: &Arc<OwnedFileHir>,
        template_expr: crate::hir_repr::OwnedExprId,
        ports: &[(String, u32)],
        inst_body_id: crate::hir_repr::OwnedBodyId,
        span: fcu::SourceSpan,
    ) -> ElabResult<u32> {
        let (head_expr, explicit_args): (
            crate::hir_repr::OwnedExprId,
            &[crate::hir_repr::OwnedArg],
        ) = match &inst_file.expr(template_expr).kind {
            crate::hir_repr::OwnedExprKind::NFApplication(callee, args)
            | crate::hir_repr::OwnedExprKind::Application(callee, args)
            | crate::hir_repr::OwnedExprKind::ExtendedApplication(callee, args) => {
                (*callee, args.as_slice())
            }
            _ => (template_expr, &[]),
        };
        let Some(tpl_decl) = crate::sigs::resolve_expr_to_decl(pt, inst_file, head_expr) else {
            let diag = pt.fcu.diags.emit(
                unit,
                inst_file.file_id,
                span,
                fcu::Severity::Error,
                Some(2201),
                "cannot resolve test template declaration".to_string(),
            );
            return Err(ElabError::Failed(diag));
        };
        let Some((tpl_file, tpl_item)) = self.load_decl_hir(pt.fcu, tpl_decl) else {
            return Ok(BodyIrHandle::NONE.0);
        };
        let (tpl_sig, tpl_body_id) = match &tpl_item.kind {
            OwnedItemKind::Fn(s, b) => (s, *b),
            _ => return Ok(BodyIrHandle::NONE.0),
        };

        let tpl_module = pt
            .fcu
            .decls
            .meta(tpl_decl)
            .map_or(tpl_file.module, |m| m.module);
        let inf_bump = semantic_pool::BumpArena::new();
        let mut elab = UnitElab::new(
            pt,
            &inf_bump,
            unit,
            decl,
            tpl_file.pkg,
            tpl_file.file_id,
            tpl_module,
            FunctionPhase::Runtime,
            SafetyLevel::Safe,
            ContractBoundary::Private,
            UnitElab::to_range(span),
        );
        elab.expected_return_ty = Some(TypeRef::from_closed(TermId::VOID));

        // Bind template clause parameters (explicit args from `use tpl<...>` or defaults from `tpl`).
        let mut body_param_name = String::from("body");
        let mut preamble_stmts = Vec::<body_ir::ExprId>::new();
        let mut pos_cursor = 0usize;
        let range = UnitElab::to_range(span);
        for cp in &tpl_sig.clause_params {
            let (cp_ty_opt, cp_default, cp_is_optional) = match cp.kind {
                crate::hir_repr::OwnedClauseParamKind::Type => (None, None, false),
                crate::hir_repr::OwnedClauseParamKind::Positional(t) => (Some(t), None, false),
                crate::hir_repr::OwnedClauseParamKind::Optional(t, d) => (Some(t), Some(d), true),
                crate::hir_repr::OwnedClauseParamKind::Variadic(t) => (Some(t), None, false),
                crate::hir_repr::OwnedClauseParamKind::TraitBound(_) => (None, None, false),
            };
            let is_body_port = cp_ty_opt.is_some_and(|t| {
                matches!(
                    tpl_file.expr(t).kind,
                    crate::hir_repr::OwnedExprKind::ContextualExprType(..)
                        | crate::hir_repr::OwnedExprKind::UnsafeContextualExprType(..)
                )
            }) || cp.name == "body";
            if is_body_port {
                body_param_name = cp.name.clone();
                continue;
            }
            let sym = elab.intern_sym(&cp.name);
            let mut eval_scope = crate::sigs::TypeEvalScope::new();
            for &(csym, cdid, cterm, cdom) in &elab.clause_scope {
                let cname = elab.pool().sym_str(csym).to_string();
                let sort = elab.pool().sort(cterm);
                eval_scope.params.push((cname, cdid, cterm, cdom, sort));
            }
            let dom_ty = match cp_ty_opt {
                Some(t) => crate::sigs::eval_type_expr(self, elab.pt, &tpl_file, t, &eval_scope)
                    .unwrap_or(TermId::ANY_TYPE),
                None => TermId::TYPE,
            };

            let supplied_expr: Option<(&OwnedFileHir, crate::hir_repr::OwnedExprId)> =
                if let Some(arg_e) = explicit_args.iter().find_map(|a| match a {
                    crate::hir_repr::OwnedArg::Named(n, e) if n == &cp.name => Some(*e),
                    _ => None,
                }) {
                    Some((inst_file.as_ref(), arg_e))
                } else if !cp_is_optional {
                    let pos = explicit_args
                        .iter()
                        .filter_map(|a| match a {
                            crate::hir_repr::OwnedArg::Positional(e) => Some(*e),
                            _ => None,
                        })
                        .nth(pos_cursor);
                    if let Some(arg_e) = pos {
                        pos_cursor += 1;
                        Some((inst_file.as_ref(), arg_e))
                    } else {
                        cp_default.map(|d| (tpl_file.as_ref(), d))
                    }
                } else {
                    cp_default.map(|d| (tpl_file.as_ref(), d))
                };

            if dom_ty == TermId::TYPE {
                let val_ty = if let Some((src_file, arg_e)) = supplied_expr {
                    crate::sigs::eval_type_expr(self, elab.pt, src_file, arg_e, &eval_scope)
                        .unwrap_or(TermId::ANY_TYPE)
                } else {
                    TermId::ANY_TYPE
                };
                elab.clause_scope
                    .push((sym, cp.def_id, val_ty, TermId::TYPE));
            } else if let Some((src_file, arg_e)) = supplied_expr {
                let prev_f = (elab.file, elab.pkg, elab.module);
                elab.file = src_file.file_id;
                elab.pkg = src_file.pkg;
                elab.module = src_file.module;
                let exp = if dom_ty != TermId::ANY_TYPE {
                    Some(TypeRef::from_closed(dom_ty))
                } else {
                    None
                };
                let (init_e, init_ty) =
                    crate::exprs::elaborate_expr(self, &mut elab, src_file, arg_e, exp)?;
                elab.file = prev_f.0;
                elab.pkg = prev_f.1;
                elab.module = prev_f.2;
                let loc = elab.alloc_local(
                    init_ty,
                    crate::locals::LocalSlotFlags::IMMUTABLE
                        | crate::locals::LocalSlotFlags::ENV_PARAM,
                    cp.local_id,
                    OptSymId::some(sym),
                );
                let let_e =
                    elab.body
                        .emit_let(loc, init_e, TypeRef::from_closed(TermId::VOID), range);
                preamble_stmts.push(let_e);
            }
        }

        elab.active_template_body = Some(crate::unit_elab::ActiveTemplateBody {
            param_name: body_param_name,
            inst_file: Arc::clone(inst_file),
            inst_body: inst_body_id,
            ports: ports.to_vec(),
        });

        let tpl_root = elaborate_body_in_unit(self, &mut elab, &tpl_file, tpl_body_id)?;
        let root_expr = if preamble_stmts.is_empty() {
            tpl_root
        } else {
            elab.body.emit_block(
                &preamble_stmts,
                tpl_root,
                TypeRef::from_closed(TermId::VOID),
                range,
            )
        };
        if let Some(first_diag) = elab.had_body_error {
            elab.flush_warnings();
            return Err(ElabError::Failed(first_diag));
        }
        let _ = elab.drive_comptime_continuations(self);
        elab.validate_and_emit_freeze_boundary()?;
        elab.flush_warnings();
        let _synth_commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.pt.tid);

        let body_ir = Arc::new(elab.body.finish(root_expr));
        let handle = elab.pt.fcu.body_store.insert(body_ir);
        elab.pt.fcu.decls.bodies.set(decl.0, handle);
        Ok(handle.0)
    }

    /// Elaborate a concrete monomorphic specialization of `decl` with concrete `type_args`
    /// (`[clause_args..., comptime_value_args...]`) and `is_default_allocator` env hint directly
    /// from `decl`'s `OwnedFileHir` (in-memory or demand-paged from `.flimg`) into a concrete
    /// `BodyIr` with zero `Rigid` parameters and full `inline if` / `inline when` / `inline for` /
    /// `comptime` evaluation!
    pub fn elaborate_specialized_fn_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        type_args: &[TermId],
        is_default_allocator: bool,
    ) -> ElabResult<Option<Arc<BodyIr>>> {
        let sig_data = *pt.ensure_decl_sig(decl, self)?;
        let meta = pt.fcu.decls.meta(decl).copied();

        let Some((file, item)) = self.load_decl_hir(pt.fcu, decl) else {
            return Ok(None);
        };
        let mut _spec_tmpl_file_holder: Option<Arc<OwnedFileHir>> = None;
        let (fn_sig, body_id): (&crate::hir_repr::OwnedFnSig, crate::hir_repr::OwnedBodyId) =
            match &item.kind {
                OwnedItemKind::Fn(s, b) | OwnedItemKind::Case(s, b) => (s, *b),
                OwnedItemKind::FunctionTemplateInstance { template, body, .. } => {
                    let head_expr = match &file.expr(*template).kind {
                        crate::hir_repr::OwnedExprKind::NFApplication(h, _) => *h,
                        _ => *template,
                    };
                    let Some(tmpl_decl) = crate::sigs::resolve_expr_to_decl(pt, &file, head_expr)
                    else {
                        return Ok(None);
                    };
                    let Some((tf, _)) = self.load_decl_hir(pt.fcu, tmpl_decl) else {
                        return Ok(None);
                    };
                    _spec_tmpl_file_holder = Some(tf);
                    let tf_ref = _spec_tmpl_file_holder.as_ref().unwrap();
                    let tidx = tf_ref.decl_to_item.get(&tmpl_decl).copied().unwrap_or(0) as usize;
                    let s = match &tf_ref.items[tidx].kind {
                        OwnedItemKind::Fn(s, _) | OwnedItemKind::FnDeclaration(s) => s,
                        _ => return Ok(None),
                    };
                    (s, *body)
                }
                OwnedItemKind::FnDeclaration(_) => return Ok(None),
                _ => return Ok(None),
            };
        if body_id.is_none() {
            return Ok(None);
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

        let decl_module = meta.map_or(file.module, |m| m.module);
        let unit = AnalUnit::fn_body(decl);
        let inf_bump = semantic_pool::BumpArena::new();
        let mut elab = UnitElab::new(
            pt,
            &inf_bump,
            unit,
            decl,
            file.pkg,
            file.file_id,
            decl_module,
            phase,
            safety,
            boundary,
            UnitElab::to_range(item.span),
        );

        // Re-elaboration can refine an open trait call to an implementation.
        // The concrete receiver may have *additional* members of the same name.
        let checked = elab.pt.fcu.decls.bodies.get(decl.0);
        if checked.is_live()
            && let Some(body) = elab.pt.fcu.body_store.get(checked)
        {
            for (i, &op) in body.ops.iter().enumerate() {
                if op != body_ir::RawOp::TRAIT_METHOD {
                    continue;
                }
                let span = body.spans[i];
                if let body_ir::ExprView::TraitMethod {
                    interface, member, ..
                } = body.expr_view(ExprId(i as u32))
                    && let Some(meta) = elab.pt.fcu.decls.meta(member)
                {
                    elab.trait_sources.insert((span, meta.name), interface);
                }
            }
        }

        if fn_sig.modifiers.is_spec {
            elab.modal.insert(crate::undo::UnitModalFlags::IN_SPEC);
        }
        if fn_sig.modifiers.is_pure {
            elab.body.header.flags |= BodyFlags::PURE;
        }
        if fn_sig.modifiers.is_inline {
            elab.body.header.flags |= BodyFlags::INLINE | BodyFlags::TRANSPARENT_BODY;
        }
        if meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_TRANSPARENT)) {
            elab.body.header.flags |= BodyFlags::TRANSPARENT_BODY;
        }
        if fn_sig.modifiers.is_test_template || fn_sig.modifiers.is_function_template {
            elab.modal
                .insert(crate::undo::UnitModalFlags::ALLOW_OPEN_DEFER);
        }

        let parent_decl_opt = meta.and_then(|m| m.parent.get());
        let parent_item = parent_decl_opt
            .and_then(|p| file.decl_to_item.get(&p))
            .map(|&pidx| &file.items[pidx as usize]);
        let parent_clauses = parent_item
            .map(|pi| pi.member_clause_params())
            .unwrap_or_default();

        let parent_is_deriver = parent_item
            .is_some_and(|pi| matches!(pi.kind, OwnedItemKind::Deriver { .. }))
            || parent_decl_opt
                .and_then(|p| elab.pt.fcu.decls.meta(p))
                .is_some_and(|pm| pm.kind == fcu::DeclKind::CodeGenerator);
        let parent_is_trait = parent_item
            .is_some_and(|pi| matches!(pi.kind, OwnedItemKind::Trait(_)))
            || parent_decl_opt
                .and_then(|p| elab.pt.fcu.decls.meta(p))
                .is_some_and(|pm| pm.kind == fcu::DeclKind::Trait);
        let self_offset = usize::from(parent_is_deriver);
        let (parent_open, parent_fixed) = if let Some(pdecl) = parent_decl_opt {
            crate::sigs::collect_effective_clauses_for_decl(
                elab.pt.fcu,
                pdecl,
                parent_clauses,
                &type_param_decls,
                self_offset,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let (fn_open, fn_fixed) = crate::sigs::collect_effective_clauses_for_decl(
            elab.pt.fcu,
            decl,
            &fn_sig.clause_params,
            &type_param_decls,
            self_offset + parent_open.len(),
        );
        let trait_has_prepended_self =
            parent_is_trait && type_args.len() > parent_open.len() + fn_open.len();
        let type_arg_offset = usize::from(parent_is_deriver || trait_has_prepended_self);
        let total_clauses = self_offset + parent_open.len() + fn_open.len();
        let mut concrete_clauses = Vec::with_capacity(total_clauses);
        // The call ABI has a carried prefix and a tail of unclaimed
        // direct quotes. Multiple physical parameters can deliver the
        // same canonical dependency. Keep the identity of the first
        // delivery separate from each parameter's position.
        struct EnvParam {
            hole_id: u32,
            origin: usize,
            binding: Option<(fcu::SymId, u32)>,
            carrier: TermId,
        }
        let mut own_env_clause_indices: Vec<u32> = Vec::new();
        // Generic inputs (including Self and comptime type arguments) can
        // carry dependencies independently of this function's own quotes.
        // Reserve their slots first so direct clauses cannot shadow them.
        let mut carried = Vec::new();
        for &arg in type_args {
            collect_carried_runtime_holes(elab.pt.fcu, elab.tid(), arg, &mut carried);
        }
        carried.sort_unstable_by_key(|&(hole, _)| hole);
        let carried_len = carried.len();
        let mut env_params: Vec<EnvParam> = carried
            .into_iter()
            .enumerate()
            .map(|(origin, (hole_id, carrier))| EnvParam {
                hole_id,
                origin,
                binding: None,
                carrier,
            })
            .collect();
        let mut trait_self_rigid_subst: Option<(DeclId, TermId)> = None;

        if parent_is_deriver || trait_has_prepended_self {
            let parent_decl = meta.and_then(|m| m.parent.get()).unwrap_or(decl);
            let self_term = type_args
                .first()
                .copied()
                .filter(|&t| t != TermId::ANY_TYPE)
                .unwrap_or_else(|| {
                    elab.pool().intern_term(
                        elab.tid(),
                        &TermKey::Rigid {
                            decl: parent_decl,
                            sort: fcu::Sort::Type,
                        },
                    )
                });
            let self_sym = elab.intern_sym("Self");
            elab.clause_scope
                .push((self_sym, None, self_term, TermId::TYPE));
            if parent_is_deriver {
                concrete_clauses.push(self_term);
                // Record the `(pkg, module)` of the matching `derive ... for Self;` site so
                // field/nominal visibility checks inside `derive fn` methods (`meta.structs.field_ptr`,
                // `construct_struct`, etc.) enforce access from the exact `derive` site rather than
                // the deriver strategy's defining package. Match `imp.subject` structurally against
                // `self_term` (not just `TypeHeadKey`) and select the unique highest-precision match
                // so e.g. `derive Sum for Wrapper<i64>` in `attacker_pkg` can never steal
                // `owner_pkg`'s `derive Sum for Wrapper<u32>` site.
                fn match_derive_subject(
                    pool: &semantic_pool::SemanticPool,
                    pat: TermId,
                    actual: TermId,
                    bound: &mut [Option<TermId>],
                    depth: u32,
                ) -> bool {
                    if depth > 24 {
                        return false;
                    }
                    if pat == actual {
                        return true;
                    }
                    match (pool.view(pat), pool.view(actual)) {
                        (
                            TermData::Bound {
                                depth: 0, index, ..
                            },
                            _,
                        ) => {
                            let idx = index as usize;
                            let Some(slot) = bound.get_mut(idx) else {
                                return false;
                            };
                            match *slot {
                                Some(prev) => prev == actual,
                                None => {
                                    *slot = Some(actual);
                                    true
                                }
                            }
                        }
                        (TermData::Pointer(p), TermData::Pointer(a))
                        | (TermData::Optional(p), TermData::Optional(a))
                        | (TermData::Lift(p), TermData::Lift(a)) => {
                            match_derive_subject(pool, p, a, bound, depth + 1)
                        }
                        (
                            TermData::Nominal { decl: pd, args: pa },
                            TermData::Nominal { decl: ad, args: aa },
                        ) => {
                            pd == ad
                                && pa.len() == aa.len()
                                && pa.iter().zip(aa.iter()).all(|(&p, &a)| {
                                    match_derive_subject(pool, p, a, bound, depth + 1)
                                })
                        }
                        (
                            TermData::NormalForm {
                                head: ph, args: pa, ..
                            },
                            TermData::NormalForm {
                                head: ah, args: aa, ..
                            },
                        ) => {
                            ph == ah
                                && pa.len() == aa.len()
                                && pa.iter().zip(aa.iter()).all(|(&p, &a)| {
                                    match_derive_subject(pool, p, a, bound, depth + 1)
                                })
                        }
                        (TermData::Tuple(pa), TermData::Tuple(aa)) => {
                            pa.len() == aa.len()
                                && pa.iter().zip(aa.iter()).all(|(&p, &a)| {
                                    match_derive_subject(pool, p, a, bound, depth + 1)
                                })
                        }
                        (
                            TermData::ErrorResult {
                                errors: pe,
                                result: pr,
                            },
                            TermData::ErrorResult {
                                errors: ae,
                                result: ar,
                            },
                        ) => {
                            match_derive_subject(pool, pr, ar, bound, depth + 1)
                                && pe.len() == ae.len()
                                && pe.iter().zip(ae.iter()).all(|(&p, &a)| {
                                    match_derive_subject(pool, p, a, bound, depth + 1)
                                })
                        }
                        _ => false,
                    }
                }
                let self_head =
                    elab.pt
                        .fcu
                        .canonicalize_type_head(fcu_tyres::type_head_key_of_term(
                            elab.pool(),
                            self_term,
                        ));
                let trait_decl_opt = parent_item.and_then(|pi| {
                    if let OwnedItemKind::Deriver { trait_ref, .. } = &pi.kind {
                        let mut tr_e = *trait_ref;
                        while let crate::hir_repr::OwnedExprKind::NFApplication(h, _)
                        | crate::hir_repr::OwnedExprKind::Application(h, _)
                        | crate::hir_repr::OwnedExprKind::ExtendedApplication(h, _) =
                            &file.expr(tr_e).kind
                        {
                            tr_e = *h;
                        }
                        crate::sigs::resolve_expr_to_decl(elab.pt, &file, tr_e)
                    } else {
                        None
                    }
                });
                let match_derive_impl_precision =
                    |fcu: &fcu::Fcu, imp_decl: DeclId| -> Option<u32> {
                        let imp = fcu.decls.impls.get(imp_decl.0)?;
                        if let Some(tr_decl) = trait_decl_opt
                            && imp.trait_decl != tr_decl
                        {
                            return None;
                        }
                        if !fcu.pool.extra_slice(imp.methods).contains(&decl.0) {
                            return None;
                        }
                        let subj_head = fcu.canonicalize_type_head(
                            fcu_tyres::type_head_key_of_term(&fcu.pool, imp.subject),
                        );
                        if subj_head != self_head && subj_head.kind != fcu::TypeHeadKind::Any {
                            return None;
                        }
                        let params = fcu_tyres::decode_param_decls(&fcu.pool, imp.type_params);
                        let mut bound: smallvec::SmallVec<[Option<TermId>; 4]> =
                            smallvec::smallvec![None; params.len()];
                        if !match_derive_subject(&fcu.pool, imp.subject, self_term, &mut bound, 0) {
                            return None;
                        }
                        let mut budget = fcu_tyres::Budget::default();
                        let prec = fcu_tyres::compute_structural_precision(
                            &fcu.pool,
                            imp.subject,
                            &mut budget,
                        )
                        .map(|p| p.depth)
                        .unwrap_or(0);
                        Some(prec)
                    };
                let mut best_prec: Option<u32> = None;
                let mut found_site: Option<(fcu::PackageId, fcu::ModuleId)> = None;
                let mut ambiguous = false;
                let consider_candidate =
                    |fcu: &fcu::Fcu,
                     imp_decl: DeclId,
                     best_prec: &mut Option<u32>,
                     found_site: &mut Option<(fcu::PackageId, fcu::ModuleId)>,
                     ambiguous: &mut bool| {
                        let Some(prec) = match_derive_impl_precision(fcu, imp_decl) else {
                            return;
                        };
                        let Some(im) = fcu.decls.meta(imp_decl) else {
                            return;
                        };
                        let site = (im.pkg, im.module);
                        match *best_prec {
                            None => {
                                *best_prec = Some(prec);
                                *found_site = Some(site);
                                *ambiguous = false;
                            }
                            Some(bp) if prec > bp => {
                                *best_prec = Some(prec);
                                *found_site = Some(site);
                                *ambiguous = false;
                            }
                            Some(bp) if prec == bp => {
                                if *found_site != Some(site) {
                                    *ambiguous = true;
                                }
                            }
                            _ => {}
                        }
                    };
                if let Some(tr_decl) = trait_decl_opt {
                    let mut cands = elab.pt.fcu.impl_index.lookup_bucket(tr_decl, self_head);
                    cands.extend(elab.pt.fcu.impl_index.lookup_blankets(tr_decl));
                    for imp_decl in cands {
                        consider_candidate(
                            elab.pt.fcu,
                            imp_decl,
                            &mut best_prec,
                            &mut found_site,
                            &mut ambiguous,
                        );
                    }
                }
                if found_site.is_none() {
                    for raw_id in 0..elab.pt.fcu.decls.decl_count() {
                        consider_candidate(
                            elab.pt.fcu,
                            DeclId(raw_id),
                            &mut best_prec,
                            &mut found_site,
                            &mut ambiguous,
                        );
                    }
                }
                elab.derive_site = if ambiguous { None } else { found_site };
            } else if let Ok(tr) = elab.pt.ensure_trait_header(parent_decl, self) {
                if let TermData::Rigid {
                    decl: self_rigid_decl,
                    ..
                } = elab.pool().view(tr.self_param)
                {
                    trait_self_rigid_subst = Some((self_rigid_decl, self_term));
                }
            }
        }

        for (raw_idx, oc) in parent_open.iter().chain(fn_open.iter()).enumerate() {
            let idx = self_offset + raw_idx;
            let arg_idx = type_arg_offset + raw_idx;
            let pd = type_param_decls
                .get(idx)
                .copied()
                .unwrap_or(fcu_tyres::ParamDecl::ty());
            let raw_supplied = type_args.get(arg_idx).copied();
            let is_comptime_any = raw_supplied == Some(TermId::ANY_TYPE)
                && (phase == FunctionPhase::Comptime
                    || meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_COMPTIME)))
                && pd.default_val == TermId::ANY_TYPE
                && pd.sort != fcu::Sort::Runtime;
            let supplied = if is_comptime_any {
                Some(TermId::ANY_TYPE)
            } else {
                raw_supplied.filter(|&t| t != TermId::ANY_TYPE)
            };
            let mut bound_term = if let Some(t) = supplied {
                t
            } else if pd.default_val != TermId::ANY_TYPE {
                semantic_pool::subst_term(
                    elab.pool(),
                    elab.tid(),
                    pd.default_val,
                    0,
                    &concrete_clauses,
                )
            } else if pd.sort == fcu::Sort::Runtime {
                let gid = elab
                    .pt
                    .fcu
                    .runtime_origins
                    .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
                elab.pool()
                    .intern_term(elab.tid(), &TermKey::RuntimeGlobal(gid))
            } else {
                elab.pool().intern_term(
                    elab.tid(),
                    &TermKey::Rigid {
                        decl: fcu::runtime_env::clause_rigid(decl, idx),
                        sort: pd.sort,
                    },
                )
            };
            let inst_dom = if concrete_clauses.is_empty() {
                pd.domain
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), pd.domain, 0, &concrete_clauses)
            };
            let sym = elab.intern_sym(&oc.name);

            if pd.sort == fcu::Sort::Runtime || oc.is_quote {
                let is_def = is_default_allocator
                    || crate::open_fn::is_default_allocator_term(elab.pt.fcu, bound_term);
                if !is_def {
                    let carrier = fcu::runtime_env::quote_carrier(elab.pt.fcu, inst_dom);
                    let binding = Some((sym, oc.local_id));
                    let origin = match elab.pool().view(bound_term) {
                        TermData::Hole {
                            index,
                            sort: fcu::Sort::Runtime,
                        } => env_params[..carried_len]
                            .iter()
                            .position(|slot| slot.hole_id == u32::from(index)),
                        _ => None,
                    };
                    if let Some(i) = origin
                        && env_params[i].binding.is_none()
                    {
                        env_params[i].binding = binding;
                        env_params[i].carrier = carrier;
                    } else {
                        // Preserve the canonical term on a repeated quote.
                        // A fresh delivery slot is not a fresh identity.
                        let pos = env_params.len();
                        if origin.is_none()
                            && matches!(
                                elab.pool().view(bound_term),
                                TermData::Hole {
                                    sort: fcu::Sort::Runtime,
                                    ..
                                }
                            )
                        {
                            bound_term = elab.pool().intern_term(
                                elab.tid(),
                                &TermKey::Hole {
                                    index: pos as u16,
                                    sort: fcu::Sort::Runtime,
                                },
                            );
                        }
                        env_params.push(EnvParam {
                            hole_id: pos as u32,
                            origin: origin.unwrap_or(pos),
                            binding,
                            carrier,
                        });
                    }
                    own_env_clause_indices.push(concrete_clauses.len() as u32);
                }
            }
            elab.clause_scope
                .push((sym, oc.def_id, bound_term, inst_dom));
            concrete_clauses.push(bound_term);
        }
        for fc in parent_fixed.iter().chain(fn_fixed.iter()) {
            let inst_term = if concrete_clauses.is_empty() {
                fc.term
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), fc.term, 0, &concrete_clauses)
            };
            let inst_dom = if concrete_clauses.is_empty() {
                fc.domain
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), fc.domain, 0, &concrete_clauses)
            };
            let sym = elab.intern_sym(&fc.name);
            elab.clause_scope
                .push((sym, fc.def_id, inst_term, inst_dom));
        }

        // The checked default body selects siblings through Self's trait
        // evidence. Retain it when realizing the same calls on a concrete
        // receiver, including selections inherited from a supertrait.
        if let Some((_, subject)) = trait_self_rigid_subst
            && let Some(interface) = meta.and_then(|m| m.parent.get())
        {
            elab.capabilities.push(fcu_tyres::TraitGoal::new(
                TypeRef::from_closed(subject),
                interface,
                concrete_clauses
                    .iter()
                    .take(parent_open.len())
                    .copied()
                    .collect(),
                fcu_tyres::QueryPhase::Runtime,
            ));
        }

        for (ci, &ct) in concrete_clauses.iter().enumerate() {
            if crate::exprs::term_contains_hole(elab.pool(), ct, 0)
                && !own_env_clause_indices.contains(&(ci as u32))
            {
                own_env_clause_indices.push(ci as u32);
            }
        }
        let ct_tail_start = type_arg_offset + parent_open.len() + fn_open.len();

        // Allocate ordinary parameters (substituting concrete_clauses + any dependent comptime args).
        let owned_body = file.body(body_id);
        let body_param_pairs: smallvec::SmallVec<[(&str, u32); 8]> =
            if let OwnedItemKind::FunctionTemplateInstance { parameters, .. } = &item.kind {
                parameters
                    .iter()
                    .map(|(n, lid)| (n.as_str(), *lid))
                    .collect()
            } else {
                owned_body
                    .params
                    .iter()
                    .map(|bp| (bp.name.as_str(), bp.local_id))
                    .collect()
            };
        let ret_env_atoms: Vec<_> = env_params
            .iter()
            .map(|slot| {
                semantic_pool::RuntimeAtom::local(
                    decl.0,
                    (body_param_pairs.len() + slot.origin) as u32,
                )
            })
            .collect();
        let fn_env = if ret_env_atoms.is_empty() {
            fcu::RuntimeEnvId::EMPTY
        } else {
            elab.intern_runtime_env(&ret_env_atoms)
        };
        let mut dep_param_vals: Vec<TermId> = vec![TermId::ANY_TYPE; body_param_pairs.len()];
        let mut own_env_dep_indices: Vec<u32> = Vec::new();
        let mut comptime_arg_cursor = ct_tail_start;
        for (idx, &(bp_name, bp_local_id)) in body_param_pairs.iter().enumerate() {
            let is_ct_param = fn_sig.params.get(idx).is_some_and(|fp| fp.ty.is_comptime());
            let is_variadic_param = fn_sig.params.get(idx).is_some_and(|fp| {
                matches!(fp.ty.kind, crate::hir_repr::OwnedTyParamKind::Variadic(..))
            });
            let raw_pty = param_tys.get(idx).copied().unwrap_or(TermId::ANY_TYPE);
            let raw_needs_type_arg = is_variadic_param
                || term_contains_any_type(elab.pool(), raw_pty, 0)
                || matches!(elab.pool().view(raw_pty), TermData::ComptimeCall { .. });
            let mut pty = if concrete_clauses.is_empty() {
                raw_pty
            } else {
                semantic_pool::subst_term(elab.pool(), elab.tid(), raw_pty, 1, &concrete_clauses)
            };
            if let Some((rigid_d, self_t)) = trait_self_rigid_subst {
                pty = semantic_pool::subst_rigids(elab.pool(), elab.tid(), pty, &mut |d, _| {
                    if d == rigid_d { Some(self_t) } else { None }
                });
            }
            if dep_param_vals.iter().any(|&v| v != TermId::ANY_TYPE) {
                pty = semantic_pool::subst_term(elab.pool(), elab.tid(), pty, 0, &dep_param_vals);
            }
            pty = crate::sigs::normalize_deferred_error_result(self, elab.pt, pty);
            if !is_ct_param
                && (raw_needs_type_arg
                    || term_contains_any_type(elab.pool(), pty, 0)
                    || matches!(elab.pool().view(pty), TermData::ComptimeCall { .. }))
            {
                if let Some(&concrete_arg_ty) = type_args.get(comptime_arg_cursor) {
                    comptime_arg_cursor += 1;
                    if concrete_arg_ty != TermId::ANY_TYPE {
                        pty = concrete_arg_ty;
                    }
                }
            }
            let name_sym = elab.intern_sym(bp_name);
            let param_env = if fn_env != fcu::RuntimeEnvId::EMPTY
                && (term_mentions_clause_indices(
                    elab.pool(),
                    raw_pty,
                    1,
                    &own_env_clause_indices,
                    0,
                ) || term_mentions_clause_indices(
                    elab.pool(),
                    raw_pty,
                    0,
                    &own_env_dep_indices,
                    0,
                ))
                && crate::exprs::term_contains_hole(elab.pool(), pty, 0)
            {
                fn_env
            } else {
                fcu::RuntimeEnvId::EMPTY
            };
            let loc = elab.alloc_param(
                TypeRef::new(pty, param_env),
                is_ct_param,
                bp_local_id,
                OptSymId::some(name_sym),
            );
            if is_ct_param {
                if let Some(slot) = elab.locals.get_mut(loc) {
                    slot.flags |= crate::locals::LocalSlotFlags::COMPTIME;
                }
                if let Some(&ct_val) = type_args.get(comptime_arg_cursor) {
                    comptime_arg_cursor += 1;
                    dep_param_vals[idx] = ct_val;
                    if crate::exprs::term_contains_hole(elab.pool(), ct_val, 0) {
                        own_env_dep_indices.push(idx as u32);
                    }
                    elab.locals.extra_mut(loc).comptime_const_val = Some(ct_val);
                    // Also bind in clause_scope so `ResolvedClauseParam` / comptime lookup sees it!
                    elab.clause_scope.push((name_sym, None, ct_val, pty));
                }
            }
        }

        // Register physical `RuntimeEnvParam` slots for non-default `quote` parameters in
        // runtime functions. In `Comptime`/`NormalForm` functions (e.g. `pure comptime fn
        // node_view_type(tag: Symbol) -> Type where quote ir: lift *IR`), `quote` clause params
        // stay symbolic `Hole` tokens in `clause_scope` rather than uninitialized runtime locals.
        if !matches!(phase, FunctionPhase::Comptime | FunctionPhase::NormalForm) {
            for (slot, atom) in env_params.into_iter().zip(ret_env_atoms) {
                let (sym, hir_local) = slot.binding.unwrap_or_else(|| {
                    (
                        elab.intern_sym("__carried_env"),
                        crate::locals::NO_HIR_LOCAL,
                    )
                });
                // A quoted input can depend on earlier runtime inputs. Its
                // carrier uses the same hole numbering as the signature,
                // independently of the slot delivering the value itself.
                let carrier = if crate::exprs::term_contains_hole(elab.pool(), slot.carrier, 0) {
                    TypeRef::new(slot.carrier, fn_env)
                } else {
                    TypeRef::from_closed(slot.carrier)
                };
                let env_loc =
                    elab.body
                        .push_env_param(decl, slot.hole_id, carrier, OptSymId::some(sym));
                let tbl_loc = elab.locals.push_slot(crate::locals::LocalSlot::new(
                    carrier,
                    crate::locals::LocalSlotFlags::IMMUTABLE
                        | crate::locals::LocalSlotFlags::ENV_PARAM,
                    hir_local,
                    OptSymId::some(sym),
                ));
                debug_assert_eq!(env_loc, tbl_loc);
                elab.set_local_runtime_atom(env_loc, atom);
            }
        }

        // Bind enclosing `derive fn` configuration parameters (e.g. `.wrap_key: ?str = null`,
        // `.deny_unknown_fields: bool = false`, `.max_depth: usize = 64usize`), preferring explicit
        // strategy arguments supplied on `derive Trait.use(deriver(args...)) for Self` over defaults!
        if let Some(pi) = parent_item {
            if let OwnedItemKind::Deriver { params, .. } = &pi.kind {
                let mut scope = crate::sigs::TypeEvalScope::new();
                for &(csym, cdid, term, dom) in &elab.clause_scope {
                    let cname = elab.pool().sym_str(csym).to_string();
                    let sort = elab.pool().sort(term);
                    scope.params.push((cname, cdid, term, dom, sort));
                }
                if let Some(&(_, _, self_t, _)) = elab.clause_scope.first() {
                    scope.self_ty = Some(self_t);
                }
                // Look up explicit strategy args on the `derive ... .use(deriver(...)) for Self` item!
                let deriver_decl = pi.decl_id;
                let mut strategy_named_vals: Vec<(String, TermId)> = Vec::new();
                let mut strategy_pos_vals: Vec<TermId> = Vec::new();
                if let Some(TermData::Nominal {
                    decl: self_decl, ..
                }) = scope.self_ty.map(|st| elab.pool().view(st))
                {
                    if let Some((self_file, _)) = self.load_decl_hir(elab.pt.fcu, self_decl) {
                        for it in &self_file.items {
                            if let OwnedItemKind::Derive {
                                strategies,
                                self_ty: d_self,
                                ..
                            } = &it.kind
                            {
                                let matches_self =
                                    crate::sigs::resolve_expr_to_decl(elab.pt, &self_file, *d_self)
                                        == Some(self_decl)
                                        || match &self_file.expr(*d_self).kind {
                                            crate::hir_repr::OwnedExprKind::NFApplication(h, _)
                                            | crate::hir_repr::OwnedExprKind::Application(h, _)
                                            | crate::hir_repr::OwnedExprKind::ExtendedApplication(
                                                h,
                                                _,
                                            ) => {
                                                crate::sigs::resolve_expr_to_decl(
                                                    elab.pt, &self_file, *h,
                                                ) == Some(self_decl)
                                            }
                                            _ => false,
                                        };
                                if !matches_self {
                                    continue;
                                }
                                for st_opt in strategies {
                                    let Some(st_e) = st_opt else { continue };
                                    if let crate::hir_repr::OwnedExprKind::Application(cal, sargs) =
                                        &self_file.expr(*st_e).kind
                                    {
                                        if crate::sigs::resolve_expr_to_decl(
                                            elab.pt, &self_file, *cal,
                                        ) == Some(deriver_decl)
                                        {
                                            let d_scope = crate::sigs::TypeEvalScope::new();
                                            for sa in sargs {
                                                match sa {
                                                    crate::hir_repr::OwnedArg::Named(nm, ve) => {
                                                        if let Ok(v) = crate::sigs::eval_type_expr(
                                                            self, elab.pt, &self_file, *ve,
                                                            &d_scope,
                                                        ) {
                                                            strategy_named_vals
                                                                .push((nm.clone(), v));
                                                        }
                                                    }
                                                    crate::hir_repr::OwnedArg::Positional(ve) => {
                                                        if let Ok(v) = crate::sigs::eval_type_expr(
                                                            self, elab.pt, &self_file, *ve,
                                                            &d_scope,
                                                        ) {
                                                            strategy_pos_vals.push(v);
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                for (dpi, dp) in params.iter().enumerate() {
                    let (dty_expr, default_expr) = match &dp.ty.kind {
                        crate::hir_repr::OwnedTyParamKind::Positional(e)
                        | crate::hir_repr::OwnedTyParamKind::PositionalDependencyCatched(_, e)
                        | crate::hir_repr::OwnedTyParamKind::Variadic(_, e) => (Some(*e), None),
                        crate::hir_repr::OwnedTyParamKind::Optional(_, e, def) => {
                            (Some(*e), Some(*def))
                        }
                        _ => (None, None),
                    };
                    let dty = dty_expr
                        .and_then(|e| {
                            crate::sigs::eval_type_expr(self, elab.pt, &file, e, &scope).ok()
                        })
                        .unwrap_or(TermId::ANY_TYPE);
                    let explicit_val = strategy_named_vals
                        .iter()
                        .find(|(n, _)| n == &dp.name)
                        .map(|(_, v)| *v)
                        .or_else(|| strategy_pos_vals.get(dpi).copied());
                    let default_val = explicit_val
                        .map(|v| {
                            if matches!(elab.pool().view(dty), TermData::Optional(_))
                                && !matches!(elab.pool().view(v), TermData::ValOptional { .. })
                            {
                                elab.pool().intern_term(
                                    elab.tid(),
                                    &TermKey::ValOptional {
                                        ty: dty,
                                        value: Some(v),
                                    },
                                )
                            } else {
                                v
                            }
                        })
                        .or_else(|| {
                            default_expr.and_then(|de| {
                                crate::sigs::eval_type_expr(self, elab.pt, &file, de, &scope)
                                    .ok()
                                    .filter(|&t| t != TermId::ANY_TYPE)
                            })
                        });
                    let name_sym = elab.intern_sym(&dp.name);
                    let hir_id = if elab.locals.lookup_hir(dp.local_id).is_none() {
                        dp.local_id
                    } else {
                        crate::locals::NO_HIR_LOCAL
                    };
                    let loc = elab.alloc_local(
                        TypeRef::from_closed(dty),
                        crate::locals::LocalSlotFlags::IMMUTABLE
                            | crate::locals::LocalSlotFlags::COMPTIME
                            | crate::locals::LocalSlotFlags::ENV_PARAM,
                        hir_id,
                        OptSymId::some(name_sym),
                    );
                    if let Some(dv) = default_val {
                        elab.locals.extra_mut(loc).comptime_const_val = Some(dv);
                    }
                }
            }
        }

        let mut inst_ret_ty = if concrete_clauses.is_empty() {
            ret_ty
        } else {
            semantic_pool::subst_term(elab.pool(), elab.tid(), ret_ty, 1, &concrete_clauses)
        };
        if let Some((rigid_d, self_t)) = trait_self_rigid_subst {
            inst_ret_ty =
                semantic_pool::subst_rigids(elab.pool(), elab.tid(), inst_ret_ty, &mut |d, _| {
                    if d == rigid_d { Some(self_t) } else { None }
                });
        }
        if dep_param_vals.iter().any(|&v| v != TermId::ANY_TYPE) {
            inst_ret_ty =
                semantic_pool::subst_term(elab.pool(), elab.tid(), inst_ret_ty, 0, &dep_param_vals);
        }
        inst_ret_ty = crate::sigs::normalize_deferred_error_result(self, elab.pt, inst_ret_ty);
        let ret_env = if fn_env != fcu::RuntimeEnvId::EMPTY
            && (term_mentions_clause_indices(elab.pool(), ret_ty, 1, &own_env_clause_indices, 0)
                || term_mentions_clause_indices(elab.pool(), ret_ty, 0, &own_env_dep_indices, 0))
            && crate::exprs::term_contains_hole(elab.pool(), inst_ret_ty, 0)
        {
            fn_env
        } else {
            fcu::RuntimeEnvId::EMPTY
        };
        elab.expected_return_ty = Some(TypeRef::new(inst_ret_ty, ret_env));

        self.elaborate_fn_contracts(
            &mut elab,
            &file,
            fn_sig,
            TypeRef::new(inst_ret_ty, ret_env),
            body_id,
            true,
        )?;

        let root_expr = elaborate_body_in_unit(self, &mut elab, &file, body_id)?;
        if let Some(first_diag) = elab.had_body_error {
            elab.flush_warnings();
            return Err(ElabError::Failed(first_diag));
        }
        let _ = elab.drive_comptime_continuations(self);
        elab.validate_and_emit_freeze_boundary()?;
        let body_ir = Arc::new(elab.body.finish(root_expr));
        crate::comptime_purity::check(self, elab.pt, file.file_id, &body_ir, fn_sig)?;
        let _synth_commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.pt.tid);
        Ok(Some(body_ir))
    }

    /// Elaborate return `&r T` reachability targets and `requires` / `ensures` / `decreases` /
    /// `outcomes` contracts into `elab.body` under `UnitModalFlags::IN_SPEC` mode.
    ///
    /// Shared by both `elaborate_fn_body` (generic/monomorphic elaboration) and `specialize_body`
    /// (concrete specialization) so `verify_specialized_body` sees the exact same declared
    /// `outcomes`, `ensures`, `decreases`, `requires`, and `result_reachability` contracts.
    pub(crate) fn elaborate_fn_contracts(
        &self,
        elab: &mut UnitElab<'_, '_, '_>,
        file: &OwnedFileHir,
        fn_sig: &crate::hir_repr::OwnedFnSig,
        ret_ty: TypeRef,
        body_id: crate::hir_repr::OwnedBodyId,
        include_outcomes: bool,
    ) -> ElabResult<()> {
        let prev_spec_modal = elab.modal;
        elab.modal.insert(crate::undo::UnitModalFlags::IN_SPEC);
        if let Some(ret_expr) = fn_sig.return_ty {
            let reach_targets = collect_return_reachability_targets(file, ret_expr);
            if !reach_targets.is_empty() {
                let mut entries = Vec::with_capacity(reach_targets.len());
                for (target_expr, target_span, success_only) in reach_targets {
                    let cp = if body_id.is_none() {
                        Some(elab.begin_attempt(crate::undo::AttemptMode::Probe))
                    } else {
                        None
                    };
                    match elaborate_expr(self, elab, file, target_expr, None) {
                        Ok((view, _)) => {
                            if let Some(cp) = cp {
                                elab.commit_attempt(cp);
                            }
                            entries.push(ReachabilityEntry {
                                view,
                                source: UnitElab::to_range(target_span),
                                success_only,
                            });
                        }
                        Err(_) => {
                            if let Some(cp) = cp {
                                elab.rollback_attempt(cp, false);
                            }
                        }
                    }
                }
                if !entries.is_empty() {
                    elab.body.set_result_reachability(&entries);
                }
            }
        }

        // Check sibling predicates for diagnostics, then fail the whole
        // declaration after restoring the result binding and spec mode.
        let mut first_error = None;
        let mut pre_exprs = Vec::new();
        let mut post_exprs = Vec::new();
        let mut dec_exprs = Vec::new();
        let mut raw_ensures_exprs = Vec::new();
        // Issue #0410: elaborate parameter value refinements (`refines { itself != 0u32 } u32`)
        // in each parameter's value scope as function preconditions.
        for (pi, p) in fn_sig.params.iter().enumerate() {
            let mut val_refs = Vec::new();
            crate::sigs::collect_param_value_refinements(self, elab.pt, file, p, &mut val_refs);
            if val_refs.is_empty() {
                continue;
            }
            let param_local = body_ir::LocalIdx::new(pi as u32);
            let param_ty = elab
                .locals
                .slots
                .get(pi)
                .map_or(TypeRef::from_closed(TermId::ANY_TYPE), |s| s.ty);
            elab.refinement_value_subjects.push((param_local, param_ty));
            for req in val_refs {
                match elaborate_predicate(self, elab, file, req) {
                    Ok(ir) => pre_exprs.push(ir),
                    Err(err) => {
                        first_error.get_or_insert(err);
                    }
                }
            }
            elab.refinement_value_subjects.pop();
        }
        let mut ret_val_refs = Vec::new();
        if let Some(ret_expr) = fn_sig.return_ty {
            crate::sigs::collect_type_value_refinements(
                self,
                elab.pt,
                file,
                ret_expr,
                &mut ret_val_refs,
            );
        }
        for c in &fn_sig.clause_constraints {
            match &c.kind {
                OwnedClauseConstraintKind::Requires(e) => {
                    let mut predicates = Vec::new();
                    crate::sigs::checked_preconditions(self, elab.pt, file, *e, &mut predicates);
                    for atom in predicates {
                        match elaborate_predicate(self, elab, file, atom.expr) {
                            Ok(ir) if atom.runtime => pre_exprs.push(ir),
                            Ok(ir) => {
                                // Keep the typed specification as a declaration
                                // requirement, outside the executable precondition
                                // list. Statement assumptions carry an explicit role.
                                elab.body.header.flags |= BodyFlags::HAS_SPEC_OPS;
                                elab.body.emit_predicate(
                                    body_ir::PredicateKind::Require,
                                    None,
                                    ir,
                                    TypeRef::from_closed(TermId::VOID),
                                    UnitElab::to_range(c.span),
                                );
                            }
                            Err(err) => {
                                first_error.get_or_insert(err);
                            }
                        }
                    }
                }
                OwnedClauseConstraintKind::Ensures(e) => {
                    raw_ensures_exprs.push(*e);
                }
                OwnedClauseConstraintKind::Decreases(e) => {
                    match elaborate_expr(self, elab, file, *e, None) {
                        Ok((ir, ty)) => {
                            let resolved = ty.core;
                            if !is_valid_decreases_measure_ty(elab.pt.fcu, resolved, 0) {
                                let ty_desc =
                                    crate::type_display::format_term(elab.pt.fcu, resolved);
                                let diag = elab.emit_error(
                                    file.expr(*e).span,
                                    Some(2287),
                                    format!(
                                        "`decreases` clause requires an integer or tuple-of-integers measure type, found `{ty_desc}`"
                                    ),
                                );
                                first_error.get_or_insert(ElabError::Failed(diag));
                            } else {
                                dec_exprs.push(ir);
                            }
                        }
                        Err(err) => {
                            first_error.get_or_insert(err);
                        }
                    }
                }
                OwnedClauseConstraintKind::OutcomeUnconditional(e) => {
                    if include_outcomes {
                        let mem_eff = TypeRef::from_closed(TermId::MEMORY_EFFECT);
                        let defer_trait_call = body_id.is_none()
                            && matches!(
                                file.expr(*e).kind,
                                OwnedExprKind::Application(..)
                                    | OwnedExprKind::ExtendedApplication(..)
                            );
                        let cp = if defer_trait_call {
                            Some(elab.begin_attempt(crate::undo::AttemptMode::Probe))
                        } else {
                            None
                        };
                        match elaborate_expr(self, elab, file, *e, Some(mem_eff)).and_then(
                            |(ir, ty)| {
                                crate::exprs::unify_expected(
                                    elab,
                                    ty,
                                    mem_eff,
                                    file.expr(*e).span,
                                )?;
                                Ok(ir)
                            },
                        ) {
                            Ok(ir) => {
                                if let Some(cp) = cp {
                                    elab.commit_attempt(cp);
                                }
                                elab.body
                                    .set_outcomes_unconditional(ir, UnitElab::to_range(c.span));
                            }
                            Err(err) => {
                                if let Some(cp) = cp {
                                    elab.rollback_attempt(cp, false);
                                } else {
                                    first_error.get_or_insert(err);
                                }
                            }
                        }
                    }
                }
                OwnedClauseConstraintKind::OutcomeCases(cases) => {
                    if !include_outcomes {
                        continue;
                    }
                    let mem_eff = TypeRef::from_closed(TermId::MEMORY_EFFECT);
                    let mut compact = Vec::with_capacity(cases.len());
                    for oc in cases {
                        let cond = match oc.condition {
                            Some(ce) => match elaborate_predicate(self, elab, file, ce) {
                                Ok(id) => id,
                                Err(err) => {
                                    first_error.get_or_insert(err);
                                    ExprId::NONE
                                }
                            },
                            None => ExprId::NONE,
                        };
                        match elaborate_expr(self, elab, file, oc.effect, Some(mem_eff)).and_then(
                            |(eff, ty)| {
                                crate::exprs::unify_expected(
                                    elab,
                                    ty,
                                    mem_eff,
                                    file.expr(oc.effect).span,
                                )?;
                                Ok(eff)
                            },
                        ) {
                            Ok(eff) => {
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
                            Err(err) => {
                                first_error.get_or_insert(err);
                            }
                        }
                    }
                    if !compact.is_empty() {
                        elab.body
                            .set_outcomes_conditional(compact, UnitElab::to_range(c.span));
                    }
                }
            }
        }
        if !raw_ensures_exprs.is_empty() || !ret_val_refs.is_empty() {
            // Bind the named return value (`-> result: T`) once for all `ensures` clauses and
            // persist its `LocalIdx` in `BodyHeader::result_local` so `comptime_vm` and `fcu_verify`
            // bind the concrete return value directly without name-matching heuristics (Issue 0172).
            elab.locals.push_scope();
            let ret_loc = if let Some(ref ret_name) = fn_sig.return_bind {
                let rsym = elab.intern_sym(ret_name);
                let loc = elab.alloc_local(
                    ret_ty,
                    crate::locals::LocalSlotFlags::IMMUTABLE,
                    fn_sig.return_binding_local.unwrap_or(u32::MAX),
                    OptSymId::some(rsym),
                );
                elab.body.header.result_local = loc;
                Some(loc)
            } else if !ret_val_refs.is_empty() {
                let rsym = elab.intern_sym("itself");
                let loc = elab.alloc_local(
                    ret_ty,
                    crate::locals::LocalSlotFlags::IMMUTABLE,
                    u32::MAX,
                    OptSymId::some(rsym),
                );
                elab.body.header.result_local = loc;
                Some(loc)
            } else {
                None
            };
            elab.modal.insert(crate::undo::UnitModalFlags::IN_ENSURES);
            elab.modal.set(
                crate::undo::UnitModalFlags::HAS_ENTRY_BODY,
                !body_id.is_none(),
            );
            for e in raw_ensures_exprs {
                match elaborate_predicate(self, elab, file, e) {
                    Ok(ir) => post_exprs.push(ir),
                    Err(err) => {
                        first_error.get_or_insert(err);
                    }
                }
            }
            if let Some(rloc) = ret_loc
                && !ret_val_refs.is_empty()
            {
                elab.refinement_value_subjects.push((rloc, ret_ty));
                for req in ret_val_refs {
                    match elaborate_predicate(self, elab, file, req) {
                        Ok(ir) => post_exprs.push(ir),
                        Err(err) => {
                            first_error.get_or_insert(err);
                        }
                    }
                }
                elab.refinement_value_subjects.pop();
            }
            elab.locals.pop_scope();
        }
        elab.modal = prev_spec_modal;
        if let Some(err) = first_error {
            return Err(err);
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
        Ok(())
    }

    /// Verify a concrete specialized `BodyIr` and return its published `FnSummaryId`.
    pub fn verify_specialized_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        body: &BodyIr,
    ) -> fcu::FnSummaryId {
        ensure_body_protocol_impl_headers(pt, self, body);
        let provider = ElabVerifyProvider { exec: self };
        fcu_verify::verify_specialized_body_summary(pt, decl, body.as_ref(), &provider)
    }

    /// Reject extra methods declared inside a trait `impl` that are not members of the trait.
    fn validate_trait_impl_extra_members(
        &self,
        pt: &mut PerThread<'_>,
        impl_decl: DeclId,
    ) -> ElabResult<()> {
        let Some(imp) = pt.fcu.decls.impls.get(impl_decl.0).copied() else {
            return Ok(());
        };
        if imp.trait_decl == DeclId(u32::MAX) {
            return Ok(());
        }
        let th = *pt.ensure_trait_header(imp.trait_decl, self)?;
        let trait_members = fcu_tyres::decode_decl_slice(&pt.fcu.pool, th.members);
        let mut allowed_names = rustc_hash::FxHashSet::default();
        for tm in trait_members {
            if let Some(meta) = pt.fcu.decls.meta(tm) {
                allowed_names.insert(meta.name);
            }
        }
        let trait_name = pt
            .fcu
            .decls
            .meta(imp.trait_decl)
            .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("trait#{}", imp.trait_decl.0));
        let impl_methods: SmallVec<[u32; 8]> = pt
            .fcu
            .pool
            .extra_slice(imp.methods)
            .iter()
            .copied()
            .collect();
        for raw_m in impl_methods {
            let method = DeclId(raw_m);
            let Some(meta) = pt.fcu.decls.meta(method) else {
                continue;
            };
            if meta.flags.contains(DeclFlags::IS_SYNTHETIC) {
                continue;
            }
            let mname = pt.fcu.pool.sym_str(meta.name);
            if mname.starts_with("__") {
                continue;
            }
            if !allowed_names.contains(&meta.name) {
                let mname = mname.to_string();
                let span = pt
                    .fcu
                    .decls
                    .cold_diag
                    .get(method.0)
                    .map_or(fcu::SourceSpan::DUMMY, |d| d.span);
                return Err(crate::sigs::sig_error(
                    pt.fcu,
                    AnalUnit::impl_header(impl_decl),
                    meta.file,
                    span,
                    format!("method `{mname}` is not a member of trait `{trait_name}`"),
                ));
            }
        }
        Ok(())
    }

    /// Enforce side-effect freedom on `spec fn` bodies and `requires`/`ensures` contracts.
    fn check_spec_and_contract_purity(
        &self,
        pt: &mut PerThread<'_>,
        file_id: FileId,
        body: &BodyIr,
        fn_sig: &crate::hir_repr::OwnedFnSig,
    ) -> ElabResult<()> {
        if fn_sig.modifiers.is_spec && body.root.is_some() {
            self.check_body_region_purity(pt, file_id, body, body.root, "spec function", false)?;
        }
        let pre_r = body.contracts.preconditions;
        for &raw in &body.extra[pre_r.start as usize..pre_r.start as usize + pre_r.len as usize] {
            self.check_body_region_purity(pt, file_id, body, ExprId(raw), "`requires` contract", true)?;
        }
        let post_r = body.contracts.postconditions;
        for &raw in &body.extra[post_r.start as usize..post_r.start as usize + post_r.len as usize] {
            self.check_body_region_purity(pt, file_id, body, ExprId(raw), "`ensures` contract", true)?;
        }
        if !fn_sig.modifiers.is_spec && body.header.flags.contains(BodyFlags::HAS_SPEC_OPS) {
            for idx in 0..body.node_count() {
                if let body_ir::ExprView::Predicate {
                    kind: body_ir::PredicateKind::Require,
                    role: None,
                    condition,
                } = body.expr_view(ExprId(idx as u32))
                {
                    self.check_body_region_purity(
                        pt,
                        file_id,
                        body,
                        condition,
                        "`requires` contract",
                        true,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn check_body_region_purity(
        &self,
        pt: &mut PerThread<'_>,
        file_id: FileId,
        body: &BodyIr,
        entry: ExprId,
        context: &str,
        in_contract: bool,
    ) -> ElabResult<()> {
        use body_ir::ExprView;
        if entry.is_none() {
            return Ok(());
        }
        let param_count = (body.header.param_count as usize) + (body.header.env_param_count as usize);
        let mut visited = vec![false; body.node_count()];
        let mut stack: SmallVec<[ExprId; 32]> = smallvec::smallvec![entry];
        let mut visited_decls = rustc_hash::FxHashSet::default();
        let reject = |pt: &PerThread<'_>, e: ExprId, msg: String| {
            let sp = body.span(e);
            crate::sigs::sig_error(
                pt.fcu,
                pt.active_unit,
                file_id,
                fcu::SourceSpan::new(sp.start, sp.end),
                msg,
            )
        };
        while let Some(e) = stack.pop() {
            if e.is_none() || e.index() >= body.node_count() || visited[e.index()] {
                continue;
            }
            visited[e.index()] = true;
            match body.expr_view(e) {
                ExprView::WritePtr { .. } | ExprView::BitWritePtr { .. } => {
                    return Err(reject(
                        pt,
                        e,
                        format!("{context} cannot perform memory writes"),
                    ));
                }
                ExprView::EffectRequest { .. } | ExprView::EffectRun { .. } => {
                    return Err(reject(
                        pt,
                        e,
                        format!("{context} cannot perform algebraic effects"),
                    ));
                }
                ExprView::EmitDiagnostic(_) => {
                    return Err(reject(
                        pt,
                        e,
                        format!("{context} cannot emit diagnostics"),
                    ));
                }
                ExprView::AssignLocal { root, value } => {
                    if in_contract || root.index() < param_count {
                        return Err(reject(
                            pt,
                            e,
                            format!("{context} cannot mutate variables or parameters"),
                        ));
                    }
                    stack.push(value);
                }
                ExprView::AssignPlace { place, value }
                | ExprView::BitAssign { place, value, .. }
                | ExprView::BitUpdate { place, value, .. } => {
                    if in_contract || place.root.index() < param_count {
                        return Err(reject(
                            pt,
                            e,
                            format!("{context} cannot mutate external state"),
                        ));
                    }
                    stack.push(value);
                }
                ExprView::Call {
                    callee,
                    arguments,
                    env_arguments,
                    ..
                } => {
                    if let Some(callee_decl) = direct_callee_decl_for_purity(body, callee) {
                        visited_decls.clear();
                        if self.callee_has_side_effect(pt, callee_decl, &mut visited_decls) {
                            let cname = pt
                                .fcu
                                .decls
                                .meta(callee_decl)
                                .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                                .unwrap_or_else(|| format!("fn#{}", callee_decl.0));
                            return Err(reject(
                                pt,
                                e,
                                format!(
                                    "{context} cannot call impure function `{cname}` with side effects"
                                ),
                            ));
                        }
                    }
                    stack.push(callee);
                    stack.extend(arguments.iter().map(|a| a.value));
                    stack.extend(env_arguments.iter());
                }
                ExprView::CallSimple { callee, arguments } => {
                    if let Some(callee_decl) = direct_callee_decl_for_purity(body, callee) {
                        visited_decls.clear();
                        if self.callee_has_side_effect(pt, callee_decl, &mut visited_decls) {
                            let cname = pt
                                .fcu
                                .decls
                                .meta(callee_decl)
                                .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
                                .unwrap_or_else(|| format!("fn#{}", callee_decl.0));
                            return Err(reject(
                                pt,
                                e,
                                format!(
                                    "{context} cannot call impure function `{cname}` with side effects"
                                ),
                            ));
                        }
                    }
                    stack.push(callee);
                    stack.extend(arguments.iter());
                }
                ExprView::Block { statements, result }
                | ExprView::CallPrep { statements, result } => {
                    stack.push(result);
                    stack.extend(statements.iter());
                }
                ExprView::If {
                    condition,
                    then_branch,
                    else_branch,
                } => {
                    stack.extend([condition, then_branch, else_branch]);
                }
                ExprView::Match {
                    value, arms_raw, ..
                } => {
                    stack.push(value);
                    for arm in ExprView::match_arms(arms_raw) {
                        stack.extend([arm.guard, arm.body]);
                    }
                }
                ExprView::LetPattern {
                    value,
                    guard,
                    otherwise,
                    ..
                } => {
                    stack.extend([value, guard, otherwise]);
                }
                ExprView::Tuple(xs)
                | ExprView::Array(xs)
                | ExprView::AnonRecord(xs)
                | ExprView::Record { fields: xs, .. }
                | ExprView::Variant { fields: xs, .. }
                | ExprView::MemViewUnion(xs) => stack.extend(xs.iter()),
                ExprView::Discard(v)
                | ExprView::Return(v)
                | ExprView::Let { value: v, .. }
                | ExprView::UnsafeScope(v)
                | ExprView::Loop { body: v, .. }
                | ExprView::OptionalPresent(v)
                | ExprView::ErrorConvert { value: v, .. }
                | ExprView::Field { value: v, .. }
                | ExprView::AnonField { value: v, .. }
                | ExprView::NamedField { value: v, .. }
                | ExprView::ReadPtr(v)
                | ExprView::AddressOf(v)
                | ExprView::PtrField { pointer: v, .. }
                | ExprView::PtrAnonField { pointer: v, .. }
                | ExprView::IntNeg(v)
                | ExprView::FloatNeg(v)
                | ExprView::Not(v)
                | ExprView::UnaryConv { operand: v, .. }
                | ExprView::BitSlice { value: v, .. }
                | ExprView::Predicate { condition: v, .. } => stack.push(v),
                ExprView::IntBinary {
                    left: a, right: b, ..
                }
                | ExprView::FloatBinary {
                    left: a, right: b, ..
                }
                | ExprView::ScalarEq(a, b)
                | ExprView::TemplateEq(a, b)
                | ExprView::ScalarLe(a, b)
                | ExprView::ScalarLt(a, b)
                | ExprView::ScalarGt(a, b)
                | ExprView::ScalarGe(a, b)
                | ExprView::BitEq(a, b)
                | ExprView::And(a, b)
                | ExprView::Or(a, b)
                | ExprView::BitIndex(a, b)
                | ExprView::BitConcat(a, b) => stack.extend([a, b]),
                _ => {}
            }
        }
        Ok(())
    }

    fn callee_has_side_effect(
        &self,
        pt: &mut PerThread<'_>,
        callee: DeclId,
        visited: &mut rustc_hash::FxHashSet<DeclId>,
    ) -> bool {
        if !visited.insert(callee) {
            return false;
        }
        let Some(meta) = pt.fcu.decls.meta(callee) else {
            return false;
        };
        if meta.flags.contains(DeclFlags::IS_SPEC) || meta.flags.contains(DeclFlags::IS_PURE) {
            return false;
        }
        if let Some(sig_data) = pt.fcu.decls.sigs.get(callee.0) {
            let (_, ret_ty) = unpack_fn_sig_types(&pt.fcu.pool, sig_data.sig);
            if matches!(
                pt.fcu.pool.view(ret_ty),
                TermData::Computation { effects, .. } if !effects.is_empty()
            ) {
                return true;
            }
        }
        let Some((callee_file, callee_item)) = self.load_decl_hir(pt.fcu, callee) else {
            return false;
        };
        let (callee_sig, callee_body) = match &callee_item.kind {
            OwnedItemKind::Fn(sig, body) => (sig, *body),
            OwnedItemKind::FnDeclaration(sig) => (sig, crate::hir_repr::OwnedBodyId::NONE),
            _ => return false,
        };
        if callee_sig.modifiers.is_spec || callee_sig.modifiers.is_pure {
            return false;
        }
        for c in &callee_sig.clause_constraints {
            match &c.kind {
                OwnedClauseConstraintKind::OutcomeUnconditional(e) => {
                    if !hir_outcome_is_readonly(&callee_file, *e) {
                        return true;
                    }
                }
                OwnedClauseConstraintKind::OutcomeCases(cases) => {
                    if cases
                        .iter()
                        .any(|oc| !hir_outcome_is_readonly(&callee_file, oc.effect))
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
        if !callee_body.is_none() {
            let root = callee_file.body(callee_body).value;
            if self.hir_expr_has_side_effect(pt, &callee_file, root, visited) {
                return true;
            }
        }
        false
    }

    fn hir_expr_has_side_effect(
        &self,
        pt: &mut PerThread<'_>,
        file: &OwnedFileHir,
        root: OwnedExprId,
        visited: &mut rustc_hash::FxHashSet<DeclId>,
    ) -> bool {
        let mut stack = vec![root];
        while let Some(eid) = stack.pop() {
            if eid.is_none() {
                continue;
            }
            match &file.expr(eid).kind {
                OwnedExprKind::EffectRequest(_) => return true,
                OwnedExprKind::Assign(lhs, rhs) | OwnedExprKind::AssignOp(_, lhs, rhs) => {
                    if hir_place_is_external_mutation(pt.fcu, file, *lhs) {
                        return true;
                    }
                    stack.push(*rhs);
                }
                OwnedExprKind::Application(callee, args)
                | OwnedExprKind::ExtendedApplication(callee, args) => {
                    if let Some(target) = crate::sigs::resolve_expr_to_decl(pt, file, *callee)
                        && self.callee_has_side_effect(pt, target, visited)
                    {
                        return true;
                    }
                    stack.push(*callee);
                    for a in args {
                        stack.push(owned_arg_expr(a));
                    }
                }
                OwnedExprKind::Block(b) | OwnedExprKind::UnsafeBlock(b) | OwnedExprKind::Loop(b) => {
                    stack.extend(b.stmts.iter().copied());
                    if let Some(e) = b.expr {
                        stack.push(e);
                    }
                }
                OwnedExprKind::If(c, then_b, else_e) => {
                    stack.push(*c);
                    stack.extend(then_b.stmts.iter().copied());
                    if let Some(e) = then_b.expr {
                        stack.push(e);
                    }
                    if let Some(e) = else_e {
                        stack.push(*e);
                    }
                }
                OwnedExprKind::When(arms) => {
                    for arm in arms {
                        if let Some(c) = arm.cond {
                            stack.push(c);
                        }
                        stack.push(arm.body);
                    }
                }
                OwnedExprKind::Match(scrut, arms) => {
                    stack.push(*scrut);
                    for arm in arms {
                        if let Some(g) = arm.guard {
                            stack.push(g);
                        }
                        stack.push(arm.body);
                    }
                }
                OwnedExprKind::Let(ld) => {
                    if let Some(i) = ld.init {
                        stack.push(i);
                    }
                    if let Some(g) = ld.guard {
                        stack.push(g);
                    }
                    if let Some(o) = ld.otherwise {
                        stack.push(o);
                    }
                }
                OwnedExprKind::Semi(e)
                | OwnedExprKind::Unary(_, e)
                | OwnedExprKind::Ref(e)
                | OwnedExprKind::Deref(e)
                | OwnedExprKind::MultiDeref(e)
                | OwnedExprKind::DstDeref(e)
                | OwnedExprKind::Projection(e, _)
                | OwnedExprKind::OptionPropagate(e)
                | OwnedExprKind::ErrorNew(e)
                | OwnedExprKind::ErrorPropagate(e) => stack.push(*e),
                OwnedExprKind::Return(opt) => {
                    if let Some(e) = opt {
                        stack.push(*e);
                    }
                }
                OwnedExprKind::Binary(_, l, r) | OwnedExprKind::Cast(l, r) => {
                    stack.push(*l);
                    stack.push(*r);
                }
                OwnedExprKind::Index(base, args) => {
                    stack.push(*base);
                    for a in args {
                        stack.push(owned_arg_expr(a));
                    }
                }
                OwnedExprKind::Tuple(xs) | OwnedExprKind::List(xs) => {
                    stack.extend(xs.iter().copied());
                }
                _ => {}
            }
        }
        false
    }
}

fn owned_arg_expr(a: &crate::hir_repr::OwnedArg) -> OwnedExprId {
    match a {
        crate::hir_repr::OwnedArg::Positional(e)
        | crate::hir_repr::OwnedArg::Named(_, e)
        | crate::hir_repr::OwnedArg::Property(_, e)
        | crate::hir_repr::OwnedArg::Expand(e)
        | crate::hir_repr::OwnedArg::Implicit(e)
        | crate::hir_repr::OwnedArg::PostLambda(e) => *e,
    }
}

fn direct_callee_decl_for_purity(body: &BodyIr, callee: ExprId) -> Option<DeclId> {
    if callee.is_none() || callee.index() >= body.node_count() {
        return None;
    }
    match body.expr_view(callee) {
        body_ir::ExprView::Function(d)
        | body_ir::ExprView::FunctionInstance { declaration: d, .. }
        | body_ir::ExprView::ComptimeFnInstance { declaration: d, .. }
        | body_ir::ExprView::PlannedFnInstance { declaration: d, .. }
        | body_ir::ExprView::TraitMethod { member: d, .. } => Some(d),
        _ => None,
    }
}

fn hir_outcome_is_readonly(file: &OwnedFileHir, expr: OwnedExprId) -> bool {
    if expr.is_none() {
        return true;
    }
    match &file.expr(expr).kind {
        OwnedExprKind::Binary(_, l, r) => {
            hir_outcome_is_readonly(file, *l) && hir_outcome_is_readonly(file, *r)
        }
        OwnedExprKind::Application(callee, _) | OwnedExprKind::ExtendedApplication(callee, _) => {
            let name = match &file.expr(*callee).kind {
                OwnedExprKind::UnresolvedIdent(n) => Some(n.as_str()),
                OwnedExprKind::ResolvedDef { name, .. } => Some(name.as_str()),
                OwnedExprKind::Path { segments, .. } => {
                    segments.last().map(|s| s.name.as_str())
                }
                OwnedExprKind::Projection(_, n) => Some(n.as_str()),
                _ => None,
            };
            matches!(name, Some("read" | "empty_effect"))
        }
        _ => false,
    }
}

fn hir_place_is_external_mutation(fcu: &Fcu, file: &OwnedFileHir, mut lhs: OwnedExprId) -> bool {
    while !lhs.is_none() {
        match &file.expr(lhs).kind {
            OwnedExprKind::Deref(_) | OwnedExprKind::MultiDeref(_) | OwnedExprKind::DstDeref(_) => {
                return true;
            }
            OwnedExprKind::ResolvedDef { def_id, .. } => {
                let is_static = file
                    .def_to_decl
                    .get(def_id)
                    .and_then(|&d| fcu.decls.meta(d))
                    .is_some_and(|m| m.kind == fcu::DeclKind::Static);
                return is_static;
            }
            OwnedExprKind::Path { res: Some(def_id), .. } => {
                let is_static = file
                    .def_to_decl
                    .get(def_id)
                    .and_then(|&d| fcu.decls.meta(d))
                    .is_some_and(|m| m.kind == fcu::DeclKind::Static);
                return is_static;
            }
            OwnedExprKind::Projection(base, _) | OwnedExprKind::Index(base, _) => {
                lhs = *base;
            }
            _ => return false,
        }
    }
    false
}

fn is_valid_decreases_measure_ty(fcu: &Fcu, ty: TermId, depth: u32) -> bool {
    if depth > 16 || ty == TermId::ANY_TYPE || ty == TermId::NEVER {
        return true;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(p) => matches!(
            p,
            semantic_pool::Primitive::Integer
                | semantic_pool::Primitive::I8
                | semantic_pool::Primitive::I16
                | semantic_pool::Primitive::I32
                | semantic_pool::Primitive::I64
                | semantic_pool::Primitive::I128
                | semantic_pool::Primitive::U8
                | semantic_pool::Primitive::U16
                | semantic_pool::Primitive::U32
                | semantic_pool::Primitive::U64
                | semantic_pool::Primitive::U128
                | semantic_pool::Primitive::Isize
                | semantic_pool::Primitive::Usize
                | semantic_pool::Primitive::SizedInt { .. }
                | semantic_pool::Primitive::Never
        ),
        TermData::Tuple(elems) => elems
            .iter()
            .all(|&e| is_valid_decreases_measure_ty(fcu, e, depth + 1)),
        TermData::NormalForm { head, args, .. } if Some(head) == fcu.protocols.tuple_nf_decl => {
            args.iter().all(|&a| match fcu.pool.view(a) {
                TermData::ValTuple(elems) => elems
                    .iter()
                    .all(|&e| is_valid_decreases_measure_ty(fcu, e, depth + 1)),
                _ => is_valid_decreases_measure_ty(fcu, a, depth + 1),
            })
        }
        TermData::RefinedTrait { base, .. }
        | TermData::RefinedCallback { base, .. }
        | TermData::TypeCore { body: base, .. } => {
            is_valid_decreases_measure_ty(fcu, base, depth + 1)
        }
        TermData::Rigid { .. }
        | TermData::Bound { .. }
        | TermData::Hole { .. }
        | TermData::DomainMarker(semantic_pool::DomainMarker::Any) => true,
        _ => false,
    }
}

/// Ensure `Copy`/`Linear`/`Drop`/`OptionCase` (and their `where` constraint traits) have
/// published `ImplHeaderData` for all nominal types appearing in `body` so `fcu_verify` and
/// `fcu_iir` always evaluate conditional impls against their true `hdr.clauses`.
fn ensure_body_protocol_impl_headers(
    pt: &mut PerThread<'_>,
    exec: &FcuElabExecutor,
    body: &BodyIr,
) {
    let mut seen = rustc_hash::FxHashSet::<TermId>::default();
    for local in &body.locals {
        if seen.insert(local.ty.core) {
            pt.ensure_protocol_impl_headers_for_term(local.ty.core, exec);
        }
    }
    for e_idx in 0..body.ops.len() {
        let ty = body.tys.get(body_ir::ExprId(e_idx as u32)).core;
        if seen.insert(ty)
            && matches!(
                pt.fcu.pool.view(ty),
                semantic_pool::TermData::Nominal { .. }
                    | semantic_pool::TermData::Pointer(_)
                    | semantic_pool::TermData::Optional(_)
                    | semantic_pool::TermData::Tuple(_)
                    | semantic_pool::TermData::ErrorResult { .. }
            )
        {
            pt.ensure_protocol_impl_headers_for_term(ty, exec);
        }
    }
}

/// [`fcu_verify::VerifyBodyProvider`] wired directly to [`FcuElabExecutor`] so `FnVerify`
/// demand-drives `FnBody`/`OpenInstance` via single-flight and drops opaque `BodyIr`s
/// immediately in `check_mode`!
struct ElabVerifyProvider<'a> {
    exec: &'a FcuElabExecutor,
}

impl VerifyBodyProvider for ElabVerifyProvider<'_> {
    fn stack_layout(
        &self,
        pt: &mut PerThread<'_>,
        ty: TermId,
    ) -> Option<semantic_pool::TypeLayout> {
        let mut world = crate::nominals::FcuLayoutWorld {
            pt,
            exec: self.exec,
        };
        semantic_pool::compute_layout(&mut world, ty, &mut 4096).ok()
    }

    fn body_for(
        &self,
        pt: &mut PerThread<'_>,
        key: VerifyKey,
    ) -> Result<Option<Arc<BodyIr>>, DiagId> {
        let handle = match key {
            VerifyKey::Decl(d) => {
                let h = pt.fcu.decls.bodies.get(d.0);
                if h.is_live() {
                    // A ready body must record the same dependency as
                    // ensure_fn_body, regardless of who won the claim.
                    pt.record_dep(fcu::Dependee::SrcBodyHash(d));
                    h
                } else if h == BodyIrHandle::DROPPED {
                    return Ok(None);
                } else {
                    // Demand-elaborate `FnBody(d)` via single-flight!
                    match pt.ensure_fn_body(d, self.exec) {
                        Ok(h2) => h2,
                        Err(ElabError::Failed(diag)) => return Err(diag),
                        Err(ElabError::TransitiveFail) => return Err(DiagId(0)),
                        Err(other) => {
                            let file = pt.fcu.decls.meta(d).map_or(FileId(0), |m| m.file);
                            let name = pt
                                .fcu
                                .cold_meta
                                .decl_path(d)
                                .unwrap_or_else(|| format!("declaration #{}", d.0));
                            let reason = match other {
                                ElabError::MissingData(_) => "unresolved dependency",
                                _ => "elaboration failed",
                            };
                            let diag = pt.fcu.diags.emit(
                                AnalUnit::fn_verify(key),
                                file,
                                fcu::SourceSpan::DUMMY,
                                Severity::Error,
                                Some(2901),
                                format!("body elaboration failed for `{name}`: {reason}"),
                            );
                            return Err(diag);
                        }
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
                        Err(other) => {
                            let file = pt
                                .fcu
                                .open_instances
                                .key(id)
                                .and_then(|k| pt.fcu.decls.meta(k.owner))
                                .map_or(FileId(0), |m| m.file);
                            let diag = pt.fcu.diags.emit(
                                AnalUnit::fn_verify(key),
                                file,
                                fcu::SourceSpan::DUMMY,
                                Severity::Error,
                                Some(2902),
                                format!(
                                    "open instance elaboration failed for instance {}: {other:?}",
                                    id.0
                                ),
                            );
                            return Err(diag);
                        }
                    }
                }
            }
            VerifyKey::DropGlue(_) => return Ok(None),
        };
        let body_opt = pt.fcu.body_store.get(handle);
        if body_opt.is_none()
            && let VerifyKey::Instance(id) = key
        {
            let file = pt
                .fcu
                .open_instances
                .key(id)
                .and_then(|k| pt.fcu.decls.meta(k.owner))
                .map_or(FileId(0), |m| m.file);
            return Err(pt.fcu.diags.emit(
                AnalUnit::fn_verify(key),
                file,
                fcu::SourceSpan::DUMMY,
                Severity::Error,
                Some(2902),
                format!("missing body for verification of open instance {}", id.0),
            ));
        }
        if let Some(body) = &body_opt {
            ensure_body_protocol_impl_headers(pt, self.exec, body);
        }
        Ok(body_opt)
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

    fn specialized_spec_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        type_args: &[TermId],
    ) -> Option<Arc<BodyIr>> {
        let cacheable = type_args.iter().all(|&t| {
            !matches!(
                pt.fcu.pool.view(t),
                semantic_pool::TermData::Hole { .. } | semantic_pool::TermData::Bound { .. }
            )
        });
        let key: (DeclId, SmallVec<[TermId; 4]>) = (decl, SmallVec::from_slice(type_args));
        if cacheable
            && let Some(cached) = self
                .exec
                .specialized_spec_bodies
                .read()
                .expect("specialized_spec_bodies lock poisoned")
                .get(&key)
        {
            return cached.clone();
        }
        let body = comptime_vm::maybe_grow_stack(512 * 1024, 8 * 1024 * 1024, || {
            self.exec
                .elaborate_specialized_fn_body(pt, decl, type_args, false)
                .ok()
                .flatten()
        });
        if cacheable {
            self.exec
                .specialized_spec_bodies
                .write()
                .expect("specialized_spec_bodies lock poisoned")
                .insert(key, body.clone());
        }
        body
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

pub(crate) fn collect_return_reachability_targets(
    file: &OwnedFileHir,
    mut expr: OwnedExprId,
) -> Vec<(OwnedExprId, fcu::SourceSpan, bool)> {
    let mut out = Vec::new();
    let mut inside_error = false;
    for _ in 0..8 {
        if expr.is_none() {
            break;
        }
        let node = file.expr(expr);
        match &node.kind {
            OwnedExprKind::ReachabilityQualifiedType { targets, inner } => {
                for &t in targets {
                    out.push((t, file.expr(t).span, inside_error));
                }
                expr = *inner;
            }
            OwnedExprKind::ErrorQualifiedType(_, res) => {
                inside_error = true;
                expr = *res;
            }
            OwnedExprKind::EffectQualifiedType(_, res) => {
                expr = *res;
            }
            _ => break,
        }
    }
    out
}

/// P3 finite default supplier termination check: reject optional parameter defaults that invoke
/// a directly or mutually recursive function lacking a `decreases` termination measure.
fn check_default_supplier_termination(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    file: &OwnedFileHir,
    expr: OwnedExprId,
) -> ElabResult<()> {
    fn collect_called_decls(
        pt: &mut PerThread<'_>,
        file: &OwnedFileHir,
        expr: OwnedExprId,
        out: &mut Vec<(DeclId, fcu::SourceSpan)>,
        depth: u32,
    ) {
        if depth > 16 || expr.is_none() {
            return;
        }
        let node = file.expr(expr);
        match &node.kind {
            OwnedExprKind::Application(head, args)
            | OwnedExprKind::ExtendedApplication(head, args)
            | OwnedExprKind::NFApplication(head, args) => {
                if !matches!(file.expr(*head).kind, OwnedExprKind::Projection(..)) {
                    if let Some(d) = crate::sigs::resolve_expr_to_decl(pt, file, *head) {
                        out.push((d, node.span));
                    }
                }
                collect_called_decls(pt, file, *head, out, depth + 1);
                for a in args {
                    let ae = match a {
                        crate::hir_repr::OwnedArg::Positional(e)
                        | crate::hir_repr::OwnedArg::Named(_, e)
                        | crate::hir_repr::OwnedArg::Property(_, e)
                        | crate::hir_repr::OwnedArg::Implicit(e)
                        | crate::hir_repr::OwnedArg::Expand(e)
                        | crate::hir_repr::OwnedArg::PostLambda(e) => *e,
                    };
                    collect_called_decls(pt, file, ae, out, depth + 1);
                }
            }
            OwnedExprKind::Binary(_, l, r) => {
                collect_called_decls(pt, file, *l, out, depth + 1);
                collect_called_decls(pt, file, *r, out, depth + 1);
            }
            OwnedExprKind::Unary(_, x)
            | OwnedExprKind::Semi(x)
            | OwnedExprKind::Return(Some(x)) => {
                collect_called_decls(pt, file, *x, out, depth + 1);
            }
            OwnedExprKind::Block(b) => {
                for &s in &b.stmts {
                    collect_called_decls(pt, file, s, out, depth + 1);
                }
                if let Some(t) = b.expr {
                    collect_called_decls(pt, file, t, out, depth + 1);
                }
            }
            OwnedExprKind::If(cond, then_blk, else_expr) => {
                collect_called_decls(pt, file, *cond, out, depth + 1);
                for &s in &then_blk.stmts {
                    collect_called_decls(pt, file, s, out, depth + 1);
                }
                if let Some(t) = then_blk.expr {
                    collect_called_decls(pt, file, t, out, depth + 1);
                }
                if let Some(e) = else_expr {
                    collect_called_decls(pt, file, *e, out, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn callee_may_diverge(
        exec: &FcuElabExecutor,
        pt: &mut PerThread<'_>,
        callee: DeclId,
        stack: &mut Vec<DeclId>,
    ) -> bool {
        if stack.contains(&callee) {
            return true;
        }
        if stack.len() > 8 {
            return false;
        }
        let Some((cfile, citem)) = exec.load_decl_hir(pt.fcu, callee) else {
            return false;
        };
        let OwnedItemKind::Fn(csig, cbody_id) = &citem.kind else {
            return false;
        };
        if csig.modifiers.is_comptime {
            return false;
        }
        let has_decreases = csig
            .clause_constraints
            .iter()
            .any(|c| matches!(c.kind, OwnedClauseConstraintKind::Decreases(_)));
        if has_decreases {
            return false;
        }
        stack.push(callee);
        let mut inner_calls = Vec::new();
        collect_called_decls(pt, &cfile, cfile.body(*cbody_id).value, &mut inner_calls, 0);
        let diverges = inner_calls
            .into_iter()
            .any(|(next_d, _)| callee_may_diverge(exec, pt, next_d, stack));
        stack.pop();
        diverges
    }

    let mut calls = Vec::new();
    collect_called_decls(elab.pt, file, expr, &mut calls, 0);
    for (callee_decl, cspan) in calls {
        let mut stack = Vec::new();
        if callee_may_diverge(exec, elab.pt, callee_decl, &mut stack) {
            let name = elab
                .pt
                .fcu
                .decls
                .meta(callee_decl)
                .map(|m| elab.pool().sym_str(m.name).to_string())
                .unwrap_or_else(|| format!("fn#{}", callee_decl.0));
            let diag = elab.emit_error(
                cspan,
                Some(2254),
                format!(
                    "default argument supplier `{name}` may diverge without `decreases` (violates P3 termination/stability)"
                ),
            );
            return Err(ElabError::Failed(diag));
        }
    }
    Ok(())
}

fn unpack_fn_sig_types(pool: &semantic_pool::SemanticPool, sig: TermId) -> (Vec<TermId>, TermId) {
    let mut cur = sig;
    loop {
        match pool.view(cur) {
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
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

pub(crate) fn remap_staged_decls_in_term(
    pool: &semantic_pool::SemanticPool,
    tid: fcu::ThreadId,
    term: TermId,
    map: &rustc_hash::FxHashMap<DeclId, DeclId>,
) -> TermId {
    match pool.view(term) {
        TermData::Nominal { decl, args } => {
            let new_decl = map.get(&decl).copied().unwrap_or(decl);
            let mut new_args: smallvec::SmallVec<[TermId; 8]> =
                smallvec::SmallVec::with_capacity(args.len());
            let mut changed = new_decl != decl;
            for a in args {
                let na = remap_staged_decls_in_term(pool, tid, a, map);
                if na != a {
                    changed = true;
                }
                new_args.push(na);
            }
            if changed {
                pool.intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: new_decl,
                        args: &new_args,
                    },
                )
            } else {
                term
            }
        }
        TermData::NormalForm { head, sort, args } => {
            let new_head = map.get(&head).copied().unwrap_or(head);
            let mut new_args: smallvec::SmallVec<[TermId; 8]> =
                smallvec::SmallVec::with_capacity(args.len());
            let mut changed = new_head != head;
            for a in args {
                let na = remap_staged_decls_in_term(pool, tid, a, map);
                if na != a {
                    changed = true;
                }
                new_args.push(na);
            }
            if changed {
                pool.intern_term(
                    tid,
                    &TermKey::NormalForm {
                        head: new_head,
                        sort,
                        args: &new_args,
                    },
                )
            } else {
                term
            }
        }
        TermData::Pointer(inner) => {
            let ni = remap_staged_decls_in_term(pool, tid, inner, map);
            if ni != inner {
                pool.intern_term(tid, &TermKey::Pointer(ni))
            } else {
                term
            }
        }
        TermData::Optional(inner) => {
            let ni = remap_staged_decls_in_term(pool, tid, inner, map);
            if ni != inner {
                pool.intern_term(tid, &TermKey::Optional(ni))
            } else {
                term
            }
        }
        TermData::Tuple(elems) => {
            let mut new_elems: smallvec::SmallVec<[TermId; 8]> =
                smallvec::SmallVec::with_capacity(elems.len());
            let mut changed = false;
            for e in elems {
                let ne = remap_staged_decls_in_term(pool, tid, e, map);
                if ne != e {
                    changed = true;
                }
                new_elems.push(ne);
            }
            if changed {
                pool.intern_term(tid, &TermKey::Tuple(&new_elems))
            } else {
                term
            }
        }
        _ => term,
    }
}

pub(crate) fn term_mentions_clause_indices(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    target_depth: u32,
    indices: &[u32],
    rec_depth: u32,
) -> bool {
    if term.is_preinterned() || indices.is_empty() || rec_depth > 16 {
        return false;
    }
    match pool.view(term) {
        TermData::Bound { depth, index, .. } => depth == target_depth && indices.contains(&index),
        TermData::Pointer(t)
        | TermData::Optional(t)
        | TermData::Lift(t)
        | TermData::PureFunction(t)
        | TermData::UnsafeFunction(t)
        | TermData::ComptimeFunction(t)
        | TermData::AbiFunction { inner: t, .. }
        | TermData::NormalFormFunction { inner: t, .. } => {
            term_mentions_clause_indices(pool, t, target_depth, indices, rec_depth + 1)
        }
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::Tuple(args)
        | TermData::ValTuple(args) => args
            .into_iter()
            .any(|a| term_mentions_clause_indices(pool, a, target_depth, indices, rec_depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => {
            fields.into_iter().any(|(_, f)| {
                term_mentions_clause_indices(pool, f, target_depth, indices, rec_depth + 1)
            })
        }
        TermData::ValNominal { ty, fields, .. } => {
            term_mentions_clause_indices(pool, ty, target_depth, indices, rec_depth + 1)
                || fields.into_iter().any(|f| {
                    term_mentions_clause_indices(pool, f, target_depth, indices, rec_depth + 1)
                })
        }
        TermData::ValListConcat { ty, parts } => {
            term_mentions_clause_indices(pool, ty, target_depth, indices, rec_depth + 1)
                || parts.into_iter().any(|p| {
                    term_mentions_clause_indices(pool, p, target_depth, indices, rec_depth + 1)
                })
        }
        TermData::ValOptional { ty, value } => {
            term_mentions_clause_indices(pool, ty, target_depth, indices, rec_depth + 1)
                || value.is_some_and(|v| {
                    term_mentions_clause_indices(pool, v, target_depth, indices, rec_depth + 1)
                })
        }
        TermData::ValError { ty, label, value } => {
            term_mentions_clause_indices(pool, ty, target_depth, indices, rec_depth + 1)
                || label.is_some_and(|l| {
                    term_mentions_clause_indices(pool, l, target_depth, indices, rec_depth + 1)
                })
                || term_mentions_clause_indices(pool, value, target_depth, indices, rec_depth + 1)
        }
        TermData::RuntimeField { base, .. }
        | TermData::RefinedTrait { base, .. }
        | TermData::RefinedCallback { base, .. } => {
            term_mentions_clause_indices(pool, base, target_depth, indices, rec_depth + 1)
        }
        TermData::ErrorResult { errors, result } => {
            term_mentions_clause_indices(pool, result, target_depth, indices, rec_depth + 1)
                || errors.into_iter().any(|e| {
                    term_mentions_clause_indices(pool, e, target_depth, indices, rec_depth + 1)
                })
        }
        TermData::DeferredErrorResult { errors, result, .. } => {
            term_mentions_clause_indices(pool, result, target_depth, indices, rec_depth + 1)
                || term_mentions_clause_indices(pool, errors, target_depth, indices, rec_depth + 1)
        }
        TermData::Computation { effects, result } => {
            term_mentions_clause_indices(pool, result, target_depth, indices, rec_depth + 1)
                || effects.into_iter().any(|e| {
                    e.args.into_iter().any(|a| {
                        term_mentions_clause_indices(pool, a, target_depth, indices, rec_depth + 1)
                    })
                })
        }
        TermData::ComptimeCall { args, .. } => args
            .into_iter()
            .any(|a| term_mentions_clause_indices(pool, a, target_depth, indices, rec_depth + 1)),
        TermData::Function { params, result } => {
            let next_d = target_depth.saturating_add(1);
            term_mentions_clause_indices(pool, result, next_d, indices, rec_depth + 1)
                || params.into_iter().any(|p| {
                    term_mentions_clause_indices(pool, p.ty, next_d, indices, rec_depth + 1)
                })
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            term_mentions_clause_indices(pool, signature, target_depth, indices, rec_depth + 1)
                || environment.into_iter().any(|e| {
                    term_mentions_clause_indices(pool, e, target_depth, indices, rec_depth + 1)
                })
        }
        TermData::ContextualClosure { context, signature } => {
            term_mentions_clause_indices(pool, signature, target_depth, indices, rec_depth + 1)
                || term_mentions_clause_indices(pool, context, target_depth, indices, rec_depth + 1)
        }
        _ => false,
    }
}

fn term_contains_any_type(pool: &semantic_pool::SemanticPool, term: TermId, depth: u32) -> bool {
    if term == TermId::ANY_TYPE {
        return true;
    }
    if depth > 8 {
        return false;
    }
    match pool.view(term) {
        TermData::Pointer(inner) | TermData::Optional(inner) | TermData::Lift(inner) => {
            term_contains_any_type(pool, inner, depth + 1)
        }
        TermData::Tuple(elems) => elems
            .into_iter()
            .any(|e| term_contains_any_type(pool, e, depth + 1)),
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
            .into_iter()
            .any(|a| term_contains_any_type(pool, a, depth + 1)),
        TermData::ValTuple(items) => items
            .into_iter()
            .any(|a| term_contains_any_type(pool, a, depth + 1)),
        TermData::ValListConcat { parts, .. } => parts
            .into_iter()
            .any(|a| term_contains_any_type(pool, a, depth + 1)),
        TermData::RefinedTrait { base, .. } | TermData::RefinedCallback { base, .. } => {
            term_contains_any_type(pool, base, depth + 1)
        }
        _ => false,
    }
}

/// Silence unused import if `BodyIrBuilder` / `AnalUnitId` are referenced via helpers.
const _: Option<(AnalUnitId, BodyIrBuilder)> = None;
