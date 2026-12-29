//! On-demand `ComptimeHost` trait and default [`FcuComptimeHost`] wired directly to
//! `Fcu` + `PerThread<'fcu>` + `UnitExecutor` with automatic `DepGraph` edge recording
//! (`03-body-ir-and-comptime.md` §三.4).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use body_ir::BodyIr;
use comptime_runtime::invoke::HostSandboxConfig;
use fcu::{
    AliasDefData, AssociatedRecipeData, ConstValData, DeclAttrBits, DeclMeta, DeclSigData,
    Dependee, Fcu, FileId, FnVerificationSummary, GeneratorData, ImplHeaderData, NominalHeaderData,
    NominalLayoutData, PackageId, PerThread, SourceSpan, TraitHeaderData, TypeHeadKey,
    TypeHeadKind, UnitExecutor, VerifyKey,
};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use semantic_pool::{
    DeclId, GlobalRuntimeId, NormalFormRole, RawTag, SemanticPool, SymId, TargetData, TermData,
    TermId, ThreadId,
};

use crate::bytecode::BytecodeCache;
use crate::cont::{HostObserve, HostRequest};
use crate::error::{VmError, VmResult};
use crate::jit::ComptimeJitEngine;
use crate::memo::MemoDepStore;

/// Read-only parameter descriptor exposed via compiler-issued `IIR.AccessToken`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IirParamSnapshot {
    pub name: String,
    pub type_name: String,
}

/// Frozen read-only snapshot of a lowered `IirUnit` registered for the duration of
/// an active `^attrs.compilation.pipeline` callback invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IirFuncSnapshot {
    pub handle_id: u64,
    pub decl_id: DeclId,
    pub name: String,
    pub symbol: String,
    pub params: Vec<IirParamSnapshot>,
    pub return_type: String,
    pub op_count: usize,
    pub block_count: usize,
    pub body_sexpr: String,
    pub is_frozen: bool,
}

/// Custom external artifact emitted by a `^attrs.compilation.pipeline` callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineArtifact {
    pub func_handle_id: u64,
    pub func_name: String,
    pub kind: String,
    pub name: String,
    pub content: String,
}

/// Abstract on-demand semantic host consumed by [`crate::vm::ComptimeVm`].
///
/// Every cross-declaration read goes through `ensure_*` methods so `FcuComptimeHost`
/// automatically invokes `PerThread::ensure_*` (single-flight + cycle detection) and
/// records exact `DepGraph` `Dependee` edges.
pub trait ComptimeHost {
    fn pool(&self) -> &SemanticPool;

    fn tid(&self) -> ThreadId;

    fn fcu(&self) -> Option<&Fcu> {
        None
    }

    fn target_data(&self) -> TargetData {
        TargetData::x86_64()
    }

    /// Pointer width and continuation ABI both affect target-sensitive reflection.
    fn target_tag(&self) -> u16 {
        let abi = self
            .fcu()
            .and_then(Fcu::continuation_stack_layout)
            .map_or(0, |layout| layout.context_save_bytes as u16);
        (abi << 8) | self.target_data().pointer_bits() as u16
    }

    /// Record a fine-grained `Dependee` edge (also used when replaying memoized deps).
    fn record_dep(&mut self, dependee: Dependee);

    fn ensure_decl_meta(&mut self, decl: DeclId) -> VmResult<DeclMeta>;

    fn ensure_decl_sig(&mut self, decl: DeclId) -> VmResult<DeclSigData>;

    /// Hosts without an active elaborator preserve residual projections.
    fn normalize_projection(&mut self, term: TermId) -> VmResult<TermId> {
        Ok(term)
    }

    fn form_nominal_type(
        &mut self,
        _decl: DeclId,
        _inputs: &[fcu::NominalInput],
    ) -> VmResult<TermId> {
        Err(VmError::TypeMismatch {
            expected: "nominal type",
            detail: "this host cannot check nominal formation".into(),
        })
    }

    fn ensure_decl_attrs(&mut self, decl: DeclId) -> VmResult<DeclAttrBits>;

    fn ensure_comptime_body(&mut self, decl: DeclId) -> VmResult<Arc<BodyIr>>;

    /// Enable or disable the Proposal 0002 Tier-1 sandbox mode permitting
    /// `meta.runtime.invoke_fn` to load runtime function bodies under fuel limits.
    fn set_runtime_invoke_sandbox(&mut self, _enabled: bool) {}

    /// Returns `true` when executing inside a Proposal 0002 Tier-1 sandbox.
    fn is_runtime_invoke_sandbox(&self) -> bool {
        false
    }

    /// Returns `true` when `meta.definitions` item synthesis is allowed in the current phase.
    fn allows_item_synthesis(&self) -> bool {
        !self.is_runtime_invoke_sandbox()
    }

    /// Compiler-enforced deterministic sandbox configuration for `meta.runtime.invoke*`.
    fn runtime_invoke_sandbox_config(&self) -> HostSandboxConfig {
        HostSandboxConfig::default()
    }

    /// Lookup a live, compiler-minted frozen function IIR snapshot for `handle_id`.
    /// Returns `None` for unknown, forged, or revoked handles.
    fn lookup_iir_func_snapshot(&self, _handle_id: u64) -> Option<IirFuncSnapshot> {
        None
    }

    /// Record a custom external artifact emitted by an active `^attrs.compilation.pipeline` callback.
    /// Returns `false` if `artifact.func_handle_id` is not an active compiler-issued handle.
    fn emit_pipeline_artifact(&mut self, _artifact: PipelineArtifact) -> bool {
        false
    }

    /// Content hash of a declaration's source/body for `meta.runtime.invoke` Early Cutoff caching.
    fn decl_code_hash(&mut self, decl: DeclId) -> [u8; 32] {
        let mut h = flurry_hash::Sha256::new();
        h.update(b"FLURRY-DECL-HASH:");
        h.update(&decl.0.to_le_bytes());
        if let Some(p) = self.decl_path(decl) {
            h.update(p.as_bytes());
        }
        h.finalize()
    }

    fn ensure_specialized_comptime_body(
        &mut self,
        _decl: DeclId,
        _type_args: &[TermId],
    ) -> VmResult<Option<Arc<BodyIr>>> {
        Ok(None)
    }

    fn ensure_const_val(&mut self, decl: DeclId) -> VmResult<ConstValData>;

    fn ensure_nominal_header(&mut self, decl: DeclId) -> VmResult<NominalHeaderData>;

    fn ensure_nominal_layout(&mut self, decl: DeclId) -> VmResult<NominalLayoutData>;

    fn ensure_alias_def(&mut self, decl: DeclId) -> VmResult<AliasDefData>;

    fn ensure_trait_header(&mut self, decl: DeclId) -> VmResult<TraitHeaderData>;

    fn ensure_impl_bucket(&mut self, trait_id: DeclId, head: TypeHeadKey) -> VmResult<Vec<DeclId>>;

    fn ensure_impl_header(&mut self, impl_decl: DeclId) -> VmResult<ImplHeaderData>;

    fn ensure_trait_assoc(&mut self, decl: DeclId) -> VmResult<AssociatedRecipeData>;

    fn ensure_fn_verify(&mut self, decl: DeclId) -> VmResult<FnVerificationSummary>;

    fn ensure_code_generator(&mut self, decl: DeclId) -> VmResult<GeneratorData>;

    fn ensure_pattern_generator(&mut self, decl: DeclId) -> VmResult<GeneratorData>;

    fn decl_path(&self, _decl: DeclId) -> Option<String> {
        None
    }

    /// Return canonical package `(name, version)` metadata for `pkg`.
    ///
    /// Used by `TypeIdWorld` so ABI `type_id` fingerprints depend on canonical package
    /// identity and SemVer rather than build-local `PackageId` numbers.
    fn package_metadata(&self, _pkg: PackageId) -> Option<(String, String)> {
        None
    }

    /// Return the human-readable source file path for `file` when available.
    fn source_file_path(&self, _file: FileId) -> Option<String> {
        None
    }

    fn decl_reflection_span(&self, _decl: DeclId) -> Option<(FileId, SourceSpan)> {
        None
    }

    fn member_spans(&self, _decl: DeclId) -> Option<Vec<(FileId, SourceSpan)>> {
        None
    }

    fn enum_variant_field_spans(&self, _decl: DeclId) -> Option<Vec<Vec<(FileId, SourceSpan)>>> {
        None
    }

    fn normal_form_role(&mut self, _head: DeclId) -> Option<NormalFormRole> {
        None
    }

    fn has_option_case_impl(&mut self, _ty: TermId) -> bool {
        false
    }

    fn decl_attr_object(&self, _decl: DeclId) -> Option<TermId> {
        None
    }

    fn member_attr_objects(&self, _decl: DeclId) -> Option<Vec<TermId>> {
        None
    }

    fn member_default_values(&self, _decl: DeclId) -> Option<Vec<Option<TermId>>> {
        None
    }

    fn global_runtime_digest(&self, origin: GlobalRuntimeId) -> Option<[u8; 32]> {
        self.pool().global_runtime_digest(origin)
    }

    fn read_build_config(&mut self, _pkg: PackageId, _key: SymId) -> Option<SymId> {
        None
    }

    fn bytecode_cache(&self) -> Option<&BytecodeCache> {
        None
    }

    fn memo_dep_store(&self) -> Option<&MemoDepStore> {
        None
    }

    fn jit_engine(&self) -> Option<&ComptimeJitEngine> {
        None
    }

    /// Query the host elaborator for an observation that may suspend execution cleanly
    /// until `UnitElab`'s `GoalQueue` resolves an inference variable, sibling argument,
    /// trait obligation, or pending declaration.
    fn observe_host_request(&mut self, request: &HostRequest) -> HostObserve {
        HostObserve::Suspend(request.clone())
    }

    /// Resolve a trait method implementation `DeclId` for `(interface, member, subject)`.
    fn resolve_trait_method(
        &mut self,
        interface: DeclId,
        member: DeclId,
        subject: TermId,
    ) -> VmResult<Option<DeclId>> {
        let raw_head = type_head_key_for_term(self.pool(), subject);
        let head = self
            .fcu()
            .map_or(raw_head, |f| f.canonicalize_type_head(raw_head));
        let candidates = self.ensure_impl_bucket(interface, head)?;
        let member_name = self.ensure_decl_meta(member).ok().map(|m| m.name);

        let mut matched_impl = false;
        let mut fallback_method: Option<DeclId> = None;
        for impl_decl in candidates {
            let hdr = self.ensure_impl_header(impl_decl)?;
            if hdr.trait_decl != interface {
                continue;
            }
            let subject_matches = hdr.subject == subject
                || hdr.subject == TermId::ANY_TYPE
                || matches!(
                    (self.pool().view(hdr.subject), self.pool().view(subject)),
                    (
                        TermData::Nominal { decl: d1, .. },
                        TermData::Nominal { decl: d2, .. }
                    ) if d1 == d2
                )
                || matches!(
                    (self.pool().view(hdr.subject), self.pool().view(subject)),
                    (
                        TermData::NormalForm { head: h1, .. },
                        TermData::NormalForm { head: h2, .. }
                    ) if h1 == h2
                )
                || matches!(
                    (self.pool().view(hdr.subject), self.pool().view(subject)),
                    (
                        TermData::NormalForm { head: h1, .. },
                        TermData::Primitive(semantic_pool::Primitive::BitVec(_))
                    ) if self.fcu().is_some_and(|f| f.decls.is_builtin_bitvec(h1))
                );
            if !subject_matches {
                continue;
            }
            matched_impl = true;
            let methods: Vec<u32> = self.pool().extra_slice(hdr.methods).to_vec();
            for m_raw in methods {
                let m_decl = DeclId(m_raw);
                let name_matches = m_decl == member
                    || member_name.is_some_and(|expected_name| {
                        self.ensure_decl_meta(m_decl)
                            .is_ok_and(|meta| meta.name == expected_name)
                    });
                if !name_matches {
                    continue;
                }
                // In two-phase traits (`impl` + `comptime impl`), prefer the comptime-callable
                // implementation over a runtime-only sibling impl.
                if self.ensure_comptime_body(m_decl).is_ok() {
                    return Ok(Some(m_decl));
                }
                if fallback_method.is_none() {
                    fallback_method = Some(m_decl);
                }
            }
        }
        if let Some(m_decl) = fallback_method {
            return Ok(Some(m_decl));
        }
        // If a matching `impl` was found for `(interface, subject)` and `member` was not
        // overridden, inherit the trait's default method implementation!
        if matched_impl && self.ensure_comptime_body(member).is_ok() {
            return Ok(Some(member));
        }
        Ok(None)
    }

    /// Resolve an associated value (`Op::AssociatedValue`) for `(interface, member, subject)`.
    fn resolve_associated_value(
        &mut self,
        interface: DeclId,
        member: DeclId,
        subject: TermId,
    ) -> VmResult<Option<AssociatedRecipeData>> {
        let raw_head = type_head_key_for_term(self.pool(), subject);
        let head = self
            .fcu()
            .map_or(raw_head, |f| f.canonicalize_type_head(raw_head));
        let candidates = self.ensure_impl_bucket(interface, head)?;
        for impl_decl in candidates {
            let hdr = self.ensure_impl_header(impl_decl)?;
            if hdr.trait_decl != interface {
                continue;
            }
            let subject_matches = hdr.subject == subject
                || hdr.subject == TermId::ANY_TYPE
                || matches!(
                    (self.pool().view(hdr.subject), self.pool().view(subject)),
                    (
                        TermData::Nominal { decl: d1, .. },
                        TermData::Nominal { decl: d2, .. }
                    ) if d1 == d2
                )
                || matches!(
                    (self.pool().view(hdr.subject), self.pool().view(subject)),
                    (
                        TermData::NormalForm { head: h1, .. },
                        TermData::Primitive(semantic_pool::Primitive::BitVec(_))
                    ) if self.fcu().is_some_and(|f| f.decls.is_builtin_bitvec(h1))
                );
            if !subject_matches {
                continue;
            }
            let recipes: Vec<u32> = self.pool().extra_slice(hdr.assoc_recipes).to_vec();
            for r_raw in recipes {
                let recipe_decl = DeclId(r_raw);
                let recipe = self.ensure_trait_assoc(recipe_decl)?;
                if recipe.member_decl == member {
                    return Ok(Some(recipe));
                }
            }
        }
        Ok(None)
    }
}

/// Shared concurrent runtime services owned alongside an `Fcu` for `ComptimeVm` execution:
/// Tier-1 compiled bytecode cache, transitive memo dependency store, and normal-form role table.
pub struct ComptimeServices {
    pub bytecode_cache: BytecodeCache,
    pub memo_deps: MemoDepStore,
    pub jit: ComptimeJitEngine,
    nf_roles: RwLock<FxHashMap<DeclId, NormalFormRole>>,
    decl_attr_objects: RwLock<FxHashMap<DeclId, TermId>>,
    member_attr_objects: RwLock<FxHashMap<DeclId, Vec<TermId>>>,
    member_default_values: RwLock<FxHashMap<DeclId, Vec<Option<TermId>>>>,
    member_spans: RwLock<FxHashMap<DeclId, Vec<(FileId, SourceSpan)>>>,
    enum_variant_field_spans: RwLock<FxHashMap<DeclId, Vec<Vec<(FileId, SourceSpan)>>>>,
    pipeline_snapshots: RwLock<FxHashMap<u64, IirFuncSnapshot>>,
    pipeline_artifacts: RwLock<Vec<PipelineArtifact>>,
    next_iir_handle_id: AtomicU64,
    runtime_invoke_sandbox: RwLock<HostSandboxConfig>,
}

impl Default for ComptimeServices {
    fn default() -> Self {
        Self::new()
    }
}

impl ComptimeServices {
    pub fn new() -> Self {
        Self {
            bytecode_cache: BytecodeCache::new(),
            memo_deps: MemoDepStore::new(),
            jit: ComptimeJitEngine::default(),
            nf_roles: RwLock::new(FxHashMap::default()),
            decl_attr_objects: RwLock::new(FxHashMap::default()),
            member_attr_objects: RwLock::new(FxHashMap::default()),
            member_default_values: RwLock::new(FxHashMap::default()),
            member_spans: RwLock::new(FxHashMap::default()),
            enum_variant_field_spans: RwLock::new(FxHashMap::default()),
            pipeline_snapshots: RwLock::new(FxHashMap::default()),
            pipeline_artifacts: RwLock::new(Vec::new()),
            next_iir_handle_id: AtomicU64::new(1),
            runtime_invoke_sandbox: RwLock::new(HostSandboxConfig::default()),
        }
    }

    /// Mint a fresh non-zero compiler-issued IIR handle ID and register its frozen snapshot.
    pub fn register_iir_func_snapshot(&self, mut snapshot: IirFuncSnapshot) -> u64 {
        let id = self.next_iir_handle_id.fetch_add(1, Ordering::Relaxed);
        snapshot.handle_id = id;
        self.pipeline_snapshots.write().insert(id, snapshot);
        id
    }

    /// Revoke a previously minted IIR handle so stale tokens cannot inspect IIR after task exit.
    pub fn revoke_iir_func_snapshot(&self, handle_id: u64) {
        self.pipeline_snapshots.write().remove(&handle_id);
    }

    /// Lookup an active compiler-issued IIR snapshot by handle ID.
    pub fn lookup_iir_func_snapshot(&self, handle_id: u64) -> Option<IirFuncSnapshot> {
        if handle_id == 0 {
            return None;
        }
        self.pipeline_snapshots.read().get(&handle_id).cloned()
    }

    /// Record an artifact emitted for an active compiler-issued IIR handle.
    pub fn emit_pipeline_artifact(&self, artifact: PipelineArtifact) -> bool {
        if artifact.func_handle_id == 0 {
            return false;
        }
        let is_live = self
            .pipeline_snapshots
            .read()
            .get(&artifact.func_handle_id)
            .is_some_and(|s| s.is_frozen);
        if !is_live {
            return false;
        }
        self.pipeline_artifacts.write().push(artifact);
        true
    }

    /// Drain all artifacts emitted for `handle_id` (used when committing a successful pipeline task).
    pub fn take_pipeline_artifacts_for_handle(&self, handle_id: u64) -> Vec<PipelineArtifact> {
        let mut guard = self.pipeline_artifacts.write();
        let mut matched = Vec::new();
        let mut kept = Vec::with_capacity(guard.len());
        for art in guard.drain(..) {
            if art.func_handle_id == handle_id {
                matched.push(art);
            } else {
                kept.push(art);
            }
        }
        *guard = kept;
        matched
    }

    /// Discard any staged artifacts emitted for a failed pipeline task.
    pub fn discard_pipeline_artifacts_for_handle(&self, handle_id: u64) {
        self.pipeline_artifacts
            .write()
            .retain(|a| a.func_handle_id != handle_id);
    }

    /// Configure the compiler-enforced Tier-2 sandbox policy for `meta.runtime.invoke*`.
    pub fn set_runtime_invoke_sandbox_config(&self, cfg: HostSandboxConfig) {
        *self.runtime_invoke_sandbox.write() = cfg;
    }

    /// Read the active compiler-enforced Tier-2 sandbox policy.
    pub fn runtime_invoke_sandbox_config(&self) -> HostSandboxConfig {
        self.runtime_invoke_sandbox.read().clone()
    }

    pub fn register_normal_form_role(&self, head: DeclId, role: NormalFormRole) {
        self.nf_roles.write().insert(head, role);
    }

    pub fn normal_form_role(&self, head: DeclId) -> Option<NormalFormRole> {
        self.nf_roles.read().get(&head).copied()
    }

    /// Find a canonical literal constructor without scanning unrelated declarations.
    pub fn normal_form_head(&self, role: NormalFormRole) -> Option<DeclId> {
        self.nf_roles
            .read()
            .iter()
            .filter_map(|(&head, &candidate)| (candidate == role).then_some(head))
            .min_by_key(|head| head.0)
    }

    pub fn register_decl_attr_object(&self, decl: DeclId, obj: TermId) {
        self.decl_attr_objects.write().insert(decl, obj);
    }

    pub fn decl_attr_object(&self, decl: DeclId) -> Option<TermId> {
        self.decl_attr_objects.read().get(&decl).copied()
    }

    pub fn register_member_attr_objects(&self, decl: DeclId, objs: Vec<TermId>) {
        self.member_attr_objects.write().insert(decl, objs);
    }

    pub fn member_attr_objects(&self, decl: DeclId) -> Option<Vec<TermId>> {
        self.member_attr_objects.read().get(&decl).cloned()
    }

    pub fn register_member_default_values(&self, decl: DeclId, defaults: Vec<Option<TermId>>) {
        self.member_default_values.write().insert(decl, defaults);
    }

    pub fn member_default_values(&self, decl: DeclId) -> Option<Vec<Option<TermId>>> {
        self.member_default_values.read().get(&decl).cloned()
    }

    pub fn register_member_spans(&self, decl: DeclId, spans: Vec<(FileId, SourceSpan)>) {
        self.member_spans.write().insert(decl, spans);
    }

    pub fn member_spans(&self, decl: DeclId) -> Option<Vec<(FileId, SourceSpan)>> {
        self.member_spans.read().get(&decl).cloned()
    }

    pub fn register_enum_variant_field_spans(
        &self,
        decl: DeclId,
        spans: Vec<Vec<(FileId, SourceSpan)>>,
    ) {
        self.enum_variant_field_spans.write().insert(decl, spans);
    }

    pub fn enum_variant_field_spans(&self, decl: DeclId) -> Option<Vec<Vec<(FileId, SourceSpan)>>> {
        self.enum_variant_field_spans.read().get(&decl).cloned()
    }
}

/// Default production [`ComptimeHost`] wired directly into [`PerThread<'fcu>`] and [`UnitExecutor`].
///
/// Zero `nir::Package` construction, zero closure cloning, automatic `DepGraph` edge tracking!
pub struct FcuComptimeHost<'pt, 'fcu, E: UnitExecutor> {
    pub pt: &'pt mut PerThread<'fcu>,
    pub exec: &'pt E,
    pub services: Option<&'pt ComptimeServices>,
    /// Optional local dependency tap used by [`crate::vm::ComptimeVm`] when recording
    /// transitive `Dependee`s of a pure memoized call.
    pub(crate) memo_dep_tap: Option<Vec<Dependee>>,
    pub(crate) allow_runtime_invoke: bool,
}

impl<'pt, 'fcu, E: UnitExecutor> FcuComptimeHost<'pt, 'fcu, E> {
    pub fn new(pt: &'pt mut PerThread<'fcu>, exec: &'pt E) -> Self {
        Self {
            pt,
            exec,
            services: None,
            memo_dep_tap: None,
            allow_runtime_invoke: false,
        }
    }

    pub fn with_services(
        pt: &'pt mut PerThread<'fcu>,
        exec: &'pt E,
        services: &'pt ComptimeServices,
    ) -> Self {
        Self {
            pt,
            exec,
            services: Some(services),
            memo_dep_tap: None,
            allow_runtime_invoke: false,
        }
    }

    #[inline]
    fn tap_dep(&mut self, dep: Dependee) {
        if let Some(ref mut tap) = self.memo_dep_tap {
            tap.push(dep);
        }
    }
}

impl<E: UnitExecutor> ComptimeHost for FcuComptimeHost<'_, '_, E> {
    #[inline]
    fn pool(&self) -> &SemanticPool {
        &self.pt.fcu.pool
    }

    #[inline]
    fn tid(&self) -> ThreadId {
        self.pt.tid
    }

    #[inline]
    fn fcu(&self) -> Option<&Fcu> {
        Some(self.pt.fcu)
    }

    #[inline]
    fn target_data(&self) -> TargetData {
        TargetData::for_arch_os(
            &self.pt.fcu.target_arch,
            &self.pt.fcu.target_os,
            self.pt.fcu.target_pointer_bits,
        )
        .unwrap_or_else(|_| TargetData::x86_64())
    }

    #[inline]
    fn record_dep(&mut self, dependee: Dependee) {
        self.tap_dep(dependee);
        self.pt.record_dep(dependee);
    }

    fn ensure_decl_meta(&mut self, decl: DeclId) -> VmResult<DeclMeta> {
        self.pt
            .fcu
            .decls
            .meta(decl)
            .copied()
            .ok_or(VmError::UnresolvedDecl(decl))
    }

    fn ensure_decl_sig(&mut self, decl: DeclId) -> VmResult<DeclSigData> {
        self.tap_dep(Dependee::DeclSig(decl));
        Ok(*self.pt.ensure_decl_sig(decl, self.exec)?)
    }

    fn normalize_projection(&mut self, term: TermId) -> VmResult<TermId> {
        let TermData::AssociatedType {
            interface, subject, ..
        } = self.pool().view(term)
        else {
            return Ok(term);
        };
        // Use the elaborator's selection and substitution rules. Ensuring the
        // implementation set also records dependencies for concrete and blanket impls.
        self.pt
            .ensure_trait_impl_headers_for_term(interface, subject, self.exec);
        Ok(self.exec.normalize_term(self.pt, term))
    }

    fn form_nominal_type(
        &mut self,
        decl: DeclId,
        inputs: &[fcu::NominalInput],
    ) -> VmResult<TermId> {
        self.tap_dep(Dependee::DeclSig(decl));
        self.exec
            .form_nominal_type(self.pt, decl, inputs)
            .map_err(|detail| VmError::TypeMismatch {
                expected: "valid nominal application",
                detail,
            })
    }

    fn ensure_decl_attrs(&mut self, decl: DeclId) -> VmResult<DeclAttrBits> {
        self.tap_dep(Dependee::DeclSig(decl));
        Ok(self.pt.ensure_decl_attrs(decl, self.exec)?)
    }

    fn set_runtime_invoke_sandbox(&mut self, enabled: bool) {
        self.allow_runtime_invoke = enabled;
    }

    fn is_runtime_invoke_sandbox(&self) -> bool {
        self.allow_runtime_invoke
    }

    fn runtime_invoke_sandbox_config(&self) -> HostSandboxConfig {
        self.services
            .map(|s| s.runtime_invoke_sandbox_config())
            .unwrap_or_default()
    }

    fn lookup_iir_func_snapshot(&self, handle_id: u64) -> Option<IirFuncSnapshot> {
        self.services
            .and_then(|s| s.lookup_iir_func_snapshot(handle_id))
    }

    fn emit_pipeline_artifact(&mut self, artifact: PipelineArtifact) -> bool {
        self.services
            .is_some_and(|s| s.emit_pipeline_artifact(artifact))
    }

    fn decl_code_hash(&mut self, decl: DeclId) -> [u8; 32] {
        self.tap_dep(Dependee::SrcBodyHash(decl));
        let mut h = flurry_hash::Sha256::new();
        h.update(b"FLURRY-DECL-CODE-V1:");
        if let Some(p) = self.decl_path(decl) {
            h.update(p.as_bytes());
        } else {
            h.update(&decl.0.to_le_bytes());
        }
        if let Ok(handle) = self.pt.ensure_comptime_body(decl, self.exec)
            && let Some(body) = self.pt.fcu.body_store.get(handle)
        {
            h.update(&(body.ops.len() as u64).to_le_bytes());
            h.update(&(body.locals.len() as u64).to_le_bytes());
            h.update(&body.root.0.to_le_bytes());
            for (&op, &d) in body.ops.iter().zip(body.data.iter()) {
                h.update(&op.0.to_le_bytes());
                h.update(&d.to_le_bytes());
            }
        }
        h.finalize()
    }

    fn ensure_comptime_body(&mut self, decl: DeclId) -> VmResult<Arc<BodyIr>> {
        self.tap_dep(Dependee::SrcBodyHash(decl));
        // Enforce phase boundary deterministically before loading any `BodyIr` so the
        // comptime VM can never execute an ordinary runtime function or race with
        // `FnVerify` dropping runtime bodies on parallel worker threads — unless explicitly
        // authorized inside a Proposal 0002 `meta.runtime.invoke_fn` Tier-1 sandbox.
        if !self.allow_runtime_invoke
            && let Some(meta) = self.pt.fcu.decls.meta(decl).copied()
        {
            let is_fn_like = matches!(meta.kind, fcu::DeclKind::Function | fcu::DeclKind::Method);
            if is_fn_like && !meta.flags.contains(fcu::DeclFlags::IS_COMPTIME) {
                let mut is_ct_sig = false;
                if let Ok(sig) = self.pt.ensure_decl_sig(decl, self.exec).copied() {
                    if sig.attrs.contains(DeclAttrBits::PURE_COMPTIME) {
                        is_ct_sig = true;
                    } else {
                        let mut cur = sig.sig;
                        for _ in 0..4 {
                            match self.pt.fcu.pool.view(cur) {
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
                    return Err(VmError::PhaseMismatch {
                        op: "call",
                        detail: "cannot call runtime function from comptime context",
                    });
                }
            }
        }
        let handle = self.pt.ensure_comptime_body(decl, self.exec)?;
        let body = self
            .pt
            .fcu
            .body_store
            .get(handle)
            .ok_or(VmError::UnresolvedDecl(decl))?;
        if !self.allow_runtime_invoke
            && body.header.phase() == Some(body_ir::FunctionPhase::Runtime)
        {
            return Err(VmError::PhaseMismatch {
                op: "call",
                detail: "cannot call runtime function from comptime context",
            });
        }
        Ok(body)
    }

    fn ensure_specialized_comptime_body(
        &mut self,
        decl: DeclId,
        type_args: &[TermId],
    ) -> VmResult<Option<Arc<BodyIr>>> {
        if type_args.is_empty() {
            return Ok(None);
        }
        match self
            .exec
            .elaborate_specialized_comptime_body(self.pt, decl, type_args)
        {
            Ok(Some(body)) => {
                if body.header.phase() == Some(body_ir::FunctionPhase::Runtime) {
                    return Ok(None);
                }
                Ok(Some(body))
            }
            Ok(None) => Ok(None),
            Err(_) => Ok(None),
        }
    }

    fn ensure_const_val(&mut self, decl: DeclId) -> VmResult<ConstValData> {
        self.tap_dep(Dependee::ConstVal(decl));
        Ok(self.pt.ensure_const_val(decl, self.exec)?)
    }

    fn ensure_nominal_header(&mut self, decl: DeclId) -> VmResult<NominalHeaderData> {
        self.tap_dep(Dependee::NominalHeader(decl));
        Ok(*self.pt.ensure_nominal_header(decl, self.exec)?)
    }

    fn ensure_nominal_layout(&mut self, decl: DeclId) -> VmResult<NominalLayoutData> {
        self.tap_dep(Dependee::NominalLayout(decl));
        Ok(*self.pt.ensure_nominal_layout(decl, self.exec)?)
    }

    fn ensure_alias_def(&mut self, decl: DeclId) -> VmResult<AliasDefData> {
        self.tap_dep(Dependee::AliasDef(decl));
        Ok(*self.pt.ensure_alias_def(decl, self.exec)?)
    }

    fn ensure_trait_header(&mut self, decl: DeclId) -> VmResult<TraitHeaderData> {
        self.tap_dep(Dependee::TraitHeader(decl));
        Ok(*self.pt.ensure_trait_header(decl, self.exec)?)
    }

    fn ensure_impl_bucket(&mut self, trait_id: DeclId, head: TypeHeadKey) -> VmResult<Vec<DeclId>> {
        self.tap_dep(Dependee::ImplSet { trait_id, head });
        self.tap_dep(Dependee::BlanketImplSet(trait_id));
        Ok(self.pt.ensure_impl_bucket(trait_id, head, self.exec)?)
    }

    fn ensure_impl_header(&mut self, impl_decl: DeclId) -> VmResult<ImplHeaderData> {
        Ok(*self.pt.ensure_impl_header(impl_decl, self.exec)?)
    }

    fn ensure_trait_assoc(&mut self, decl: DeclId) -> VmResult<AssociatedRecipeData> {
        self.tap_dep(Dependee::TraitAssoc(decl));
        Ok(*self.pt.ensure_trait_assoc(decl, self.exec)?)
    }

    fn ensure_fn_verify(&mut self, decl: DeclId) -> VmResult<FnVerificationSummary> {
        self.tap_dep(Dependee::FnSummary(decl));
        Ok(*self.pt.ensure_fn_verify(VerifyKey::Decl(decl), self.exec)?)
    }

    fn ensure_code_generator(&mut self, decl: DeclId) -> VmResult<GeneratorData> {
        Ok(*self.pt.ensure_code_generator(decl, self.exec)?)
    }

    fn ensure_pattern_generator(&mut self, decl: DeclId) -> VmResult<GeneratorData> {
        Ok(*self.pt.ensure_pattern_generator(decl, self.exec)?)
    }

    fn decl_path(&self, decl: DeclId) -> Option<String> {
        self.pt.fcu.cold_meta.decl_path(decl).or_else(|| {
            let meta = self.pt.fcu.decls.meta(decl)?;
            Some(self.pt.fcu.pool.sym_str(meta.name).to_string())
        })
    }

    fn package_metadata(&self, pkg: PackageId) -> Option<(String, String)> {
        let fcu = self.pt.fcu;
        let name_sym = fcu.packages.package_name(pkg)?;
        let name = fcu.pool.sym_str(name_sym).to_string();
        let version = fcu
            .cold_meta
            .package_versions
            .read()
            .get(&pkg)
            .cloned()
            .unwrap_or_else(|| "0.0.0".to_string());
        Some((name, version))
    }

    fn source_file_path(&self, file: FileId) -> Option<String> {
        let fcu = self.pt.fcu;
        fcu.hir
            .file(file)
            .map(|f| fcu.pool.sym_str(f.path).to_string())
    }

    fn decl_reflection_span(&self, decl: DeclId) -> Option<(FileId, SourceSpan)> {
        self.pt.fcu.cold_meta.reflection_span(decl)
    }

    fn member_spans(&self, decl: DeclId) -> Option<Vec<(FileId, SourceSpan)>> {
        self.services.and_then(|s| s.member_spans(decl))
    }

    fn enum_variant_field_spans(&self, decl: DeclId) -> Option<Vec<Vec<(FileId, SourceSpan)>>> {
        self.services.and_then(|s| s.enum_variant_field_spans(decl))
    }

    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole> {
        self.services.and_then(|s| s.normal_form_role(head))
    }

    fn has_option_case_impl(&mut self, ty: TermId) -> bool {
        let mut stack: Vec<(TermId, usize)> = vec![(ty, 0)];
        while let Some((cur, depth)) = stack.pop() {
            if depth > 16 {
                continue;
            }
            if let TermData::Nominal { decl, args } = self.pt.fcu.pool.view(cur) {
                let args_vec: Vec<TermId> = args.into_iter().collect();
                if let Ok(hdr) = self.pt.ensure_nominal_header(decl, self.exec).copied()
                    && matches!(
                        hdr.kind,
                        fcu::DeclKind::Struct
                            | fcu::DeclKind::SyntheticStruct
                            | fcu::DeclKind::Newtype
                    )
                {
                    let fws: Vec<TermId> = self
                        .pt
                        .fcu
                        .pool
                        .extra_slice(hdr.fields)
                        .chunks_exact(2)
                        .map(|w| TermId(w[1]))
                        .collect();
                    for raw_ft in fws {
                        let ft = if args_vec.is_empty() {
                            raw_ft
                        } else {
                            semantic_pool::subst_term(
                                &self.pt.fcu.pool,
                                self.pt.tid,
                                raw_ft,
                                0,
                                &args_vec,
                            )
                        };
                        stack.push((ft, depth + 1));
                    }
                }
            }
        }
        if let Some(opt_tr) = self.pt.fcu.protocols.option_case_trait {
            self.pt
                .ensure_trait_impl_headers_for_term(opt_tr, ty, self.exec);
        }
        self.pt.fcu.has_option_case_impl(ty)
    }

    fn read_build_config(&mut self, pkg: PackageId, key: SymId) -> Option<SymId> {
        self.record_dep(Dependee::BuildConfigKey { pkg, key });
        self.pt.fcu.build_config.read_and_record(pkg, key)
    }

    fn bytecode_cache(&self) -> Option<&BytecodeCache> {
        self.services.map(|s| &s.bytecode_cache)
    }

    fn memo_dep_store(&self) -> Option<&MemoDepStore> {
        self.services.map(|s| &s.memo_deps)
    }

    fn jit_engine(&self) -> Option<&ComptimeJitEngine> {
        self.services.map(|s| &s.jit)
    }

    fn decl_attr_object(&self, decl: DeclId) -> Option<TermId> {
        self.services.and_then(|s| s.decl_attr_object(decl))
    }

    fn member_attr_objects(&self, decl: DeclId) -> Option<Vec<TermId>> {
        self.services.and_then(|s| s.member_attr_objects(decl))
    }

    fn member_default_values(&self, decl: DeclId) -> Option<Vec<Option<TermId>>> {
        self.services
            .and_then(|s| s.member_default_values(decl))
            .or_else(|| self.pt.fcu.member_default_values.read().get(&decl).cloned())
    }
}

/// Extract the canonical [`TypeHeadKey`] of a `TermId` for `FrozenImplIndex` queries.
///
/// Zero special-casing for `Tuple` or `meta.List<Type>`: normal forms uniformly map to
/// `TypeHeadKey::normal_form(head)`.
pub fn type_head_key_for_term(pool: &SemanticPool, term: TermId) -> TypeHeadKey {
    let (tag, data) = pool.term_header(term);
    match tag {
        RawTag::NOMINAL_NULLARY => TypeHeadKey::nominal(DeclId(data)),
        RawTag::NOMINAL => match pool.view(term) {
            TermData::Nominal { decl, .. } => TypeHeadKey::nominal(decl),
            _ => TypeHeadKey::new(TypeHeadKind::Any, 0),
        },
        RawTag::NORMAL_FORM_TYPE | RawTag::NORMAL_FORM_VALUE | RawTag::NORMAL_FORM_RUNTIME => {
            match pool.view(term) {
                TermData::NormalForm { head, .. } => TypeHeadKey::normal_form(head),
                _ => TypeHeadKey::new(TypeHeadKind::Any, 0),
            }
        }
        RawTag::TRAIT_OBJ_NULLARY => TypeHeadKey::trait_object(DeclId(data)),
        RawTag::TRAIT_OBJ => match pool.view(term) {
            TermData::TraitObject { interface, .. } => TypeHeadKey::trait_object(interface),
            _ => TypeHeadKey::new(TypeHeadKind::Any, 0),
        },
        RawTag::PRIMITIVE => TypeHeadKey::primitive(data),
        RawTag::PRIMITIVE_BIT_VEC => TypeHeadKey::new(TypeHeadKind::PrimitiveBitVec, 0),
        RawTag::POINTER => TypeHeadKey::pointer(),
        RawTag::OPTIONAL => TypeHeadKey::optional(),
        RawTag::ERROR_RESULT | RawTag::DEFERRED_ERROR_RESULT => {
            TypeHeadKey::new(TypeHeadKind::ErrorResult, 0)
        }
        RawTag::COMPUTATION => TypeHeadKey::new(TypeHeadKind::Computation, 0),
        RawTag::TUPLE => TypeHeadKey::new(TypeHeadKind::Tuple, 0),
        RawTag::RECORD => TypeHeadKey::new(TypeHeadKind::Record, 0),
        RawTag::FUNCTION
        | RawTag::COMPTIME_FUNCTION
        | RawTag::UNSAFE_FUNCTION
        | RawTag::PURE_FUNCTION
        | RawTag::NF_FN_NO_COLLECTOR
        | RawTag::NF_FN_COLLECTED => TypeHeadKey::new(TypeHeadKind::Function, 0),
        RawTag::CLOSURE | RawTag::CONTEXTUAL_CLOSURE => TypeHeadKey::new(TypeHeadKind::Closure, 0),
        RawTag::CODE_EXPR => TypeHeadKey::new(TypeHeadKind::CodeExpr, 0),
        RawTag::CODE_PATTERN => TypeHeadKey::new(TypeHeadKind::CodePattern, 0),
        _ => TypeHeadKey::new(TypeHeadKind::Any, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_iir_registry_mints_verifies_emits_and_revokes_handles() {
        let services = ComptimeServices::new();
        assert!(services.lookup_iir_func_snapshot(0).is_none());
        assert!(services.lookup_iir_func_snapshot(999).is_none());

        let hid = services.register_iir_func_snapshot(IirFuncSnapshot {
            handle_id: 0,
            decl_id: DeclId(7),
            name: "step_kernel".into(),
            symbol: "step_kernel".into(),
            params: vec![IirParamSnapshot {
                name: "x".into(),
                type_name: "f32".into(),
            }],
            return_type: "f32".into(),
            op_count: 5,
            block_count: 1,
            body_sexpr: "(iir-unit step_kernel)".into(),
            is_frozen: true,
        });
        assert_ne!(hid, 0);
        let snap = services
            .lookup_iir_func_snapshot(hid)
            .expect("live handle must resolve");
        assert_eq!(snap.name, "step_kernel");
        assert_eq!(snap.params.len(), 1);

        assert!(services.emit_pipeline_artifact(PipelineArtifact {
            func_handle_id: hid,
            func_name: "step_kernel".into(),
            kind: "custom-ir".into(),
            name: "step_kernel.cir".into(),
            content: "emit-ok".into(),
        }));
        // Forged handle ID must be rejected
        assert!(!services.emit_pipeline_artifact(PipelineArtifact {
            func_handle_id: hid + 99,
            func_name: "forged".into(),
            kind: "custom-ir".into(),
            name: "forged.cir".into(),
            content: "bad".into(),
        }));

        let arts = services.take_pipeline_artifacts_for_handle(hid);
        assert_eq!(arts.len(), 1);
        assert_eq!(arts[0].content, "emit-ok");

        services.revoke_iir_func_snapshot(hid);
        assert!(services.lookup_iir_func_snapshot(hid).is_none());
        assert!(!services.emit_pipeline_artifact(PipelineArtifact {
            func_handle_id: hid,
            func_name: "step_kernel".into(),
            kind: "custom-ir".into(),
            name: "after_revoke.cir".into(),
            content: "stale".into(),
        }));
    }
}
