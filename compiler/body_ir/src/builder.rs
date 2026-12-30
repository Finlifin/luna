//! Ergonomic flat-SoA [`BodyIrBuilder`] with O(1) rollback checkpoints (`LocalUndoLog`)
//! and pure-local hygienic CMTT [`BodyFragment`] splicing.

use crate::contracts::{
    BodyContracts, BodyFragment, CompactOutcomeCase, CompactOutcomes, EntrySnapshot, ParamDefault,
    PredicateLabel, ReachabilityEntry,
};
use crate::handles::{
    AnalUnitId, BodyFlags, BodyIrHeader, ContractBoundary, DeclId, ExpansionSource, ExprId,
    ExtraIdx, ExtraSlice, FragmentIdx, FunctionPhase, LocalFlags, LocalIdx, LocalMeta,
    MatchPlanIdx, OptDeclId, OptSymId, OptTermId, PatId, RawOp, ReturnEmptyReplacement,
    RuntimeDelivery, RuntimeEnvId, RuntimeEnvParam, SENTINEL_U32, SafetyLevel, SmallRange,
    SourceRange, SymId, TermId, TypeRef, generated_source_range, pack_flags24, pack_sub, pack2,
    source_range_expansion_index,
};
use crate::ir::{BodyIr, TypeRefColumn};
use crate::match_plan::CompactMatchPlan;
use crate::ops::{
    ArgumentPassing, AtomicMemoryEffectKind, BitSelection, BuildMetadataEntry, BuildNominalKind,
    CallArgument, CaptureSpec, ClauseOperandsInput, ContextualLiteral, EffectAbi,
    EffectHandlerInput, EffectOp, EnumStructureQuery, ErrorConversion, ExprView, FloatOp,
    ImplicitQueryKind, IntegerOp, IntrinsicBinding, MatchArmRef, MemSpecUnaryOp, MemoryRootKind,
    NfArgView, NormalFormArgumentInput, NormalFormInputPlanInput, NormalFormPreparation,
    NormalMatchArmInput, ObjectEditKind, ObjectEntry, ObjectQueryKind, PlaceField, PortBinding,
    PredicateKind, PredicateRole, ReflectUnaryOp, TextQueryKind, TypeComponent, TypeKindQuery,
    TypeLayoutQuery, TypeProjectionInput, TypeQualifier, TypeUnaryOp, UnaryConvOp, decode_expr,
    encode_bit_selections, encode_bool_bitset, encode_effect_handler, encode_nf_arg,
    encode_nf_plan, pack_bit_slice_inline, pack_effect_request_data, pack_function_type_data,
    pack_intrinsic_binding, pack_mem_spec_nullary, pack_pending_num_sub, pack_predicate_sub,
};
use crate::patterns::{PatInlineLit, PatView, PatternStore};

/// O(1) truncation checkpoint for speculative elaboration rollback (`UnitElab::LocalUndoLog`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyBuilderCheckpoint {
    pub ops_len: usize,
    pub extra_len: usize,
    pub pat_ops_len: usize,
    pub pat_extra_len: usize,
    pub locals_len: usize,
    pub entry_snapshots_len: usize,
    pub entry_reads_len: usize,
    pub env_params_len: usize,
    pub runtime_deliveries_len: usize,
    pub return_empty_replacements_len: usize,
    pub match_plans_len: usize,
    pub quote_fragments_len: usize,
    pub expansions_len: usize,
    pub flags: BodyFlags,
}

/// Flat-SoA builder for a single [`BodyIr`].
#[derive(Clone, Debug)]
pub struct BodyIrBuilder {
    pub header: BodyIrHeader,
    ops: Vec<RawOp>,
    data: Vec<u64>,
    tys: TypeRefColumn,
    extra: Vec<u32>,
    patterns: PatternStore,
    locals: Vec<LocalMeta>,
    env_params: Vec<RuntimeEnvParam>,
    runtime_deliveries: Vec<RuntimeDelivery>,
    return_empty_replacements: Vec<ReturnEmptyReplacement>,
    match_plans: Vec<CompactMatchPlan>,
    contracts: BodyContracts,
    entry_reads: Vec<ExprId>,
    quote_fragments: Vec<BodyFragment>,
    spans: Vec<SourceRange>,
    pat_spans: Vec<SourceRange>,
    expansions: Vec<ExpansionSource>,
}

impl BodyIrBuilder {
    pub fn new(
        owner: AnalUnitId,
        decl: DeclId,
        phase: FunctionPhase,
        safety: SafetyLevel,
        boundary: ContractBoundary,
        body_span: SourceRange,
    ) -> Self {
        Self {
            header: BodyIrHeader::new(owner, decl, phase, safety, boundary, body_span),
            ops: Vec::new(),
            data: Vec::new(),
            tys: TypeRefColumn::new(),
            extra: Vec::new(),
            patterns: PatternStore::new(),
            locals: Vec::new(),
            env_params: Vec::new(),
            runtime_deliveries: Vec::new(),
            return_empty_replacements: Vec::new(),
            match_plans: Vec::new(),
            contracts: BodyContracts::default(),
            entry_reads: Vec::new(),
            quote_fragments: Vec::new(),
            spans: Vec::new(),
            pat_spans: Vec::new(),
            expansions: Vec::new(),
        }
    }

    pub fn with_capacity(
        owner: AnalUnitId,
        decl: DeclId,
        phase: FunctionPhase,
        safety: SafetyLevel,
        boundary: ContractBoundary,
        body_span: SourceRange,
        expr_cap: usize,
    ) -> Self {
        Self {
            header: BodyIrHeader::new(owner, decl, phase, safety, boundary, body_span),
            ops: Vec::with_capacity(expr_cap),
            data: Vec::with_capacity(expr_cap),
            tys: TypeRefColumn::with_capacity(expr_cap),
            extra: Vec::with_capacity(expr_cap),
            patterns: PatternStore::new(),
            locals: Vec::new(),
            env_params: Vec::new(),
            runtime_deliveries: Vec::new(),
            return_empty_replacements: Vec::new(),
            match_plans: Vec::new(),
            contracts: BodyContracts::default(),
            entry_reads: Vec::new(),
            quote_fragments: Vec::new(),
            spans: Vec::with_capacity(expr_cap),
            pat_spans: Vec::new(),
            expansions: Vec::new(),
        }
    }

    /// Decode a previously emitted pattern node.
    #[inline]
    pub fn pat_view(&self, pat: PatId) -> crate::patterns::PatView<'_> {
        self.patterns.view(pat)
    }

    /// Update the recorded `TypeRef` of an already-emitted expression.
    #[inline]
    pub fn set_ty(&mut self, id: ExprId, ty: TypeRef) {
        self.tys.set(id, ty);
    }

    /// Capture an O(1) rollback checkpoint.
    pub fn checkpoint(&self) -> BodyBuilderCheckpoint {
        BodyBuilderCheckpoint {
            ops_len: self.ops.len(),
            extra_len: self.extra.len(),
            pat_ops_len: self.patterns.ops.len(),
            pat_extra_len: self.patterns.extra.len(),
            locals_len: self.locals.len(),
            entry_snapshots_len: self.contracts.entry_snapshots.len(),
            entry_reads_len: self.entry_reads.len(),
            env_params_len: self.env_params.len(),
            runtime_deliveries_len: self.runtime_deliveries.len(),
            return_empty_replacements_len: self.return_empty_replacements.len(),
            match_plans_len: self.match_plans.len(),
            quote_fragments_len: self.quote_fragments.len(),
            expansions_len: self.expansions.len(),
            flags: self.header.flags,
        }
    }

    /// Roll back all emitted expressions, patterns, locals, match plans, and expansions in O(1).
    pub fn rollback(&mut self, cp: BodyBuilderCheckpoint) {
        self.ops.truncate(cp.ops_len);
        self.data.truncate(cp.ops_len);
        self.tys.truncate(cp.ops_len);
        self.spans.truncate(cp.ops_len);
        self.extra.truncate(cp.extra_len);
        self.patterns.truncate(cp.pat_ops_len, cp.pat_extra_len);
        self.pat_spans.truncate(cp.pat_ops_len);
        self.locals.truncate(cp.locals_len);
        self.entry_reads.truncate(cp.entry_reads_len);
        self.contracts
            .entry_snapshots
            .truncate(cp.entry_snapshots_len);
        self.env_params.truncate(cp.env_params_len);
        self.runtime_deliveries.truncate(cp.runtime_deliveries_len);
        self.return_empty_replacements
            .truncate(cp.return_empty_replacements_len);
        self.match_plans.truncate(cp.match_plans_len);
        self.quote_fragments.truncate(cp.quote_fragments_len);
        self.expansions.truncate(cp.expansions_len);
        self.header.flags = cp.flags;
    }

    #[inline]
    pub fn expr_count(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn local_count(&self) -> usize {
        self.locals.len()
    }

    #[inline]
    pub fn expr_ty(&self, id: ExprId) -> TypeRef {
        self.tys.get(id)
    }

    #[inline]
    pub fn expr_span(&self, id: ExprId) -> SourceRange {
        self.spans[id.index()]
    }

    #[inline]
    pub fn expr_view(&self, id: ExprId) -> ExprView<'_> {
        decode_expr(self.ops[id.index()], self.data[id.index()], &self.extra)
    }

    /// Finalize this builder into an immutable flat [`BodyIr`] with root expression `root`.
    pub fn finish(mut self, root: ExprId) -> BodyIr {
        let root = if self.entry_reads.is_empty() {
            root
        } else {
            let reads = std::mem::take(&mut self.entry_reads);
            self.emit_block(&reads, root, self.expr_ty(root), self.expr_span(root))
        };
        if self.tys.has_runtime_envs() {
            self.header.flags |= BodyFlags::HAS_RUNTIME_ENVS;
        }
        BodyIr {
            header: self.header,
            ops: self.ops,
            data: self.data,
            tys: self.tys,
            extra: self.extra,
            patterns: self.patterns,
            locals: self.locals,
            env_params: self.env_params,
            runtime_deliveries: self.runtime_deliveries,
            return_empty_replacements: self.return_empty_replacements,
            match_plans: self.match_plans,
            contracts: self.contracts,
            quote_fragments: self.quote_fragments,
            root,
            spans: self.spans,
            pat_spans: self.pat_spans,
            expansions: self.expansions,
        }
    }

    // ========================================================================
    // Locals, env_params, deliveries, match plans, fragments, expansions
    // ========================================================================

    pub fn push_local(&mut self, meta: LocalMeta) -> LocalIdx {
        let id = LocalIdx::from_usize(self.locals.len());
        if meta.ty.env != RuntimeEnvId::EMPTY {
            self.header.flags |= BodyFlags::HAS_RUNTIME_ENVS;
        }
        self.locals.push(meta);
        id
    }

    pub fn push_param(&mut self, ty: TypeRef, name: OptSymId, mutable: bool) -> LocalIdx {
        let mut flags = LocalFlags::PARAM;
        if mutable {
            flags |= LocalFlags::MUTABLE;
        }
        let id = self.push_local(LocalMeta::new(ty, name, flags, 0));
        self.header.param_count = self
            .header
            .param_count
            .checked_add(1)
            .expect("param_count overflow");
        id
    }

    pub fn push_env_param(
        &mut self,
        decl: DeclId,
        hole_id: u32,
        ty: TypeRef,
        name: OptSymId,
    ) -> LocalIdx {
        let local = self.push_local(LocalMeta::new(ty, name, LocalFlags::ENV_PARAM, 0));
        self.env_params.push(RuntimeEnvParam {
            decl,
            hole_id,
            local,
            ty,
        });
        self.header.env_param_count = self
            .header
            .env_param_count
            .checked_add(1)
            .expect("env_param_count overflow");
        self.header.flags |= BodyFlags::HAS_RUNTIME_ENVS;
        local
    }

    pub fn push_runtime_delivery(&mut self, hole_id: u32, expr: ExprId) {
        self.runtime_deliveries
            .push(RuntimeDelivery { hole_id, expr });
        self.header.flags |= BodyFlags::HAS_RUNTIME_ENVS;
    }

    pub fn push_return_empty_replacement(&mut self, span: SourceRange, replacement_decl: DeclId) {
        self.return_empty_replacements.push(ReturnEmptyReplacement {
            span,
            replacement_decl,
        });
    }

    pub fn push_match_plan(&mut self, plan: CompactMatchPlan) -> MatchPlanIdx {
        let idx = MatchPlanIdx::from_usize(self.match_plans.len());
        self.match_plans.push(plan);
        idx
    }

    pub fn push_quote_fragment(&mut self, fragment: BodyFragment) -> FragmentIdx {
        let idx = FragmentIdx::from_usize(self.quote_fragments.len());
        self.quote_fragments.push(fragment);
        self.header.flags |= BodyFlags::HAS_QUOTES;
        idx
    }

    pub fn push_expansion(&mut self, original: SourceRange, site: SourceRange) -> SourceRange {
        let idx = u32::try_from(self.expansions.len()).expect("expansion index overflow");
        self.expansions.push(ExpansionSource { original, site });
        generated_source_range(idx)
    }

    // ========================================================================
    // Contract registration (stored in the same BodyIr extra pool!)
    // ========================================================================

    pub fn set_preconditions(&mut self, exprs: &[ExprId]) {
        self.contracts.preconditions = self.push_expr_range(exprs);
    }

    pub fn set_postconditions(&mut self, exprs: &[ExprId]) {
        self.contracts.postconditions = self.push_expr_range(exprs);
    }

    pub fn set_decreases(&mut self, exprs: &[ExprId]) {
        self.contracts.decreases = self.push_expr_range(exprs);
    }

    pub fn set_result_reachability(&mut self, entries: &[ReachabilityEntry]) {
        if entries.is_empty() {
            self.contracts.result_reachability = SmallRange::EMPTY;
            return;
        }
        let start = self.extra.len() as u32;
        for e in entries {
            self.extra.push(e.view.0);
            self.extra.push(e.source.start);
            self.extra.push(e.source.end);
            self.extra.push(u32::from(e.success_only));
        }
        self.contracts.result_reachability = SmallRange::new(start, (entries.len() * 4) as u32);
    }

    /// Keep entry loads in the executable tree so the ordinary memory,
    /// ownership and effect checks visit them before the original body.
    pub fn add_entry_read(&mut self, local: LocalIdx, value: ExprId) {
        self.locals[local.index()]
            .flags
            .insert(LocalFlags::ENTRY_OBSERVATION);
        let binding = self.emit_let(
            local,
            value,
            TypeRef::from_closed(TermId::VOID),
            self.expr_span(value),
        );
        self.entry_reads.push(binding);
    }

    pub fn entry_snapshot_for(&self, param: LocalIdx) -> Option<LocalIdx> {
        self.contracts
            .entry_snapshots
            .iter()
            .find(|s| s.param == param)
            .map(|s| s.snapshot)
    }

    pub fn add_entry_snapshot(&mut self, param: LocalIdx, snapshot: LocalIdx) {
        self.contracts
            .entry_snapshots
            .push(EntrySnapshot { param, snapshot });
    }

    pub fn add_default(&mut self, param_index: u32, expr: ExprId) {
        self.contracts
            .defaults
            .push(ParamDefault { param_index, expr });
    }

    pub fn set_outcomes_unconditional(&mut self, effect: ExprId, source: SourceRange) {
        self.contracts.outcomes = Some(CompactOutcomes::Unconditional { effect, source });
        self.header.flags |= BodyFlags::HAS_SPEC_OPS;
    }

    pub fn set_outcomes_conditional(
        &mut self,
        cases: Vec<CompactOutcomeCase>,
        source: SourceRange,
    ) {
        self.contracts.outcomes = Some(CompactOutcomes::Conditional { cases, source });
        self.header.flags |= BodyFlags::HAS_SPEC_OPS;
    }

    pub fn add_predicate_label(&mut self, expr: ExprId, label: SymId) {
        self.contracts
            .predicate_labels
            .push(PredicateLabel { expr, label });
    }

    fn push_expr_range(&mut self, exprs: &[ExprId]) -> SmallRange {
        if exprs.is_empty() {
            return SmallRange::EMPTY;
        }
        let start = self.extra.len() as u32;
        for e in exprs {
            self.extra.push(e.0);
        }
        SmallRange::new(start, exprs.len() as u32)
    }

    // ========================================================================
    // Low-level expression push (maintains SoA length invariants & flags)
    // ========================================================================

    #[inline]
    pub fn push_expr(&mut self, op: RawOp, data: u64, ty: TypeRef, span: SourceRange) -> ExprId {
        let id = ExprId::from_usize(self.ops.len());
        self.ops.push(op);
        self.data.push(data);
        self.tys.push(ty);
        self.spans.push(span);
        if ty.env != RuntimeEnvId::EMPTY {
            self.header.flags |= BodyFlags::HAS_RUNTIME_ENVS;
        }
        if op == RawOp::LOOP {
            self.header.flags |= BodyFlags::HAS_LOOPS;
        } else if op.is_effect_op() {
            self.header.flags |= BodyFlags::HAS_EFFECTS;
        } else if op.is_spec_op() {
            self.header.flags |= BodyFlags::HAS_SPEC_OPS;
        } else if op == RawOp::UNSAFE_SCOPE {
            self.header.flags |= BodyFlags::HAS_UNSAFE;
        } else if matches!(op, RawOp::QUOTE_EXPR | RawOp::SPLICE_EXPR) {
            self.header.flags |= BodyFlags::HAS_QUOTES;
        }
        id
    }

    // ========================================================================
    // Pattern emission helpers (tracks cold `pat_spans` in lockstep)
    // ========================================================================

    #[inline]
    fn finish_pat(&mut self, id: PatId, span: SourceRange) -> PatId {
        self.pat_spans.push(span);
        debug_assert_eq!(self.patterns.len(), self.pat_spans.len());
        id
    }

    pub fn pat_wild(&mut self, span: SourceRange) -> PatId {
        let id = self.patterns.push_wild();
        self.finish_pat(id, span)
    }

    pub fn pat_unit(&mut self, span: SourceRange) -> PatId {
        let id = self.patterns.push_unit();
        self.finish_pat(id, span)
    }

    pub fn pat_optional_absent(&mut self, span: SourceRange) -> PatId {
        let id = self.patterns.push_optional_absent();
        self.finish_pat(id, span)
    }

    pub fn pat_optional_present(&mut self, inner: PatId, span: SourceRange) -> PatId {
        let id = self.patterns.push_optional_present(inner);
        self.finish_pat(id, span)
    }

    pub fn pat_binding(&mut self, local: LocalIdx, inner: PatId, span: SourceRange) -> PatId {
        let id = self.patterns.push_binding(local, inner);
        self.finish_pat(id, span)
    }

    pub fn pat_observe(&mut self, local: LocalIdx, inner: PatId, span: SourceRange) -> PatId {
        let id = self.patterns.push_observe(local, inner);
        self.finish_pat(id, span)
    }

    pub fn pat_error_result(&mut self, label: OptTermId, inner: PatId, span: SourceRange) -> PatId {
        let id = self.patterns.push_error_result(label, inner);
        self.finish_pat(id, span)
    }

    pub fn pat_lit_inline(&mut self, lit: PatInlineLit, span: SourceRange) -> PatId {
        let id = self.patterns.push_lit_inline(lit);
        self.finish_pat(id, span)
    }

    pub fn pat_lit_term(&mut self, term: TermId, span: SourceRange) -> PatId {
        let id = self.patterns.push_lit_term(term);
        self.finish_pat(id, span)
    }

    pub fn pat_lit_pending(
        &mut self,
        is_float: bool,
        negative: bool,
        spelling: SymId,
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_lit_pending(is_float, negative, spelling);
        self.finish_pat(id, span)
    }

    pub fn pat_variant(
        &mut self,
        declaration: DeclId,
        index: u32,
        fields: &[PatId],
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_variant(declaration, index, fields);
        self.finish_pat(id, span)
    }

    pub fn pat_record(
        &mut self,
        declaration: DeclId,
        fields: &[PatId],
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_record(declaration, fields);
        self.finish_pat(id, span)
    }

    pub fn pat_anon_record(&mut self, fields: &[(SymId, PatId)], span: SourceRange) -> PatId {
        let id = self.patterns.push_anon_record(fields);
        self.finish_pat(id, span)
    }

    pub fn pat_tuple(&mut self, fields: &[PatId], span: SourceRange) -> PatId {
        let id = self.patterns.push_tuple(fields);
        self.finish_pat(id, span)
    }

    pub fn pat_type_tuple(&mut self, fields: &[PatId], span: SourceRange) -> PatId {
        let id = self.patterns.push_type_tuple(fields);
        self.finish_pat(id, span)
    }

    pub fn pat_nominal_type(
        &mut self,
        declaration: DeclId,
        fields: &[PatId],
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_nominal_type(declaration, fields);
        self.finish_pat(id, span)
    }

    pub fn pat_normal_form(
        &mut self,
        head: DeclId,
        arguments: &[PatId],
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_normal_form(head, arguments);
        self.finish_pat(id, span)
    }

    pub fn pat_or(&mut self, patterns: &[PatId], span: SourceRange) -> PatId {
        let id = self.patterns.push_or(patterns);
        self.finish_pat(id, span)
    }

    pub fn pat_guard(&mut self, pattern: PatId, condition: ExprId, span: SourceRange) -> PatId {
        let id = self.patterns.push_guard(pattern, condition);
        self.finish_pat(id, span)
    }

    pub fn pat_then(
        &mut self,
        first: PatId,
        value: ExprId,
        next: PatId,
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_then(first, value, next);
        self.finish_pat(id, span)
    }

    pub fn pat_remap(
        &mut self,
        pattern: PatId,
        bindings: &[(LocalIdx, LocalIdx)],
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_remap(pattern, bindings);
        self.finish_pat(id, span)
    }

    pub fn pat_code_evidence(
        &mut self,
        outputs: &[(LocalIdx, TypeRef)],
        span: SourceRange,
    ) -> PatId {
        let id = self.patterns.push_code_evidence(outputs);
        self.finish_pat(id, span)
    }

    // ========================================================================
    // Typed expression emitters for ALL 166+ ops (A through I)
    // ========================================================================

    // --- A. Literals, locals, functions, frozen/staged values ---

    pub fn emit_unit(&mut self, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::UNIT, 0, ty, span)
    }

    pub fn emit_lit_bool(&mut self, value: bool, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_BOOL, value as u64, ty, span)
    }

    pub fn emit_lit_char(&mut self, ch: char, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_CHAR, ch as u32 as u64, ty, span)
    }

    pub fn emit_lit_f16(&mut self, bits: u16, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_F16, bits as u64, ty, span)
    }

    pub fn emit_lit_bf16(&mut self, bits: u16, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_BF16, bits as u64, ty, span)
    }

    pub fn emit_lit_f32(&mut self, bits: u32, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_F32, bits as u64, ty, span)
    }

    pub fn emit_lit_f64(&mut self, bits: u64, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_F64, bits, ty, span)
    }

    pub fn emit_lit_i64(&mut self, value: i64, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_I64, value as u64, ty, span)
    }

    pub fn emit_lit_u64(&mut self, value: u64, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_U64, value, ty, span)
    }

    pub fn emit_lit_str(&mut self, sym: SymId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.header.flags |= BodyFlags::MENTIONS_STR;
        self.push_expr(RawOp::LIT_STR, sym.0 as u64, ty, span)
    }

    pub fn emit_lit_sym(&mut self, sym: SymId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_SYM, sym.0 as u64, ty, span)
    }

    pub fn emit_lit_term(&mut self, term: TermId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LIT_TERM, term.0 as u64, ty, span)
    }

    pub fn emit_lit_pending_num(
        &mut self,
        is_float: bool,
        negative: bool,
        spelling: SymId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let data = pack_sub(pack_pending_num_sub(is_float, negative), spelling.0);
        self.push_expr(RawOp::LIT_PENDING_NUM, data, ty, span)
    }

    pub fn emit_local(&mut self, local: LocalIdx, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::LOCAL, local.0 as u64, ty, span)
    }

    pub fn emit_function(&mut self, decl: DeclId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::FUNCTION, decl.0 as u64, ty, span)
    }

    pub fn emit_type_value(&mut self, value: TypeRef, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(
            RawOp::TYPE_VALUE,
            pack2(value.core.0, value.env.0),
            ty,
            span,
        )
    }

    pub fn emit_comptime_value(
        &mut self,
        value: TypeRef,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::COMPTIME_VALUE,
            pack2(value.core.0, value.env.0),
            ty,
            span,
        )
    }

    pub fn emit_staged_value(&mut self, value: TypeRef, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(
            RawOp::STAGED_VALUE,
            pack2(value.core.0, value.env.0),
            ty,
            span,
        )
    }

    // --- B. Optional, error results & algebraic effects ---

    pub fn emit_optional_present(
        &mut self,
        inner: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::OPTIONAL_PRESENT, inner.0 as u64, ty, span)
    }

    pub fn emit_optional_absent(&mut self, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::OPTIONAL_ABSENT, 0, ty, span)
    }

    pub fn emit_error_convert(
        &mut self,
        conversion: ErrorConversion,
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::ERROR_CONVERT,
            pack_sub(conversion as u8, value.0),
            ty,
            span,
        )
    }

    pub fn emit_effect_resume(&mut self, value: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::EFFECT_RESUME, value.0 as u64, ty, span)
    }

    pub fn emit_effect_computation(
        &mut self,
        effects: &[EffectOp],
        body: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(effects.len() as u32);
        for op in effects {
            self.extra.push(op.declaration.0);
            self.extra.push(op.arguments.start);
            self.extra.push(op.arguments.len);
        }
        self.push_expr(RawOp::EFFECT_COMPUTATION, pack2(body.0, idx.0), ty, span)
    }

    pub fn emit_effect_run(
        &mut self,
        computation: ExprId,
        slots: &[u32],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(slots.len() as u32);
        self.extra.extend_from_slice(slots);
        self.push_expr(RawOp::EFFECT_RUN, pack2(computation.0, idx.0), ty, span)
    }

    pub fn emit_effect_request(
        &mut self,
        operation: EffectOp,
        abi: EffectAbi,
        allowed_index: u32,
        signature: TypeRef,
        arguments: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            operation.declaration.0,
            operation.arguments.start,
            operation.arguments.len,
            signature.core.0,
            signature.env.0,
            arguments.len() as u32,
        ]);
        for a in arguments {
            self.extra.push(a.0);
        }
        let data = pack_effect_request_data(abi, allowed_index, idx);
        self.push_expr(RawOp::EFFECT_REQUEST, data, ty, span)
    }

    pub fn emit_effect_handle(
        &mut self,
        computation: ExprId,
        handlers: &[EffectHandlerInput<'_>],
        outer: &[EffectOp],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let handler_offs: Vec<u32> = handlers
            .iter()
            .map(|h| encode_effect_handler(&mut self.extra, h).0)
            .collect();
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(handler_offs.len() as u32);
        self.extra.push(outer.len() as u32);
        self.extra.extend_from_slice(&handler_offs);
        for op in outer {
            self.extra.push(op.declaration.0);
            self.extra.push(op.arguments.start);
            self.extra.push(op.arguments.len);
        }
        self.push_expr(RawOp::EFFECT_HANDLE, pack2(computation.0, idx.0), ty, span)
    }

    // --- C. Bindings, assignment, control flow, match & calls ---

    pub fn emit_block(
        &mut self,
        statements: &[ExprId],
        result: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(statements.len() as u32);
        for s in statements {
            self.extra.push(s.0);
        }
        self.push_expr(RawOp::BLOCK, pack2(result.0, idx.0), ty, span)
    }

    pub fn emit_call_prep(
        &mut self,
        statements: &[ExprId],
        result: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(statements.len() as u32);
        for s in statements {
            self.extra.push(s.0);
        }
        self.push_expr(RawOp::CALL_PREP, pack2(result.0, idx.0), ty, span)
    }

    pub fn emit_let(
        &mut self,
        binding: LocalIdx,
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::LET, pack2(binding.0, value.0), ty, span)
    }

    pub fn emit_let_pattern(
        &mut self,
        pattern: PatId,
        value: ExprId,
        guard: ExprId,
        otherwise: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra
            .extend_from_slice(&[value.0, guard.0, otherwise.0]);
        self.push_expr(RawOp::LET_PATTERN, pack2(pattern.0, idx.0), ty, span)
    }

    pub fn emit_assign(
        &mut self,
        root: LocalIdx,
        fields: &[PlaceField],
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if fields.is_empty() {
            self.push_expr(RawOp::ASSIGN_LOCAL, pack2(root.0, value.0), ty, span)
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(root.0);
            self.extra.push(fields.len() as u32);
            for f in fields {
                self.extra.push(f.owner.to_raw());
                self.extra.push(f.index);
            }
            self.push_expr(RawOp::ASSIGN_PLACE, pack2(value.0, idx.0), ty, span)
        }
    }

    pub fn emit_if(
        &mut self,
        condition: ExprId,
        then_branch: ExprId,
        else_branch: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(then_branch.0);
        self.extra.push(else_branch.0);
        self.push_expr(RawOp::IF, pack2(condition.0, idx.0), ty, span)
    }

    pub fn emit_match(
        &mut self,
        value: ExprId,
        match_plan: MatchPlanIdx,
        arms: &[MatchArmRef],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(match_plan.0);
        self.extra.push(arms.len() as u32);
        for arm in arms {
            self.extra
                .extend_from_slice(&[arm.pattern.0, arm.guard.0, arm.body.0]);
        }
        self.push_expr(RawOp::MATCH, pack2(value.0, idx.0), ty, span)
    }

    pub fn emit_loop(
        &mut self,
        identity: LocalIdx,
        body: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::LOOP, pack2(identity.0, body.0), ty, span)
    }

    pub fn emit_break(&mut self, identity: LocalIdx, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::BREAK, identity.0 as u64, ty, span)
    }

    pub fn emit_continue(&mut self, identity: LocalIdx, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::CONTINUE, identity.0 as u64, ty, span)
    }

    pub fn emit_return(&mut self, value: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::RETURN, value.0 as u64, ty, span)
    }

    /// Install a wrapper conversion determined after closure result inference.
    pub fn set_return_value(&mut self, exit: ExprId, value: ExprId) {
        assert!(self.ops[exit.index()] == RawOp::RETURN);
        self.data[exit.index()] = value.0 as u64;
    }

    pub fn emit_discard(&mut self, expr: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::DISCARD, expr.0 as u64, ty, span)
    }

    pub fn emit_unsafe_scope(&mut self, expr: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::UNSAFE_SCOPE, expr.0 as u64, ty, span)
    }

    /// Automatically selects zero-overhead `CALL_SIMPLE` (`4 B/arg`) when `env_arguments` and
    /// `parameter_bindings` are empty and all arguments are positional non-default `Value` args.
    pub fn emit_call(
        &mut self,
        callee: ExprId,
        arguments: &[CallArgument],
        env_arguments: &[ExprId],
        parameter_bindings: &[LocalIdx],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let is_simple = env_arguments.is_empty()
            && parameter_bindings.is_empty()
            && arguments.iter().enumerate().all(|(i, a)| {
                a.passing == ArgumentPassing::Value && !a.is_default && a.parameter == i as u32
            });
        if is_simple {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(arguments.len() as u32);
            for a in arguments {
                self.extra.push(a.value.0);
            }
            self.push_expr(RawOp::CALL_SIMPLE, pack2(callee.0, idx.0), ty, span)
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(arguments.len() as u32);
            self.extra.push(env_arguments.len() as u32);
            self.extra.push(parameter_bindings.len() as u32);
            for a in arguments {
                let [w0, w1] = a.encode();
                self.extra.push(w0);
                self.extra.push(w1);
            }
            for e in env_arguments {
                self.extra.push(e.0);
            }
            for b in parameter_bindings {
                self.extra.push(b.0);
            }
            self.push_expr(RawOp::CALL, pack2(callee.0, idx.0), ty, span)
        }
    }

    pub fn emit_pending_member_call(
        &mut self,
        callee: ExprId,
        arguments: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let id = self.emit_call_simple(callee, arguments, ty, span);
        self.ops[id.index()] = RawOp::PENDING_MEMBER_CALL;
        id
    }

    pub fn emit_call_simple(
        &mut self,
        callee: ExprId,
        arguments: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(arguments.len() as u32);
        for a in arguments {
            self.extra.push(a.0);
        }
        self.push_expr(RawOp::CALL_SIMPLE, pack2(callee.0, idx.0), ty, span)
    }

    pub fn emit_intrinsic(
        &mut self,
        family: DeclId,
        variant: u32,
        binding: Option<IntrinsicBinding>,
        inputs: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let (flags, op_id, sig_term_raw) = pack_intrinsic_binding(binding);
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra
            .extend_from_slice(&[family.0, variant, sig_term_raw, inputs.len() as u32]);
        for i in inputs {
            self.extra.push(i.0);
        }
        let data = pack_flags24(flags, op_id, idx.0);
        self.push_expr(RawOp::INTRINSIC, data, ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_dyn_cast(
        &mut self,
        value: ExprId,
        interface: DeclId,
        interface_arguments: ExtraSlice,
        subject: TypeRef,
        by_pointer: bool,
        env_arguments: &[ExprId],
        env_identities: &[TypeRef],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        debug_assert_eq!(env_arguments.len(), env_identities.len());
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            interface.0,
            interface_arguments.start,
            interface_arguments.len,
            subject.core.0,
            subject.env.0,
            by_pointer as u32,
            env_arguments.len() as u32,
        ]);
        for e in env_arguments {
            self.extra.push(e.0);
        }
        for id in env_identities {
            self.extra.push(id.core.0);
            self.extra.push(id.env.0);
        }
        self.push_expr(RawOp::DYN_CAST, pack2(value.0, idx.0), ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_dyn_call(
        &mut self,
        receiver: ExprId,
        interface: DeclId,
        interface_arguments: ExtraSlice,
        member: DeclId,
        by_value_receiver: bool,
        arguments: &[CallArgument],
        parameter_bindings: &[LocalIdx],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            interface.0,
            interface_arguments.start,
            interface_arguments.len,
            member.0,
            by_value_receiver as u32,
            arguments.len() as u32,
            parameter_bindings.len() as u32,
        ]);
        for a in arguments {
            let [w0, w1] = a.encode();
            self.extra.push(w0);
            self.extra.push(w1);
        }
        for b in parameter_bindings {
            self.extra.push(b.0);
        }
        self.push_expr(RawOp::DYN_CALL, pack2(receiver.0, idx.0), ty, span)
    }

    // --- D. Aggregates, field projection, closures & callable instances ---

    pub fn emit_tuple(&mut self, items: &[ExprId], ty: TypeRef, span: SourceRange) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for i in items {
            self.extra.push(i.0);
        }
        self.push_expr(RawOp::TUPLE, pack2(items.len() as u32, idx.0), ty, span)
    }

    pub fn emit_array(&mut self, items: &[ExprId], ty: TypeRef, span: SourceRange) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for i in items {
            self.extra.push(i.0);
        }
        self.push_expr(RawOp::ARRAY, pack2(items.len() as u32, idx.0), ty, span)
    }

    pub fn emit_type_list(&mut self, items: &[ExprId], ty: TypeRef, span: SourceRange) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for i in items {
            self.extra.push(i.0);
        }
        self.push_expr(RawOp::TYPE_LIST, pack2(items.len() as u32, idx.0), ty, span)
    }

    pub fn emit_record(
        &mut self,
        declaration: DeclId,
        fields: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(fields.len() as u32);
        for f in fields {
            self.extra.push(f.0);
        }
        self.push_expr(RawOp::RECORD, pack2(declaration.0, idx.0), ty, span)
    }

    pub fn emit_anon_record(
        &mut self,
        fields: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for f in fields {
            self.extra.push(f.0);
        }
        self.push_expr(
            RawOp::ANON_RECORD,
            pack2(fields.len() as u32, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_object(
        &mut self,
        entries: &[ObjectEntry],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for e in entries {
            self.extra.push(e.name.0);
            self.extra.push(e.value.0);
        }
        self.push_expr(RawOp::OBJECT, pack2(entries.len() as u32, idx.0), ty, span)
    }

    pub fn emit_variant(
        &mut self,
        declaration: DeclId,
        index: u32,
        fields: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if fields.is_empty() {
            self.push_expr(RawOp::VARIANT_UNIT, pack2(declaration.0, index), ty, span)
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(index);
            self.extra.push(fields.len() as u32);
            for f in fields {
                self.extra.push(f.0);
            }
            self.push_expr(RawOp::VARIANT, pack2(declaration.0, idx.0), ty, span)
        }
    }

    pub fn emit_field(
        &mut self,
        value: ExprId,
        declaration: OptDeclId,
        index: u32,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if declaration.0 == SENTINEL_U32 {
            self.push_expr(RawOp::FIELD, pack2(value.0, index), ty, span)
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(declaration.0);
            self.extra.push(index);
            self.push_expr(RawOp::FIELD_EXPLICIT, pack2(value.0, idx.0), ty, span)
        }
    }

    pub fn emit_anon_field(
        &mut self,
        value: ExprId,
        name: OptSymId,
        index: u32,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if name.0 == SENTINEL_U32 {
            self.push_expr(RawOp::ANON_FIELD, pack2(value.0, index), ty, span)
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(name.0);
            self.extra.push(index);
            self.push_expr(RawOp::ANON_FIELD_EXPLICIT, pack2(value.0, idx.0), ty, span)
        }
    }

    pub fn emit_named_field(
        &mut self,
        value: ExprId,
        name: SymId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::NAMED_FIELD, pack2(value.0, name.0), ty, span)
    }

    pub fn emit_closure(
        &mut self,
        parameters: &[LocalIdx],
        captures: &[CaptureSpec],
        body: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(parameters.len() as u32);
        self.extra.push(captures.len() as u32);
        for p in parameters {
            self.extra.push(p.0);
        }
        for c in captures {
            self.extra
                .extend_from_slice(&[c.binding.0, c.ty.core.0, c.ty.env.0, c.initializer.0]);
        }
        self.push_expr(RawOp::CLOSURE, pack2(body.0, idx.0), ty, span)
    }

    pub fn emit_function_instance(
        &mut self,
        declaration: DeclId,
        arguments: ExtraSlice,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if arguments.len == 0 {
            self.push_expr(
                RawOp::FUNCTION_INSTANCE,
                pack2(declaration.0, SENTINEL_U32),
                ty,
                span,
            )
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(arguments.start);
            self.extra.push(arguments.len);
            self.push_expr(
                RawOp::FUNCTION_INSTANCE,
                pack2(declaration.0, idx.0),
                ty,
                span,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_trait_method(
        &mut self,
        interface: DeclId,
        member: DeclId,
        interface_arguments: ExtraSlice,
        method_arguments: ExtraSlice,
        subject: TypeRef,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            interface.0,
            interface_arguments.start,
            interface_arguments.len,
            method_arguments.start,
            method_arguments.len,
            subject.core.0,
            subject.env.0,
        ]);
        self.push_expr(RawOp::TRAIT_METHOD, pack2(member.0, idx.0), ty, span)
    }

    pub fn emit_associated_value(
        &mut self,
        interface: DeclId,
        member: DeclId,
        interface_arguments: ExtraSlice,
        subject: TypeRef,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            interface.0,
            interface_arguments.start,
            interface_arguments.len,
            subject.core.0,
            subject.env.0,
        ]);
        self.push_expr(RawOp::ASSOCIATED_VALUE, pack2(member.0, idx.0), ty, span)
    }

    pub fn emit_comptime_fn_instance(
        &mut self,
        declaration: DeclId,
        inputs: &ClauseOperandsInput,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(inputs.statements.len() as u32);
        self.extra.push(inputs.arguments.len() as u32);
        self.extra.push(inputs.observations.len() as u32);
        for s in &inputs.statements {
            self.extra.push(s.0);
        }
        for a in &inputs.arguments {
            self.extra.push(a.0);
        }
        for &(slot, term) in &inputs.observations {
            self.extra.push(slot);
            self.extra.push(term.0);
        }
        self.push_expr(
            RawOp::COMPTIME_FN_INSTANCE,
            pack2(declaration.0, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_planned_fn_instance(
        &mut self,
        declaration: DeclId,
        arguments: &[NormalFormArgumentInput],
        plan: Option<&NormalFormInputPlanInput>,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let arg_offs: Vec<u32> = arguments
            .iter()
            .map(|a| encode_nf_arg(&mut self.extra, a).0)
            .collect();
        let plan_off = plan.map_or(ExtraIdx::NONE, |p| encode_nf_plan(&mut self.extra, p));
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(plan_off.0);
        self.extra.push(arg_offs.len() as u32);
        self.extra.extend_from_slice(&arg_offs);
        self.push_expr(
            RawOp::PLANNED_FN_INSTANCE,
            pack2(declaration.0, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_build_metadata(
        &mut self,
        owner: u64,
        selector: ExprId,
        entries: &[BuildMetadataEntry],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(owner as u32);
        self.extra.push((owner >> 32) as u32);
        self.extra.push(entries.len() as u32);
        for e in entries {
            self.extra
                .extend_from_slice(&[e.key.0, e.id as u32, (e.id >> 32) as u32, e.term.0]);
        }
        self.push_expr(RawOp::BUILD_METADATA, pack2(selector.0, idx.0), ty, span)
    }

    // --- E. Scalar arithmetic, comparisons, logic & bit vectors ---

    pub fn emit_int_neg(&mut self, expr: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::INT_NEG, expr.0 as u64, ty, span)
    }

    pub fn emit_int_binary(
        &mut self,
        op: IntegerOp,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(op.to_raw_op(), pack2(left.0, right.0), ty, span)
    }

    pub fn emit_float_neg(&mut self, expr: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::FLOAT_NEG, expr.0 as u64, ty, span)
    }

    pub fn emit_float_binary(
        &mut self,
        op: FloatOp,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(op.to_raw_op(), pack2(left.0, right.0), ty, span)
    }

    pub fn emit_binary(
        &mut self,
        op: RawOp,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(op, pack2(left.0, right.0), ty, span)
    }

    pub fn emit_not(&mut self, expr: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::NOT, expr.0 as u64, ty, span)
    }

    pub fn emit_unary_conv(
        &mut self,
        op: UnaryConvOp,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::UNARY_CONV, pack_sub(op as u8, operand.0), ty, span)
    }

    pub fn emit_bit_slice(
        &mut self,
        value: ExprId,
        start: u32,
        end: u32,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if start <= u16::MAX as u32 && end <= u16::MAX as u32 {
            self.push_expr(
                RawOp::BIT_SLICE,
                pack_bit_slice_inline(value, start, end),
                ty,
                span,
            )
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(start);
            self.extra.push(end);
            self.push_expr(RawOp::BIT_SLICE_WIDE, pack2(value.0, idx.0), ty, span)
        }
    }

    pub fn emit_bit_window(
        &mut self,
        value: ExprId,
        start: ExprId,
        end: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(start.0);
        self.extra.push(end.0);
        self.push_expr(RawOp::BIT_WINDOW, pack2(value.0, idx.0), ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_bit_assign(
        &mut self,
        root: LocalIdx,
        fields: &[PlaceField],
        storage_type: TypeRef,
        start: u32,
        end: u32,
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            storage_type.core.0,
            storage_type.env.0,
            start,
            end,
            root.0,
            fields.len() as u32,
        ]);
        for f in fields {
            self.extra.push(f.owner.to_raw());
            self.extra.push(f.index);
        }
        self.push_expr(RawOp::BIT_ASSIGN, pack2(value.0, idx.0), ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_bit_update(
        &mut self,
        root: LocalIdx,
        fields: &[PlaceField],
        storage_type: TypeRef,
        selections: &[BitSelection],
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            storage_type.core.0,
            storage_type.env.0,
            root.0,
            fields.len() as u32,
            selections.len() as u32,
        ]);
        for f in fields {
            self.extra.push(f.owner.to_raw());
            self.extra.push(f.index);
        }
        encode_bit_selections(&mut self.extra, selections);
        self.push_expr(RawOp::BIT_UPDATE, pack2(value.0, idx.0), ty, span)
    }

    pub fn emit_bit_write_ptr(
        &mut self,
        pointer: ExprId,
        selections: &[BitSelection],
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(value.0);
        self.extra.push(selections.len() as u32);
        encode_bit_selections(&mut self.extra, selections);
        self.push_expr(RawOp::BIT_WRITE_PTR, pack2(pointer.0, idx.0), ty, span)
    }

    // --- F. Runtime pointers ---

    pub fn emit_address_of(&mut self, expr: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::ADDRESS_OF, expr.0 as u64, ty, span)
    }

    pub fn emit_const_address(
        &mut self,
        declaration: DeclId,
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::CONST_ADDRESS,
            pack2(declaration.0, value.0),
            ty,
            span,
        )
    }

    pub fn emit_static_address(
        &mut self,
        declaration: DeclId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::STATIC_ADDRESS, declaration.0 as u64, ty, span)
    }

    pub fn emit_read_ptr(&mut self, pointer: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::READ_PTR, pointer.0 as u64, ty, span)
    }

    pub fn emit_write_ptr(
        &mut self,
        pointer: ExprId,
        value: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::WRITE_PTR, pack2(pointer.0, value.0), ty, span)
    }

    pub fn emit_ptr_field(
        &mut self,
        pointer: ExprId,
        declaration: OptDeclId,
        index: u32,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if declaration.0 == SENTINEL_U32 {
            self.push_expr(RawOp::PTR_FIELD, pack2(pointer.0, index), ty, span)
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(declaration.0);
            self.extra.push(index);
            self.push_expr(RawOp::PTR_FIELD_EXPLICIT, pack2(pointer.0, idx.0), ty, span)
        }
    }

    pub fn emit_ptr_anon_field(
        &mut self,
        pointer: ExprId,
        name: OptSymId,
        index: u32,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        if name.0 == SENTINEL_U32 {
            self.push_expr(RawOp::PTR_ANON_FIELD, pack2(pointer.0, index), ty, span)
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(name.0);
            self.extra.push(index);
            self.push_expr(
                RawOp::PTR_ANON_FIELD_EXPLICIT,
                pack2(pointer.0, idx.0),
                ty,
                span,
            )
        }
    }

    // --- G. Type constructors, normal forms & staged inline ---

    pub fn emit_type_unary(
        &mut self,
        op: TypeUnaryOp,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::TYPE_UNARY, pack_sub(op as u8, operand.0), ty, span)
    }

    pub fn emit_trait_object_type(
        &mut self,
        interface: DeclId,
        arguments: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(arguments.len() as u32);
        for a in arguments {
            self.extra.push(a.0);
        }
        self.push_expr(
            RawOp::TRAIT_OBJECT_TYPE,
            pack2(interface.0, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_closure_type(
        &mut self,
        environment: &[ExprId],
        signature: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(environment.len() as u32);
        for e in environment {
            self.extra.push(e.0);
        }
        self.push_expr(RawOp::CLOSURE_TYPE, pack2(signature.0, idx.0), ty, span)
    }

    pub fn emit_function_type(
        &mut self,
        comptime: bool,
        comptime_parameters: &[bool],
        parameters: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        debug_assert_eq!(comptime_parameters.len(), parameters.len());
        let idx = ExtraIdx::from_usize(self.extra.len());
        encode_bool_bitset(&mut self.extra, comptime_parameters);
        for p in parameters {
            self.extra.push(p.0);
        }
        let data = pack_function_type_data(comptime, parameters.len() as u32, idx);
        self.push_expr(RawOp::FUNCTION_TYPE, data, ty, span)
    }

    pub fn emit_function_result_type(
        &mut self,
        signature: ExprId,
        result: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::FUNCTION_RESULT_TYPE,
            pack2(signature.0, result.0),
            ty,
            span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_nominal_type(
        &mut self,
        declaration: DeclId,
        preparations: &[NormalFormPreparation],
        bindings: Option<&[LocalIdx]>,
        order: Option<&[u32]>,
        arguments: &[NormalFormArgumentInput],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let arg_offs: Vec<u32> = arguments
            .iter()
            .map(|a| encode_nf_arg(&mut self.extra, a).0)
            .collect();
        let idx = ExtraIdx::from_usize(self.extra.len());
        let flags = (bindings.is_some() as u32) | ((order.is_some() as u32) << 1);
        let bind_slice = bindings.unwrap_or(&[]);
        let ord_slice = order.unwrap_or(&[]);
        self.extra.extend_from_slice(&[
            flags,
            preparations.len() as u32,
            bind_slice.len() as u32,
            ord_slice.len() as u32,
            arg_offs.len() as u32,
        ]);
        for p in preparations {
            self.extra.push(p.before);
            self.extra.push(p.expression.0);
        }
        for b in bind_slice {
            self.extra.push(b.0);
        }
        self.extra.extend_from_slice(ord_slice);
        self.extra.extend_from_slice(&arg_offs);
        self.push_expr(RawOp::NOMINAL_TYPE, pack2(declaration.0, idx.0), ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_with_type_inputs(
        &mut self,
        projections: &[TypeProjectionInput],
        preparations: &[NormalFormPreparation],
        parameters: &[DeclId],
        arguments: &[NormalFormArgumentInput],
        body: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let arg_offs: Vec<u32> = arguments
            .iter()
            .map(|a| encode_nf_arg(&mut self.extra, a).0)
            .collect();
        let mut proj_words = Vec::new();
        for p in projections {
            proj_words.push(p.slot);
            proj_words.push(p.path.len() as u32);
            for &c in &p.path {
                proj_words.push(c as u32);
            }
        }
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.extend_from_slice(&[
            projections.len() as u32,
            proj_words.len() as u32,
            preparations.len() as u32,
            parameters.len() as u32,
            arg_offs.len() as u32,
        ]);
        self.extra.extend_from_slice(&proj_words);
        for p in preparations {
            self.extra.push(p.before);
            self.extra.push(p.expression.0);
        }
        for d in parameters {
            self.extra.push(d.0);
        }
        self.extra.extend_from_slice(&arg_offs);
        self.push_expr(RawOp::WITH_TYPE_INPUTS, pack2(body.0, idx.0), ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_check_type_alias(
        &mut self,
        declaration: DeclId,
        preparations: &[NormalFormPreparation],
        bindings: Option<&[LocalIdx]>,
        order: Option<&[u32]>,
        arguments: &[NormalFormArgumentInput],
        body: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let arg_offs: Vec<u32> = arguments
            .iter()
            .map(|a| encode_nf_arg(&mut self.extra, a).0)
            .collect();
        let idx = ExtraIdx::from_usize(self.extra.len());
        let flags = (bindings.is_some() as u32) | ((order.is_some() as u32) << 1);
        let bind_slice = bindings.unwrap_or(&[]);
        let ord_slice = order.unwrap_or(&[]);
        self.extra.extend_from_slice(&[
            body.0,
            flags,
            preparations.len() as u32,
            bind_slice.len() as u32,
            ord_slice.len() as u32,
            arg_offs.len() as u32,
        ]);
        for p in preparations {
            self.extra.push(p.before);
            self.extra.push(p.expression.0);
        }
        for b in bind_slice {
            self.extra.push(b.0);
        }
        self.extra.extend_from_slice(ord_slice);
        self.extra.extend_from_slice(&arg_offs);
        self.push_expr(
            RawOp::CHECK_TYPE_ALIAS,
            pack2(declaration.0, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_normal_form_type(
        &mut self,
        head: DeclId,
        arguments: &[NormalFormArgumentInput],
        plan: Option<&NormalFormInputPlanInput>,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let arg_offs: Vec<u32> = arguments
            .iter()
            .map(|a| encode_nf_arg(&mut self.extra, a).0)
            .collect();
        let plan_off = plan.map_or(ExtraIdx::NONE, |p| encode_nf_plan(&mut self.extra, p));
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(plan_off.0);
        self.extra.push(arg_offs.len() as u32);
        self.extra.extend_from_slice(&arg_offs);
        self.push_expr(RawOp::NORMAL_FORM_TYPE, pack2(head.0, idx.0), ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_apply_normal_form(
        &mut self,
        callee: ExprId,
        input_ids: &[DeclId],
        arguments: &[NormalFormArgumentInput],
        plan: Option<&NormalFormInputPlanInput>,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let arg_offs: Vec<u32> = arguments
            .iter()
            .map(|a| encode_nf_arg(&mut self.extra, a).0)
            .collect();
        let plan_off = plan.map_or(ExtraIdx::NONE, |p| encode_nf_plan(&mut self.extra, p));
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(plan_off.0);
        self.extra.push(input_ids.len() as u32);
        self.extra.push(arg_offs.len() as u32);
        for d in input_ids {
            self.extra.push(d.0);
        }
        self.extra.extend_from_slice(&arg_offs);
        self.push_expr(RawOp::APPLY_NORMAL_FORM, pack2(callee.0, idx.0), ty, span)
    }

    pub fn emit_type_equal(
        &mut self,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::TYPE_EQUAL, pack2(left.0, right.0), ty, span)
    }

    // --- H. Reflection, diagnostics, comptime construction & list/object/text ---

    pub fn emit_reflect_unary(
        &mut self,
        op: ReflectUnaryOp,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::REFLECT_UNARY,
            pack_sub(op as u8, operand.0),
            ty,
            span,
        )
    }

    pub fn emit_implicit_query(
        &mut self,
        kind: ImplicitQueryKind,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::IMPLICIT_QUERY,
            pack_sub(kind as u8, operand.0),
            ty,
            span,
        )
    }

    pub fn emit_enum_structure(
        &mut self,
        subject: ExprId,
        query: EnumStructureQuery,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::ENUM_STRUCTURE,
            pack_sub(query as u8, subject.0),
            ty,
            span,
        )
    }

    pub fn emit_type_kind(
        &mut self,
        kind: TypeKindQuery,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::TYPE_KIND, pack_sub(kind as u8, operand.0), ty, span)
    }

    pub fn emit_type_qualified(
        &mut self,
        qualifier: TypeQualifier,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::TYPE_QUALIFIED,
            pack_sub(qualifier as u8, operand.0),
            ty,
            span,
        )
    }

    pub fn emit_type_layout(
        &mut self,
        query: TypeLayoutQuery,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::TYPE_LAYOUT,
            pack_sub(query as u8, operand.0),
            ty,
            span,
        )
    }

    pub fn emit_object_edit(
        &mut self,
        subject: ExprId,
        operation: ObjectEditKind,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::OBJECT_EDIT,
            pack_sub(operation as u8, subject.0),
            ty,
            span,
        )
    }

    pub fn emit_object_query(
        &mut self,
        subject: ExprId,
        query: ObjectQueryKind,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::OBJECT_QUERY,
            pack_sub(query as u8, subject.0),
            ty,
            span,
        )
    }

    pub fn emit_text_query(
        &mut self,
        subject: ExprId,
        query: TextQueryKind,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.header.flags |= BodyFlags::MENTIONS_STR;
        self.push_expr(
            RawOp::TEXT_QUERY,
            pack_sub(query as u8, subject.0),
            ty,
            span,
        )
    }

    pub fn emit_construct_struct(
        &mut self,
        fields: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::CONSTRUCT_STRUCT, fields.0 as u64, ty, span)
    }

    pub fn emit_construct_enum(
        &mut self,
        variant: ExprId,
        fields: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::CONSTRUCT_ENUM, pack2(variant.0, fields.0), ty, span)
    }

    pub fn emit_variant_field_type(
        &mut self,
        subject: ExprId,
        variant: ExprId,
        field: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(variant.0);
        self.extra.push(field.0);
        self.push_expr(RawOp::VARIANT_FIELD_TYPE, pack2(subject.0, idx.0), ty, span)
    }

    pub fn emit_comptime_field_entry(
        &mut self,
        value: ExprId,
        field: ExprId,
        entry_ty: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(field.0);
        self.extra.push(entry_ty.0);
        self.push_expr(RawOp::COMPTIME_FIELD_ENTRY, pack2(value.0, idx.0), ty, span)
    }

    pub fn emit_enum_variant_field_ptr(
        &mut self,
        pointer: ExprId,
        variant: ExprId,
        field: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(variant.0);
        self.extra.push(field.0);
        self.push_expr(
            RawOp::ENUM_VARIANT_FIELD_PTR,
            pack2(pointer.0, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_compile_error(&mut self, msg: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::COMPILE_ERROR, msg.0 as u64, ty, span)
    }

    pub fn emit_diagnostic(&mut self, packet: ExprId, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(RawOp::EMIT_DIAGNOSTIC, packet.0 as u64, ty, span)
    }

    pub fn emit_build_nominal(
        &mut self,
        kind: BuildNominalKind,
        packet: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::BUILD_NOMINAL,
            pack_sub(kind as u8, packet.0),
            ty,
            span,
        )
    }

    pub fn emit_publish_local_def(
        &mut self,
        template: DeclId,
        captures: &[(LocalIdx, ExprId)],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(captures.len() as u32);
        for &(local, expr) in captures {
            self.extra.push(local.0);
            self.extra.push(expr.0);
        }
        self.push_expr(RawOp::PUBLISH_LOCAL_DEF, pack2(template.0, idx.0), ty, span)
    }

    // --- I. Verification predicates, memory spec views/effects & CMTT ---

    pub fn emit_predicate(
        &mut self,
        kind: PredicateKind,
        role: Option<PredicateRole>,
        condition: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::PREDICATE,
            pack_sub(pack_predicate_sub(kind, role), condition.0),
            ty,
            span,
        )
    }

    pub fn emit_memory_view_root(
        &mut self,
        root: MemoryRootKind,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::MEM_SPEC_NULLARY,
            pack_mem_spec_nullary(Some(root)),
            ty,
            span,
        )
    }

    pub fn emit_memory_view_empty(&mut self, ty: TypeRef, span: SourceRange) -> ExprId {
        self.push_expr(
            RawOp::MEM_SPEC_NULLARY,
            pack_mem_spec_nullary(None),
            ty,
            span,
        )
    }

    pub fn emit_mem_spec_unary(
        &mut self,
        op: MemSpecUnaryOp,
        operand: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(
            RawOp::MEM_SPEC_UNARY,
            pack_sub(op as u8, operand.0),
            ty,
            span,
        )
    }

    pub fn emit_mem_ref_cell_view(
        &mut self,
        target: ExprId,
        range: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::MEM_REF_CELL_VIEW, pack2(target.0, range.0), ty, span)
    }

    pub fn emit_mem_view_union(
        &mut self,
        views: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for v in views {
            self.extra.push(v.0);
        }
        self.push_expr(
            RawOp::MEM_VIEW_UNION,
            pack2(views.len() as u32, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_mem_effect_atomic(
        &mut self,
        kind: AtomicMemoryEffectKind,
        view: ExprId,
        target: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(view.0);
        self.extra.push(target.0);
        self.push_expr(
            RawOp::MEM_EFFECT_ATOMIC,
            pack_sub(kind as u8, idx.0),
            ty,
            span,
        )
    }

    pub fn emit_mem_effect_join(
        &mut self,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::MEM_EFFECT_JOIN, pack2(left.0, right.0), ty, span)
    }

    pub fn emit_mem_separated(
        &mut self,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::MEM_SEPARATED, pack2(left.0, right.0), ty, span)
    }

    pub fn emit_mem_sub_view(
        &mut self,
        left: ExprId,
        right: ExprId,
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        self.push_expr(RawOp::MEM_SUB_VIEW, pack2(left.0, right.0), ty, span)
    }

    pub fn emit_assert_reachability(
        &mut self,
        value: ExprId,
        targets: &[ExprId],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(targets.len() as u32);
        for t in targets {
            self.extra.push(t.0);
        }
        self.push_expr(RawOp::ASSERT_REACHABILITY, pack2(value.0, idx.0), ty, span)
    }

    pub fn emit_quote_expr(
        &mut self,
        fragment: FragmentIdx,
        ports: &[PortBinding],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(ports.len() as u32);
        for p in ports {
            self.extra.push(p.port.0);
            self.extra.push(p.local.0);
        }
        self.push_expr(RawOp::QUOTE_EXPR, pack2(fragment.0, idx.0), ty, span)
    }

    pub fn emit_splice_expr(
        &mut self,
        code: ExprId,
        ports: &[PortBinding],
        ty: TypeRef,
        span: SourceRange,
    ) -> ExprId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(ports.len() as u32);
        for p in ports {
            self.extra.push(p.port.0);
            self.extra.push(p.local.0);
        }
        self.push_expr(RawOp::SPLICE_EXPR, pack2(code.0, idx.0), ty, span)
    }

    // ========================================================================
    // Pure-local hygienic CMTT fragment splicing (zero global counters!)
    // ========================================================================

    /// Hygienically splice `fragment` into `self` with O(L) dense local rebasing,
    /// port substitution, and unit-local expansion provenance relocation.
    ///
    /// Returns the rebased root [`ExprId`] in `self`.
    pub fn splice_fragment(
        &mut self,
        fragment: &BodyFragment,
        port_args: &[(SymId, LocalIdx)],
        splice_site: SourceRange,
    ) -> ExprId {
        self.splice_fragment_with_nested_splices(fragment, port_args, &[], splice_site)
    }

    /// Splice `fragment` into `self`, additionally replacing any listed nested
    /// `SpliceExpr` expression IDs `(splice_expr_id, code_expr_id, inner_fragment, inner_ports)`
    /// directly with the spliced `inner_fragment` while preserving dense local/pattern/expr maps.
    pub fn splice_fragment_with_nested_splices(
        &mut self,
        fragment: &BodyFragment,
        port_args: &[(SymId, LocalIdx)],
        nested_splices: &[(ExprId, ExprId, &BodyFragment, Vec<(SymId, LocalIdx)>)],
        splice_site: SourceRange,
    ) -> ExprId {
        let src = &fragment.ir;

        // 1. Dense O(L) local map: ports map to caller locals; ONLY fragment-internal locals
        // actually referenced by `src` (or nested splices / live nested quote fragments) allocate
        // fresh slots in `self`, preventing exponential O(3^V) dead-local amplification across
        // repeated quote/splice loops (e.g. `derive Clone` over multi-variant enums).
        let mut used_local = vec![false; src.locals.len()];
        let mut has_live_quote_expr = false;
        let mark_local = |used: &mut [bool], l: LocalIdx| {
            if let Some(slot) = l.to_option().and_then(|idx| used.get_mut(idx.index())) {
                *slot = true;
            }
        };
        for (_, _, _, inner_ports) in nested_splices {
            for &(_, loc) in inner_ports {
                mark_local(&mut used_local, loc);
            }
        }
        for pi in 0..src.patterns.len() {
            match src.pat_view(PatId::from_usize(pi)) {
                PatView::Binding { local, .. } | PatView::Observe { local, .. } => {
                    mark_local(&mut used_local, local);
                }
                PatView::Remap { bindings, .. } => {
                    for (f, t) in bindings.iter() {
                        mark_local(&mut used_local, f);
                        mark_local(&mut used_local, t);
                    }
                }
                PatView::CodeEvidence(outputs) => {
                    for (l, _) in outputs.iter() {
                        mark_local(&mut used_local, l);
                    }
                }
                _ => {}
            }
        }
        for ei in 0..src.node_count() {
            let eid = ExprId::from_usize(ei);
            if nested_splices
                .iter()
                .any(|&(s, c, _, _)| s == eid || (c.is_some() && c == eid))
            {
                continue;
            }
            match src.expr_view(eid) {
                ExprView::Local(l) | ExprView::Break(l) | ExprView::Continue(l) => {
                    mark_local(&mut used_local, l);
                }
                ExprView::Let { binding, .. } => mark_local(&mut used_local, binding),
                ExprView::AssignLocal { root, .. } => mark_local(&mut used_local, root),
                ExprView::AssignPlace { place, .. }
                | ExprView::BitAssign { place, .. }
                | ExprView::BitUpdate { place, .. } => mark_local(&mut used_local, place.root),
                ExprView::Loop { identity, .. } => mark_local(&mut used_local, identity),
                ExprView::Call {
                    parameter_bindings, ..
                }
                | ExprView::DynCall {
                    parameter_bindings, ..
                } => {
                    for l in parameter_bindings.iter() {
                        mark_local(&mut used_local, l);
                    }
                }
                ExprView::Closure {
                    parameters,
                    captures,
                    ..
                } => {
                    for l in parameters.iter() {
                        mark_local(&mut used_local, l);
                    }
                    for c in captures.iter() {
                        mark_local(&mut used_local, c.binding);
                    }
                }
                ExprView::PlannedFnInstance { plan, .. }
                | ExprView::NormalFormType { plan, .. }
                | ExprView::ApplyNormalForm { plan, .. } => {
                    if let Some(p) = plan {
                        for l in p.bindings.iter() {
                            mark_local(&mut used_local, l);
                        }
                    }
                }
                ExprView::NominalType { bindings, .. }
                | ExprView::CheckTypeAlias { bindings, .. } => {
                    if let Some(bs) = bindings {
                        for l in bs.iter() {
                            mark_local(&mut used_local, l);
                        }
                    }
                }
                ExprView::PublishLocalDef { captures, .. } => {
                    for (l, _) in captures.iter() {
                        mark_local(&mut used_local, l);
                    }
                }
                ExprView::QuoteExpr { ports, .. } => {
                    has_live_quote_expr = true;
                    for p in ports.iter() {
                        mark_local(&mut used_local, p.local);
                    }
                }
                ExprView::SpliceExpr { ports, .. } => {
                    for p in ports.iter() {
                        mark_local(&mut used_local, p.local);
                    }
                }
                _ => {}
            }
        }
        if has_live_quote_expr {
            for qf in &src.quote_fragments {
                for port in qf.ports.iter() {
                    mark_local(&mut used_local, port.default_caller_local);
                }
                for cap in qf.capture_outer_locals.iter() {
                    mark_local(&mut used_local, cap.outer_local);
                }
            }
        }

        let mut local_map = vec![LocalIdx::NONE; src.locals.len()];
        for port in fragment.ports.iter() {
            let target = port_args
                .iter()
                .find(|&&(name, _)| name == port.name)
                .map(|&(_, local)| local)
                .or_else(|| port.default_caller_local.to_option());
            if let Some(target_local) = target {
                local_map[port.fragment_local.index()] = target_local;
            }
        }
        for (i, meta) in src.locals.iter().enumerate() {
            if local_map[i].is_none() && used_local[i] {
                local_map[i] = self.push_local(*meta);
            }
        }

        // 1.5. Pre-splice nested CMTT fragments into `self` before computing `pat_base`/`expr_base`
        // so all remaining expressions & patterns in `fragment` preserve exact 1-to-1 base shifts!
        let mut pre_spliced: Vec<(ExprId, ExprId)> = Vec::with_capacity(nested_splices.len());
        let mut dead_code_exprs: Vec<ExprId> = Vec::with_capacity(nested_splices.len());
        for (splice_eid, code_eid, inner_frag, inner_ports) in nested_splices {
            let mapped_ports: Vec<(SymId, LocalIdx)> = inner_ports
                .iter()
                .map(|&(sym, loc)| {
                    let mapped = local_map
                        .get(loc.index())
                        .copied()
                        .filter(|l| l.is_some())
                        .unwrap_or(loc);
                    (sym, mapped)
                })
                .collect();
            let spliced_root = self.splice_fragment(inner_frag, &mapped_ports, splice_site);
            pre_spliced.push((*splice_eid, spliced_root));
            if code_eid.is_some() {
                dead_code_exprs.push(*code_eid);
            }
        }

        // 2. Relocate unit-local expansion provenance table.
        let exp_base = self.expansions.len() as u32;
        let relocate_span = |range: SourceRange| -> SourceRange {
            match source_range_expansion_index(range) {
                Some(idx) => generated_source_range(idx + exp_base),
                None => range,
            }
        };
        for exp in &src.expansions {
            self.expansions.push(ExpansionSource {
                original: relocate_span(exp.original),
                site: relocate_span(exp.site),
            });
        }

        // 3. Copy match plans and live nested quote fragments with linear base shifts.
        let plan_base = self.match_plans.len() as u32;
        self.match_plans.extend(src.match_plans.iter().cloned());
        let frag_base = self.quote_fragments.len() as u32;
        if has_live_quote_expr {
            for qf in &src.quote_fragments {
                let mut cloned = qf.clone();
                for port in cloned.ports.iter_mut() {
                    if let Some(dl) = port.default_caller_local.to_option()
                        && let Some(&mapped) = local_map.get(dl.index())
                        && mapped.is_some()
                    {
                        port.default_caller_local = mapped;
                    }
                }
                for cap in cloned.capture_outer_locals.iter_mut() {
                    if let Some(ol) = cap.outer_local.to_option()
                        && let Some(&mapped) = local_map.get(ol.index())
                        && mapped.is_some()
                    {
                        cap.outer_local = mapped;
                    }
                }
                self.quote_fragments.push(cloned);
            }
        }

        let expr_base = self.ops.len() as u32;
        let pat_base = self.patterns.len() as u32;

        let map_expr = |e: ExprId| -> ExprId {
            if e.is_none() {
                ExprId::NONE
            } else if let Some(&(_, replacement)) = pre_spliced.iter().find(|&&(k, _)| k == e) {
                replacement
            } else {
                ExprId(e.0 + expr_base)
            }
        };
        let map_pat = |p: PatId| -> PatId {
            if p.is_none() {
                PatId::NONE
            } else {
                PatId(p.0 + pat_base)
            }
        };
        let map_local = |l: LocalIdx| -> LocalIdx {
            if l.is_none() {
                LocalIdx::NONE
            } else {
                let mapped = local_map.get(l.index()).copied().unwrap_or(LocalIdx::NONE);
                debug_assert!(
                    mapped.is_some(),
                    "unmarked local {l:?} referenced during splice_fragment_with_nested_splices"
                );
                mapped
            }
        };
        let map_plan = |m: MatchPlanIdx| -> MatchPlanIdx {
            if m.is_none() {
                MatchPlanIdx::NONE
            } else {
                MatchPlanIdx(m.0 + plan_base)
            }
        };

        // 4. Copy & rebase all patterns in dense index order 0..P.
        for pi in 0..src.patterns.len() {
            let pid = PatId::from_usize(pi);
            let pspan = self.push_expansion(relocate_span(src.pat_span(pid)), splice_site);
            match src.pat_view(pid) {
                PatView::Wild => {
                    self.pat_wild(pspan);
                }
                PatView::Unit => {
                    self.pat_unit(pspan);
                }
                PatView::OptionalAbsent => {
                    self.pat_optional_absent(pspan);
                }
                PatView::OptionalPresent(inner) => {
                    self.pat_optional_present(map_pat(inner), pspan);
                }
                PatView::Binding { local, inner } => {
                    self.pat_binding(map_local(local), map_pat(inner), pspan);
                }
                PatView::Observe { local, inner } => {
                    self.pat_observe(map_local(local), map_pat(inner), pspan);
                }
                PatView::ErrorResult { label, inner } => {
                    self.pat_error_result(label, map_pat(inner), pspan);
                }
                PatView::LitInline(lit) => {
                    self.pat_lit_inline(lit, pspan);
                }
                PatView::LitTerm(term) => {
                    self.pat_lit_term(term, pspan);
                }
                PatView::LitPending {
                    is_float,
                    negative,
                    spelling,
                } => {
                    self.pat_lit_pending(is_float, negative, spelling, pspan);
                }
                PatView::VariantUnit { declaration, index } => {
                    self.pat_variant(declaration, index, &[], pspan);
                }
                PatView::Variant {
                    declaration,
                    index,
                    fields,
                } => {
                    let mapped: Vec<PatId> = fields.iter().map(map_pat).collect();
                    self.pat_variant(declaration, index, &mapped, pspan);
                }
                PatView::Record {
                    declaration,
                    fields,
                } => {
                    let mapped: Vec<PatId> = fields.iter().map(map_pat).collect();
                    self.pat_record(declaration, &mapped, pspan);
                }
                PatView::AnonRecord(fields) => {
                    let mapped: Vec<(SymId, PatId)> =
                        fields.iter().map(|(s, p)| (s, map_pat(p))).collect();
                    self.pat_anon_record(&mapped, pspan);
                }
                PatView::Tuple(fields) => {
                    let mapped: Vec<PatId> = fields.iter().map(map_pat).collect();
                    self.pat_tuple(&mapped, pspan);
                }
                PatView::TypeTuple(fields) => {
                    let mapped: Vec<PatId> = fields.iter().map(map_pat).collect();
                    self.pat_type_tuple(&mapped, pspan);
                }
                PatView::NominalType {
                    declaration,
                    fields,
                } => {
                    let mapped: Vec<PatId> = fields.iter().map(map_pat).collect();
                    self.pat_nominal_type(declaration, &mapped, pspan);
                }
                PatView::NormalForm { head, arguments } => {
                    let mapped: Vec<PatId> = arguments.iter().map(map_pat).collect();
                    self.pat_normal_form(head, &mapped, pspan);
                }
                PatView::Or(pats) => {
                    let mapped: Vec<PatId> = pats.iter().map(map_pat).collect();
                    self.pat_or(&mapped, pspan);
                }
                PatView::Guard { pattern, condition } => {
                    self.pat_guard(map_pat(pattern), map_expr(condition), pspan);
                }
                PatView::Then { first, value, next } => {
                    self.pat_then(map_pat(first), map_expr(value), map_pat(next), pspan);
                }
                PatView::Remap { pattern, bindings } => {
                    let mapped: Vec<(LocalIdx, LocalIdx)> = bindings
                        .iter()
                        .map(|(f, t)| (map_local(f), map_local(t)))
                        .collect();
                    self.pat_remap(map_pat(pattern), &mapped, pspan);
                }
                PatView::CodeEvidence(outputs) => {
                    let mapped: Vec<(LocalIdx, TypeRef)> =
                        outputs.iter().map(|(l, t)| (map_local(l), t)).collect();
                    self.pat_code_evidence(&mapped, pspan);
                }
                PatView::Unknown(op, data) => {
                    let id = PatId::from_usize(self.patterns.ops.len());
                    self.patterns.ops.push(op);
                    self.patterns.data.push(data);
                    self.finish_pat(id, pspan);
                }
            }
        }

        // 5. Copy & rebase all expressions in dense index order 0..N.
        for ei in 0..src.node_count() {
            let eid = ExprId::from_usize(ei);
            let ty = src.ty(eid);
            let span = self.push_expansion(relocate_span(src.span(eid)), splice_site);
            if pre_spliced.iter().any(|&(k, _)| k == eid) || dead_code_exprs.contains(&eid) {
                self.emit_unit(ty, span);
                continue;
            }
            match src.expr_view(eid) {
                ExprView::Unit => {
                    self.emit_unit(ty, span);
                }
                ExprView::LitBool(b) => {
                    self.emit_lit_bool(b, ty, span);
                }
                ExprView::LitChar(c) => {
                    self.emit_lit_char(c, ty, span);
                }
                ExprView::LitF16(bits) => {
                    self.emit_lit_f16(bits, ty, span);
                }
                ExprView::LitBf16(bits) => {
                    self.emit_lit_bf16(bits, ty, span);
                }
                ExprView::LitF32(bits) => {
                    self.emit_lit_f32(bits, ty, span);
                }
                ExprView::LitF64(bits) => {
                    self.emit_lit_f64(bits, ty, span);
                }
                ExprView::LitI64(v) => {
                    self.emit_lit_i64(v, ty, span);
                }
                ExprView::LitU64(v) => {
                    self.emit_lit_u64(v, ty, span);
                }
                ExprView::LitStr(s) => {
                    self.emit_lit_str(s, ty, span);
                }
                ExprView::LitSym(s) => {
                    self.emit_lit_sym(s, ty, span);
                }
                ExprView::LitTerm(t) => {
                    self.emit_lit_term(t, ty, span);
                }
                ExprView::LitPendingNum {
                    is_float,
                    negative,
                    spelling,
                } => {
                    self.emit_lit_pending_num(is_float, negative, spelling, ty, span);
                }
                ExprView::Local(l) => {
                    self.emit_local(map_local(l), ty, span);
                }
                ExprView::Function(d) => {
                    self.emit_function(d, ty, span);
                }
                ExprView::TypeValue(v) => {
                    self.emit_type_value(v, ty, span);
                }
                ExprView::ComptimeValue(v) => {
                    self.emit_comptime_value(v, ty, span);
                }
                ExprView::StagedValue(v) => {
                    self.emit_staged_value(v, ty, span);
                }
                ExprView::OptionalPresent(e) => {
                    self.emit_optional_present(map_expr(e), ty, span);
                }
                ExprView::OptionalAbsent => {
                    self.emit_optional_absent(ty, span);
                }
                ExprView::ErrorConvert { conversion, value } => {
                    self.emit_error_convert(conversion, map_expr(value), ty, span);
                }
                ExprView::EffectResume(e) => {
                    self.emit_effect_resume(map_expr(e), ty, span);
                }
                ExprView::EffectComputation { body, effects } => {
                    let effs: Vec<EffectOp> = effects.iter().collect();
                    self.emit_effect_computation(&effs, map_expr(body), ty, span);
                }
                ExprView::EffectRun { computation, slots } => {
                    self.emit_effect_run(map_expr(computation), slots, ty, span);
                }
                ExprView::EffectRequest {
                    operation,
                    abi,
                    allowed_index,
                    signature,
                    arguments,
                } => {
                    let args: Vec<ExprId> = arguments.iter().map(map_expr).collect();
                    self.emit_effect_request(
                        operation,
                        abi,
                        allowed_index,
                        signature,
                        &args,
                        ty,
                        span,
                    );
                }
                ExprView::EffectHandle {
                    computation,
                    handlers,
                    outer,
                } => {
                    let mut owned_arms: Vec<Vec<MatchArmRef>> = Vec::with_capacity(handlers.len());
                    let mut meta = Vec::with_capacity(handlers.len());
                    for h in handlers.iter() {
                        let arms: Vec<MatchArmRef> = h
                            .arms()
                            .map(|a| MatchArmRef {
                                pattern: map_pat(a.pattern),
                                guard: map_expr(a.guard),
                                body: map_expr(a.body),
                            })
                            .collect();
                        owned_arms.push(arms);
                        meta.push((h.operation, h.abi, h.is_inline, h.fallback, h.signature));
                    }
                    let h_inputs: Vec<EffectHandlerInput<'_>> = meta
                        .iter()
                        .zip(&owned_arms)
                        .map(
                            |(&(operation, abi, is_inline, fallback, signature), arms)| {
                                EffectHandlerInput {
                                    operation,
                                    abi,
                                    is_inline,
                                    fallback,
                                    signature,
                                    arms,
                                }
                            },
                        )
                        .collect();
                    let outer_vec: Vec<EffectOp> = outer.iter().collect();
                    self.emit_effect_handle(map_expr(computation), &h_inputs, &outer_vec, ty, span);
                }
                ExprView::Block { statements, result } => {
                    let stmts: Vec<ExprId> = statements.iter().map(map_expr).collect();
                    self.emit_block(&stmts, map_expr(result), ty, span);
                }
                ExprView::CallPrep { statements, result } => {
                    let stmts: Vec<ExprId> = statements.iter().map(map_expr).collect();
                    self.emit_call_prep(&stmts, map_expr(result), ty, span);
                }
                ExprView::Let { binding, value } => {
                    self.emit_let(map_local(binding), map_expr(value), ty, span);
                }
                ExprView::LetPattern {
                    pattern,
                    value,
                    guard,
                    otherwise,
                } => {
                    self.emit_let_pattern(
                        map_pat(pattern),
                        map_expr(value),
                        map_expr(guard),
                        map_expr(otherwise),
                        ty,
                        span,
                    );
                }
                ExprView::AssignLocal { root, value } => {
                    self.emit_assign(map_local(root), &[], map_expr(value), ty, span);
                }
                ExprView::AssignPlace { place, value } => {
                    let fields: Vec<PlaceField> = place.fields().collect();
                    self.emit_assign(map_local(place.root), &fields, map_expr(value), ty, span);
                }
                ExprView::If {
                    condition,
                    then_branch,
                    else_branch,
                } => {
                    self.emit_if(
                        map_expr(condition),
                        map_expr(then_branch),
                        map_expr(else_branch),
                        ty,
                        span,
                    );
                }
                ExprView::Match {
                    value,
                    match_plan,
                    arms_raw,
                } => {
                    let arms: Vec<MatchArmRef> = ExprView::match_arms(arms_raw)
                        .map(|a| MatchArmRef {
                            pattern: map_pat(a.pattern),
                            guard: map_expr(a.guard),
                            body: map_expr(a.body),
                        })
                        .collect();
                    self.emit_match(map_expr(value), map_plan(match_plan), &arms, ty, span);
                }
                ExprView::Loop { identity, body } => {
                    self.emit_loop(map_local(identity), map_expr(body), ty, span);
                }
                ExprView::Break(l) => {
                    self.emit_break(map_local(l), ty, span);
                }
                ExprView::Continue(l) => {
                    self.emit_continue(map_local(l), ty, span);
                }
                ExprView::Return(e) => {
                    self.emit_return(map_expr(e), ty, span);
                }
                ExprView::Discard(e) => {
                    self.emit_discard(map_expr(e), ty, span);
                }
                ExprView::UnsafeScope(e) => {
                    self.emit_unsafe_scope(map_expr(e), ty, span);
                }
                ExprView::Call {
                    callee,
                    arguments,
                    env_arguments,
                    parameter_bindings,
                } => {
                    let args: Vec<CallArgument> = arguments
                        .iter()
                        .map(|mut a| {
                            a.value = map_expr(a.value);
                            a
                        })
                        .collect();
                    let envs: Vec<ExprId> = env_arguments.iter().map(map_expr).collect();
                    let binds: Vec<LocalIdx> = parameter_bindings.iter().map(map_local).collect();
                    self.emit_call(map_expr(callee), &args, &envs, &binds, ty, span);
                }
                ExprView::CallSimple { callee, arguments } => {
                    let args: Vec<ExprId> = arguments.iter().map(map_expr).collect();
                    if src.ops[ei] == RawOp::PENDING_MEMBER_CALL {
                        self.emit_pending_member_call(map_expr(callee), &args, ty, span);
                    } else {
                        self.emit_call_simple(map_expr(callee), &args, ty, span);
                    }
                }
                ExprView::Intrinsic {
                    family,
                    variant,
                    binding,
                    inputs,
                } => {
                    let ins: Vec<ExprId> = inputs.iter().map(map_expr).collect();
                    self.emit_intrinsic(family, variant, binding, &ins, ty, span);
                }
                ExprView::DynCast {
                    value,
                    interface,
                    interface_arguments,
                    subject,
                    by_pointer,
                    env_arguments,
                    env_identities,
                } => {
                    let eas: Vec<ExprId> = env_arguments.iter().map(map_expr).collect();
                    let eis: Vec<TypeRef> = env_identities.iter().collect();
                    self.emit_dyn_cast(
                        map_expr(value),
                        interface,
                        interface_arguments,
                        subject,
                        by_pointer,
                        &eas,
                        &eis,
                        ty,
                        span,
                    );
                }
                ExprView::DynCall {
                    receiver,
                    interface,
                    interface_arguments,
                    member,
                    by_value_receiver,
                    arguments,
                    parameter_bindings,
                } => {
                    let args: Vec<CallArgument> = arguments
                        .iter()
                        .map(|mut a| {
                            a.value = map_expr(a.value);
                            a
                        })
                        .collect();
                    let binds: Vec<LocalIdx> = parameter_bindings.iter().map(map_local).collect();
                    self.emit_dyn_call(
                        map_expr(receiver),
                        interface,
                        interface_arguments,
                        member,
                        by_value_receiver,
                        &args,
                        &binds,
                        ty,
                        span,
                    );
                }
                ExprView::Tuple(items) => {
                    let v: Vec<ExprId> = items.iter().map(map_expr).collect();
                    self.emit_tuple(&v, ty, span);
                }
                ExprView::Array(items) => {
                    let v: Vec<ExprId> = items.iter().map(map_expr).collect();
                    self.emit_array(&v, ty, span);
                }
                ExprView::TypeList(items) => {
                    let v: Vec<ExprId> = items.iter().map(map_expr).collect();
                    self.emit_type_list(&v, ty, span);
                }
                ExprView::Record {
                    declaration,
                    fields,
                } => {
                    let v: Vec<ExprId> = fields.iter().map(map_expr).collect();
                    self.emit_record(declaration, &v, ty, span);
                }
                ExprView::AnonRecord(fields) => {
                    let v: Vec<ExprId> = fields.iter().map(map_expr).collect();
                    self.emit_anon_record(&v, ty, span);
                }
                ExprView::Object(entries) => {
                    let v: Vec<ObjectEntry> = entries
                        .iter()
                        .map(|e| ObjectEntry {
                            name: e.name,
                            value: map_expr(e.value),
                        })
                        .collect();
                    self.emit_object(&v, ty, span);
                }
                ExprView::VariantUnit { declaration, index } => {
                    self.emit_variant(declaration, index, &[], ty, span);
                }
                ExprView::Variant {
                    declaration,
                    index,
                    fields,
                } => {
                    let v: Vec<ExprId> = fields.iter().map(map_expr).collect();
                    self.emit_variant(declaration, index, &v, ty, span);
                }
                ExprView::Field {
                    value,
                    declaration,
                    index,
                } => {
                    self.emit_field(map_expr(value), declaration, index, ty, span);
                }
                ExprView::AnonField { value, name, index } => {
                    self.emit_anon_field(map_expr(value), name, index, ty, span);
                }
                ExprView::NamedField { value, name } => {
                    self.emit_named_field(map_expr(value), name, ty, span);
                }
                ExprView::Closure {
                    body,
                    parameters,
                    captures,
                } => {
                    let params: Vec<LocalIdx> = parameters.iter().map(map_local).collect();
                    let caps: Vec<CaptureSpec> = captures
                        .iter()
                        .map(|c| CaptureSpec {
                            binding: map_local(c.binding),
                            ty: c.ty,
                            initializer: map_expr(c.initializer),
                        })
                        .collect();
                    self.emit_closure(&params, &caps, map_expr(body), ty, span);
                }
                ExprView::FunctionInstance {
                    declaration,
                    arguments,
                } => {
                    self.emit_function_instance(declaration, arguments, ty, span);
                }
                ExprView::TraitMethod {
                    interface,
                    member,
                    interface_arguments,
                    method_arguments,
                    subject,
                } => {
                    self.emit_trait_method(
                        interface,
                        member,
                        interface_arguments,
                        method_arguments,
                        subject,
                        ty,
                        span,
                    );
                }
                ExprView::AssociatedValue {
                    interface,
                    member,
                    interface_arguments,
                    subject,
                } => {
                    self.emit_associated_value(
                        interface,
                        member,
                        interface_arguments,
                        subject,
                        ty,
                        span,
                    );
                }
                ExprView::ComptimeFnInstance {
                    declaration,
                    inputs,
                } => {
                    let ci = ClauseOperandsInput {
                        statements: inputs.statements.iter().map(map_expr).collect(),
                        arguments: inputs.arguments.iter().map(map_expr).collect(),
                        observations: inputs.observations().collect(),
                    };
                    self.emit_comptime_fn_instance(declaration, &ci, ty, span);
                }
                ExprView::PlannedFnInstance {
                    declaration,
                    arguments,
                    plan,
                } => {
                    let args: Vec<NormalFormArgumentInput> = arguments
                        .iter()
                        .map(|a| rebase_nf_arg(a, &map_expr, &map_pat, &relocate_span))
                        .collect();
                    let plan_owned = plan.map(|p| NormalFormInputPlanInput {
                        order: p.order.to_vec(),
                        bindings: p.bindings.iter().map(map_local).collect(),
                        preparations: p
                            .preparations
                            .iter()
                            .map(|pr| NormalFormPreparation {
                                before: pr.before,
                                expression: map_expr(pr.expression),
                            })
                            .collect(),
                    });
                    self.emit_planned_fn_instance(
                        declaration,
                        &args,
                        plan_owned.as_ref(),
                        ty,
                        span,
                    );
                }
                ExprView::BuildMetadata {
                    owner,
                    selector,
                    entries,
                } => {
                    let es: Vec<BuildMetadataEntry> = entries.iter().collect();
                    self.emit_build_metadata(owner, map_expr(selector), &es, ty, span);
                }
                ExprView::IntNeg(e) => {
                    self.emit_int_neg(map_expr(e), ty, span);
                }
                ExprView::IntBinary { op, left, right } => {
                    self.emit_int_binary(op, map_expr(left), map_expr(right), ty, span);
                }
                ExprView::FloatNeg(e) => {
                    self.emit_float_neg(map_expr(e), ty, span);
                }
                ExprView::FloatBinary { op, left, right } => {
                    self.emit_float_binary(op, map_expr(left), map_expr(right), ty, span);
                }
                ExprView::ScalarEq(l, r) => {
                    self.emit_binary(RawOp::SCALAR_EQ, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::TemplateEq(l, r) => {
                    self.emit_binary(RawOp::TEMPLATE_EQ, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::ScalarLe(l, r) => {
                    self.emit_binary(RawOp::SCALAR_LE, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::ScalarLt(l, r) => {
                    self.emit_binary(RawOp::SCALAR_LT, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::ScalarGt(l, r) => {
                    self.emit_binary(RawOp::SCALAR_GT, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::ScalarGe(l, r) => {
                    self.emit_binary(RawOp::SCALAR_GE, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::BitEq(l, r) => {
                    self.emit_binary(RawOp::BIT_EQ, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::Not(e) => {
                    self.emit_not(map_expr(e), ty, span);
                }
                ExprView::And(l, r) => {
                    self.emit_binary(RawOp::AND, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::Or(l, r) => {
                    self.emit_binary(RawOp::OR, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::UnaryConv { op, operand } => {
                    self.emit_unary_conv(op, map_expr(operand), ty, span);
                }
                ExprView::BitIndex(v, i) => {
                    self.emit_binary(RawOp::BIT_INDEX, map_expr(v), map_expr(i), ty, span);
                }
                ExprView::BitConcat(l, r) => {
                    self.emit_binary(RawOp::BIT_CONCAT, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::BitSlice { value, start, end } => {
                    self.emit_bit_slice(map_expr(value), start, end, ty, span);
                }
                ExprView::BitWindow { value, start, end } => {
                    self.emit_bit_window(map_expr(value), map_expr(start), map_expr(end), ty, span);
                }
                ExprView::BitAssign {
                    place,
                    storage_type,
                    start,
                    end,
                    value,
                } => {
                    let fields: Vec<PlaceField> = place.fields().collect();
                    self.emit_bit_assign(
                        map_local(place.root),
                        &fields,
                        storage_type,
                        start,
                        end,
                        map_expr(value),
                        ty,
                        span,
                    );
                }
                ExprView::BitUpdate {
                    place,
                    storage_type,
                    selections,
                    value,
                } => {
                    let fields: Vec<PlaceField> = place.fields().collect();
                    let sels: Vec<BitSelection> = selections
                        .map(|s| match s {
                            BitSelection::Static { start, end } => {
                                BitSelection::Static { start, end }
                            }
                            BitSelection::Index(e) => BitSelection::Index(map_expr(e)),
                            BitSelection::Window { start, end, width } => BitSelection::Window {
                                start: map_expr(start),
                                end: map_expr(end),
                                width,
                            },
                        })
                        .collect();
                    self.emit_bit_update(
                        map_local(place.root),
                        &fields,
                        storage_type,
                        &sels,
                        map_expr(value),
                        ty,
                        span,
                    );
                }
                ExprView::BitWritePtr {
                    pointer,
                    selections,
                    value,
                } => {
                    let sels: Vec<BitSelection> = selections
                        .map(|s| match s {
                            BitSelection::Static { start, end } => {
                                BitSelection::Static { start, end }
                            }
                            BitSelection::Index(e) => BitSelection::Index(map_expr(e)),
                            BitSelection::Window { start, end, width } => BitSelection::Window {
                                start: map_expr(start),
                                end: map_expr(end),
                                width,
                            },
                        })
                        .collect();
                    self.emit_bit_write_ptr(map_expr(pointer), &sels, map_expr(value), ty, span);
                }
                ExprView::AddressOf(e) => {
                    self.emit_address_of(map_expr(e), ty, span);
                }
                ExprView::ConstAddress { declaration, value } => {
                    self.emit_const_address(declaration, map_expr(value), ty, span);
                }
                ExprView::StaticAddress(d) => {
                    self.emit_static_address(d, ty, span);
                }
                ExprView::ReadPtr(e) => {
                    self.emit_read_ptr(map_expr(e), ty, span);
                }
                ExprView::WritePtr { pointer, value } => {
                    self.emit_write_ptr(map_expr(pointer), map_expr(value), ty, span);
                }
                ExprView::PtrField {
                    pointer,
                    declaration,
                    index,
                } => {
                    self.emit_ptr_field(map_expr(pointer), declaration, index, ty, span);
                }
                ExprView::PtrAnonField {
                    pointer,
                    name,
                    index,
                } => {
                    self.emit_ptr_anon_field(map_expr(pointer), name, index, ty, span);
                }
                ExprView::TypeUnary { op, operand } => {
                    self.emit_type_unary(op, map_expr(operand), ty, span);
                }
                ExprView::TraitObjectType {
                    interface,
                    arguments,
                } => {
                    let args: Vec<ExprId> = arguments.iter().map(map_expr).collect();
                    self.emit_trait_object_type(interface, &args, ty, span);
                }
                ExprView::ClosureType {
                    environment,
                    signature,
                } => {
                    let envs: Vec<ExprId> = environment.iter().map(map_expr).collect();
                    self.emit_closure_type(&envs, map_expr(signature), ty, span);
                }
                ExprView::FunctionType {
                    comptime,
                    comptime_parameters,
                    parameters,
                } => {
                    let cp: Vec<bool> = comptime_parameters.iter().collect();
                    let ps: Vec<ExprId> = parameters.iter().map(map_expr).collect();
                    self.emit_function_type(comptime, &cp, &ps, ty, span);
                }
                ExprView::FunctionResultType { signature, result } => {
                    self.emit_function_result_type(map_expr(signature), map_expr(result), ty, span);
                }
                ExprView::NominalType {
                    declaration,
                    preparations,
                    bindings,
                    order,
                    arguments,
                } => {
                    let preps: Vec<NormalFormPreparation> = preparations
                        .iter()
                        .map(|p| NormalFormPreparation {
                            before: p.before,
                            expression: map_expr(p.expression),
                        })
                        .collect();
                    let binds: Option<Vec<LocalIdx>> =
                        bindings.map(|b| b.iter().map(map_local).collect());
                    let args: Vec<NormalFormArgumentInput> = arguments
                        .iter()
                        .map(|a| rebase_nf_arg(a, &map_expr, &map_pat, &relocate_span))
                        .collect();
                    self.emit_nominal_type(
                        declaration,
                        &preps,
                        binds.as_deref(),
                        order,
                        &args,
                        ty,
                        span,
                    );
                }
                ExprView::WithTypeInputs {
                    projections,
                    preparations,
                    parameters,
                    arguments,
                    body,
                } => {
                    let projs: Vec<TypeProjectionInput> = projections
                        .iter()
                        .map(|(slot, path)| TypeProjectionInput {
                            slot,
                            path: path
                                .iter()
                                .filter_map(|&c| TypeComponent::from_u8(c as u8))
                                .collect(),
                        })
                        .collect();
                    let preps: Vec<NormalFormPreparation> = preparations
                        .iter()
                        .map(|p| NormalFormPreparation {
                            before: p.before,
                            expression: map_expr(p.expression),
                        })
                        .collect();
                    let params: Vec<DeclId> = parameters.iter().collect();
                    let args: Vec<NormalFormArgumentInput> = arguments
                        .iter()
                        .map(|a| rebase_nf_arg(a, &map_expr, &map_pat, &relocate_span))
                        .collect();
                    self.emit_with_type_inputs(
                        &projs,
                        &preps,
                        &params,
                        &args,
                        map_expr(body),
                        ty,
                        span,
                    );
                }
                ExprView::CheckTypeAlias {
                    declaration,
                    preparations,
                    bindings,
                    order,
                    arguments,
                    body,
                } => {
                    let preps: Vec<NormalFormPreparation> = preparations
                        .iter()
                        .map(|p| NormalFormPreparation {
                            before: p.before,
                            expression: map_expr(p.expression),
                        })
                        .collect();
                    let binds: Option<Vec<LocalIdx>> =
                        bindings.map(|b| b.iter().map(map_local).collect());
                    let args: Vec<NormalFormArgumentInput> = arguments
                        .iter()
                        .map(|a| rebase_nf_arg(a, &map_expr, &map_pat, &relocate_span))
                        .collect();
                    self.emit_check_type_alias(
                        declaration,
                        &preps,
                        binds.as_deref(),
                        order,
                        &args,
                        map_expr(body),
                        ty,
                        span,
                    );
                }
                ExprView::NormalFormType {
                    head,
                    arguments,
                    plan,
                } => {
                    let args: Vec<NormalFormArgumentInput> = arguments
                        .iter()
                        .map(|a| rebase_nf_arg(a, &map_expr, &map_pat, &relocate_span))
                        .collect();
                    let plan_owned = plan.map(|p| NormalFormInputPlanInput {
                        order: p.order.to_vec(),
                        bindings: p.bindings.iter().map(map_local).collect(),
                        preparations: p
                            .preparations
                            .iter()
                            .map(|pr| NormalFormPreparation {
                                before: pr.before,
                                expression: map_expr(pr.expression),
                            })
                            .collect(),
                    });
                    self.emit_normal_form_type(head, &args, plan_owned.as_ref(), ty, span);
                }
                ExprView::ApplyNormalForm {
                    callee,
                    input_ids,
                    arguments,
                    plan,
                } => {
                    let ids: Vec<DeclId> = input_ids.iter().collect();
                    let args: Vec<NormalFormArgumentInput> = arguments
                        .iter()
                        .map(|a| rebase_nf_arg(a, &map_expr, &map_pat, &relocate_span))
                        .collect();
                    let plan_owned = plan.map(|p| NormalFormInputPlanInput {
                        order: p.order.to_vec(),
                        bindings: p.bindings.iter().map(map_local).collect(),
                        preparations: p
                            .preparations
                            .iter()
                            .map(|pr| NormalFormPreparation {
                                before: pr.before,
                                expression: map_expr(pr.expression),
                            })
                            .collect(),
                    });
                    self.emit_apply_normal_form(
                        map_expr(callee),
                        &ids,
                        &args,
                        plan_owned.as_ref(),
                        ty,
                        span,
                    );
                }
                ExprView::TypeEqual(l, r) => {
                    self.emit_type_equal(map_expr(l), map_expr(r), ty, span);
                }
                ExprView::ReflectUnary { op, operand } => {
                    self.emit_reflect_unary(op, map_expr(operand), ty, span);
                }
                ExprView::ImplicitQuery { kind, operand } => {
                    self.emit_implicit_query(kind, map_expr(operand), ty, span);
                }
                ExprView::EnumStructure { subject, query } => {
                    self.emit_enum_structure(map_expr(subject), query, ty, span);
                }
                ExprView::TypeKind { kind, operand } => {
                    self.emit_type_kind(kind, map_expr(operand), ty, span);
                }
                ExprView::TypeQualified { qualifier, operand } => {
                    self.emit_type_qualified(qualifier, map_expr(operand), ty, span);
                }
                ExprView::TypeLayout { query, operand } => {
                    self.emit_type_layout(query, map_expr(operand), ty, span);
                }
                ExprView::ObjectEdit { subject, operation } => {
                    self.emit_object_edit(map_expr(subject), operation, ty, span);
                }
                ExprView::ObjectQuery { subject, query } => {
                    self.emit_object_query(map_expr(subject), query, ty, span);
                }
                ExprView::TextQuery { subject, query } => {
                    self.emit_text_query(map_expr(subject), query, ty, span);
                }
                ExprView::TypeListIndex(l, i) => {
                    self.emit_binary(RawOp::TYPE_LIST_INDEX, map_expr(l), map_expr(i), ty, span);
                }
                ExprView::ListConcat(l, r) => {
                    self.emit_binary(RawOp::LIST_CONCAT, map_expr(l), map_expr(r), ty, span);
                }
                ExprView::TypeHasField { subject, field } => {
                    self.emit_binary(
                        RawOp::TYPE_HAS_FIELD,
                        map_expr(subject),
                        map_expr(field),
                        ty,
                        span,
                    );
                }
                ExprView::TypeFieldType { subject, field } => {
                    self.emit_binary(
                        RawOp::TYPE_FIELD_TYPE,
                        map_expr(subject),
                        map_expr(field),
                        ty,
                        span,
                    );
                }
                ExprView::StructFieldType { subject, field } => {
                    self.emit_binary(
                        RawOp::STRUCT_FIELD_TYPE,
                        map_expr(subject),
                        map_expr(field),
                        ty,
                        span,
                    );
                }
                ExprView::FieldPtr { pointer, field } => {
                    self.emit_binary(
                        RawOp::FIELD_PTR,
                        map_expr(pointer),
                        map_expr(field),
                        ty,
                        span,
                    );
                }
                ExprView::FieldValue { value, field } => {
                    self.emit_binary(
                        RawOp::FIELD_VALUE,
                        map_expr(value),
                        map_expr(field),
                        ty,
                        span,
                    );
                }
                ExprView::ConstructStruct { fields } => {
                    self.emit_construct_struct(map_expr(fields), ty, span);
                }
                ExprView::ConstructEnum { variant, fields } => {
                    self.emit_construct_enum(map_expr(variant), map_expr(fields), ty, span);
                }
                ExprView::VariantFieldType {
                    subject,
                    variant,
                    field,
                } => {
                    self.emit_variant_field_type(
                        map_expr(subject),
                        map_expr(variant),
                        map_expr(field),
                        ty,
                        span,
                    );
                }
                ExprView::ComptimeFieldEntry {
                    value,
                    field,
                    ty: entry_ty,
                } => {
                    self.emit_comptime_field_entry(
                        map_expr(value),
                        map_expr(field),
                        map_expr(entry_ty),
                        ty,
                        span,
                    );
                }
                ExprView::EnumVariantFieldPtr {
                    pointer,
                    variant,
                    field,
                } => {
                    self.emit_enum_variant_field_ptr(
                        map_expr(pointer),
                        map_expr(variant),
                        map_expr(field),
                        ty,
                        span,
                    );
                }
                ExprView::CompileError(e) => {
                    self.emit_compile_error(map_expr(e), ty, span);
                }
                ExprView::EmitDiagnostic(e) => {
                    self.emit_diagnostic(map_expr(e), ty, span);
                }
                ExprView::BuildNominal { kind, packet } => {
                    self.emit_build_nominal(kind, map_expr(packet), ty, span);
                }
                ExprView::PublishLocalDef { template, captures } => {
                    let caps: Vec<(LocalIdx, ExprId)> = captures
                        .iter()
                        .map(|(l, e)| (map_local(l), map_expr(e)))
                        .collect();
                    self.emit_publish_local_def(template, &caps, ty, span);
                }
                ExprView::Predicate {
                    kind,
                    role,
                    condition,
                } => {
                    self.emit_predicate(kind, role, map_expr(condition), ty, span);
                }
                ExprView::MemoryViewRoot(r) => {
                    self.emit_memory_view_root(r, ty, span);
                }
                ExprView::MemoryViewEmpty => {
                    self.emit_memory_view_empty(ty, span);
                }
                ExprView::MemSpecUnary { op, operand } => {
                    self.emit_mem_spec_unary(op, map_expr(operand), ty, span);
                }
                ExprView::MemRefCellView { target, range } => {
                    self.emit_mem_ref_cell_view(map_expr(target), map_expr(range), ty, span);
                }
                ExprView::MemViewUnion(views) => {
                    let vs: Vec<ExprId> = views.iter().map(map_expr).collect();
                    self.emit_mem_view_union(&vs, ty, span);
                }
                ExprView::MemEffectAtomic { kind, view, target } => {
                    self.emit_mem_effect_atomic(kind, map_expr(view), map_expr(target), ty, span);
                }
                ExprView::MemEffectJoin(l, r) => {
                    self.emit_mem_effect_join(map_expr(l), map_expr(r), ty, span);
                }
                ExprView::MemSeparated(l, r) => {
                    self.emit_mem_separated(map_expr(l), map_expr(r), ty, span);
                }
                ExprView::MemSubView(l, r) => {
                    self.emit_mem_sub_view(map_expr(l), map_expr(r), ty, span);
                }
                ExprView::AssertReachability { value, targets } => {
                    let ts: Vec<ExprId> = targets.iter().map(map_expr).collect();
                    self.emit_assert_reachability(map_expr(value), &ts, ty, span);
                }
                ExprView::QuoteExpr { fragment: f, ports } => {
                    let ps: Vec<PortBinding> = ports
                        .iter()
                        .map(|p| PortBinding {
                            port: p.port,
                            local: map_local(p.local),
                        })
                        .collect();
                    let shifted = if f.is_none() {
                        FragmentIdx::NONE
                    } else {
                        FragmentIdx(f.0 + frag_base)
                    };
                    self.emit_quote_expr(shifted, &ps, ty, span);
                }
                ExprView::SpliceExpr { code, ports } => {
                    let ps: Vec<PortBinding> = ports
                        .iter()
                        .map(|p| PortBinding {
                            port: p.port,
                            local: map_local(p.local),
                        })
                        .collect();
                    self.emit_splice_expr(map_expr(code), &ps, ty, span);
                }
                ExprView::Unknown(op, data) => {
                    self.push_expr(op, data, ty, span);
                }
            }
        }

        map_expr(src.root)
    }
}

fn rebase_nf_arg(
    view: NfArgView<'_>,
    map_expr: &impl Fn(ExprId) -> ExprId,
    map_pat: &impl Fn(PatId) -> PatId,
    relocate_span: &impl Fn(SourceRange) -> SourceRange,
) -> NormalFormArgumentInput {
    match view {
        NfArgView::Value(e) => NormalFormArgumentInput::Value(map_expr(e)),
        NfArgView::ListSpread(e) => NormalFormArgumentInput::ListSpread(map_expr(e)),
        NfArgView::Literal { source, value } => NormalFormArgumentInput::Literal {
            source: relocate_span(source),
            value,
        },
        NfArgView::List { source, items } => NormalFormArgumentInput::List {
            source: relocate_span(source),
            items: items
                .iter()
                .map(|i| rebase_nf_arg(i, map_expr, map_pat, relocate_span))
                .collect(),
        },
        NfArgView::Tuple { source, items } => NormalFormArgumentInput::Tuple {
            source: relocate_span(source),
            items: items
                .iter()
                .map(|i| rebase_nf_arg(i, map_expr, map_pat, relocate_span))
                .collect(),
        },
        NfArgView::If {
            source, condition, ..
        } => {
            let (t, e) = view.if_branches().expect("valid If NfArgView");
            NormalFormArgumentInput::If {
                source: relocate_span(source),
                condition: map_expr(condition),
                then_input: Box::new(rebase_nf_arg(t, map_expr, map_pat, relocate_span)),
                else_input: Box::new(rebase_nf_arg(e, map_expr, map_pat, relocate_span)),
            }
        }
        NfArgView::Block {
            source, statements, ..
        } => NormalFormArgumentInput::Block {
            source: relocate_span(source),
            statements: statements.iter().map(map_expr).collect(),
            result: view
                .block_result()
                .map(|r| Box::new(rebase_nf_arg(r, map_expr, map_pat, relocate_span))),
        },
        NfArgView::Match { source, value, .. } => NormalFormArgumentInput::Match {
            source: relocate_span(source),
            value: map_expr(value),
            arms: view
                .match_arms()
                .expect("valid Match NfArgView")
                .map(|a| NormalMatchArmInput {
                    pattern: map_pat(a.pattern),
                    guard: map_expr(a.guard),
                    body: rebase_nf_arg(a.body, map_expr, map_pat, relocate_span),
                })
                .collect(),
        },
        NfArgView::Invalid => NormalFormArgumentInput::Literal {
            source: SourceRange { start: 0, end: 0 },
            value: ContextualLiteral::Null,
        },
    }
}
