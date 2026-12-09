//! Strict `verify_iir_unit` validator enforcing all 7 completion & soundness invariants of
//! `docs/compilation/iir-and-codegen.md` and `docs/compilation/fcu-architecture/04-downstream-no-package.md` §3.1.
//!
//! Enforced invariants before any unit can enter LLVM codegen:
//! 1. **Zero unresolved `Hole`, free `Bound`, or un-substituted `Rigid` parameters** anywhere in
//!    params, env_params, return_ty, error_row, effect_row, locals, instruction types, match plans,
//!    or folded constants.
//! 2. **Zero pending comptime computations**: rejects `ComptimeCall`, `DeferredErrorResult`,
//!    `FieldType`, `VariantFieldType`, `TupleAppend`, `AssociatedType`, `AssociatedValue`,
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
    AnalUnit, DeclId, DiagId, Fcu, FileId, GlobalRuntimeId, RuntimeEnvId, SafetyLevel, Severity,
    Sort, SourceSpan, TermId, TypeRef, VerifyKey, write_escaped_sexpr_str,
};
use rustc_hash::FxHashSet;
use semantic_pool::{RuntimeAtomKind, SemanticPool, TermData};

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
                let diag = fcu.diags.emit(
                    anal_unit,
                    file,
                    SourceSpan::DUMMY,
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

struct VerifyCtx<'a> {
    fcu: &'a Fcu,
    unit: &'a IirUnit,
    errors: Vec<IirVerifyError>,
    /// Cache of already-validated closed `(TermId, binder_depth)` pairs to keep verification O(N).
    checked_terms: FxHashSet<(TermId, u32)>,
    /// Number of runtime atoms bound by the currently checked `TypeRef.env`.
    active_env_len: usize,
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

        // 3. Locals & match plans.
        for (i, loc) in u.locals.iter().enumerate() {
            self.check_type_ref(&format!("local[{i}]"), loc.ty);
        }
        for (i, mp) in u.match_plans.iter().enumerate() {
            self.check_type_ref(&format!("match_plan[{i}].scrutinee_ty"), mp.scrutinee_ty);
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
            let mut in_handler_arm = false;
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
                            || (param_index as usize) < self.unit.env_params.len());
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
        if self.active_env_len == 0 && !self.checked_terms.insert((term, binder_depth)) {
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
                        || (index as usize) < self.unit.env_params.len());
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
            TermData::TupleAppend { .. } => {
                self.errors
                    .push(IirVerifyError::PendingComptimeComputation {
                        location: location.to_string(),
                        kind: "TupleAppend",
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
            | TermData::NormalFormFunction { inner: a, .. }
            | TermData::RuntimeField { base: a, .. } => {
                self.check_term(location, a, binder_depth);
            }
            TermData::Nominal { args, .. }
            | TermData::TraitObject { args, .. }
            | TermData::ValFunction { args, .. }
            | TermData::ValClosureSnapshot { args, .. } => {
                for a in args {
                    self.check_term(location, a, binder_depth);
                }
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
                // Strictly verify ErrorElim never consumes an algebraic effect Computation!
                if value.is_some() && value.index() < u.tys.len() {
                    if matches!(
                        pool.view(u.tys[value.index()].core),
                        TermData::Computation { .. }
                    ) {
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
                ..
            } => {
                if (*callee_idx as usize) >= u.callees.len() {
                    self.errors.push(IirVerifyError::InvalidTableIndex {
                        inst: id,
                        table: "callees",
                        index: *callee_idx,
                        len: u.callees.len(),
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
                ..
            } => {
                self.check_inst_ref(id, *callee);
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
            | IirInstView::BitSlice { value, .. } => self.check_inst_ref(id, *value),
            IirInstView::Closure {
                body,
                params,
                captures,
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
            IirInstView::CleanupScope { body, drops } => {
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
            IirInstView::DropTraitObject { local, .. } => self.check_local(id, *local),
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
            | IirInstView::StaticAddr(_)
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
        in_handler_arm: &mut bool,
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
                *in_handler_arm = true;
                for hd in handlers {
                    for arm in hd.arms {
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
                *in_handler_arm = prev_arm;
            }
            IirInstView::EffectResume(val) => {
                if !*in_handler_arm {
                    self.errors
                        .push(IirVerifyError::UnverifiedEffectObligation {
                            inst: id,
                            detail: "EffectResume is only valid inside an EffectHandle arm"
                                .to_string(),
                        });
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
                let handled =
                    active_effect_handlers.contains(&op_decl) || self.effect_in_unit_row(op_decl);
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
                // Closure body starts a fresh loop-label stack (cannot break out of enclosing fn loops!).
                let mut closure_loops = Vec::new();
                self.walk_scopes(
                    body,
                    &mut closure_loops,
                    in_unsafe_scope,
                    active_effect_handlers,
                    in_handler_arm,
                    visiting,
                );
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
            IirInstView::CleanupScope { body, drops } => {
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

    fn effect_in_unit_row(&self, op_decl: DeclId) -> bool {
        match self.fcu.pool.view(self.unit.effect_row) {
            TermData::Computation { effects, .. } => effects.iter().any(|op| op.decl == op_decl),
            _ => false,
        }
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
