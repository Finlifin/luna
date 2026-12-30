//! Strict `verify_iir_unit` validator enforcing all 7 completion & soundness invariants of
//! `docs/compilation/iir-and-codegen.md` and `docs/compilation/fcu-architecture/04-downstream-no-package.md` §3.1.
//!
//! Enforced invariants before any unit can enter LLVM codegen:
//! 1. **Zero unresolved `Hole`, free `Bound`, or un-substituted `Rigid` parameters** anywhere in
//!    params, env_params, return_ty, error_row, effect_row, locals, instruction types, match plans,
//!    or folded constants.
//! 2. **Zero pending comptime computations**: rejects `ComptimeCall`, `DeferredErrorResult`,
//!    `FieldType`, `VariantFieldType`, `AssociatedType`, `AssociatedValue`,
//!    `AssociatedTypeCall`, `CodeExpr`, `CodePattern`, and `ValListConcat`. Legitimate closed
//!    `NormalForm` heads ARE preserved and validated recursively on their arguments!
//! 3. **Zero dangling runtime environments**: every `RuntimeAtom` inside every `RuntimeEnvId` must
//!    resolve to an in-scope `env_param`, valid `unit.locals` binding, registered `GlobalRuntimeId`,
//!    or `RuntimeEnvDeliveryPlan` entry (with valid `Field` base indices).
//! 4. **Valid local, instruction, callee, vtable, match-plan, and lexical loop-label targets**:
//!    `Break(label)` / `Continue(label)` must target an enclosing active `Loop { label, .. }`.
//! 5. **Strict Error vs Algebraic Effect ABI Separation**: `ErrorWrap`/`ErrorElim` never operate on
//!    effect `Computation` types; `EffectRequest`/`EffectHandle`/`EffectResume` never operate on
//!    `ErrorResult` types; `EffectResume` is only legal inside an `EffectHandle` arm; `error_row`
//!    and `effect_row` never cross-contaminate.
//! 6. **Verified safety, intrinsic & effect obligations**: rejects pending intrinsics, unverified
//!    raw-pointer / `UnsafeScope` ops outside unsafe/verified contexts, and non-direct `Capturing` /
//!    `Async` effects when `summary` does not certify `HAS_NON_DIRECT_EFFECT`.
//! 7. **Columnar integrity & diagnostic spans**: `ops`, `data`, `tys`, and `spans` lengths match
//!    and diagnostic-relevant operations retain valid span entries.

use std::fmt;

use body_ir::{EffectAbi, IntrinsicSigKind, LocalIdx, PatView};
use fcu::{
    AnalUnit, DeclId, DeclKind, DiagId, Fcu, FileId, GlobalRuntimeId, RuntimeEnvId, SafetyLevel,
    Severity, Sort, SourceSpan, TermId, TypeRef, VerifyKey, write_escaped_sexpr_str,
};
use rustc_hash::FxHashSet;
use semantic_pool::{Primitive, RuntimeAtomKind, SemanticPool, TermData};
use smallvec::SmallVec;

use crate::unit::{EnvDeliverySource, IirId, IirInstView, IirUnit};

/// Structured validation failure reported by [`verify_iir_unit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IirVerifyError {
    /// Columnar SoA arrays (`ops`, `data`, `tys`, `spans`) have mismatched lengths.
    ColumnLengthMismatch {
        ops: usize,
        data: usize,
        tys: usize,
        spans: usize,
    },
    /// Unknown/corrupt `RawIirOp` discriminant or malformed `extra` payload.
    MalformedInstruction { inst: IirId, raw_op: u8 },
    /// Unresolved canonical `TermData::Hole` survived into concrete IIR.
    UnresolvedHole {
        location: String,
        index: u16,
        sort: Sort,
    },
    /// Free de Bruijn `TermData::Bound` escaped its enclosing binder into concrete IIR.
    UnresolvedBound {
        location: String,
        depth: u32,
        index: u32,
        sort: Sort,
    },
    /// Un-substituted generic `TermData::Rigid` parameter survived into concrete IIR.
    UnresolvedRigid {
        location: String,
        decl: DeclId,
        sort: Sort,
    },
    /// Pending comptime type/value computation was not reduced before IIR completion.
    PendingComptimeComputation {
        location: String,
        kind: &'static str,
    },
    /// `RuntimeEnvId` references a runtime identity not delivered by `env_params`, in-scope
    /// locals, `RuntimeEnvDeliveryPlan`, or registered `GlobalRuntimeId`s.
    DanglingRuntimeEnv {
        location: String,
        env: RuntimeEnvId,
        detail: String,
    },
    /// Out-of-bounds `LocalIdx` reference.
    InvalidLocal {
        inst: IirId,
        local: LocalIdx,
        local_count: usize,
    },
    /// Out-of-bounds `IirId` operand or root reference.
    InvalidInstRef {
        location: String,
        target: IirId,
        inst_count: usize,
    },
    /// `Break` or `Continue` targets a loop label that is not an enclosing active `Loop`.
    InvalidLoopTarget { inst: IirId, label: LocalIdx },
    /// Out-of-bounds table index (`callees`, `vtables`, `drop_glues`, `match_plans`, `patterns`).
    InvalidTableIndex {
        inst: IirId,
        table: &'static str,
        index: u32,
        len: usize,
    },
    /// Error-result transport and algebraic effect control ABIs were cross-contaminated.
    ErrorEffectAbiContamination { location: String, detail: String },
    /// Unverified safety or intrinsic obligation reached the codegen boundary.
    UnverifiedSafetyObligation { inst: IirId, detail: String },
    /// Unverified algebraic effect obligation (e.g., unhandled `Capturing` ABI or stray `resume`).
    UnverifiedEffectObligation { inst: IirId, detail: String },
}

impl IirVerifyError {
    pub const fn inst(&self) -> Option<IirId> {
        let id = match self {
            Self::MalformedInstruction { inst, .. }
            | Self::InvalidLocal { inst, .. }
            | Self::InvalidLoopTarget { inst, .. }
            | Self::InvalidTableIndex { inst, .. }
            | Self::UnverifiedSafetyObligation { inst, .. }
            | Self::UnverifiedEffectObligation { inst, .. } => *inst,
            _ => IirId::NONE,
        };
        if id.is_some() { Some(id) } else { None }
    }

    pub const fn error_code(&self) -> u32 {
        match self {
            Self::ColumnLengthMismatch { .. } | Self::MalformedInstruction { .. } => 8100,
            Self::UnresolvedHole { .. } => 8101,
            Self::UnresolvedBound { .. } => 8102,
            Self::UnresolvedRigid { .. } => 8103,
            Self::PendingComptimeComputation { .. } => 8104,
            Self::DanglingRuntimeEnv { .. } => 8105,
            Self::InvalidLocal { .. } => 8106,
            Self::InvalidInstRef { .. } => 8107,
            Self::InvalidLoopTarget { .. } => 8108,
            Self::InvalidTableIndex { .. } => 8109,
            Self::ErrorEffectAbiContamination { .. } => 8110,
            Self::UnverifiedSafetyObligation { .. } => 8111,
            Self::UnverifiedEffectObligation { .. } => 8112,
        }
    }
}

impl fmt::Display for IirVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ColumnLengthMismatch {
                ops,
                data,
                tys,
                spans,
            } => write!(
                f,
                "(iir-error column-length-mismatch (ops {ops}) (data {data}) (tys {tys}) (spans {spans}))"
            ),
            Self::MalformedInstruction { inst, raw_op } => write!(
                f,
                "(iir-error malformed-instruction (inst {}) (raw-op 0x{raw_op:02x}))",
                inst.0
            ),
            Self::UnresolvedHole {
                location,
                index,
                sort,
            } => {
                f.write_str("(iir-error unresolved-hole ")?;
                write_escaped_sexpr_str(f, location)?;
                write!(f, " (index {index}) (sort {}))", sort.sexpr_name())
            }
            Self::UnresolvedBound {
                location,
                depth,
                index,
                sort,
            } => {
                f.write_str("(iir-error unresolved-bound ")?;
                write_escaped_sexpr_str(f, location)?;
                write!(
                    f,
                    " (depth {depth}) (index {index}) (sort {}))",
                    sort.sexpr_name()
                )
            }
            Self::UnresolvedRigid {
                location,
                decl,
                sort,
            } => {
                f.write_str("(iir-error unresolved-rigid ")?;
                write_escaped_sexpr_str(f, location)?;
                write!(f, " (decl {}) (sort {}))", decl.0, sort.sexpr_name())
            }
            Self::PendingComptimeComputation { location, kind } => {
                f.write_str("(iir-error pending-comptime-computation ")?;
                write_escaped_sexpr_str(f, location)?;
                write!(f, " (kind {kind}))")
            }
            Self::DanglingRuntimeEnv {
                location,
                env,
                detail,
            } => {
                f.write_str("(iir-error dangling-runtime-env ")?;
                write_escaped_sexpr_str(f, location)?;
                write!(f, " (env {}) ", env.0)?;
                write_escaped_sexpr_str(f, detail)?;
                f.write_str(")")
            }
            Self::InvalidLocal {
                inst,
                local,
                local_count,
            } => write!(
                f,
                "(iir-error invalid-local (inst {}) (local {}) (count {local_count}))",
                inst.0, local.0
            ),
            Self::InvalidInstRef {
                location,
                target,
                inst_count,
            } => {
                f.write_str("(iir-error invalid-inst-ref ")?;
                write_escaped_sexpr_str(f, location)?;
                write!(f, " (target {}) (count {inst_count}))", target.0)
            }
            Self::InvalidLoopTarget { inst, label } => write!(
                f,
                "(iir-error invalid-loop-target (inst {}) (label {}))",
                inst.0, label.0
            ),
            Self::InvalidTableIndex {
                inst,
                table,
                index,
                len,
            } => write!(
                f,
                "(iir-error invalid-table-index (inst {}) (table {table}) (index {index}) (len {len}))",
                inst.0
            ),
            Self::ErrorEffectAbiContamination { location, detail } => {
                f.write_str("(iir-error error-effect-abi-contamination ")?;
                write_escaped_sexpr_str(f, location)?;
                f.write_str(" ")?;
                write_escaped_sexpr_str(f, detail)?;
                f.write_str(")")
            }
            Self::UnverifiedSafetyObligation { inst, detail } => {
                write!(
                    f,
                    "(iir-error unverified-safety-obligation (inst {}) ",
                    inst.0
                )?;
                write_escaped_sexpr_str(f, detail)?;
                f.write_str(")")
            }
            Self::UnverifiedEffectObligation { inst, detail } => {
                write!(
                    f,
                    "(iir-error unverified-effect-obligation (inst {}) ",
                    inst.0
                )?;
                write_escaped_sexpr_str(f, detail)?;
                f.write_str(")")
            }
        }
    }
}

/// Strictly validate an [`IirUnit`] against all completion and soundness invariants of
/// `docs/compilation/iir-and-codegen.md`.
///
/// Returns `Ok(())` iff the unit is 100% ready for LLVM-C / backend projection, or
/// `Err(errors)` listing every detected violation deterministically.
pub fn verify_iir_unit(fcu: &Fcu, unit: &IirUnit) -> Result<(), Vec<IirVerifyError>> {
    let mut ctx = VerifyCtx {
        fcu,
        unit,
        errors: Vec::new(),
        checked_terms: FxHashSet::default(),
        active_env_len: 0,
        active_shape_holes: None,
        active_effect_row: unit.effect_row,
        async_work: None,
    };
    ctx.run();
    if ctx.errors.is_empty() {
        Ok(())
    } else {
        Err(ctx.errors)
    }
}

/// Validate `unit` and emit deterministic error diagnostics into `fcu.diags` on failure.
pub fn verify_iir_unit_and_emit(fcu: &Fcu, unit: &IirUnit) -> Result<(), DiagId> {
    match verify_iir_unit(fcu, unit) {
        Ok(()) => Ok(()),
        Err(errors) => {
            let file = fcu.decls.meta(unit.key.decl).map_or(FileId(0), |m| m.file);
            let anal_unit = AnalUnit::fn_verify(VerifyKey::Decl(unit.key.decl));
            let mut first_diag = None;
            for err in errors {
                let span = err
                    .inst()
                    .and_then(|id| unit.spans.get(id.index()))
                    .filter(|sr| sr.start != 0 || sr.end != 0)
                    .map(|sr| SourceSpan::new(sr.start, sr.end))
                    .or_else(|| {
                        unit.root
                            .is_some()
                            .then(|| unit.spans.get(unit.root.index()))
                            .flatten()
                            .filter(|sr| sr.start != 0 || sr.end != 0)
                            .map(|sr| SourceSpan::new(sr.start, sr.end))
                    })
                    .unwrap_or(SourceSpan::DUMMY);
                let diag = fcu.diags.emit(
                    anal_unit,
                    file,
                    span,
                    Severity::Error,
                    Some(err.error_code()),
                    err.to_string(),
                );
                if first_diag.is_none() {
                    first_diag = Some(diag);
                }
            }
            Err(first_diag.expect("non-empty verify error list"))
        }
    }
}

struct BoundSubst<'s> {
    args: &'s [TermId],
    parent: Option<&'s BoundSubst<'s>>,
}

struct VerifyCtx<'a> {
    fcu: &'a Fcu,
    unit: &'a IirUnit,
    errors: Vec<IirVerifyError>,
    /// Cache of already-validated closed `(TermId, binder_depth)` pairs to keep verification O(N).
    checked_terms: FxHashSet<(TermId, u32)>,
    /// Number of runtime atoms bound by the currently checked `TypeRef.env`.
    active_env_len: usize,
    /// Exact runtime `hole_id`s bound by the currently checked `RuntimeEnvShapeId`
    /// (`drop_glues`, `vtables`, `callees`), which may be sparse when earlier holes
    /// are statically satisfied (e.g. default allocator elided to zero physical slots).
    active_shape_holes: Option<SmallVec<[u32; 4]>>,
    /// Effect row of the currently walked function or closure body (issues/0366).
    active_effect_row: TermId,
    /// Only the work closure of the current async arm receives an ancestor snapshot.
    async_work: Option<IirId>,
}

impl<'a> VerifyCtx<'a> {
    fn run(&mut self) {
        let u = self.unit;

        // 1. Columnar SoA integrity.
        if u.ops.len() != u.data.len() || u.ops.len() != u.tys.len() || u.ops.len() != u.spans.len()
        {
            self.errors.push(IirVerifyError::ColumnLengthMismatch {
                ops: u.ops.len(),
                data: u.data.len(),
                tys: u.tys.len(),
                spans: u.spans.len(),
            });
            return;
        }

        // 2. Signature, delivery plan, error_row / effect_row separation.
        for (i, p) in u.params.iter().enumerate() {
            if p.local.index() >= u.locals.len() {
                self.errors.push(IirVerifyError::InvalidLocal {
                    inst: IirId::NONE,
                    local: p.local,
                    local_count: u.locals.len(),
                });
            }
            self.check_type_ref(&format!("param[{i}]"), p.ty);
        }

        for (i, ep) in u.env_params.iter().enumerate() {
            if ep.local.index() >= u.locals.len() {
                self.errors.push(IirVerifyError::InvalidLocal {
                    inst: IirId::NONE,
                    local: ep.local,
                    local_count: u.locals.len(),
                });
            }
            self.check_type_ref(&format!("env_param[{i}]"), ep.ty);
        }

        self.check_delivery_plan();
        self.check_type_ref("return_ty", u.return_ty);
        self.check_term("error_row", u.error_row, 0);
        self.check_term("effect_row", u.effect_row, 0);
        self.check_error_and_effect_rows();
        self.check_foreign_abi_contract();

        // 3. Locals & match plans.
        for (i, loc) in u.locals.iter().enumerate() {
            self.check_type_ref(&format!("local[{i}]"), loc.ty);
        }
        for (i, mp) in u.match_plans.iter().enumerate() {
            self.check_type_ref(&format!("match_plan[{i}].scrutinee_ty"), mp.scrutinee_ty);
            for vc in &mp.view_calls {
                if vc.observe_local.index() >= u.locals.len() {
                    self.errors.push(IirVerifyError::InvalidLocal {
                        inst: IirId::NONE,
                        local: vc.observe_local,
                        local_count: u.locals.len(),
                    });
                }
                let ci = IirId(vc.call_expr_raw);
                if ci.is_some() && ci.index() >= u.ops.len() {
                    self.errors.push(IirVerifyError::InvalidInstRef {
                        location: format!("match_plan[{i}].view_calls"),
                        target: ci,
                        inst_count: u.ops.len(),
                    });
                }
            }
        }
        for p_idx in 0..u.patterns.ops.len() {
            let pid = body_ir::PatId(p_idx as u32);
            match u.patterns.view(pid) {
                PatView::ErrorResult { label, .. } => {
                    if let Some(lbl) = label.get() {
                        self.check_term(&format!("pattern[{p_idx}].error_label"), lbl, 0);
                    }
                }
                PatView::LitTerm(t) => {
                    self.check_term(&format!("pattern[{p_idx}].lit_term"), t, 0);
                }
                PatView::CodeEvidence(outs) => {
                    for (loc, ty) in outs.iter() {
                        if loc.index() >= u.locals.len() {
                            self.errors.push(IirVerifyError::InvalidLocal {
                                inst: IirId::NONE,
                                local: loc,
                                local_count: u.locals.len(),
                            });
                        }
                        self.check_type_ref(&format!("pattern[{p_idx}].code_evidence"), ty);
                    }
                }
                _ => {}
            }
        }

        // 3b. Outgoing codegen tables: statics, drop_glues, vtables, callees (`SND-06-04`).
        let decl_count = self.fcu.decls.decl_count() as usize;
        for (i, &decl) in u.statics.iter().enumerate() {
            let Some(meta) = self.fcu.decls.meta(decl) else {
                self.errors.push(IirVerifyError::InvalidTableIndex {
                    inst: IirId::NONE,
                    table: "statics",
                    index: decl.0,
                    len: decl_count,
                });
                continue;
            };
            if !matches!(
                meta.kind,
                DeclKind::Static | DeclKind::Const | DeclKind::AssocConst
            ) {
                self.errors.push(IirVerifyError::InvalidTableIndex {
                    inst: IirId::NONE,
                    table: "statics",
                    index: decl.0,
                    len: decl_count,
                });
                continue;
            }
            if let Some(cv) = self.fcu.decls.consts.get(decl.0) {
                self.check_term(&format!("constant[{i}].ty"), cv.ty, 0);
                self.check_term(&format!("constant[{i}].init"), cv.val, 0);
            }
            if let Some(st) = self.fcu.decls.statics.get(decl.0) {
                self.check_term(&format!("static[{i}].ty"), st.ty, 0);
                if st.init != TermId::VAL_UNIT
                    && st.init != TermId::ANY_TYPE
                    && st.init != TermId(0)
                {
                    self.check_term(&format!("static[{i}].init"), st.init, 0);
                }
            }
        }
        for (i, dg) in u.drop_glues.iter().enumerate() {
            let shape_holes: SmallVec<[u32; 4]> =
                crate::mono::resolve_runtime_env_shape(dg.env_shape)
                    .slots
                    .iter()
                    .map(|s| s.hole_id)
                    .collect();
            let prev = self.active_shape_holes.replace(shape_holes);
            self.check_term(&format!("drop_glue[{i}].ty"), dg.ty, 0);
            self.active_shape_holes = prev;
        }
        for (i, vt) in u.vtables.iter().enumerate() {
            if !self
                .fcu
                .decls
                .meta(vt.interface)
                .is_some_and(|m| m.kind == DeclKind::Trait)
            {
                self.errors.push(IirVerifyError::InvalidTableIndex {
                    inst: IirId::NONE,
                    table: "vtables.interface",
                    index: vt.interface.0,
                    len: decl_count,
                });
            }
            let shape_holes: SmallVec<[u32; 4]> =
                crate::mono::resolve_runtime_env_shape(vt.env_shape)
                    .slots
                    .iter()
                    .map(|s| s.hole_id)
                    .collect();
            let prev = self.active_shape_holes.replace(shape_holes);
            for arg in self.fcu.pool.term_slice(vt.interface_args) {
                self.check_term(&format!("vtable[{i}].interface_arg"), arg, 0);
            }
            self.check_term(&format!("vtable[{i}].subject_ty"), vt.subject_ty, 0);
            self.active_shape_holes = prev;
        }
        for (i, callee) in u.callees.iter().enumerate() {
            let shape_holes: SmallVec<[u32; 4]> =
                crate::mono::resolve_runtime_env_shape(callee.env_shape)
                    .slots
                    .iter()
                    .map(|s| s.hole_id)
                    .collect();
            let prev = self.active_shape_holes.replace(shape_holes);
            for arg in self.fcu.pool.term_slice(callee.type_args) {
                self.check_term(&format!("callee[{i}].type_arg"), arg, 0);
            }
            self.active_shape_holes = prev;
        }
        if u.callee_effect_rows.len() > u.callees.len() {
            self.errors.push(IirVerifyError::InvalidTableIndex {
                inst: IirId::NONE,
                table: "callee_effect_rows",
                index: u.callee_effect_rows.len() as u32,
                len: u.callees.len(),
            });
        }
        for (i, &eff_row) in u.callee_effect_rows.iter().enumerate() {
            let prev = if let Some(callee) = u.callees.get(i) {
                let shape_holes: SmallVec<[u32; 4]> =
                    crate::mono::resolve_runtime_env_shape(callee.env_shape)
                        .slots
                        .iter()
                        .map(|s| s.hole_id)
                        .collect();
                self.active_shape_holes.replace(shape_holes)
            } else {
                None
            };
            self.check_term(&format!("callee_effect_row[{i}]"), eff_row, 0);
            if u.callees.get(i).is_some() {
                self.active_shape_holes = prev;
            }
        }
        if u.callee_takes_exec_ctx.len() > u.callees.len() {
            self.errors.push(IirVerifyError::InvalidTableIndex {
                inst: IirId::NONE,
                table: "callee_takes_exec_ctx",
                index: u.callee_takes_exec_ctx.len() as u32,
                len: u.callees.len(),
            });
        }

        // 4. All instructions: types, decoding, table bounds, safety/effect contracts.
        for i in 0..u.ops.len() {
            let id = IirId(i as u32);
            self.check_type_ref(&format!("inst[{i}].ty"), u.tys[i]);
            let Some(view) = u.inst_view(id) else {
                self.errors.push(IirVerifyError::MalformedInstruction {
                    inst: id,
                    raw_op: u.ops[i].0,
                });
                continue;
            };
            self.check_inst_flat(id, &view);
        }

        // 5. Root & lexical control-flow / loop-label / effect-handle scope walk.
        if u.ops.is_empty() {
            if u.root.is_some() {
                self.errors.push(IirVerifyError::InvalidInstRef {
                    location: "unit.root".to_string(),
                    target: u.root,
                    inst_count: 0,
                });
            }
        } else if u.root.is_none() || u.root.index() >= u.ops.len() {
            self.errors.push(IirVerifyError::InvalidInstRef {
                location: "unit.root".to_string(),
                target: u.root,
                inst_count: u.ops.len(),
            });
        } else {
            let mut active_loops = Vec::new();
            let mut in_unsafe_scope =
                u.behavior.is_unsafe() || matches!(u.behavior.safety_level, SafetyLevel::Verified);
            let mut active_effect_handlers: Vec<DeclId> = Vec::new();
            let mut in_handler_arm: Option<EffectAbi> = None;
            let mut visited_stack = FxHashSet::default();
            self.walk_scopes(
                u.root,
                &mut active_loops,
                &mut in_unsafe_scope,
                &mut active_effect_handlers,
                &mut in_handler_arm,
                &mut visited_stack,
            );
        }
    }

    fn check_delivery_plan(&mut self) {
        let u = self.unit;
        for (i, entry) in u.env_delivery_plan.entries.iter().enumerate() {
            self.check_term(
                &format!("env_delivery_plan[{i}].carrier_ty"),
                entry.carrier_ty,
                0,
            );
            match entry.source {
                EnvDeliverySource::EnvParam(idx) => {
                    if (idx as usize) >= u.env_params.len() {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: format!("env_delivery_plan[{i}]"),
                            env: RuntimeEnvId::EMPTY,
                            detail: format!(
                                "env param index {idx} out of bounds (env_params.len = {})",
                                u.env_params.len()
                            ),
                        });
                    }
                }
                EnvDeliverySource::LocalBinding(local) => {
                    if local.index() >= u.locals.len() {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: format!("env_delivery_plan[{i}]"),
                            env: RuntimeEnvId::EMPTY,
                            detail: format!(
                                "local binding {} out of bounds (locals.len = {})",
                                local.0,
                                u.locals.len()
                            ),
                        });
                    }
                }
                EnvDeliverySource::GlobalSingleton(gid) => {
                    if !self.is_valid_global_runtime(gid) {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: format!("env_delivery_plan[{i}]"),
                            env: RuntimeEnvId::EMPTY,
                            detail: format!("unregistered GlobalRuntimeId({})", gid.0),
                        });
                    }
                }
                EnvDeliverySource::DefaultAllocatorZeroSize => {}
                EnvDeliverySource::FieldOf { base_entry, .. } => {
                    if (base_entry as usize) >= i {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: format!("env_delivery_plan[{i}]"),
                            env: RuntimeEnvId::EMPTY,
                            detail: format!(
                                "FieldOf base_entry {base_entry} must refer to an earlier entry (< {i})"
                            ),
                        });
                    }
                }
            }
        }
    }

    fn check_foreign_abi_contract(&mut self) {
        let abi = self.unit.link_attrs.abi;
        let is_foreign = matches!(
            abi,
            crate::unit::CallConv::C
                | crate::unit::CallConv::System
                | crate::unit::CallConv::Stdcall
                | crate::unit::CallConv::Win64
                | crate::unit::CallConv::Sysv64
        );
        if !is_foreign {
            return;
        }
        if self.effect_row_is_non_empty(self.unit.effect_row) {
            self.errors
                .push(IirVerifyError::ErrorEffectAbiContamination {
                    location: "unit.effect_row".to_string(),
                    detail: "foreign C ABI function must have an empty algebraic effect row"
                        .to_string(),
                });
        }
        if !self.unit.env_params.is_empty() {
            self.errors
                .push(IirVerifyError::ErrorEffectAbiContamination {
                    location: "unit.env_params".to_string(),
                    detail:
                        "foreign C ABI function cannot carry hidden `quote` runtime environments"
                            .to_string(),
                });
        }
        for (i, p) in self.unit.params.iter().enumerate() {
            if !self.is_valid_foreign_c_abi_type(p.ty.core, false, 0) {
                self.errors
                    .push(IirVerifyError::ErrorEffectAbiContamination {
                        location: format!("param[{i}]"),
                        detail: "parameter type is not a supported concrete C ABI representation"
                            .to_string(),
                    });
            }
        }
        if !self.is_valid_foreign_c_abi_type(self.unit.return_ty.core, true, 0) {
            self.errors
                .push(IirVerifyError::ErrorEffectAbiContamination {
                    location: "return_ty".to_string(),
                    detail: "return type is not a supported concrete C ABI representation"
                        .to_string(),
                });
        }
    }

    fn effect_row_is_non_empty(&self, mut row: TermId) -> bool {
        for _ in 0..8 {
            if row == TermId::EMPTY_ROW || row == TermId(0) {
                return false;
            }
            match self.fcu.pool.view(row) {
                TermData::Computation { effects, result } => {
                    if !effects.is_empty() {
                        return true;
                    }
                    row = result;
                }
                _ => return false,
            }
        }
        false
    }

    fn is_valid_foreign_c_abi_type(&self, raw_ty: TermId, is_return: bool, depth: usize) -> bool {
        self.is_valid_foreign_c_abi_type_in(raw_ty, None, is_return, depth)
    }

    fn resolve_bound_in<'s>(
        &self,
        mut ty: TermId,
        mut subst: Option<&'s BoundSubst<'s>>,
    ) -> (TermId, Option<&'s BoundSubst<'s>>) {
        for _ in 0..8 {
            let TermData::Bound { index, .. } = self.fcu.pool.view(ty) else {
                break;
            };
            let Some(env) = subst else {
                break;
            };
            let Some(&replacement) = env.args.get(index as usize) else {
                break;
            };
            ty = replacement;
            subst = env.parent;
        }
        (ty, subst)
    }

    fn is_valid_foreign_c_abi_type_in<'s>(
        &self,
        raw_ty: TermId,
        subst: Option<&'s BoundSubst<'s>>,
        is_return: bool,
        depth: usize,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        let (resolved_ty, active_subst) = self.resolve_bound_in(raw_ty, subst);
        let ty = match self.fcu.pool.view(resolved_ty) {
            TermData::ErrorResult { errors, result } if errors.is_empty() => result,
            TermData::Computation { effects, result } if effects.is_empty() => result,
            _ => resolved_ty,
        };
        match self.fcu.pool.view(ty) {
            TermData::Primitive(p) => crate::c_abi::is_c_abi_primitive(p, is_return),
            TermData::Pointer(_) | TermData::AbiFunction { .. } => true,
            TermData::Optional(inner) => {
                let (resolved_inner, inner_subst) = self.resolve_bound_in(inner, active_subst);
                self.fcu.has_option_case_impl(resolved_inner)
                    && self.is_c_pointer_like_type_in(resolved_inner, inner_subst, depth + 1)
            }
            TermData::Nominal { decl, args } => {
                let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
                    return false;
                };
                if hdr.packed_mode == semantic_pool::PackedMode::Bit as u8 {
                    return false;
                }
                match hdr.kind {
                    DeclKind::Union => {
                        let words = self.fcu.pool.extra_slice(hdr.fields);
                        if words.is_empty() {
                            return false;
                        }
                        let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                        let child_subst = BoundSubst {
                            args: &arg_vec,
                            parent: active_subst,
                        };
                        for pair in words.chunks_exact(2) {
                            let raw_ft = TermId(pair[1]);
                            if !self.is_valid_foreign_c_abi_type_in(
                                raw_ft,
                                Some(&child_subst),
                                false,
                                depth + 1,
                            ) {
                                return false;
                            }
                        }
                        true
                    }
                    DeclKind::Newtype | DeclKind::Struct | DeclKind::SyntheticStruct => {
                        let words = self.fcu.pool.extra_slice(hdr.fields);
                        let field_count = words.len() / 2;
                        if field_count == 0 {
                            return false;
                        }
                        if field_count > 1
                            && !self
                                .fcu
                                .decls
                                .meta(decl)
                                .is_some_and(|m| m.flags.contains(fcu::DeclFlags::C_ABI))
                        {
                            return false;
                        }
                        let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                        let child_subst = BoundSubst {
                            args: &arg_vec,
                            parent: active_subst,
                        };
                        for pair in words.chunks_exact(2) {
                            let raw_ft = TermId(pair[1]);
                            if !self.is_valid_foreign_c_abi_type_in(
                                raw_ft,
                                Some(&child_subst),
                                false,
                                depth + 1,
                            ) {
                                return false;
                            }
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn is_c_pointer_like_type_in<'s>(
        &self,
        raw_ty: TermId,
        subst: Option<&'s BoundSubst<'s>>,
        depth: usize,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        let (ty, active_subst) = self.resolve_bound_in(raw_ty, subst);
        match self.fcu.pool.view(ty) {
            TermData::Pointer(_) | TermData::AbiFunction { .. } => true,
            TermData::Primitive(Primitive::Usize) if depth > 0 => true,
            TermData::Nominal { decl, args } => {
                let Some(hdr) = self.fcu.decls.nominals.get(decl.0) else {
                    return false;
                };
                if !matches!(
                    hdr.kind,
                    DeclKind::Newtype | DeclKind::Struct | DeclKind::SyntheticStruct
                ) {
                    return false;
                }
                let words = self.fcu.pool.extra_slice(hdr.fields);
                if words.len() != 2 {
                    return false;
                }
                let raw_ft = TermId(words[1]);
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                let child_subst = BoundSubst {
                    args: &arg_vec,
                    parent: active_subst,
                };
                self.is_c_pointer_like_type_in(raw_ft, Some(&child_subst), depth + 1)
            }
            _ => false,
        }
    }

    fn check_error_and_effect_rows(&mut self) {
        let pool = &self.fcu.pool;
        if matches!(pool.view(self.unit.error_row), TermData::Computation { .. }) {
            self.errors
                .push(IirVerifyError::ErrorEffectAbiContamination {
                    location: "unit.error_row".to_string(),
                    detail: "error_row must never hold an algebraic effect Computation".to_string(),
                });
        }
        if matches!(
            pool.view(self.unit.effect_row),
            TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
        ) {
            self.errors
                .push(IirVerifyError::ErrorEffectAbiContamination {
                    location: "unit.effect_row".to_string(),
                    detail: "effect_row must never hold an ErrorResult".to_string(),
                });
        }
    }

    fn is_valid_global_runtime(&self, gid: GlobalRuntimeId) -> bool {
        // GlobalRuntimeId(0) is pre-interned as `DefaultAllocator` in `Fcu::runtime_origins`.
        gid == GlobalRuntimeId(0)
            || self.fcu.runtime_origins.origin(gid).is_some()
            || self.fcu.pool.global_runtime_info(gid).is_some()
    }

    fn check_type_ref(&mut self, location: &str, ty: TypeRef) {
        let env_len = if ty.env.is_empty() {
            0
        } else {
            self.check_runtime_env(location, ty.env);
            self.fcu.pool.env_atoms(ty.env).len()
        };
        let prev = self.active_env_len;
        self.active_env_len = env_len;
        self.check_term(location, ty.core, 0);
        self.active_env_len = prev;
    }

    fn check_runtime_env(&mut self, location: &str, env: RuntimeEnvId) {
        let atoms = self.fcu.pool.env_atoms(env);
        for (idx, atom) in atoms.iter().enumerate() {
            match atom.as_entry() {
                RuntimeAtomKind::Global(gid) => {
                    if !self.is_valid_global_runtime(gid) {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: location.to_string(),
                            env,
                            detail: format!(
                                "atom[{idx}] references unregistered GlobalRuntimeId({})",
                                gid.0
                            ),
                        });
                    }
                }
                RuntimeAtomKind::Local { owner, slot } => {
                    let local = LocalIdx(slot);
                    let valid_in_locals = local.index() < self.unit.locals.len()
                        && (owner == self.unit.key.decl.0 || owner == 0);
                    let valid_in_plan = self.unit.env_delivery_plan.has_local(local)
                        || self.unit.env_delivery_plan.find_by_hole(slot).is_some()
                        || self
                            .unit
                            .env_params
                            .iter()
                            .any(|ep| ep.local == local || ep.hole_id == slot);
                    if !valid_in_locals && !valid_in_plan {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: location.to_string(),
                            env,
                            detail: format!(
                                "atom[{idx}] local(owner={owner}, slot={slot}) has no in-scope local or delivery entry"
                            ),
                        });
                    }
                }
                RuntimeAtomKind::Rigid(decl) => {
                    let backed_by_env_param = self.unit.env_params.iter().any(|ep| ep.decl == decl);
                    if !backed_by_env_param {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: location.to_string(),
                            env,
                            detail: format!(
                                "atom[{idx}] rigid(decl={}) is not delivered by any env_param",
                                decl.0
                            ),
                        });
                    }
                }
                RuntimeAtomKind::Bound { depth, param_index } => {
                    let backed = depth == 0
                        && (self
                            .unit
                            .env_delivery_plan
                            .find_by_hole(param_index)
                            .is_some()
                            || (param_index as usize) < self.unit.env_params.len()
                            || self
                                .unit
                                .env_params
                                .iter()
                                .any(|ep| ep.hole_id == param_index));
                    if !backed {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: location.to_string(),
                            env,
                            detail: format!(
                                "atom[{idx}] dangling bound runtime parameter (depth={depth}, param={param_index})"
                            ),
                        });
                    }
                }
                RuntimeAtomKind::Field { base_index, .. } => {
                    if (base_index as usize) >= idx {
                        self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                            location: location.to_string(),
                            env,
                            detail: format!(
                                "atom[{idx}] field base_index {base_index} must point to earlier atom (< {idx})"
                            ),
                        });
                    }
                }
            }
        }
    }

    fn check_term(&mut self, location: &str, term: TermId, binder_depth: u32) {
        if term.is_preinterned() {
            return;
        }
        if self.active_env_len == 0
            && self.active_shape_holes.is_none()
            && !self.checked_terms.insert((term, binder_depth))
        {
            return;
        }
        let pool: &SemanticPool = &self.fcu.pool;
        match pool.view(term) {
            // Leaves that are always concrete & valid:
            TermData::Primitive(_)
            | TermData::DomainMarker(_)
            | TermData::ValUnit
            | TermData::ValBool(_)
            | TermData::ValChar(_)
            | TermData::ValFloat16(_)
            | TermData::ValBFloat16(_)
            | TermData::ValFloat32(_)
            | TermData::ValFloat64(_)
            | TermData::ValInt(_)
            | TermData::ValDecimal(_)
            | TermData::ValBitVec(_)
            | TermData::ValString(_)
            | TermData::ValSymbol(_)
            | TermData::ValStoreHandle { .. } => {}

            TermData::RuntimeGlobal(gid) => {
                if !self.is_valid_global_runtime(gid) {
                    self.errors.push(IirVerifyError::DanglingRuntimeEnv {
                        location: location.to_string(),
                        env: RuntimeEnvId::EMPTY,
                        detail: format!("term references unregistered GlobalRuntimeId({})", gid.0),
                    });
                }
            }

            // Legitimate runtime-dependent `Hole(i, Runtime)` bound by `TypeRef.env` or
            // `unit.env_params` is valid in IIR (`AGENTS.md` §5); reject all unbound holes!
            TermData::Hole { index, sort } => {
                let bound_runtime_hole = sort == Sort::Runtime
                    && ((index as usize) < self.active_env_len
                        || self
                            .active_shape_holes
                            .as_ref()
                            .is_some_and(|holes| holes.contains(&u32::from(index)))
                        || (index as usize) < self.unit.env_params.len()
                        || self
                            .unit
                            .env_params
                            .iter()
                            .any(|ep| ep.hole_id == u32::from(index)));
                if !bound_runtime_hole {
                    self.errors.push(IirVerifyError::UnresolvedHole {
                        location: location.to_string(),
                        index,
                        sort,
                    });
                }
            }
            TermData::Bound { depth, index, sort } => {
                if depth >= binder_depth {
                    self.errors.push(IirVerifyError::UnresolvedBound {
                        location: location.to_string(),
                        depth,
                        index,
                        sort,
                    });
                }
            }
            TermData::Rigid { decl, sort } => {
                self.errors.push(IirVerifyError::UnresolvedRigid {
                    location: location.to_string(),
                    decl,
                    sort,
                });
            }

            // Strictly rejected pending comptime computations (`iir-and-codegen.md`):
            TermData::ComptimeCall { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "ComptimeCall",
                    });
            }
            TermData::DeferredErrorResult { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "DeferredErrorResult",
                    });
            }
            TermData::FieldType { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "FieldType",
                    });
            }
            TermData::VariantFieldType { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "VariantFieldType",
                    });
            }
            TermData::AssociatedType { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "AssociatedType",
                    });
            }
            TermData::AssociatedValue { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "AssociatedValue",
                    });
            }
            TermData::AssociatedTypeCall { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "AssociatedTypeCall",
                    });
            }
            TermData::CodeExpr { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "CodeExpr",
                    });
            }
            TermData::CodePattern { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "CodePattern",
                    });
            }
            TermData::ValListConcat { parts, .. } => {
                // `ValListConcat` is SemanticPool's canonical representation of a concrete
                // `meta.List<T>` comptime value (e.g. inside `Tuple<.Es = [f32, f32, u64]>`).
                // Validate every element recursively so no unresolved Bound/Rigid/Hole remains.
                for p in parts {
                    self.check_term(location, p, binder_depth);
                }
            }

            // Legitimate NormalForm keeps its unexpanded head (`AGENTS.md` §5); validate its args!
            TermData::NormalForm { args, .. } => {
                for a in args {
                    self.check_term(location, a, binder_depth);
                }
            }

            // Recursive structural children:
            TermData::Optional(a)
            | TermData::Pointer(a)
            | TermData::Lift(a)
            | TermData::ComptimeFunction(a)
            | TermData::UnsafeFunction(a)
            | TermData::PureFunction(a)
            | TermData::AbiFunction { inner: a, .. }
            | TermData::NormalFormFunction { inner: a, .. }
            | TermData::RuntimeField { base: a, .. } => {
                self.check_term(location, a, binder_depth);
            }
            TermData::Nominal { decl, args } => {
                if self
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.kind == fcu::DeclKind::AssocType)
                {
                    self.errors
                        .push(IirVerifyError::PendingComptimeComputation {
                            location: location.to_string(),
                            kind: "AssocTypeNominal",
                        });
                }
                for a in args {
                    self.check_term(location, a, binder_depth);
                }
            }
            TermData::TraitObject { args, .. }
            | TermData::ValFunction { args, .. }
            | TermData::ValClosureSnapshot { args, .. } => {
                for a in args {
                    self.check_term(location, a, binder_depth);
                }
            }
            TermData::RefinedTrait { base, args, .. } => {
                self.check_term(location, base, binder_depth);
                for a in args {
                    self.check_term(location, a, binder_depth);
                }
            }
            TermData::RefinedCallback { base, .. } => {
                self.check_term(location, base, binder_depth);
            }
            TermData::Function { params, result } => {
                for p in params {
                    self.check_term(location, p.ty, binder_depth + 1);
                }
                self.check_term(location, result, binder_depth + 1);
            }
            TermData::TypeCore { holes, body } => {
                // `TypeCore` is a parameterized core whose own holes are only valid inside a
                // runtime-dependent `TypeRef` if delivered via `env`; raw unresolved `Hole`s inside
                // `body` are checked at depth + 1, while `Hole` nodes themselves are rejected unless
                // bounded by `holes`? No: in concrete `IirUnit`, even `TypeCore` holes must be
                // substituted or resolved into concrete nominal/env carrier types!
                for h in holes {
                    self.check_term(location, h.ty, binder_depth + 1);
                }
                self.check_term(location, body, binder_depth + 1);
            }
            TermData::ErrorResult { errors, result } => {
                for e in errors {
                    self.check_term(location, e, binder_depth);
                }
                self.check_term(location, result, binder_depth);
            }
            TermData::Computation { effects, result } => {
                for op in effects {
                    for a in op.args {
                        self.check_term(location, a, binder_depth);
                    }
                }
                self.check_term(location, result, binder_depth);
            }
            TermData::ContextualClosure { context, signature } => {
                self.check_term(location, context, binder_depth);
                self.check_term(location, signature, binder_depth);
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                for e in environment {
                    self.check_term(location, e, binder_depth);
                }
                self.check_term(location, signature, binder_depth);
            }
            TermData::ClosureContextValue(items)
            | TermData::Tuple(items)
            | TermData::ValTuple(items) => {
                for it in items {
                    self.check_term(location, it, binder_depth);
                }
            }
            TermData::Record(fields) | TermData::ValRecord(fields) => {
                for (_, t) in fields {
                    self.check_term(location, t, binder_depth);
                }
            }
            TermData::ValNominal { ty, fields, .. } => {
                self.check_term(location, ty, binder_depth);
                for f in fields {
                    self.check_term(location, f, binder_depth);
                }
            }
            TermData::ValOptional { ty, value } => {
                self.check_term(location, ty, binder_depth);
                if let Some(v) = value {
                    self.check_term(location, v, binder_depth);
                }
            }
            TermData::ValError { ty, label, value } => {
                self.check_term(location, ty, binder_depth);
                if let Some(l) = label {
                    self.check_term(location, l, binder_depth);
                }
                self.check_term(location, value, binder_depth);
            }
            TermData::ValMethod {
                subject,
                interface_args,
                method_args,
                ..
            } => {
                self.check_term(location, subject, binder_depth);
                for a in interface_args {
                    self.check_term(location, a, binder_depth);
                }
                for a in method_args {
                    self.check_term(location, a, binder_depth);
                }
            }
            TermData::ValClosure { ty, captures, .. } => {
                self.check_term(location, ty, binder_depth);
                for c in captures {
                    self.check_term(location, c, binder_depth);
                }
            }
            TermData::ValBuiltinAttr { payload, .. } => {
                self.check_term(location, payload, binder_depth);
            }
        }
    }

    fn check_local(&mut self, inst: IirId, local: LocalIdx) {
        if local.is_none() || local.index() >= self.unit.locals.len() {
            self.errors.push(IirVerifyError::InvalidLocal {
                inst,
                local,
                local_count: self.unit.locals.len(),
            });
        }
    }

    fn check_inst_ref(&mut self, inst: IirId, target: IirId) {
        if target.is_none() || target.index() >= self.unit.ops.len() {
            self.errors.push(IirVerifyError::InvalidInstRef {
                location: format!("inst[{}]", inst.0),
                target,
                inst_count: self.unit.ops.len(),
            });
        }
    }

    fn check_opt_inst_ref(&mut self, inst: IirId, target: IirId) {
        if target.is_some() && target.index() >= self.unit.ops.len() {
            self.errors.push(IirVerifyError::InvalidInstRef {
                location: format!("inst[{}]", inst.0),
                target,
                inst_count: self.unit.ops.len(),
            });
        }
    }

    fn check_inst_flat(&mut self, id: IirId, view: &IirInstView) {
        let u = self.unit;
        let pool = &self.fcu.pool;
        let inst_ty = u.tys[id.index()];

        match view {
            IirInstView::LitConstTerm(t) => {
                self.check_term(&format!("inst[{}].lit_const", id.0), *t, 0);
            }
            IirInstView::Local(l) => self.check_local(id, *l),
            IirInstView::FnRef { callee_idx } => {
                if (*callee_idx as usize) >= u.callees.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "callees",
                        index: *callee_idx,
                        len: u.callees.len(),
                    });
                } else if u.callee_takes_exec_ctx.get(*callee_idx as usize) == Some(&true)
                    && !crate::unit::signature_takes_exec_ctx(self.fcu, inst_ty.core)
                {
                    self.errors
                        .push(IirVerifyError::ErrorEffectAbiContamination {
                            location: format!("inst[{}] (fn-ref)", id.0),
                            detail: "function reference omits the callee's execution context"
                                .into(),
                        });
                }
            }
            IirInstView::ConstAddr { value, .. } => self.check_inst_ref(id, *value),
            IirInstView::Block { stmts, result } => {
                for &s in stmts {
                    self.check_inst_ref(id, s);
                }
                self.check_opt_inst_ref(id, *result);
            }
            IirInstView::Let { binding, value }
            | IirInstView::AssignLocal {
                root: binding,
                value,
            } => {
                self.check_local(id, *binding);
                self.check_inst_ref(id, *value);
            }
            IirInstView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
                ..
            } => {
                if pattern.index() >= u.patterns.ops.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "patterns",
                        index: pattern.0,
                        len: u.patterns.ops.len(),
                    });
                }
                self.check_inst_ref(id, *value);
                self.check_opt_inst_ref(id, *guard);
                self.check_opt_inst_ref(id, *otherwise);
            }
            IirInstView::AssignPlace { root, value, .. } => {
                self.check_local(id, *root);
                self.check_inst_ref(id, *value);
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                self.check_inst_ref(id, *cond);
                self.check_inst_ref(id, *then_br);
                self.check_opt_inst_ref(id, *else_br);
            }
            IirInstView::Match {
                value,
                match_plan,
                arms,
            } => {
                self.check_inst_ref(id, *value);
                if match_plan.is_some() && match_plan.index() >= u.match_plans.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "match_plans",
                        index: match_plan.0,
                        len: u.match_plans.len(),
                    });
                }
                for arm in arms {
                    if arm.pattern.index() >= u.patterns.ops.len() {
                        self.errors.push(IirVerifyError::InvalidTableIndex {
                            inst: id,
                            table: "patterns",
                            index: arm.pattern.0,
                            len: u.patterns.ops.len(),
                        });
                    }
                    self.check_opt_inst_ref(id, arm.guard);
                    self.check_inst_ref(id, arm.body);
                }
            }
            IirInstView::ErrorElim {
                value,
                match_plan,
                arms,
            } => {
                self.check_inst_ref(id, *value);
                // Strictly verify ErrorElim never consumes a pure algebraic effect Computation
                // (effect-wrapped error results like `#Clock !IdErr Uuid` share the inner ErrorResult ABI).
                if value.is_some() && value.index() < u.tys.len() {
                    let mut cur = u.tys[value.index()].core;
                    let mut was_comp = false;
                    let mut visited = smallvec::SmallVec::<[TermId; 8]>::new();
                    while let TermData::Computation { result, .. } = pool.view(cur) {
                        if visited.contains(&cur) {
                            break;
                        }
                        visited.push(cur);
                        was_comp = true;
                        cur = result;
                    }
                    if was_comp
                        && !matches!(
                            pool.view(cur),
                            TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                        )
                    {
                        self.errors
                            .push(IirVerifyError::ErrorEffectAbiContamination {
                                location: format!("inst[{}] (error-elim)", id.0),
                                detail:
                                    "ErrorElim scrutinee cannot be an algebraic effect Computation"
                                        .to_string(),
                            });
                    }
                }
                if match_plan.is_some() && match_plan.index() >= u.match_plans.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "match_plans",
                        index: match_plan.0,
                        len: u.match_plans.len(),
                    });
                }
                for arm in arms {
                    if arm.pattern.index() >= u.patterns.ops.len() {
                        self.errors.push(IirVerifyError::InvalidTableIndex {
                            inst: id,
                            table: "patterns",
                            index: arm.pattern.0,
                            len: u.patterns.ops.len(),
                        });
                    }
                    self.check_opt_inst_ref(id, arm.guard);
                    self.check_inst_ref(id, arm.body);
                }
            }
            IirInstView::Loop { label, body } => {
                self.check_local(id, *label);
                self.check_inst_ref(id, *body);
            }
            IirInstView::Break(label) | IirInstView::Continue(label) => {
                self.check_local(id, *label);
            }
            IirInstView::Return(val) => self.check_opt_inst_ref(id, *val),
            IirInstView::Discard(e)
            | IirInstView::UnsafeScope(e)
            | IirInstView::IntNeg(e)
            | IirInstView::FloatNeg(e)
            | IirInstView::Not(e)
            | IirInstView::UnaryConv { operand: e, .. }
            | IirInstView::AddressOf(e)
            | IirInstView::ReadPtr(e)
            | IirInstView::OptionalPresent(e)
            | IirInstView::RuntimeCheck { condition: e } => self.check_inst_ref(id, *e),
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                callsite_behavior_idx,
            } => {
                if (*callee_idx as usize) >= u.callees.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "callees",
                        index: *callee_idx,
                        len: u.callees.len(),
                    });
                }
                if let Some(cs_idx) = *callsite_behavior_idx
                    && (cs_idx as usize) >= u.callsite_behaviors.len()
                {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "callsite_behaviors",
                        index: cs_idx,
                        len: u.callsite_behaviors.len(),
                    });
                }
                for &a in args {
                    self.check_inst_ref(id, a);
                }
                for &e in env_args {
                    self.check_inst_ref(id, e);
                }
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                callsite_behavior_idx,
            } => {
                self.check_inst_ref(id, *callee);
                if let Some(cs_idx) = *callsite_behavior_idx
                    && (cs_idx as usize) >= u.callsite_behaviors.len()
                {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "callsite_behaviors",
                        index: cs_idx,
                        len: u.callsite_behaviors.len(),
                    });
                }
                for &a in args {
                    self.check_inst_ref(id, a);
                }
                for &e in env_args {
                    self.check_inst_ref(id, e);
                }
            }
            IirInstView::Intrinsic {
                binding, inputs, ..
            } => {
                if let Some(b) = binding {
                    if b.comptime {
                        self.errors
                            .push(IirVerifyError::UnverifiedSafetyObligation {
                                inst: id,
                                detail: "comptime-only intrinsic cannot reach runtime IIR"
                                    .to_string(),
                            });
                    }
                    if matches!(b.sig_kind, IntrinsicSigKind::Pending) {
                        self.errors
                            .push(IirVerifyError::UnverifiedSafetyObligation {
                                inst: id,
                                detail: "pending intrinsic signature must be resolved before IIR"
                                    .to_string(),
                            });
                    }
                    let inst_env = self.unit.tys[id.index()].env;
                    self.check_type_ref(
                        &format!("inst[{}].intrinsic_sig", id.0),
                        TypeRef::new(b.sig_term, inst_env),
                    );
                }
                for &inp in inputs {
                    self.check_inst_ref(id, inp);
                }
            }
            IirInstView::DynCast {
                value,
                vtable_idx,
                env_args,
                method_callees,
                drop_glue_idx,
                ..
            } => {
                self.check_inst_ref(id, *value);
                if (*vtable_idx as usize) >= u.vtables.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "vtables",
                        index: *vtable_idx,
                        len: u.vtables.len(),
                    });
                }
                for &e in env_args {
                    self.check_inst_ref(id, e);
                }
                for &mc in method_callees {
                    if (mc as usize) >= u.callees.len() {
                        self.errors.push(IirVerifyError::InvalidTableIndex {
                            inst: id,
                            table: "callees",
                            index: mc,
                            len: u.callees.len(),
                        });
                    }
                }
                if let Some(dg) = *drop_glue_idx
                    && (dg as usize) >= u.drop_glues.len()
                {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "drop_glues",
                        index: dg,
                        len: u.drop_glues.len(),
                    });
                }
            }
            IirInstView::DynCall { receiver, args, .. } => {
                self.check_inst_ref(id, *receiver);
                for &a in args {
                    self.check_inst_ref(id, a);
                }
            }
            IirInstView::Tuple(items)
            | IirInstView::Array(items)
            | IirInstView::AnonRecord(items)
            | IirInstView::Record { fields: items, .. }
            | IirInstView::Variant { fields: items, .. } => {
                for &it in items {
                    self.check_inst_ref(id, it);
                }
            }
            IirInstView::Field { value, .. }
            | IirInstView::AnonField { value, .. }
            | IirInstView::PtrField { pointer: value, .. }
            | IirInstView::PtrAnonField { pointer: value, .. }
            | IirInstView::UnionInit { value, .. }
            | IirInstView::BitSlice { value, .. } => self.check_inst_ref(id, *value),
            IirInstView::Closure {
                body,
                params,
                captures,
                ..
            } => {
                self.check_inst_ref(id, *body);
                for &p in params {
                    self.check_local(id, p);
                }
                for (ci, cap) in captures.iter().enumerate() {
                    self.check_local(id, cap.binding);
                    self.check_type_ref(&format!("inst[{}].capture[{ci}]", id.0), cap.ty);
                    self.check_opt_inst_ref(id, cap.initializer);
                }
            }
            IirInstView::IntBinary { left, right, .. }
            | IirInstView::FloatBinary { left, right, .. }
            | IirInstView::ScalarCmp { left, right, .. }
            | IirInstView::BitEq(left, right)
            | IirInstView::And(left, right)
            | IirInstView::Or(left, right)
            | IirInstView::BitIndex(left, right)
            | IirInstView::BitConcat(left, right)
            | IirInstView::WritePtr {
                pointer: left,
                value: right,
            } => {
                self.check_inst_ref(id, *left);
                self.check_inst_ref(id, *right);
            }
            IirInstView::BitWindow { value, start, end } => {
                self.check_inst_ref(id, *value);
                self.check_inst_ref(id, *start);
                self.check_inst_ref(id, *end);
            }
            IirInstView::BitAssign {
                root,
                storage_type,
                value,
                ..
            } => {
                self.check_local(id, *root);
                self.check_type_ref(&format!("inst[{}].storage_type", id.0), *storage_type);
                self.check_inst_ref(id, *value);
            }
            IirInstView::BitUpdate {
                root,
                storage_type,
                selections,
                value,
                ..
            } => {
                self.check_local(id, *root);
                self.check_type_ref(&format!("inst[{}].storage_type", id.0), *storage_type);
                for sel in selections {
                    match *sel {
                        crate::unit::IirBitSelection::Static { .. } => {}
                        crate::unit::IirBitSelection::Index(idx) => self.check_inst_ref(id, idx),
                        crate::unit::IirBitSelection::Window { start, end, .. } => {
                            self.check_inst_ref(id, start);
                            self.check_inst_ref(id, end);
                        }
                    }
                }
                self.check_inst_ref(id, *value);
            }
            IirInstView::BitWritePtr {
                pointer,
                selections,
                value,
            } => {
                self.check_inst_ref(id, *pointer);
                for sel in selections {
                    match *sel {
                        crate::unit::IirBitSelection::Static { .. } => {}
                        crate::unit::IirBitSelection::Index(idx) => self.check_inst_ref(id, idx),
                        crate::unit::IirBitSelection::Window { start, end, .. } => {
                            self.check_inst_ref(id, start);
                            self.check_inst_ref(id, end);
                        }
                    }
                }
                self.check_inst_ref(id, *value);
            }
            IirInstView::ErrorWrap { value, .. } => {
                self.check_inst_ref(id, *value);
                if matches!(pool.view(inst_ty.core), TermData::Computation { .. }) {
                    self.errors
                        .push(IirVerifyError::ErrorEffectAbiContamination {
                            location: format!("inst[{}] (error-wrap)", id.0),
                            detail:
                                "ErrorWrap result type cannot be an algebraic effect Computation"
                                    .to_string(),
                        });
                }
            }
            IirInstView::EffectComputation { body, effects } => {
                self.check_inst_ref(id, *body);
                if matches!(pool.view(inst_ty.core), TermData::ErrorResult { .. }) {
                    self.errors
                        .push(IirVerifyError::ErrorEffectAbiContamination {
                            location: format!("inst[{}] (effect-computation)", id.0),
                            detail:
                                "EffectComputation cannot have ErrorResult as outer transport ABI"
                                    .to_string(),
                        });
                }
                for &(_, args) in effects {
                    for &t in &pool.term_slice(args) {
                        self.check_term(&format!("inst[{}].effect_args", id.0), t, 0);
                    }
                }
            }
            IirInstView::EffectRun { computation, .. } => self.check_inst_ref(id, *computation),
            IirInstView::EffectRequest {
                op_args,
                abi,
                signature,
                args,
                ..
            } => {
                for &t in &pool.term_slice(*op_args) {
                    self.check_term(&format!("inst[{}].effect_req_args", id.0), t, 0);
                }
                self.check_type_ref(&format!("inst[{}].effect_req_sig", id.0), *signature);
                if matches!(
                    pool.view(signature.core),
                    TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                ) {
                    self.errors
                        .push(IirVerifyError::ErrorEffectAbiContamination {
                            location: format!("inst[{}] (effect-request)", id.0),
                            detail: "EffectRequest signature cannot be an ErrorResult".to_string(),
                        });
                }
                if matches!(abi, EffectAbi::Capturing | EffectAbi::Async)
                    && !u.behavior.has_non_direct_effect()
                {
                    self.errors.push(IirVerifyError::UnverifiedEffectObligation {
                        inst: id,
                        detail: format!(
                            "non-direct effect ABI ({}) requires VerifyFlags::HAS_NON_DIRECT_EFFECT",
                            abi.as_str()
                        ),
                    });
                }
                for &a in args {
                    self.check_inst_ref(id, a);
                }
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                self.check_inst_ref(id, *computation);
                for (hi, hd) in handlers.iter().enumerate() {
                    self.check_type_ref(&format!("inst[{}].handler[{hi}].sig", id.0), hd.signature);
                    if matches!(
                        pool.view(hd.signature.core),
                        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
                    ) {
                        self.errors
                            .push(IirVerifyError::ErrorEffectAbiContamination {
                                location: format!("inst[{}].handler[{hi}]", id.0),
                                detail: "EffectHandle handler signature cannot be an ErrorResult"
                                    .to_string(),
                            });
                    }
                    if matches!(hd.abi, EffectAbi::Capturing | EffectAbi::Async)
                        && !u.behavior.has_non_direct_effect()
                    {
                        self.errors.push(IirVerifyError::UnverifiedEffectObligation {
                            inst: id,
                            detail: format!(
                                "non-direct EffectHandle handler ABI ({}) requires VerifyFlags::HAS_NON_DIRECT_EFFECT",
                                hd.abi.as_str()
                            ),
                        });
                    }
                    if hd.abi == EffectAbi::Capturing && hd.arms.is_empty() {
                        self.errors
                            .push(IirVerifyError::UnverifiedEffectObligation {
                                inst: id,
                                detail:
                                    "Capturing EffectHandle handler must provide at least one arm"
                                        .to_string(),
                            });
                    }
                    for arm in &hd.arms {
                        if arm.pattern.index() >= u.patterns.ops.len() {
                            self.errors.push(IirVerifyError::InvalidTableIndex {
                                inst: id,
                                table: "patterns",
                                index: arm.pattern.0,
                                len: u.patterns.ops.len(),
                            });
                        }
                        self.check_opt_inst_ref(id, arm.guard);
                        self.check_inst_ref(id, arm.body);
                    }
                }
                for &(_, args) in outer {
                    for &t in &pool.term_slice(args) {
                        self.check_term(&format!("inst[{}].effect_outer", id.0), t, 0);
                    }
                }
            }
            IirInstView::EffectResume(val) => {
                self.check_inst_ref(id, *val);
            }
            IirInstView::CleanupScope { body, drops, .. } => {
                self.check_inst_ref(id, *body);
                for &d in drops {
                    self.check_inst_ref(id, d);
                }
            }
            IirInstView::DropCall {
                local,
                drop_ty,
                drop_glue_idx,
                ..
            } => {
                self.check_local(id, *local);
                let loc_env_len = u
                    .locals
                    .get(local.index())
                    .map(|l| {
                        if l.ty.env.is_empty() {
                            0
                        } else {
                            self.fcu.pool.env_atoms(l.ty.env).len()
                        }
                    })
                    .unwrap_or(0);
                let prev = self.active_env_len;
                self.active_env_len = loc_env_len.max(prev);
                self.check_term(&format!("inst[{}].drop_ty", id.0), *drop_ty, 0);
                self.active_env_len = prev;
                if (*drop_glue_idx as usize) >= u.drop_glues.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "drop_glues",
                        index: *drop_glue_idx,
                        len: u.drop_glues.len(),
                    });
                }
            }
            IirInstView::DropCallPtr {
                ptr,
                drop_ty,
                drop_glue_idx,
                ..
            } => {
                self.check_inst_ref(id, *ptr);
                let ptr_env_len = u
                    .tys
                    .get(ptr.index())
                    .map(|ty| {
                        if ty.env.is_empty() {
                            0
                        } else {
                            self.fcu.pool.env_atoms(ty.env).len()
                        }
                    })
                    .unwrap_or(0);
                let prev = self.active_env_len;
                self.active_env_len = ptr_env_len.max(prev);
                self.check_term(&format!("inst[{}].drop_ty", id.0), *drop_ty, 0);
                self.active_env_len = prev;
                if (*drop_glue_idx as usize) >= u.drop_glues.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "drop_glues",
                        index: *drop_glue_idx,
                        len: u.drop_glues.len(),
                    });
                }
            }
            IirInstView::PtrElem { pointer, index } => {
                self.check_inst_ref(id, *pointer);
                self.check_inst_ref(id, *index);
            }
            IirInstView::EnumVariantIndex { pointer } => self.check_inst_ref(id, *pointer),
            IirInstView::DropTraitObject { local, .. } => self.check_local(id, *local),
            IirInstView::StaticAddr(decl) => {
                if !self.fcu.decls.meta(*decl).is_some_and(|m| {
                    matches!(
                        m.kind,
                        DeclKind::Static | DeclKind::Const | DeclKind::AssocConst
                    )
                }) {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "statics",
                        index: decl.0,
                        len: self.fcu.decls.decl_count() as usize,
                    });
                }
            }
            IirInstView::Unit
            | IirInstView::LitBool(_)
            | IirInstView::LitChar(_)
            | IirInstView::LitF16(_)
            | IirInstView::LitBf16(_)
            | IirInstView::LitF32(_)
            | IirInstView::LitF64(_)
            | IirInstView::LitI64(_)
            | IirInstView::LitU64(_)
            | IirInstView::LitStr(_)
            | IirInstView::LitSym(_)
            | IirInstView::VariantUnit { .. }
            | IirInstView::OptionalAbsent
            | IirInstView::AbortOom => {}
        }
    }

    fn walk_scopes(
        &mut self,
        id: IirId,
        active_loops: &mut Vec<LocalIdx>,
        in_unsafe_scope: &mut bool,
        active_effect_handlers: &mut Vec<DeclId>,
        in_handler_arm: &mut Option<EffectAbi>,
        visiting: &mut FxHashSet<IirId>,
    ) {
        if id.is_none() || id.index() >= self.unit.ops.len() {
            return;
        }
        if !visiting.insert(id) {
            return;
        }
        let Some(view) = self.unit.inst_view(id) else {
            visiting.remove(&id);
            return;
        };

        // Flurry `*T` pointer dereference & field projection ops (`ReadPtr`/`WritePtr`/`PtrField`/
        // `PtrAnonField`/`BitWritePtr`) are safe in `Safe`/`Verified`/`Unsafe` functions once
        // verified by `fcu_verify` (Flurry has a single verified pointer type `*T`).
        let _ = &in_unsafe_scope;

        match view {
            IirInstView::Loop { label, body } => {
                active_loops.push(label);
                self.walk_scopes(
                    body,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                active_loops.pop();
            }
            IirInstView::Break(label) | IirInstView::Continue(label) => {
                if !active_loops.contains(&label) {
                    self.errors
                        .push(IirVerifyError::InvalidLoopTarget { inst: id, label });
                }
            }
            IirInstView::UnsafeScope(inner) => {
                let prev = *in_unsafe_scope;
                *in_unsafe_scope = true;
                self.walk_scopes(
                    inner,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                *in_unsafe_scope = prev;
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let prev_len = active_effect_handlers.len();
                for hd in &handlers {
                    active_effect_handlers.push(hd.op_decl);
                }
                self.walk_scopes(
                    computation,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                active_effect_handlers.truncate(prev_len);

                let prev_arm = *in_handler_arm;
                for hd in handlers {
                    *in_handler_arm = Some(hd.abi);
                    for arm in hd.arms {
                        self.walk_pattern_scopes(
                            arm.pattern,
                            active_loops,
                            in_unsafe_scope,
                            active_effect_handlers,
                            in_handler_arm,
                            visiting,
                        );
                        self.walk_scopes(
                            arm.guard,
                            active_loops,
                            in_unsafe_scope,
                            active_effect_handlers,
                            in_handler_arm,
                            visiting,
                        );
                        let previous_work = self.async_work;
                        self.async_work = match hd.abi {
                            EffectAbi::Async => self.async_arm_work(arm.body),
                            _ => None,
                        };
                        self.walk_scopes(
                            arm.body,
                            active_loops,
                            in_unsafe_scope,
                            active_effect_handlers,
                            in_handler_arm,
                            visiting,
                        );
                        self.async_work = previous_work;
                    }
                }
                *in_handler_arm = prev_arm;
            }
            IirInstView::EffectResume(val) => {
                match *in_handler_arm {
                    None => {
                        self.errors
                            .push(IirVerifyError::UnverifiedEffectObligation {
                                inst: id,
                                detail: "EffectResume is only valid inside an EffectHandle arm"
                                    .to_string(),
                            });
                    }
                    Some(EffectAbi::DirectPassing) => {
                        self.errors
                            .push(IirVerifyError::UnverifiedEffectObligation {
                            inst: id,
                            detail:
                                "EffectResume is not permitted inside a DirectPassing handler arm"
                                    .to_string(),
                        });
                    }
                    Some(_) => {}
                }
                self.walk_scopes(
                    val,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
            }
            IirInstView::EffectRequest { op_decl, args, .. } => {
                let parent_eff = self.fcu.decls.meta(op_decl).and_then(|m| m.parent.get());
                let handled = active_effect_handlers.contains(&op_decl)
                    || parent_eff.is_some_and(|p| active_effect_handlers.contains(&p))
                    || self.effect_in_row(self.active_effect_row, op_decl);
                if !handled {
                    self.errors.push(IirVerifyError::UnverifiedEffectObligation {
                        inst: id,
                        detail: format!(
                            "effect operation DeclId({}) is neither handled by an enclosing EffectHandle nor declared in unit.effect_row",
                            op_decl.0
                        ),
                    });
                }
                for a in args {
                    self.walk_scopes(
                        a,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
            }
            IirInstView::Closure { body, captures, .. } => {
                // Capture initializers evaluate in the enclosing scope.
                for c in captures {
                    self.walk_scopes(
                        c.initializer,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
                // Loop labels and resume never cross a closure boundary. The spawned
                // task receives outer evidence in addition to its runtime ABI row.
                // The handler being installed was already popped before walking arms.
                let mut closure_loops = Vec::new();
                let mut closure_handlers = Vec::new();
                if self.async_work == Some(id) {
                    closure_handlers.extend_from_slice(active_effect_handlers);
                    closure_handlers.extend(
                        crate::unit::effect_operations(self.fcu, self.active_effect_row)
                            .map(|op| op.decl),
                    );
                }
                let mut closure_arm: Option<EffectAbi> = None;
                let prev_effect_row = self.active_effect_row;
                self.active_effect_row = self
                    .unit
                    .tys
                    .get(id.index())
                    .map_or(TermId::EMPTY_ROW, |tr| {
                        crate::unit::callable_effect_row(self.fcu, tr.core)
                    });
                self.walk_scopes(
                    body,
                    &mut closure_loops,
                    in_unsafe_scope,
                    &mut closure_handlers,
                    &mut closure_arm,
                    visiting,
                );
                self.active_effect_row = prev_effect_row;
            }
            IirInstView::Block { stmts, result } => {
                for s in stmts {
                    self.walk_scopes(
                        s,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
                self.walk_scopes(
                    result,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                self.walk_scopes(
                    cond,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                self.walk_scopes(
                    then_br,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                self.walk_scopes(
                    else_br,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
            }
            IirInstView::Match { value, arms, .. } | IirInstView::ErrorElim { value, arms, .. } => {
                self.walk_scopes(
                    value,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                for arm in arms {
                    self.walk_pattern_scopes(
                        arm.pattern,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                    self.walk_scopes(
                        arm.guard,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                    self.walk_scopes(
                        arm.body,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
            }
            IirInstView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
                ..
            } => {
                self.walk_scopes(
                    value,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                self.walk_pattern_scopes(
                    pattern,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                if guard.is_some() {
                    self.walk_scopes(
                        guard,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
                if otherwise.is_some() {
                    self.walk_scopes(
                        otherwise,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
            }
            IirInstView::CleanupScope { body, drops, .. } => {
                self.walk_scopes(
                    body,
                    active_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
                for d in drops {
                    self.walk_scopes(
                        d,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
            }
            other => {
                for child in direct_child_insts(&other) {
                    self.walk_scopes(
                        child,
                        active_loops,
                        in_unsafe_scope,
                        active_effect_handlers,
                        in_handler_arm,
                        visiting,
                    );
                }
            }
        }

        visiting.remove(&id);
    }

    /// Walk embedded expressions inside `PatView::Then` / `PatView::Guard` patterns so unhandled
    /// effects or illegal loop exits inside pattern expressions are verified (`issues/0278`).
    fn walk_pattern_scopes(
        &mut self,
        pat: body_ir::PatId,
        active_loops: &mut Vec<LocalIdx>,
        in_unsafe_scope: &mut bool,
        active_effect_handlers: &mut Vec<DeclId>,
        in_handler_arm: &mut Option<EffectAbi>,
        visiting: &mut FxHashSet<IirId>,
    ) {
        let mut pat_exprs: SmallVec<[IirId; 4]> = SmallVec::new();
        crate::inline_effects::visit_pat_expr_insts(self.unit, pat, &mut |pe| pat_exprs.push(pe));
        for pe in pat_exprs {
            self.walk_scopes(
                pe,
                active_loops,
                in_unsafe_scope,
                active_effect_handlers,
                in_handler_arm,
                visiting,
            );
        }
    }

    fn async_arm_work(&self, mut body: IirId) -> Option<IirId> {
        // Elaboration delivers the work to the registered spawn operation. Follow
        // only the arm's result, never arbitrary calls or closure captures in it.
        for _ in 0..self.unit.ops.len() {
            match self.unit.inst_view(body)? {
                IirInstView::CleanupScope { body: inner, .. }
                | IirInstView::EffectRun {
                    computation: inner, ..
                } => body = inner,
                IirInstView::CallDirect {
                    callee_idx, args, ..
                } if self.unit.callees.get(callee_idx as usize)?.decl
                    == self.fcu.protocols.async_spawn_task_fn? =>
                {
                    return args.get(1).copied();
                }
                IirInstView::Closure { .. } if self.fcu.protocols.async_spawn_task_fn.is_none() => {
                    return Some(body);
                }
                _ => return None,
            }
        }
        None
    }

    fn effect_in_row(&self, mut cur: TermId, op_decl: DeclId) -> bool {
        let parent_eff = self.fcu.decls.meta(op_decl).and_then(|m| m.parent.get());
        let mut visited = smallvec::SmallVec::<[TermId; 8]>::new();
        loop {
            if visited.contains(&cur) {
                break;
            }
            visited.push(cur);
            match self.fcu.pool.view(cur) {
                TermData::Computation { effects, result } => {
                    if effects
                        .iter()
                        .any(|op| op.decl == op_decl || parent_eff == Some(op.decl))
                    {
                        return true;
                    }
                    cur = result;
                }
                TermData::ErrorResult { result, .. }
                | TermData::DeferredErrorResult { result, .. } => {
                    cur = result;
                }
                _ => break,
            }
        }
        false
    }
}

fn direct_child_insts(view: &IirInstView) -> Vec<IirId> {
    let mut out = Vec::new();
    match view {
        IirInstView::ConstAddr { value, .. }
        | IirInstView::Let { value, .. }
        | IirInstView::AssignLocal { value, .. }
        | IirInstView::AssignPlace { value, .. }
        | IirInstView::Return(value)
        | IirInstView::Discard(value)
        | IirInstView::Field { value, .. }
        | IirInstView::AnonField { value, .. }
        | IirInstView::IntNeg(value)
        | IirInstView::FloatNeg(value)
        | IirInstView::Not(value)
        | IirInstView::UnaryConv { operand: value, .. }
        | IirInstView::BitSlice { value, .. }
        | IirInstView::BitAssign { value, .. }
        | IirInstView::AddressOf(value)
        | IirInstView::ReadPtr(value)
        | IirInstView::PtrField { pointer: value, .. }
        | IirInstView::PtrAnonField { pointer: value, .. }
        | IirInstView::OptionalPresent(value)
        | IirInstView::ErrorWrap { value, .. }
        | IirInstView::EffectComputation { body: value, .. }
        | IirInstView::EffectRun {
            computation: value, ..
        }
        | IirInstView::RuntimeCheck { condition: value } => {
            if value.is_some() {
                out.push(*value);
            }
        }
        IirInstView::LetPattern {
            value,
            guard,
            otherwise,
            ..
        } => {
            out.push(*value);
            if guard.is_some() {
                out.push(*guard);
            }
            if otherwise.is_some() {
                out.push(*otherwise);
            }
        }
        IirInstView::CallDirect { args, env_args, .. } => {
            out.extend_from_slice(args);
            out.extend_from_slice(env_args);
        }
        IirInstView::CallIndirect {
            callee,
            args,
            env_args,
            ..
        } => {
            out.push(*callee);
            out.extend_from_slice(args);
            out.extend_from_slice(env_args);
        }
        IirInstView::Intrinsic { inputs, .. } => out.extend_from_slice(inputs),
        IirInstView::DynCast {
            value, env_args, ..
        } => {
            out.push(*value);
            out.extend_from_slice(env_args);
        }
        IirInstView::DynCall { receiver, args, .. } => {
            out.push(*receiver);
            out.extend_from_slice(args);
        }
        IirInstView::Tuple(items)
        | IirInstView::Array(items)
        | IirInstView::AnonRecord(items)
        | IirInstView::Record { fields: items, .. }
        | IirInstView::Variant { fields: items, .. } => out.extend_from_slice(items),
        IirInstView::UnionInit { value, .. } | IirInstView::EnumVariantIndex { pointer: value } => {
            out.push(*value)
        }
        IirInstView::IntBinary { left, right, .. }
        | IirInstView::FloatBinary { left, right, .. }
        | IirInstView::ScalarCmp { left, right, .. }
        | IirInstView::BitEq(left, right)
        | IirInstView::And(left, right)
        | IirInstView::Or(left, right)
        | IirInstView::BitIndex(left, right)
        | IirInstView::BitConcat(left, right)
        | IirInstView::WritePtr {
            pointer: left,
            value: right,
        } => {
            out.push(*left);
            out.push(*right);
        }
        IirInstView::BitWindow { value, start, end } => {
            out.push(*value);
            out.push(*start);
            out.push(*end);
        }
        IirInstView::BitUpdate {
            selections, value, ..
        } => {
            for sel in selections {
                match *sel {
                    crate::unit::IirBitSelection::Static { .. } => {}
                    crate::unit::IirBitSelection::Index(i) => out.push(i),
                    crate::unit::IirBitSelection::Window { start, end, .. } => {
                        out.push(start);
                        out.push(end);
                    }
                }
            }
            out.push(*value);
        }
        IirInstView::BitWritePtr {
            pointer,
            selections,
            value,
        } => {
            out.push(*pointer);
            for sel in selections {
                match *sel {
                    crate::unit::IirBitSelection::Static { .. } => {}
                    crate::unit::IirBitSelection::Index(i) => out.push(i),
                    crate::unit::IirBitSelection::Window { start, end, .. } => {
                        out.push(start);
                        out.push(end);
                    }
                }
            }
            out.push(*value);
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod capturing_tests {
    use super::*;
    use crate::lower::lower_mono_unit;
    use crate::mono::MonoKey;
    use body_ir::{
        AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, EffectAbi, EffectHandlerInput,
        EffectOp, ExprId, FunctionPhase, LocalFlags, LocalMeta, MatchArmRef, OptSymId,
        SafetyLevel as BodySafety, SourceRange,
    };
    use fcu::{
        ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
        ExtraSlice, Fcu, FileId, FnVerificationSummary, MemoryEffect, ModuleId, OptDeclId,
        PackageId, PurityTier, SafetyLevel, StableDefHash128, SummaryInput, TermId, ThreadId,
        TypeRef, VerifyFlags,
    };
    use semantic_pool::{EffectOpRef, TermKey};

    fn sp(s: u32, e: u32) -> SourceRange {
        SourceRange::new(s, e)
    }

    fn reg_decl(fcu: &Fcu, name: &str, kind: DeclKind) -> DeclId {
        let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
        let digest = flurry_hash::Sha256::digest(name.as_bytes());
        let mut stable = [0u8; 16];
        stable.copy_from_slice(&digest[..16]);
        let decl = fcu.decls.alloc_static_decl(DeclMeta {
            pkg: PackageId(0),
            kind,
            boundary: ContractBoundary::Public,
            file: FileId(0),
            module: ModuleId(0),
            flags: DeclFlags::IS_PUBLIC,
            hir_item: 0,
            name: sym,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128(stable),
        });
        fcu.cold_meta.set_decl_path(decl, format!("test.{name}"));
        fcu.decls.sigs.publish(
            decl.0,
            DeclSigData {
                sig: TermId::VOID,
                type_params: ExtraSlice::EMPTY,
                normal_params: ExtraSlice::EMPTY,
                param_domains: ExtraSlice::EMPTY,
                capabilities: ExtraSlice::EMPTY,
                requirements: ExtraSlice::EMPTY,
                result_guarantees: ExtraSlice::EMPTY,
                defaults: ExtraSlice::EMPTY,
                lexical_plan_id: 0,
                safety_level: SafetyLevel::Safe,
                attrs: DeclAttrBits::empty(),
            },
        );
        decl
    }

    fn summary_with_flags(fcu: &Fcu, flags: VerifyFlags) -> FnVerificationSummary {
        let id = fcu.summaries.publish(&SummaryInput {
            flags,
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P1,
            memory_effect: MemoryEffect::Unknown,
            boundary: ContractBoundary::Public,
            ..SummaryInput::default()
        });
        *fcu.summaries.get(id).expect("summary")
    }

    #[test]
    fn function_reference_must_transport_callee_context() {
        let fcu = Fcu::new(1);
        let caller = reg_decl(&fcu, "caller", DeclKind::Function);
        let callee = reg_decl(&fcu, "callee", DeclKind::Function);
        let sig = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Function {
                params: &[],
                result: TermId::VOID,
            },
        );
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            caller,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 20),
        );
        let value = b.emit_function(callee, TypeRef::from_closed(sig), sp(1, 8));
        let body = b.finish(value);
        let sum = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(caller), body.as_ref(), &sum)
            .expect("lower function value");
        unit.callee_takes_exec_ctx = vec![false];
        verify_iir_unit(&fcu, &unit).expect("ordinary function");
        unit.callee_takes_exec_ctx[0] = true;
        let errors = verify_iir_unit(&fcu, &unit).expect_err("missing context");
        assert!(errors.iter().any(|err| matches!(
            err, IirVerifyError::ErrorEffectAbiContamination { detail, .. }
                if detail.contains("execution context")
        )));
    }

    #[test]
    fn error_wrapped_evidence_substitutes_nested_arguments_and_stops_at_functions() {
        use crate::unit::{
            callable_effect_row, collect_evidence_slots, collect_evidence_slots_with_args,
        };
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let op = reg_decl(&fcu, "offset", DeclKind::EffectOp);
        let bound = fcu.pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: semantic_pool::Sort::Type,
            },
        );
        let wrapped = |ty| {
            let pair = fcu
                .pool
                .intern_term(tid, &TermKey::Tuple(&[ty, TermId::U32]));
            let row = fcu.pool.intern_term(
                tid,
                &TermKey::Computation {
                    effects: &[EffectOpRef {
                        decl: op,
                        args: &[pair],
                    }],
                    result: TermId::I32,
                },
            );
            fcu.pool.intern_term(
                tid,
                &TermKey::ErrorResult {
                    errors: &[TermId::U8],
                    result: row,
                },
            )
        };
        let generic = wrapped(bound);
        let concrete = wrapped(TermId::I64);
        let expected = collect_evidence_slots(&fcu, concrete);
        assert_eq!(expected.len(), 1);
        assert_eq!(
            collect_evidence_slots_with_args(&fcu, generic, &[TermId::I64]),
            expected
        );
        assert_ne!(
            collect_evidence_slots_with_args(&fcu, generic, &[TermId::F64]),
            expected
        );
        let function = |result| {
            fcu.pool.intern_term(
                tid,
                &TermKey::Function {
                    params: &[],
                    result,
                },
            )
        };
        let inner = function(concrete);
        assert_eq!(
            collect_evidence_slots(&fcu, callable_effect_row(&fcu, inner)),
            expected
        );
        assert_eq!(
            callable_effect_row(&fcu, function(inner)),
            TermId::EMPTY_ROW
        );
    }

    #[test]
    fn capturing_handle_accepts_with_non_direct_flag_and_rejects_without() {
        let fcu = Fcu::new(1);
        let op_decl = reg_decl(&fcu, "ask_cap", DeclKind::EffectOp);
        let fn_decl = reg_decl(&fcu, "run_cap", DeclKind::Function);
        let comp_ty = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Computation {
                effects: &[EffectOpRef {
                    decl: op_decl,
                    args: &[],
                }],
                result: TermId::U32,
            },
        );

        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 80),
        );
        let arg = b.emit_lit_u64(7, TypeRef::from_closed(TermId::U32), sp(10, 11));
        let op = EffectOp {
            declaration: op_decl,
            arguments: ExtraSlice::EMPTY,
        };
        let req = b.emit_effect_request(
            op,
            EffectAbi::Capturing,
            0,
            TypeRef::from_closed(TermId::U32),
            &[arg],
            TypeRef::from_closed(TermId::U32),
            sp(10, 20),
        );
        let comp = b.emit_effect_computation(&[op], req, TypeRef::from_closed(comp_ty), sp(10, 22));
        let p_wild = b.pat_wild(sp(30, 31));
        let resume_val = b.emit_lit_u64(42, TypeRef::from_closed(TermId::U32), sp(35, 37));
        let resume =
            b.emit_effect_resume(resume_val, TypeRef::from_closed(TermId::U32), sp(32, 38));
        let handle = b.emit_effect_handle(
            comp,
            &[EffectHandlerInput {
                operation: op,
                abi: EffectAbi::Capturing,
                is_inline: false,
                signature: TypeRef::from_closed(TermId::U32),
                fallback: None,
                arms: &[MatchArmRef {
                    pattern: p_wild,
                    guard: ExprId::NONE,
                    body: resume,
                }],
            }],
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(0, 60),
        );
        let body = b.finish(handle);

        // 1. With HAS_NON_DIRECT_EFFECT: lowering + verify_iir_unit succeeds.
        let sum_ok = summary_with_flags(
            &fcu,
            VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED | VerifyFlags::HAS_NON_DIRECT_EFFECT),
        );
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut unit = lower_mono_unit(
            &mut pt,
            MonoKey::monomorphic(fn_decl),
            body.as_ref(),
            &sum_ok,
        )
        .expect("capturing handle with HAS_NON_DIRECT_EFFECT must verify");
        assert!(unit.uses_capturing_continuations(&fcu));

        // 2. Clearing HAS_NON_DIRECT_EFFECT must be rejected by verify_iir_unit.
        unit.behavior.flags = VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED);
        let errs =
            verify_iir_unit(&fcu, &unit).expect_err("must reject missing HAS_NON_DIRECT_EFFECT");
        assert!(
            errs.iter()
                .any(|e| e.to_string().contains("HAS_NON_DIRECT_EFFECT")),
            "unexpected errors: {errs:?}"
        );
    }

    #[test]
    fn direct_passing_and_closure_reject_effect_resume() {
        let fcu = Fcu::new(1);
        let op_dp = reg_decl(&fcu, "dp_eff", DeclKind::EffectOp);
        let op_cap = reg_decl(&fcu, "cap_eff", DeclKind::EffectOp);
        let fn_dp = reg_decl(&fcu, "bad_dp_resume", DeclKind::Function);
        let fn_cl = reg_decl(&fcu, "bad_closure_resume", DeclKind::Function);
        let comp_dp = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Computation {
                effects: &[EffectOpRef {
                    decl: op_dp,
                    args: &[],
                }],
                result: TermId::U32,
            },
        );
        let comp_cap = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Computation {
                effects: &[EffectOpRef {
                    decl: op_cap,
                    args: &[],
                }],
                result: TermId::U32,
            },
        );

        // (a) EffectResume inside DirectPassing handler arm must be rejected.
        let mut b1 = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_dp,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 60),
        );
        let eff_dp = EffectOp {
            declaration: op_dp,
            arguments: ExtraSlice::EMPTY,
        };
        let req1 = b1.emit_effect_request(
            eff_dp,
            EffectAbi::DirectPassing,
            0,
            TypeRef::from_closed(TermId::U32),
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(10, 15),
        );
        let c1 =
            b1.emit_effect_computation(&[eff_dp], req1, TypeRef::from_closed(comp_dp), sp(10, 16));
        let pw1 = b1.pat_wild(sp(20, 21));
        let v1 = b1.emit_lit_u64(1, TypeRef::from_closed(TermId::U32), sp(22, 23));
        let r1 = b1.emit_effect_resume(v1, TypeRef::from_closed(TermId::U32), sp(22, 28));
        let h1 = b1.emit_effect_handle(
            c1,
            &[EffectHandlerInput {
                operation: eff_dp,
                abi: EffectAbi::DirectPassing,
                is_inline: false,
                signature: TypeRef::from_closed(TermId::U32),
                fallback: None,
                arms: &[MatchArmRef {
                    pattern: pw1,
                    guard: ExprId::NONE,
                    body: r1,
                }],
            }],
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(0, 50),
        );
        let body1 = b1.finish(h1);
        let sum1 = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let err1 = lower_mono_unit(&mut pt, MonoKey::monomorphic(fn_dp), body1.as_ref(), &sum1)
            .expect_err("DirectPassing arm containing EffectResume must fail verify_iir_unit");
        let msg1 = &fcu.diags.get(err1).expect("diag").message;
        assert!(msg1.contains("DirectPassing"), "unexpected error: {msg1}");

        // (b) EffectResume inside a Closure nested in a Capturing handler arm must be rejected.
        let mut b2 = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_cl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 80),
        );
        let eff_cap = EffectOp {
            declaration: op_cap,
            arguments: ExtraSlice::EMPTY,
        };
        let req2 = b2.emit_effect_request(
            eff_cap,
            EffectAbi::Capturing,
            0,
            TypeRef::from_closed(TermId::U32),
            &[],
            TypeRef::from_closed(TermId::U32),
            sp(10, 15),
        );
        let c2 = b2.emit_effect_computation(
            &[eff_cap],
            req2,
            TypeRef::from_closed(comp_cap),
            sp(10, 16),
        );
        let pw2 = b2.pat_wild(sp(20, 21));
        let cl_param = b2.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::U32),
            OptSymId::NONE,
            LocalFlags::PARAM,
            1,
        ));
        let v2 = b2.emit_local(cl_param, TypeRef::from_closed(TermId::U32), sp(30, 31));
        let r2 = b2.emit_effect_resume(v2, TypeRef::from_closed(TermId::U32), sp(30, 36));
        let fn_sig = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Function {
                params: &[semantic_pool::ParamSpec {
                    ty: TermId::U32,
                    sort: fcu::Sort::Runtime,
                }],
                result: TermId::U32,
            },
        );
        let cl_ty = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Closure {
                environment: &[],
                signature: fn_sig,
            },
        );
        let cl_expr = b2.emit_closure(
            &[cl_param],
            &[],
            r2,
            TypeRef::from_closed(cl_ty),
            sp(25, 40),
        );
        let h2 = b2.emit_effect_handle(
            c2,
            &[EffectHandlerInput {
                operation: eff_cap,
                abi: EffectAbi::Capturing,
                is_inline: false,
                signature: TypeRef::from_closed(TermId::U32),
                fallback: None,
                arms: &[MatchArmRef {
                    pattern: pw2,
                    guard: ExprId::NONE,
                    body: cl_expr,
                }],
            }],
            &[],
            TypeRef::from_closed(cl_ty),
            sp(0, 70),
        );
        let body2 = b2.finish(h2);
        let sum2 = summary_with_flags(
            &fcu,
            VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED | VerifyFlags::HAS_NON_DIRECT_EFFECT),
        );
        let err2 = lower_mono_unit(&mut pt, MonoKey::monomorphic(fn_cl), body2.as_ref(), &sum2)
            .expect_err("EffectResume inside Closure in Capturing arm must fail verify_iir_unit");
        let msg2 = &fcu.diags.get(err2).expect("diag").message;
        assert!(msg2.contains("EffectResume"), "unexpected error: {msg2}");
    }

    #[test]
    fn verify_rejects_bad_statics_drop_glues_vtables_and_preserves_spans() {
        use crate::mono::{DropGlueRoot, DynVtableKey, RuntimeEnvShapeId};
        use body_ir::{AnalUnitId, BodyIrBuilder, FunctionPhase, SourceRange};
        use fcu::{ExtraSlice, StaticData, ThreadId};
        use semantic_pool::{Sort, TermKey};

        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let fn_decl = reg_decl(&fcu, "table_check_fn", DeclKind::Function);
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(10, 40),
        );
        let lit = b.emit_lit_u64(7, TypeRef::from_closed(TermId::U32), sp(15, 20));
        let body = b.finish(lit);
        let sum = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(tid);
        let base_unit =
            lower_mono_unit(&mut pt, MonoKey::monomorphic(fn_decl), body.as_ref(), &sum)
                .expect("baseline unit must verify");

        // 1. Unregistered static decl in `u.statics` is rejected.
        let mut bad_static = base_unit.clone();
        bad_static.statics.push(DeclId(9999));
        let errs = verify_iir_unit(&fcu, &bad_static).expect_err("must reject unregistered static");
        assert!(
            errs.iter().any(|e| matches!(
                e,
                IirVerifyError::InvalidTableIndex {
                    table: "statics",
                    ..
                }
            )),
            "unexpected errors: {errs:?}"
        );

        // 2. Non-static DeclKind (Function) in `u.statics` is rejected.
        let mut bad_static_kind = base_unit.clone();
        bad_static_kind.statics.push(fn_decl);
        let errs = verify_iir_unit(&fcu, &bad_static_kind)
            .expect_err("must reject Function decl in statics");
        assert!(
            errs.iter().any(|e| matches!(
                e,
                IirVerifyError::InvalidTableIndex {
                    table: "statics",
                    ..
                }
            )),
            "unexpected errors: {errs:?}"
        );

        // 3. Static with unresolved Rigid type in `fcu.decls.statics` is rejected.
        let bad_st_decl = reg_decl(&fcu, "bad_rigid_static", DeclKind::Static);
        let rigid_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Rigid {
                decl: fn_decl,
                sort: Sort::Type,
            },
        );
        fcu.decls.statics.publish(
            bad_st_decl.0,
            StaticData {
                ty: rigid_ty,
                init: TermId::VAL_UNIT,
                is_mut: false,
                volatile: false,
            },
        );
        let mut bad_static_ty = base_unit.clone();
        bad_static_ty.statics.push(bad_st_decl);
        let errs = verify_iir_unit(&fcu, &bad_static_ty)
            .expect_err("must reject static with unresolved Rigid ty");
        assert!(
            errs.iter()
                .any(|e| matches!(e, IirVerifyError::UnresolvedRigid { location, .. } if location.starts_with("static[0].ty"))),
            "unexpected errors: {errs:?}"
        );

        // 4. `drop_glues` entry with unresolved Hole/Rigid is rejected.
        let hole_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 0,
                sort: Sort::Type,
            },
        );
        let mut bad_dg = base_unit.clone();
        bad_dg
            .drop_glues
            .push(DropGlueRoot::new(hole_ty, RuntimeEnvShapeId::EMPTY));
        let errs = verify_iir_unit(&fcu, &bad_dg).expect_err("must reject unresolved drop_glue ty");
        assert!(
            errs.iter()
                .any(|e| matches!(e, IirVerifyError::UnresolvedHole { location, .. } if location == "drop_glue[0].ty")),
            "unexpected errors: {errs:?}"
        );

        // 5. `vtables` entry with non-Trait interface or unresolved subject_ty is rejected.
        let struct_decl = reg_decl(&fcu, "NotATrait", DeclKind::Struct);
        let trait_decl = reg_decl(&fcu, "MyTrait", DeclKind::Trait);
        let mut bad_vt_iface = base_unit.clone();
        bad_vt_iface.vtables.push(DynVtableKey {
            interface: struct_decl,
            interface_args: ExtraSlice::EMPTY,
            subject_ty: TermId::U32,
            env_shape: RuntimeEnvShapeId::EMPTY,
            owns_payload: false,
        });
        let errs = verify_iir_unit(&fcu, &bad_vt_iface)
            .expect_err("must reject non-Trait interface in vtable");
        assert!(
            errs.iter().any(|e| matches!(
                e,
                IirVerifyError::InvalidTableIndex {
                    table: "vtables.interface",
                    ..
                }
            )),
            "unexpected errors: {errs:?}"
        );

        let mut bad_vt_subj = base_unit.clone();
        bad_vt_subj.vtables.push(DynVtableKey {
            interface: trait_decl,
            interface_args: ExtraSlice::EMPTY,
            subject_ty: rigid_ty,
            env_shape: RuntimeEnvShapeId::EMPTY,
            owns_payload: false,
        });
        let errs = verify_iir_unit(&fcu, &bad_vt_subj)
            .expect_err("must reject unresolved Rigid subject_ty in vtable");
        assert!(
            errs.iter()
                .any(|e| matches!(e, IirVerifyError::UnresolvedRigid { location, .. } if location == "vtable[0].subject_ty")),
            "unexpected errors: {errs:?}"
        );

        // 6. Instruction-anchored error preserves non-dummy SourceSpan in `verify_iir_unit_and_emit`.
        let mut bad_span_unit = base_unit.clone();
        bad_span_unit.push_inst(
            crate::unit::IirOp::Local,
            999u64,
            TypeRef::from_closed(TermId::U32),
            SourceRange::new(123, 145),
        );
        let diag_id =
            verify_iir_unit_and_emit(&fcu, &bad_span_unit).expect_err("must reject invalid local");
        let diag = fcu.diags.get(diag_id).expect("emitted diag");
        assert_eq!(diag.span, SourceSpan::new(123, 145));
    }

    #[test]
    fn foreign_c_abi_validates_nested_generic_bound_and_i128() {
        use fcu::{DeclFlags, ExtraSlice, NominalHeaderData, ThreadId};
        use semantic_pool::{PackedMode, Sort, TermKey};

        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;

        // Inner<T> { x: T, y: i128 } (C ABI struct)
        let inner_decl = fcu.decls.alloc_static_decl(fcu::DeclMeta {
            name: fcu.pool.intern_sym(tid, "InnerC"),
            kind: DeclKind::Struct,
            pkg: fcu::PackageId(0),
            module: fcu::ModuleId(0),
            file: FileId(0),
            boundary: fcu::ContractBoundary::Public,
            hir_item: 0,
            flags: DeclFlags::C_ABI | DeclFlags::IS_PUBLIC,
            parent: fcu::OptDeclId::NONE,
            stable_hash: fcu::StableDefHash128::from_u128(0xC001_0001),
        });
        let bound0 = fcu.pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            },
        );
        let f_x = fcu.pool.intern_sym(tid, "x");
        let f_y = fcu.pool.intern_sym(tid, "y");
        let inner_fields = fcu
            .pool
            .alloc_extra(tid, &[f_x.0, bound0.0, f_y.0, TermId::I128.0]);
        fcu.decls.nominals.publish(
            inner_decl.0,
            NominalHeaderData {
                kind: DeclKind::Struct,
                packed_mode: PackedMode::None as u8,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: inner_fields,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );

        // Outer<T> { nested: InnerC<T>, tag: u32 } (C ABI struct with nested generic field!)
        let outer_decl = fcu.decls.alloc_static_decl(fcu::DeclMeta {
            name: fcu.pool.intern_sym(tid, "OuterC"),
            kind: DeclKind::Struct,
            pkg: fcu::PackageId(0),
            module: fcu::ModuleId(0),
            file: FileId(0),
            boundary: fcu::ContractBoundary::Public,
            hir_item: 0,
            flags: DeclFlags::C_ABI | DeclFlags::IS_PUBLIC,
            parent: fcu::OptDeclId::NONE,
            stable_hash: fcu::StableDefHash128::from_u128(0xC001_0002),
        });
        let inner_of_b0 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: inner_decl,
                args: &[bound0],
            },
        );
        let f_nested = fcu.pool.intern_sym(tid, "nested");
        let f_tag = fcu.pool.intern_sym(tid, "tag");
        let outer_fields = fcu
            .pool
            .alloc_extra(tid, &[f_nested.0, inner_of_b0.0, f_tag.0, TermId::U32.0]);
        fcu.decls.nominals.publish(
            outer_decl.0,
            NominalHeaderData {
                kind: DeclKind::Struct,
                packed_mode: PackedMode::None as u8,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: outer_fields,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );

        let fn_decl = reg_decl(&fcu, "c_nested_fn", DeclKind::Function);
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 20),
        );
        let unit_e = b.emit_unit(TypeRef::from_closed(TermId::VOID), sp(0, 2));
        let body = b.finish(unit_e);
        let sum = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(tid);
        let mut unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(fn_decl), body.as_ref(), &sum)
            .expect("base unit");
        unit.link_attrs.abi = crate::unit::CallConv::C;

        // Valid instantiation: OuterC<f64> (nested Bound(0) -> f64, plus i128 field).
        let outer_f64 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: outer_decl,
                args: &[TermId::F64],
            },
        );
        unit.locals.push(crate::unit::IirLocalMeta {
            ty: TypeRef::from_closed(outer_f64),
            name: OptSymId::NONE,
            flags: LocalFlags::PARAM,
            scope_depth: 0,
        });
        unit.params.push(crate::unit::IirParam {
            local: LocalIdx(0),
            name: OptSymId::NONE,
            ty: TypeRef::from_closed(outer_f64),
            ptr_attrs: crate::unit::PointerParamAttrs::empty(),
            disposition: crate::unit::AffineParamDisposition::Copy,
        });
        verify_iir_unit(&fcu, &unit).expect("OuterC<f64> with nested Bound and i128 must verify");

        // Invalid instantiation: OuterC<str> (str is NOT a C ABI scalar!).
        let outer_str = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: outer_decl,
                args: &[TermId::STR],
            },
        );
        unit.locals[0].ty = TypeRef::from_closed(outer_str);
        unit.params[0].ty = TypeRef::from_closed(outer_str);
        let errs =
            verify_iir_unit(&fcu, &unit).expect_err("OuterC<str> must fail C ABI verification");
        assert!(
            errs.iter().any(|e| matches!(
                e,
                IirVerifyError::ErrorEffectAbiContamination { location, .. } if location == "param[0]"
            )),
            "unexpected errors: {errs:?}"
        );
    }

    #[test]
    fn issue_0307_aapcs64_union_hfa_signatures() {
        use crate::c_abi::{CAbiClass, classify_c_abi_signature};
        use crate::llvm_emit::PhysicalLlvmType as Phys;
        use crate::unit::CallConv;
        use semantic_pool::Sort;

        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let aggregate = |name: &str, kind, fields: &[TermId], args: &[TermId]| {
            let decl = reg_decl(&fcu, name, kind);
            let words: Vec<_> = fields
                .iter()
                .enumerate()
                .flat_map(|(i, t)| [fcu.pool.intern_sym(tid, &format!("f{i}")).0, t.0])
                .collect();
            fcu.decls.nominals.publish(
                decl.0,
                fcu::NominalHeaderData {
                    kind,
                    packed_mode: 0,
                    is_sized: true,
                    is_comptime_only: false,
                    align_override: 0,
                    type_params: ExtraSlice::EMPTY,
                    fields: fcu.pool.alloc_extra(tid, &words),
                    variants: ExtraSlice::EMPTY,
                    nf_result_ty: fcu::OptTermId::NONE,
                },
            );
            fcu.pool.intern_term(tid, &TermKey::Nominal { decl, args })
        };
        let signature =
            |ty| classify_c_abi_signature(&fcu, "aarch64-linux-gnu", CallConv::C, &[ty], ty);
        let expect = |ty, elem, len, width| {
            let class = CAbiClass::Coerced {
                parts: smallvec::smallvec![Phys::Array {
                    elem: Box::new(elem),
                    len
                }],
                part_offsets: smallvec::smallvec![0],
                size: len * width,
                align: width,
            };
            assert_eq!(signature(ty), (class.clone(), vec![class]));
        };
        let f = TermId::F32;
        let d = TermId::F64;
        let u = aggregate("Aliases", DeclKind::Union, &[f; 6], &[]);
        expect(u, Phys::Float32, 1, 4);
        let wrapper = aggregate("Wrapper", DeclKind::Struct, &[u], &[]);
        expect(wrapper, Phys::Float32, 1, 4);
        let pair = aggregate("Pair", DeclKind::Struct, &[u, f], &[]);
        expect(pair, Phys::Float32, 2, 4);
        let nested = aggregate("Nested", DeclKind::Union, &[u, pair], &[]);
        expect(nested, Phys::Float32, 2, 4);
        let bound = fcu.pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            },
        );
        let generic = aggregate("Four", DeclKind::Struct, &[bound; 4], &[bound]);
        let wide = aggregate("Wide", DeclKind::Union, &[generic, bound], &[d]);
        expect(wide, Phys::Float64, 4, 8);
        for (name, other) in [("MixedFloat", d), ("MixedInteger", TermId::U64)] {
            let mixed = aggregate(name, DeclKind::Union, &[u, other], &[]);
            let (ret, params) = signature(mixed);
            assert_eq!(params, vec![ret.clone()]);
            assert!(
                matches!(ret,CAbiClass::Coerced{parts,..} if parts.as_slice()==[Phys::Int(64)])
            );
        }
        let five = aggregate("Five", DeclKind::Struct, &[d; 5], &[]);
        let oversized = aggregate("TooLarge", DeclKind::Union, &[five, d], &[]);
        assert!(matches!(
            signature(oversized).0,
            CAbiClass::Indirect { size: 40, .. }
        ));
    }

    #[test]
    fn union_init_verify_display_and_c_abi_classification() {
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;

        let union_decl = reg_decl(&fcu, "FloatBits", DeclKind::Union);
        let f_u = fcu.pool.intern_sym(tid, "u");
        let f_f = fcu.pool.intern_sym(tid, "f");
        let fields_slice = fcu
            .pool
            .alloc_extra(tid, &[f_u.0, TermId::U32.0, f_f.0, TermId::F32.0]);
        fcu.decls.nominals.publish(
            union_decl.0,
            fcu::NominalHeaderData {
                kind: DeclKind::Union,
                packed_mode: 0,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: fields_slice,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );
        let union_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: union_decl,
                args: &[],
            },
        );

        // Verify C ABI classification: `union { u: u32, f: f32 }` merges INTEGER + SSE -> Int(32) on SysV AMD64 & Win64.
        assert_eq!(
            crate::c_abi::classify_c_abi_type(&fcu, union_ty, crate::c_abi::CAbiTarget::SysVAmd64),
            crate::c_abi::CAbiClass::Coerced {
                parts: smallvec::smallvec![crate::llvm_emit::PhysicalLlvmType::Int(32)],
                part_offsets: smallvec::smallvec![0],
                size: 4,
                align: 4,
            }
        );
        assert_eq!(
            crate::c_abi::classify_c_abi_type(&fcu, union_ty, crate::c_abi::CAbiTarget::Win64),
            crate::c_abi::CAbiClass::Coerced {
                parts: smallvec::smallvec![crate::llvm_emit::PhysicalLlvmType::Int(32)],
                part_offsets: smallvec::smallvec![0],
                size: 4,
                align: 4,
            }
        );

        // Lower `Variant` on `DeclKind::Union` -> `IirOp::UnionInit`, verify & check S-expr display.
        let fn_decl = reg_decl(&fcu, "make_bits", DeclKind::Function);
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 20),
        );
        let lit = b.emit_lit_u64(0x3f80_0000, TypeRef::from_closed(TermId::U32), sp(0, 10));
        let uinit = b.emit_variant(
            union_decl,
            0,
            &[lit],
            TypeRef::from_closed(union_ty),
            sp(0, 20),
        );
        let body = b.finish(uinit);
        let sum = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(tid);
        let mut unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(fn_decl), body.as_ref(), &sum)
            .expect("union lower");
        unit.link_attrs.abi = crate::unit::CallConv::C;
        verify_iir_unit(&fcu, &unit).expect("C ABI union function must verify");

        let sexpr = format!("{}", crate::display::IirUnitDisplay(&fcu, &unit));
        assert!(
            sexpr.contains("(union-init "),
            "expected `(union-init ...)` in IIR display:\n{sexpr}"
        );
    }

    #[test]
    fn verify_accepts_sparse_runtime_hole_ids_in_drop_glue_and_rejects_unbound() {
        let fcu = Fcu::new(1);
        let tid = ThreadId(0);
        let fn_decl = reg_decl(&fcu, "sparse_env_fn", DeclKind::Function);
        let box_decl = reg_decl(&fcu, "SparseBox", DeclKind::Struct);

        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 10),
        );
        let unit_lit = b.emit_unit(TypeRef::from_closed(TermId::VOID), sp(0, 10));
        let body = b.finish(unit_lit);
        let sum = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(tid);
        let base_unit =
            lower_mono_unit(&mut pt, MonoKey::monomorphic(fn_decl), body.as_ref(), &sum)
                .expect("lower base unit");

        let hole1 = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 1,
                sort: Sort::Runtime,
            },
        );
        let hole2 = fcu.pool.intern_term(
            tid,
            &TermKey::Hole {
                index: 2,
                sort: Sort::Runtime,
            },
        );
        let ty_hole1 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: box_decl,
                args: &[hole1],
            },
        );
        let ty_hole2 = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: box_decl,
                args: &[hole2],
            },
        );

        let ptr_u8 = fcu.pool.intern_term(tid, &TermKey::Pointer(TermId::U8));
        let sparse_shape = crate::mono::intern_runtime_env_shape(crate::mono::RuntimeEnvShape {
            slots: smallvec::smallvec![crate::mono::RuntimeEnvSlotSpec::custom_allocator_ptr(
                1, 42, ptr_u8,
            )],
            eliminates_alloc_err: false,
            alloc_err_ty: None,
        });

        let mut ok_unit = base_unit.clone();
        ok_unit
            .drop_glues
            .push(crate::mono::DropGlueRoot::new(ty_hole1, sparse_shape));
        verify_iir_unit(&fcu, &ok_unit)
            .expect("drop_glue with sparse hole_id=1 must accept Hole(1, Runtime)");

        let mut bad_unit = base_unit;
        bad_unit
            .drop_glues
            .push(crate::mono::DropGlueRoot::new(ty_hole2, sparse_shape));
        let errs = verify_iir_unit(&fcu, &bad_unit)
            .expect_err("drop_glue with sparse hole_id=1 must reject Hole(2, Runtime)");
        assert!(
            errs.iter().any(|e| matches!(
                e,
                IirVerifyError::UnresolvedHole {
                    location,
                    index: 2,
                    sort: Sort::Runtime,
                } if location == "drop_glue[0].ty"
            )),
            "unexpected errors: {errs:?}"
        );
    }

    #[test]
    fn issue_0278_walk_scopes_catches_unhandled_effect_in_pat_then_and_guard() {
        use crate::unit::IirOp;

        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let eff_decl = reg_decl(&fcu, "ping", DeclKind::EffectOp);
        let fn_decl = reg_decl(&fcu, "pure_fn", DeclKind::Function);
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 10),
        );
        let unit_lit = b.emit_unit(TypeRef::from_closed(TermId::VOID), sp(0, 10));
        let body_ir = b.finish(unit_lit);
        let sum = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(tid);
        let base_unit = lower_mono_unit(
            &mut pt,
            MonoKey::monomorphic(fn_decl),
            body_ir.as_ref(),
            &sum,
        )
        .expect("lower base unit");

        // 1. Match arm with PatView::Then containing an unhandled EffectRequest.
        let mut unit = base_unit.clone();
        let scrut = unit.push_inst(
            IirOp::LitI64,
            1,
            TypeRef::from_closed(TermId::I32),
            sp(0, 1),
        );
        let req_extra = unit.extra.len() as u32;
        unit.extra.extend_from_slice(&[eff_decl.0, 0, 0, 0, 0, 0]);
        let eff_req = unit.push_inst(
            IirOp::EffectRequest,
            req_extra as u64,
            TypeRef::from_closed(TermId::I32),
            sp(0, 1),
        );
        let arm_body = unit.push_inst(
            IirOp::LitI64,
            42,
            TypeRef::from_closed(TermId::I32),
            sp(0, 1),
        );
        let wild = unit.patterns.push_wild();
        let then_pat = unit.patterns.push_then(wild, body_ir::ExprId(0), wild);
        unit.pat_exprs.push((then_pat, eff_req));

        let match_extra = unit.extra.len() as u32;
        unit.extra.extend_from_slice(&[
            body_ir::MatchPlanIdx::NONE.0,
            1,
            then_pat.0,
            IirId::NONE.0,
            arm_body.0,
        ]);
        let match_id = unit.push_inst(
            IirOp::Match,
            (scrut.0 as u64) | ((match_extra as u64) << 32),
            TypeRef::from_closed(TermId::I32),
            sp(0, 1),
        );
        unit.root = match_id;

        let res = verify_iir_unit(&fcu, &unit);
        assert!(
            matches!(
                res,
                Err(ref errs)
                    if errs.iter().any(|e| matches!(e, IirVerifyError::UnverifiedEffectObligation { .. }))
            ),
            "verify_iir_unit must reject unhandled EffectRequest inside PatView::Then: {res:?}"
        );

        // 2. LetPattern containing a nested PatView::Guard with an unhandled EffectRequest.
        let mut unit2 = base_unit;
        let scrut2 = unit2.push_inst(
            IirOp::LitI64,
            1,
            TypeRef::from_closed(TermId::I32),
            sp(0, 1),
        );
        let req2_extra = unit2.extra.len() as u32;
        unit2.extra.extend_from_slice(&[eff_decl.0, 0, 0, 0, 0, 0]);
        let eff_req2 = unit2.push_inst(
            IirOp::EffectRequest,
            req2_extra as u64,
            TypeRef::from_closed(TermId::BOOL),
            sp(0, 1),
        );
        let wild2 = unit2.patterns.push_wild();
        let guard_pat = unit2.patterns.push_guard(wild2, body_ir::ExprId(0));
        unit2.pat_exprs.push((guard_pat, eff_req2));
        let lp_extra = unit2.extra.len() as u32;
        unit2
            .extra
            .extend_from_slice(&[scrut2.0, IirId::NONE.0, IirId::NONE.0, 0]);
        let lp_id = unit2.push_inst(
            IirOp::LetPattern,
            (guard_pat.0 as u64) | ((lp_extra as u64) << 32),
            TypeRef::from_closed(TermId::VOID),
            sp(0, 1),
        );
        unit2.root = lp_id;
        let res2 = verify_iir_unit(&fcu, &unit2);
        assert!(
            matches!(
                res2,
                Err(ref errs)
                    if errs.iter().any(|e| matches!(e, IirVerifyError::UnverifiedEffectObligation { .. }))
            ),
            "verify_iir_unit must reject unhandled EffectRequest inside LetPattern PatView::Guard: {res2:?}"
        );
    }

    #[test]
    fn issue_0185_lower_cmp_hoists_only_rvalue_temps() {
        use crate::unit::IirOp;
        use fcu::{ExtraSlice, NominalHeaderData};
        use semantic_pool::PackedMode;

        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let cont_ty = fcu
            .pool
            .intern_term(tid, &TermKey::Primitive(Primitive::Continuation));
        let opt_cont_ty = fcu.pool.intern_term(tid, &TermKey::Optional(cont_ty));
        let ptr_opt_ty = fcu.pool.intern_term(tid, &TermKey::Pointer(opt_cont_ty));
        let holder_decl = reg_decl(&fcu, "Holder", DeclKind::Struct);
        let field_sym = fcu.pool.intern_sym(tid, "opt");
        let fields_slice = fcu.pool.alloc_extra(tid, &[field_sym.0, opt_cont_ty.0]);
        fcu.decls.nominals.publish(
            holder_decl.0,
            NominalHeaderData {
                kind: DeclKind::Struct,
                packed_mode: PackedMode::None as u8,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: fields_slice,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );
        let holder_ty = fcu.pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: holder_decl,
                args: &[],
            },
        );

        let fn_decl = reg_decl(&fcu, "cmp_test", DeclKind::Function);
        let sum = summary_with_flags(&fcu, VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED));
        let mut pt = fcu.per_thread(tid);

        // 1. Borrowed field projection `h.opt == null` must NOT hoist or emit CleanupScope.
        {
            let mut b = BodyIrBuilder::new(
                AnalUnitId::ZERO,
                fn_decl,
                FunctionPhase::Runtime,
                BodySafety::Safe,
                BodyBoundary::Public,
                sp(0, 10),
            );
            let h_loc = b.push_local(LocalMeta::new(
                TypeRef::from_closed(holder_ty),
                OptSymId::NONE,
                LocalFlags::PARAM,
                0,
            ));
            let h_e = b.emit_local(h_loc, TypeRef::from_closed(holder_ty), sp(0, 1));
            let f_e = b.emit_field(
                h_e,
                OptDeclId::some(holder_decl),
                0,
                TypeRef::from_closed(opt_cont_ty),
                sp(0, 2),
            );
            let null_e = b.emit_optional_absent(TypeRef::from_closed(opt_cont_ty), sp(3, 7));
            let eq_e = b.emit_binary(
                body_ir::RawOp::SCALAR_EQ,
                f_e,
                null_e,
                TypeRef::from_closed(TermId::BOOL),
                sp(0, 7),
            );
            let body_ir = b.finish(eq_e);
            let unit = lower_mono_unit(
                &mut pt,
                MonoKey::monomorphic(fn_decl),
                body_ir.as_ref(),
                &sum,
            )
            .expect("lower borrowed field cmp");
            let cleanup_count = unit
                .ops
                .iter()
                .filter(|op| **op == IirOp::CleanupScope.raw())
                .count();
            assert_eq!(
                cleanup_count, 0,
                "borrowed field comparison h.opt == null must not emit synthetic CleanupScope"
            );
        }

        // 2. Borrowed pointer read `p.* == null` must NOT hoist or emit CleanupScope.
        {
            let mut b = BodyIrBuilder::new(
                AnalUnitId::ZERO,
                fn_decl,
                FunctionPhase::Runtime,
                BodySafety::Unsafe,
                BodyBoundary::Public,
                sp(0, 10),
            );
            let p_loc = b.push_local(LocalMeta::new(
                TypeRef::from_closed(ptr_opt_ty),
                OptSymId::NONE,
                LocalFlags::PARAM,
                0,
            ));
            let p_e = b.emit_local(p_loc, TypeRef::from_closed(ptr_opt_ty), sp(0, 1));
            let read_e = b.emit_read_ptr(p_e, TypeRef::from_closed(opt_cont_ty), sp(0, 3));
            let null_e = b.emit_optional_absent(TypeRef::from_closed(opt_cont_ty), sp(4, 8));
            let eq_e = b.emit_binary(
                body_ir::RawOp::SCALAR_EQ,
                read_e,
                null_e,
                TypeRef::from_closed(TermId::BOOL),
                sp(0, 8),
            );
            let body_ir = b.finish(eq_e);
            let unit = lower_mono_unit(
                &mut pt,
                MonoKey::monomorphic(fn_decl),
                body_ir.as_ref(),
                &sum,
            )
            .expect("lower ptr read cmp");
            let cleanup_count = unit
                .ops
                .iter()
                .filter(|op| **op == IirOp::CleanupScope.raw())
                .count();
            assert_eq!(
                cleanup_count, 0,
                "borrowed pointer read comparison p.* == null must not emit synthetic CleanupScope"
            );
        }

        // 3. Owned rvalue temporary `OptionalPresent(c) == null` MUST emit 1 synthetic CleanupScope.
        {
            let mut b = BodyIrBuilder::new(
                AnalUnitId::ZERO,
                fn_decl,
                FunctionPhase::Runtime,
                BodySafety::Safe,
                BodyBoundary::Public,
                sp(0, 10),
            );
            let c_loc = b.push_local(LocalMeta::new(
                TypeRef::from_closed(cont_ty),
                OptSymId::NONE,
                LocalFlags::PARAM,
                0,
            ));
            let c_e = b.emit_local(c_loc, TypeRef::from_closed(cont_ty), sp(0, 1));
            let opt_e = b.emit_optional_present(c_e, TypeRef::from_closed(opt_cont_ty), sp(0, 2));
            let null_e = b.emit_optional_absent(TypeRef::from_closed(opt_cont_ty), sp(3, 7));
            let eq_e = b.emit_binary(
                body_ir::RawOp::SCALAR_EQ,
                opt_e,
                null_e,
                TypeRef::from_closed(TermId::BOOL),
                sp(0, 7),
            );
            let body_ir = b.finish(eq_e);
            let unit = lower_mono_unit(
                &mut pt,
                MonoKey::monomorphic(fn_decl),
                body_ir.as_ref(),
                &sum,
            )
            .expect("lower rvalue temp cmp");
            let cleanup_count = unit
                .ops
                .iter()
                .filter(|op| **op == IirOp::CleanupScope.raw())
                .count();
            assert_eq!(
                cleanup_count, 1,
                "owned rvalue temporary comparison must emit 1 synthetic CleanupScope"
            );
        }
    }
}
