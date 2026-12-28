//! Deterministic Lisp-style S-expression formatter for [`crate::BodyIr`] and [`crate::BodyIrRef`].
//!
//! Strictly adheres to `AGENTS.md` §5 and `03-body-ir-and-comptime.md` §二.6:
//! - Balanced S-expressions with escaped strings/symbols (`write_quoted_str`).
//! - Resolves `TermId` / `TypeRef` / `SymId` via `&SemanticPool` without printing thread IDs,
//!   lanes, hashes, or memory addresses (`threads=1` and `threads=N` produce byte-identical output).
//! - Supports optional [`DeclNameResolver`] so `fcu` can render canonical `<pkg>.<path>` names.

use crate::contracts::CompactOutcomesRef;
use crate::handles::{DeclId, ExprId, LocalIdx, PatId, SemanticPool, SymId};
use crate::ir::{BodyIr, BodyIrRef};
use crate::match_plan::{
    CompactDagNodeView, CompactMatchPlanRef, CompactPlaceStep, CompactSwitchView,
    CompactVariantTag, decode_bindings,
};
use crate::ops::{
    BitSelection, ContextualLiteral, EffectOp, ExprView, FieldOwner, NfArgView, NfPlanView,
    TypeComponent,
};
use crate::patterns::{PatInlineLit, PatView};
use semantic_pool::display::{TermDisplay, TypeRefDisplay, write_quoted_str};
use std::fmt;

/// Optional declaration-name resolver allowing `fcu` to render canonical `<pkg>.<path>` names
/// while keeping `body_ir` independent of `fcu`.
pub trait DeclNameResolver {
    fn fmt_decl(&self, decl: DeclId, f: &mut fmt::Formatter<'_>) -> fmt::Result;
}

/// Default resolver rendering declarations deterministically as `(decl N)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NumericDeclResolver;

impl DeclNameResolver for NumericDeclResolver {
    fn fmt_decl(&self, decl: DeclId, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(decl {})", decl.0)
    }
}

/// Deterministic Lisp-style S-expression formatter for a [`BodyIr`] / [`BodyIrRef`].
pub struct BodyIrDisplay<'a> {
    pub body: BodyIrRef<'a>,
    pub pool: &'a SemanticPool,
    pub decls: &'a dyn DeclNameResolver,
}

static DEFAULT_DECLS: NumericDeclResolver = NumericDeclResolver;

impl<'a> BodyIrDisplay<'a> {
    #[inline]
    pub fn new(body: &'a BodyIr, pool: &'a SemanticPool) -> Self {
        Self {
            body: body.as_ref(),
            pool,
            decls: &DEFAULT_DECLS,
        }
    }

    #[inline]
    pub fn from_ref(body: BodyIrRef<'a>, pool: &'a SemanticPool) -> Self {
        Self {
            body,
            pool,
            decls: &DEFAULT_DECLS,
        }
    }

    #[inline]
    pub fn with_decl_resolver(
        body: BodyIrRef<'a>,
        pool: &'a SemanticPool,
        decls: &'a dyn DeclNameResolver,
    ) -> Self {
        Self { body, pool, decls }
    }

    /// Format a single expression subtree within this `BodyIr`.
    #[inline]
    pub fn expr(&self, id: ExprId) -> ExprDisplay<'a> {
        ExprDisplay {
            body: self.body,
            pool: self.pool,
            decls: self.decls,
            expr: id,
        }
    }

    /// Format a single pattern subtree within this `BodyIr`.
    #[inline]
    pub fn pat(&self, id: PatId) -> PatDisplay<'a> {
        PatDisplay {
            body: self.body,
            pool: self.pool,
            decls: self.decls,
            pat: id,
        }
    }
}

/// Standalone S-expression formatter for one expression inside a [`BodyIrRef`].
pub struct ExprDisplay<'a> {
    pub body: BodyIrRef<'a>,
    pub pool: &'a SemanticPool,
    pub decls: &'a dyn DeclNameResolver,
    pub expr: ExprId,
}

/// Standalone S-expression formatter for one pattern inside a [`BodyIrRef`].
pub struct PatDisplay<'a> {
    pub body: BodyIrRef<'a>,
    pub pool: &'a SemanticPool,
    pub decls: &'a dyn DeclNameResolver,
    pub pat: PatId,
}

impl fmt::Display for ExprDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_expr(self.body, self.pool, self.decls, self.expr, f)
    }
}

impl fmt::Display for PatDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_pat(self.body, self.pool, self.decls, self.pat, f)
    }
}

impl fmt::Display for BodyIrDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = self.body;
        let h = b.header;
        f.write_str("(body-ir (decl ")?;
        self.decls.fmt_decl(h.decl, f)?;
        write!(
            f,
            ") (phase {}) (safety {}) (boundary {})",
            h.phase().map_or("unknown", |p| p.as_str()),
            h.safety().map_or("unknown", |s| s.as_str()),
            h.boundary().map_or("unknown", |x| x.as_str()),
        )?;

        if !b.locals.is_empty() {
            f.write_str(" (locals")?;
            for (idx, meta) in b.locals.iter().enumerate() {
                write!(f, " (local %{idx} ")?;
                match meta.name.get() {
                    Some(sym) => write_quoted_str(f, self.pool.sym_str(sym))?,
                    None => f.write_str("_")?,
                }
                write!(f, " {})", TypeRefDisplay(self.pool, meta.ty))?;
            }
            f.write_str(")")?;
        }

        if !b.env_params.is_empty() {
            f.write_str(" (env-params")?;
            for ep in b.env_params {
                f.write_str(" (env-param ")?;
                self.decls.fmt_decl(ep.decl, f)?;
                write!(
                    f,
                    " (hole {}) {} {})",
                    ep.hole_id,
                    ep.local,
                    TypeRefDisplay(self.pool, ep.ty)
                )?;
            }
            f.write_str(")")?;
        }

        if !b.runtime_deliveries.is_empty() {
            f.write_str(" (runtime-deliveries")?;
            for rd in b.runtime_deliveries {
                write!(f, " (delivery (hole {}) ", rd.hole_id)?;
                fmt_expr(b, self.pool, self.decls, rd.expr, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")?;
        }

        if !b.contracts.is_empty() {
            fmt_contracts(b, self.pool, self.decls, f)?;
        }

        if !b.match_plans.is_empty() {
            f.write_str(" (match-plans")?;
            for i in 0..b.match_plans.len() {
                if let Ok(Some(plan)) = b
                    .match_plans
                    .get(crate::handles::MatchPlanIdx::from_usize(i))
                {
                    write!(f, " (plan #{i} ")?;
                    fmt_match_plan(plan, self.pool, f)?;
                    f.write_str(")")?;
                }
            }
            f.write_str(")")?;
        }

        if !b.quote_fragments.is_empty() {
            f.write_str(" (quote-fragments")?;
            for i in 0..b.quote_fragments.len() {
                if let Ok(Some(frag)) = b.quote_fragments.get(i) {
                    write!(
                        f,
                        " (fragment #{i} (result-ty {}) ",
                        TypeRefDisplay(self.pool, frag.result_ty)
                    )?;
                    let sub = BodyIrDisplay::with_decl_resolver(frag.ir, self.pool, self.decls);
                    write!(f, "{sub})")?;
                }
            }
            f.write_str(")")?;
        }

        f.write_str(" (root ")?;
        if b.root.is_none() {
            f.write_str("none")?;
        } else {
            fmt_expr(b, self.pool, self.decls, b.root, f)?;
        }
        f.write_str("))")
    }
}

fn fmt_sym(pool: &SemanticPool, sym: SymId, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write_quoted_str(f, pool.sym_str(sym))
}

fn fmt_effect_op(
    op: EffectOp,
    decls: &dyn DeclNameResolver,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    f.write_str("(effect-op ")?;
    decls.fmt_decl(op.declaration, f)?;
    if op.arguments.len > 0 {
        write!(
            f,
            " (args-slice {} {})",
            op.arguments.start, op.arguments.len
        )?;
    }
    f.write_str(")")
}

fn fmt_contracts(
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    let c = b.contracts;
    f.write_str(" (contracts")?;
    let pre = c.preconditions_slice(b.extra);
    if !pre.is_empty() {
        f.write_str(" (requires")?;
        for e in pre.iter() {
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, e, f)?;
        }
        f.write_str(")")?;
    }
    let post = c.postconditions_slice(b.extra);
    if !post.is_empty() {
        f.write_str(" (ensures")?;
        for e in post.iter() {
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, e, f)?;
        }
        f.write_str(")")?;
    }
    let dec = c.decreases_slice(b.extra);
    if !dec.is_empty() {
        f.write_str(" (decreases")?;
        for e in dec.iter() {
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, e, f)?;
        }
        f.write_str(")")?;
    }
    if !c.result_reachability.is_empty() {
        f.write_str(" (reachability")?;
        for r in c.reachability_targets(b.extra) {
            f.write_str(" (target ")?;
            fmt_expr(b, pool, decls, r.view, f)?;
            f.write_str(")")?;
        }
        f.write_str(")")?;
    }
    if !c.entry_snapshots.is_empty() {
        f.write_str(" (entry-snapshots")?;
        for s in c.entry_snapshots {
            write!(f, " ({} {})", s.param, s.snapshot)?;
        }
        f.write_str(")")?;
    }
    if !c.defaults.is_empty() {
        f.write_str(" (defaults")?;
        for d in c.defaults {
            write!(f, " (param {} ", d.param_index)?;
            fmt_expr(b, pool, decls, d.expr, f)?;
            f.write_str(")")?;
        }
        f.write_str(")")?;
    }
    if let Some(outcomes) = c.outcomes {
        match outcomes {
            CompactOutcomesRef::Unconditional { effect, .. } => {
                f.write_str(" (outcomes ")?;
                fmt_expr(b, pool, decls, effect, f)?;
                f.write_str(")")?;
            }
            CompactOutcomesRef::Conditional { cases, .. } => {
                f.write_str(" (outcomes")?;
                for case in cases {
                    f.write_str(" (case")?;
                    if let Some(sym) = case.label.get() {
                        f.write_str(" (label ")?;
                        fmt_sym(pool, sym, f)?;
                        f.write_str(")")?;
                    }
                    if case.condition.is_some() {
                        f.write_str(" (cond ")?;
                        fmt_expr(b, pool, decls, case.condition, f)?;
                        f.write_str(")")?;
                    } else {
                        f.write_str(" (else)")?;
                    }
                    f.write_str(" (effect ")?;
                    fmt_expr(b, pool, decls, case.effect, f)?;
                    f.write_str("))")?;
                }
                f.write_str(")")?;
            }
        }
    }
    if !c.predicate_labels.is_empty() {
        f.write_str(" (predicate-labels")?;
        for pl in c.predicate_labels {
            write!(f, " ({} ", pl.expr)?;
            fmt_sym(pool, pl.label, f)?;
            f.write_str(")")?;
        }
        f.write_str(")")?;
    }
    f.write_str(")")
}

fn fmt_match_plan(
    plan: CompactMatchPlanRef<'_>,
    pool: &SemanticPool,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    write!(
        f,
        "(match-plan (scrutinee {}) (root @{}) (flags {:#x})",
        TypeRefDisplay(pool, plan.scrutinee_ty),
        plan.dag_root,
        plan.flags.bits()
    )?;
    if !plan.unreachable_arms.is_empty() {
        f.write_str(" (unreachable")?;
        for &arm in plan.unreachable_arms {
            write!(f, " {arm}")?;
        }
        f.write_str(")")?;
    }
    f.write_str(" (nodes")?;
    for i in 0..plan.dag_nodes.len() {
        write!(f, " (@{i} ")?;
        match plan.node_view(i as u32) {
            CompactDagNodeView::Fail => f.write_str("(fail)")?,
            CompactDagNodeView::Leaf {
                arm_index,
                bindings_raw,
            } => {
                write!(f, "(leaf (arm {arm_index})")?;
                fmt_dag_bindings(plan, bindings_raw, pool, f)?;
                f.write_str(")")?;
            }
            CompactDagNodeView::Bind {
                arm_index,
                next,
                bindings_raw,
            } => {
                write!(f, "(bind (arm {arm_index}) (next @{next})")?;
                fmt_dag_bindings(plan, bindings_raw, pool, f)?;
                f.write_str(")")?;
            }
            CompactDagNodeView::GuardCheck {
                guard_id,
                on_pass,
                on_fail,
                bindings_raw,
            } => {
                write!(
                    f,
                    "(guard-check (guard {guard_id}) (pass @{on_pass}) (fail @{on_fail})"
                )?;
                fmt_dag_bindings(plan, bindings_raw, pool, f)?;
                f.write_str(")")?;
            }
            CompactDagNodeView::Switch { place_extra, kind } => {
                f.write_str("(switch ")?;
                fmt_dag_place(plan, place_extra, pool, f)?;
                f.write_str(" ")?;
                match kind {
                    CompactSwitchView::Bool { on_false, on_true } => {
                        write!(f, "(bool (false @{on_false}) (true @{on_true}))")?;
                    }
                    CompactSwitchView::Optional {
                        on_null,
                        on_present,
                    } => {
                        write!(f, "(optional (null @{on_null}) (present @{on_present}))")?;
                    }
                    CompactSwitchView::Error {
                        on_ok, default_err, ..
                    } => {
                        write!(f, "(error (ok @{on_ok})")?;
                        if let Some(cases) = kind.error_cases() {
                            for (sym, target) in cases {
                                f.write_str(" (")?;
                                fmt_sym(pool, sym, f)?;
                                write!(f, " @{target})")?;
                            }
                        }
                        if let Some(d) = default_err {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Enum { default, .. } => {
                        f.write_str("(enum")?;
                        if let Some(cases) = kind.enum_cases() {
                            for (tag, target) in cases {
                                f.write_str(" (")?;
                                match tag {
                                    CompactVariantTag::Named(s) => fmt_sym(pool, s, f)?,
                                    CompactVariantTag::Discrete(c) => write!(f, "{c}")?,
                                }
                                write!(f, " @{target})")?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Int { default, .. } => {
                        f.write_str("(int")?;
                        if let Some(cases) = kind.int_cases() {
                            for c in cases {
                                write!(f, " (range {:?} {:?} @{})", c.lo, c.hi, c.target)?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Char { default, .. } => {
                        f.write_str("(char")?;
                        if let Some(cases) = kind.char_cases() {
                            for c in cases {
                                write!(
                                    f,
                                    " (range {} {} @{})",
                                    c.lo as u32, c.hi as u32, c.target
                                )?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::ListLen { default, .. } => {
                        f.write_str("(list-len")?;
                        if let Some(cases) = kind.list_len_cases() {
                            for c in cases {
                                match c.max_inclusive {
                                    Some(max) => write!(f, " ({}..={} @{})", c.min, max, c.target)?,
                                    None => write!(f, " ({}.. @{})", c.min, c.target)?,
                                }
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::BitSlice {
                        lo, hi, default, ..
                    } => {
                        write!(f, "(bit-slice {lo}..{hi}")?;
                        if let Some(cases) = kind.bit_slice_cases() {
                            for c in cases {
                                write!(f, " (target @{})", c.target)?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Case {
                        id,
                        is_predicate,
                        on_miss,
                        on_hit,
                    } => {
                        write!(
                            f,
                            "(case {id} (pred {is_predicate}) (miss @{on_miss}) (hit @{on_hit}))"
                        )?;
                    }
                    CompactSwitchView::Unknown(t) => write!(f, "(unknown-switch {t})")?,
                }
                f.write_str(")")?;
            }
            CompactDagNodeView::Unknown(t) => write!(f, "(unknown-node {t})")?,
        }
        f.write_str(")")?;
    }
    f.write_str("))")
}

fn fmt_dag_place(
    plan: CompactMatchPlanRef<'_>,
    place_extra: crate::handles::ExtraIdx,
    pool: &SemanticPool,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    f.write_str("(place root")?;
    for step in plan.place_steps(place_extra) {
        f.write_str(" ")?;
        match step {
            CompactPlaceStep::TupleField(i) => write!(f, "(tuple-field {i})")?,
            CompactPlaceStep::RecordField(s) => {
                f.write_str("(record-field ")?;
                fmt_sym(pool, s, f)?;
                f.write_str(")")?;
            }
            CompactPlaceStep::OptionalInner => f.write_str("(opt-inner)")?,
            CompactPlaceStep::ErrorOkInner => f.write_str("(ok-inner)")?,
            CompactPlaceStep::ErrorErrInner => f.write_str("(err-inner)")?,
            CompactPlaceStep::VariantTupleField { tag, index } => {
                f.write_str("(variant-field ")?;
                match tag {
                    CompactVariantTag::Named(s) => fmt_sym(pool, s, f)?,
                    CompactVariantTag::Discrete(c) => write!(f, "{c}")?,
                }
                write!(f, " {index})")?;
            }
            CompactPlaceStep::VariantRecordField { tag, field } => {
                f.write_str("(variant-record-field ")?;
                match tag {
                    CompactVariantTag::Named(s) => fmt_sym(pool, s, f)?,
                    CompactVariantTag::Discrete(c) => write!(f, "{c}")?,
                }
                f.write_str(" ")?;
                fmt_sym(pool, field, f)?;
                f.write_str(")")?;
            }
            CompactPlaceStep::ListElem(i) => write!(f, "(list-elem {i})")?,
            CompactPlaceStep::ListRest(from) => write!(f, "(list-rest {from})")?,
            CompactPlaceStep::BitSlice { lo, hi } => write!(f, "(bit-slice {lo} {hi})")?,
            CompactPlaceStep::CasePayload(id) => write!(f, "(case-payload {id})")?,
        }
    }
    f.write_str(")")
}

fn fmt_dag_bindings(
    plan: CompactMatchPlanRef<'_>,
    bindings_raw: &[u32],
    pool: &SemanticPool,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    if bindings_raw.is_empty() {
        return Ok(());
    }
    f.write_str(" (bindings")?;
    for b in decode_bindings(bindings_raw) {
        f.write_str(" (")?;
        fmt_sym(pool, b.name, f)?;
        f.write_str(" ")?;
        fmt_dag_place(plan, b.place_extra, pool, f)?;
        f.write_str(")")?;
    }
    f.write_str(")")
}

fn fmt_nf_arg(
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    arg: NfArgView<'_>,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    match arg {
        NfArgView::Value(e) => fmt_expr(b, pool, decls, e, f),
        NfArgView::ListSpread(e) => {
            f.write_str("(spread ")?;
            fmt_expr(b, pool, decls, e, f)?;
            f.write_str(")")
        }
        NfArgView::Literal { value, .. } => match value {
            ContextualLiteral::Null => f.write_str("(ctx-null)"),
            ContextualLiteral::Unit => f.write_str("(ctx-unit)"),
            ContextualLiteral::Symbol(sym) => {
                f.write_str("(ctx-sym ")?;
                fmt_sym(pool, sym, f)?;
                f.write_str(")")
            }
            ContextualLiteral::Integer { spelling, negative } => {
                write!(f, "(ctx-int (neg {negative}) ")?;
                fmt_sym(pool, spelling, f)?;
                f.write_str(")")
            }
            ContextualLiteral::Float { spelling, negative } => {
                write!(f, "(ctx-float (neg {negative}) ")?;
                fmt_sym(pool, spelling, f)?;
                f.write_str(")")
            }
        },
        NfArgView::List { items, .. } => {
            f.write_str("(ctx-list")?;
            for it in items.iter() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, it, f)?;
            }
            f.write_str(")")
        }
        NfArgView::Tuple { items, .. } => {
            f.write_str("(ctx-tuple")?;
            for it in items.iter() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, it, f)?;
            }
            f.write_str(")")
        }
        NfArgView::If { condition, .. } => {
            f.write_str("(ctx-if ")?;
            fmt_expr(b, pool, decls, condition, f)?;
            if let Some((t, e)) = arg.if_branches() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, t, f)?;
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, e, f)?;
            }
            f.write_str(")")
        }
        NfArgView::Block { statements, .. } => {
            f.write_str("(ctx-block")?;
            for s in statements.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, s, f)?;
            }
            if let Some(res) = arg.block_result() {
                f.write_str(" (result ")?;
                fmt_nf_arg(b, pool, decls, res, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        NfArgView::Match { value, .. } => {
            f.write_str("(ctx-match ")?;
            fmt_expr(b, pool, decls, value, f)?;
            if let Some(arms) = arg.match_arms() {
                for arm in arms {
                    f.write_str(" (arm ")?;
                    fmt_pat(b, pool, decls, arm.pattern, f)?;
                    if arm.guard.is_some() {
                        f.write_str(" (guard ")?;
                        fmt_expr(b, pool, decls, arm.guard, f)?;
                        f.write_str(")")?;
                    }
                    f.write_str(" ")?;
                    fmt_nf_arg(b, pool, decls, arm.body, f)?;
                    f.write_str(")")?;
                }
            }
            f.write_str(")")
        }
        NfArgView::Invalid => f.write_str("(ctx-invalid)"),
    }
}

fn fmt_nf_plan(
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    plan: NfPlanView<'_>,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    f.write_str(" (plan (order")?;
    for &o in plan.order {
        write!(f, " {o}")?;
    }
    f.write_str(") (bindings")?;
    for l in plan.bindings.iter() {
        write!(f, " {l}")?;
    }
    f.write_str(") (preps")?;
    for p in plan.preparations.iter() {
        write!(f, " (before {} ", p.before)?;
        fmt_expr(b, pool, decls, p.expression, f)?;
        f.write_str(")")?;
    }
    f.write_str("))")
}

fn fmt_bit_selections(
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    sels: impl Iterator<Item = BitSelection>,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    f.write_str("(sels")?;
    for s in sels {
        match s {
            BitSelection::Static { start, end } => write!(f, " (static {start} {end})")?,
            BitSelection::Index(e) => {
                f.write_str(" (index ")?;
                fmt_expr(b, pool, decls, e, f)?;
                f.write_str(")")?;
            }
            BitSelection::Window { start, end, width } => {
                f.write_str(" (window ")?;
                fmt_expr(b, pool, decls, start, f)?;
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, end, f)?;
                write!(f, " {width})")?;
            }
        }
    }
    f.write_str(")")
}

fn fmt_place(
    place: crate::ops::PlaceView<'_>,
    decls: &dyn DeclNameResolver,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    write!(f, "(place {}", place.root)?;
    for field in place.fields() {
        f.write_str(" (field ")?;
        match field.owner {
            FieldOwner::Nominal(d) => decls.fmt_decl(d, f)?,
            FieldOwner::Anonymous => f.write_str("anon")?,
        }
        write!(f, " {})", field.index)?;
    }
    f.write_str(")")
}

fn fmt_pat(
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    id: PatId,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    match b.pat_view(id) {
        PatView::Wild => f.write_str("(wild)"),
        PatView::Unit => f.write_str("(unit-pat)"),
        PatView::OptionalAbsent => f.write_str("(opt-absent-pat)"),
        PatView::OptionalPresent(inner) => {
            f.write_str("(opt-present-pat ")?;
            fmt_pat(b, pool, decls, inner, f)?;
            f.write_str(")")
        }
        PatView::Binding { local, inner } => {
            write!(f, "(binding-pat {local} ")?;
            fmt_pat(b, pool, decls, inner, f)?;
            f.write_str(")")
        }
        PatView::Observe { local, inner } => {
            write!(f, "(observe-pat {local} ")?;
            fmt_pat(b, pool, decls, inner, f)?;
            f.write_str(")")
        }
        PatView::ErrorResult { label, inner } => {
            f.write_str("(error-result-pat ")?;
            match label.get() {
                Some(t) => write!(f, "(err {}) ", TermDisplay(pool, t))?,
                None => f.write_str("ok ")?,
            }
            fmt_pat(b, pool, decls, inner, f)?;
            f.write_str(")")
        }
        PatView::LitInline(lit) => match lit {
            PatInlineLit::Bool(v) => write!(f, "(lit-pat {v})"),
            PatInlineLit::Char(c) => write!(f, "(lit-pat (char {}))", c as u32),
            PatInlineLit::Float16(bits) => write!(f, "(lit-pat (f16 {bits:#06x}))"),
            PatInlineLit::BFloat16(bits) => write!(f, "(lit-pat (bf16 {bits:#06x}))"),
            PatInlineLit::Float32(bits) => write!(f, "(lit-pat (f32 {bits:#010x}))"),
            PatInlineLit::I32(v) => write!(f, "(lit-pat {v}i32)"),
            PatInlineLit::U32(v) => write!(f, "(lit-pat {v}u32)"),
        },
        PatView::LitTerm(t) => write!(f, "(lit-term-pat {})", TermDisplay(pool, t)),
        PatView::LitPending {
            is_float,
            negative,
            spelling,
        } => {
            write!(f, "(lit-pending-pat (float {is_float}) (neg {negative}) ")?;
            fmt_sym(pool, spelling, f)?;
            f.write_str(")")
        }
        PatView::VariantUnit { declaration, index } => {
            f.write_str("(variant-pat ")?;
            decls.fmt_decl(declaration, f)?;
            write!(f, " {index})")
        }
        PatView::Variant {
            declaration,
            index,
            fields,
        } => {
            f.write_str("(variant-pat ")?;
            decls.fmt_decl(declaration, f)?;
            write!(f, " {index}")?;
            for p in fields.iter() {
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        PatView::Record {
            declaration,
            fields,
        } => {
            f.write_str("(record-pat ")?;
            decls.fmt_decl(declaration, f)?;
            for p in fields.iter() {
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        PatView::AnonRecord(fields) => {
            f.write_str("(anon-record-pat")?;
            for (sym, p) in fields.iter() {
                f.write_str(" (")?;
                fmt_sym(pool, sym, f)?;
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        PatView::Tuple(fields) => {
            f.write_str("(tuple-pat")?;
            for p in fields.iter() {
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        PatView::TypeTuple(fields) => {
            f.write_str("(type-tuple-pat")?;
            for p in fields.iter() {
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        PatView::NominalType {
            declaration,
            fields,
        } => {
            f.write_str("(nominal-type-pat ")?;
            decls.fmt_decl(declaration, f)?;
            for p in fields.iter() {
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        PatView::NormalForm { head, arguments } => {
            f.write_str("(normal-form-pat ")?;
            decls.fmt_decl(head, f)?;
            for p in arguments.iter() {
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        PatView::Or(pats) => {
            f.write_str("(or-pat")?;
            for p in pats.iter() {
                f.write_str(" ")?;
                fmt_pat(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        PatView::Guard { pattern, condition } => {
            f.write_str("(guard-pat ")?;
            fmt_pat(b, pool, decls, pattern, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, condition, f)?;
            f.write_str(")")
        }
        PatView::Then { first, value, next } => {
            f.write_str("(then-pat ")?;
            fmt_pat(b, pool, decls, first, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(" ")?;
            fmt_pat(b, pool, decls, next, f)?;
            f.write_str(")")
        }
        PatView::Remap { pattern, bindings } => {
            f.write_str("(remap-pat ")?;
            fmt_pat(b, pool, decls, pattern, f)?;
            for (from, to) in bindings.iter() {
                write!(f, " ({from} {to})")?;
            }
            f.write_str(")")
        }
        PatView::CodeEvidence(outputs) => {
            f.write_str("(code-evidence-pat")?;
            for (local, ty) in outputs.iter() {
                write!(f, " ({local} {})", TypeRefDisplay(pool, ty))?;
            }
            f.write_str(")")
        }
        PatView::Unknown(op, data) => write!(f, "(unknown-pat {:#04x} {data:#x})", op.0),
    }
}

fn fmt_expr(
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    id: ExprId,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    match b.expr_view(id) {
        // --- A ---
        ExprView::Unit => f.write_str("(unit)"),
        ExprView::LitBool(v) => write!(f, "{v}"),
        ExprView::LitChar(c) => write!(f, "(char {})", c as u32),
        ExprView::LitF16(bits) => write!(f, "(f16 {bits:#06x})"),
        ExprView::LitBf16(bits) => write!(f, "(bf16 {bits:#06x})"),
        ExprView::LitF32(bits) => write!(f, "(f32 {bits:#010x})"),
        ExprView::LitF64(bits) => write!(f, "(f64 {bits:#018x})"),
        ExprView::LitI64(v) => write!(f, "{v}i64"),
        ExprView::LitU64(v) => write!(f, "{v}u64"),
        ExprView::LitStr(s) => {
            f.write_str("(str ")?;
            fmt_sym(pool, s, f)?;
            f.write_str(")")
        }
        ExprView::LitSym(s) => {
            f.write_str("(sym ")?;
            fmt_sym(pool, s, f)?;
            f.write_str(")")
        }
        ExprView::LitTerm(t) => write!(f, "(lit-term {})", TermDisplay(pool, t)),
        ExprView::LitPendingNum {
            is_float,
            negative,
            spelling,
        } => {
            write!(f, "(pending-num (float {is_float}) (neg {negative}) ")?;
            fmt_sym(pool, spelling, f)?;
            f.write_str(")")
        }
        ExprView::Local(l) => write!(f, "{l}"),
        ExprView::Function(d) => {
            f.write_str("(fn ")?;
            decls.fmt_decl(d, f)?;
            f.write_str(")")
        }
        ExprView::TypeValue(v) => write!(f, "(type-value {})", TypeRefDisplay(pool, v)),
        ExprView::ComptimeValue(v) => write!(f, "(comptime-value {})", TypeRefDisplay(pool, v)),
        ExprView::StagedValue(v) => write!(f, "(staged-value {})", TypeRefDisplay(pool, v)),

        // --- B ---
        ExprView::OptionalPresent(e) => {
            f.write_str("(opt-present ")?;
            fmt_expr(b, pool, decls, e, f)?;
            f.write_str(")")
        }
        ExprView::OptionalAbsent => f.write_str("(opt-absent)"),
        ExprView::ErrorConvert { conversion, value } => {
            write!(f, "(error-convert {conversion} ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }
        ExprView::EffectResume(e) => {
            f.write_str("(effect-resume ")?;
            fmt_expr(b, pool, decls, e, f)?;
            f.write_str(")")
        }
        ExprView::EffectComputation { body, effects } => {
            f.write_str("(effect-computation (effects")?;
            for op in effects.iter() {
                f.write_str(" ")?;
                fmt_effect_op(op, decls, f)?;
            }
            f.write_str(") ")?;
            fmt_expr(b, pool, decls, body, f)?;
            f.write_str(")")
        }
        ExprView::EffectRun { computation, slots } => {
            f.write_str("(effect-run ")?;
            fmt_expr(b, pool, decls, computation, f)?;
            f.write_str(" (slots")?;
            for &s in slots {
                write!(f, " {s}")?;
            }
            f.write_str("))")
        }
        ExprView::EffectRequest {
            operation,
            abi,
            allowed_index,
            signature,
            arguments,
        } => {
            f.write_str("(effect-request ")?;
            fmt_effect_op(operation, decls, f)?;
            write!(
                f,
                " (abi {abi}) (slot {allowed_index}) (sig {})",
                TypeRefDisplay(pool, signature)
            )?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, a, f)?;
            }
            f.write_str(")")
        }
        ExprView::EffectHandle {
            computation,
            handlers,
            outer,
        } => {
            f.write_str("(effect-handle ")?;
            fmt_expr(b, pool, decls, computation, f)?;
            f.write_str(" (handlers")?;
            for h in handlers.iter() {
                f.write_str(" (handler ")?;
                fmt_effect_op(h.operation, decls, f)?;
                write!(f, " (abi {})", h.abi)?;
                if let Some(fb) = h.fallback {
                    write!(f, " (fallback {fb})")?;
                }
                for arm in h.arms() {
                    f.write_str(" (arm ")?;
                    fmt_pat(b, pool, decls, arm.pattern, f)?;
                    if arm.guard.is_some() {
                        f.write_str(" (guard ")?;
                        fmt_expr(b, pool, decls, arm.guard, f)?;
                        f.write_str(")")?;
                    }
                    f.write_str(" ")?;
                    fmt_expr(b, pool, decls, arm.body, f)?;
                    f.write_str(")")?;
                }
                f.write_str(")")?;
            }
            f.write_str(") (outer")?;
            for op in outer.iter() {
                f.write_str(" ")?;
                fmt_effect_op(op, decls, f)?;
            }
            f.write_str("))")
        }

        // --- C ---
        ExprView::Block { statements, result } => {
            f.write_str("(block")?;
            for s in statements.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, s, f)?;
            }
            if result.is_some() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, result, f)?;
            }
            f.write_str(")")
        }
        ExprView::CallPrep { statements, result } => {
            f.write_str("(call-prep")?;
            for s in statements.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, s, f)?;
            }
            if result.is_some() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, result, f)?;
            }
            f.write_str(")")
        }
        ExprView::Let { binding, value } => {
            write!(f, "(let {binding} ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }
        ExprView::LetPattern {
            pattern,
            value,
            guard,
            otherwise,
        } => {
            f.write_str("(let-pattern ")?;
            fmt_pat(b, pool, decls, pattern, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, value, f)?;
            if guard.is_some() {
                f.write_str(" (guard ")?;
                fmt_expr(b, pool, decls, guard, f)?;
                f.write_str(")")?;
            }
            if otherwise.is_some() {
                f.write_str(" (otherwise ")?;
                fmt_expr(b, pool, decls, otherwise, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::AssignLocal { root, value } => {
            write!(f, "(assign {root} ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }
        ExprView::AssignPlace { place, value } => {
            f.write_str("(assign ")?;
            fmt_place(place, decls, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }
        ExprView::If {
            condition,
            then_branch,
            else_branch,
        } => {
            f.write_str("(if ")?;
            fmt_expr(b, pool, decls, condition, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, then_branch, f)?;
            if else_branch.is_some() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, else_branch, f)?;
            }
            f.write_str(")")
        }
        ExprView::Match {
            value,
            match_plan,
            arms_raw,
        } => {
            f.write_str("(match ")?;
            fmt_expr(b, pool, decls, value, f)?;
            if match_plan.is_some() {
                write!(f, " (plan #{})", match_plan.0)?;
            }
            for arm in ExprView::match_arms(arms_raw) {
                f.write_str(" (arm ")?;
                fmt_pat(b, pool, decls, arm.pattern, f)?;
                if arm.guard.is_some() {
                    f.write_str(" (guard ")?;
                    fmt_expr(b, pool, decls, arm.guard, f)?;
                    f.write_str(")")?;
                }
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, arm.body, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::Loop { identity, body } => {
            write!(f, "(loop {identity} ")?;
            fmt_expr(b, pool, decls, body, f)?;
            f.write_str(")")
        }
        ExprView::Break(l) => write!(f, "(break {l})"),
        ExprView::Continue(l) => write!(f, "(continue {l})"),
        ExprView::Return(e) => {
            if e.is_none() {
                f.write_str("(return)")
            } else {
                f.write_str("(return ")?;
                fmt_expr(b, pool, decls, e, f)?;
                f.write_str(")")
            }
        }
        ExprView::Discard(e) => {
            f.write_str("(discard ")?;
            fmt_expr(b, pool, decls, e, f)?;
            f.write_str(")")
        }
        ExprView::UnsafeScope(e) => {
            f.write_str("(unsafe ")?;
            fmt_expr(b, pool, decls, e, f)?;
            f.write_str(")")
        }
        ExprView::Call {
            callee,
            arguments,
            env_arguments,
            parameter_bindings,
        } => {
            f.write_str("(call ")?;
            fmt_expr(b, pool, decls, callee, f)?;
            for a in arguments.iter() {
                write!(
                    f,
                    " (arg {} {} (default {}) ",
                    a.parameter, a.passing, a.is_default
                )?;
                fmt_expr(b, pool, decls, a.value, f)?;
                f.write_str(")")?;
            }
            if !env_arguments.is_empty() {
                f.write_str(" (env-args")?;
                for e in env_arguments.iter() {
                    f.write_str(" ")?;
                    fmt_expr(b, pool, decls, e, f)?;
                }
                f.write_str(")")?;
            }
            if !parameter_bindings.is_empty() {
                f.write_str(" (param-binds")?;
                for l in parameter_bindings.iter() {
                    write!(f, " {l}")?;
                }
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::CallSimple { callee, arguments } => {
            if b.ops[id.index()] == crate::RawOp::PENDING_MEMBER_CALL {
                f.write_str("(pending-member-call ")?;
            } else {
                f.write_str("(call ")?;
            }
            fmt_expr(b, pool, decls, callee, f)?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, a, f)?;
            }
            f.write_str(")")
        }
        ExprView::Intrinsic {
            family,
            variant,
            binding,
            inputs,
        } => {
            f.write_str("(intrinsic ")?;
            decls.fmt_decl(family, f)?;
            write!(f, " {variant}")?;
            if let Some(bind) = binding {
                write!(
                    f,
                    " (bound op={} comptime={} sig={})",
                    bind.operation_id,
                    bind.comptime,
                    TermDisplay(pool, bind.sig_term)
                )?;
            }
            for i in inputs.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, i, f)?;
            }
            f.write_str(")")
        }
        ExprView::DynCast {
            value,
            interface,
            subject,
            by_pointer,
            env_arguments,
            ..
        } => {
            f.write_str("(dyn-cast ")?;
            decls.fmt_decl(interface, f)?;
            write!(
                f,
                " (subject {}) (by-ptr {by_pointer}) ",
                TypeRefDisplay(pool, subject)
            )?;
            fmt_expr(b, pool, decls, value, f)?;
            if !env_arguments.is_empty() {
                f.write_str(" (env-args")?;
                for e in env_arguments.iter() {
                    f.write_str(" ")?;
                    fmt_expr(b, pool, decls, e, f)?;
                }
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::DynCall {
            receiver,
            interface,
            member,
            by_value_receiver,
            arguments,
            ..
        } => {
            f.write_str("(dyn-call ")?;
            decls.fmt_decl(interface, f)?;
            f.write_str(" ")?;
            decls.fmt_decl(member, f)?;
            write!(f, " (by-val {by_value_receiver}) ")?;
            fmt_expr(b, pool, decls, receiver, f)?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, a.value, f)?;
            }
            f.write_str(")")
        }

        // --- D ---
        ExprView::Tuple(items) => fmt_list_op("tuple", items, b, pool, decls, f),
        ExprView::Array(items) => fmt_list_op("array", items, b, pool, decls, f),
        ExprView::TypeList(items) => fmt_list_op("type-list", items, b, pool, decls, f),
        ExprView::Record {
            declaration,
            fields,
        } => {
            f.write_str("(record ")?;
            decls.fmt_decl(declaration, f)?;
            for e in fields.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, e, f)?;
            }
            f.write_str(")")
        }
        ExprView::AnonRecord(fields) => fmt_list_op("anon-record", fields, b, pool, decls, f),
        ExprView::Object(entries) => {
            f.write_str("(object")?;
            for entry in entries.iter() {
                f.write_str(" (entry ")?;
                match entry.name.get() {
                    Some(sym) => fmt_sym(pool, sym, f)?,
                    None => f.write_str("_")?,
                }
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, entry.value, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::VariantUnit { declaration, index } => {
            f.write_str("(variant ")?;
            decls.fmt_decl(declaration, f)?;
            write!(f, " {index})")
        }
        ExprView::Variant {
            declaration,
            index,
            fields,
        } => {
            f.write_str("(variant ")?;
            decls.fmt_decl(declaration, f)?;
            write!(f, " {index}")?;
            for e in fields.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, e, f)?;
            }
            f.write_str(")")
        }
        ExprView::Field {
            value,
            declaration,
            index,
        } => {
            f.write_str("(field ")?;
            fmt_expr(b, pool, decls, value, f)?;
            if let Some(d) = declaration.get() {
                f.write_str(" ")?;
                decls.fmt_decl(d, f)?;
            }
            write!(f, " {index})")
        }
        ExprView::AnonField { value, name, index } => {
            f.write_str("(anon-field ")?;
            fmt_expr(b, pool, decls, value, f)?;
            if let Some(s) = name.get() {
                f.write_str(" ")?;
                fmt_sym(pool, s, f)?;
            }
            write!(f, " {index})")
        }
        ExprView::NamedField { value, name } => {
            f.write_str("(named-field ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(" ")?;
            fmt_sym(pool, name, f)?;
            f.write_str(")")
        }
        ExprView::Closure {
            body,
            parameters,
            captures,
        } => {
            f.write_str("(closure (params")?;
            for p in parameters.iter() {
                write!(f, " {p}")?;
            }
            f.write_str(") (captures")?;
            for c in captures.iter() {
                write!(f, " ({} {}", c.binding, TypeRefDisplay(pool, c.ty))?;
                if c.initializer.is_some() {
                    f.write_str(" ")?;
                    fmt_expr(b, pool, decls, c.initializer, f)?;
                }
                f.write_str(")")?;
            }
            f.write_str(") ")?;
            fmt_expr(b, pool, decls, body, f)?;
            f.write_str(")")
        }
        ExprView::FunctionInstance {
            declaration,
            arguments,
        } => {
            f.write_str("(fn-inst ")?;
            decls.fmt_decl(declaration, f)?;
            if arguments.len > 0 {
                write!(f, " (args-slice {} {})", arguments.start, arguments.len)?;
            }
            f.write_str(")")
        }
        ExprView::TraitMethod {
            interface,
            member,
            subject,
            ..
        } => {
            f.write_str("(trait-method ")?;
            decls.fmt_decl(interface, f)?;
            f.write_str(" ")?;
            decls.fmt_decl(member, f)?;
            write!(f, " {})", TypeRefDisplay(pool, subject))
        }
        ExprView::AssociatedValue {
            interface,
            member,
            subject,
            ..
        } => {
            f.write_str("(assoc-value ")?;
            decls.fmt_decl(interface, f)?;
            f.write_str(" ")?;
            decls.fmt_decl(member, f)?;
            write!(f, " {})", TypeRefDisplay(pool, subject))
        }
        ExprView::ComptimeFnInstance {
            declaration,
            inputs,
        } => {
            f.write_str("(comptime-fn-inst ")?;
            decls.fmt_decl(declaration, f)?;
            f.write_str(" (stmts")?;
            for s in inputs.statements.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, s, f)?;
            }
            f.write_str(") (args")?;
            for a in inputs.arguments.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, a, f)?;
            }
            f.write_str("))")
        }
        ExprView::PlannedFnInstance {
            declaration,
            arguments,
            plan,
        } => {
            f.write_str("(planned-fn-inst ")?;
            decls.fmt_decl(declaration, f)?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, a, f)?;
            }
            if let Some(p) = plan {
                fmt_nf_plan(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        ExprView::BuildMetadata {
            owner,
            selector,
            entries,
        } => {
            write!(f, "(build-metadata (owner {owner}) ")?;
            fmt_expr(b, pool, decls, selector, f)?;
            f.write_str(" (entries")?;
            for e in entries.iter() {
                f.write_str(" (")?;
                fmt_sym(pool, e.key, f)?;
                write!(f, " {}", e.id)?;
                if let Some(t) = e.term.get() {
                    write!(f, " {}", TermDisplay(pool, t))?;
                }
                f.write_str(")")?;
            }
            f.write_str("))")
        }

        // --- E ---
        ExprView::IntNeg(e) => fmt_unary_op("int-neg", e, b, pool, decls, f),
        ExprView::IntBinary { op, left, right } => {
            write!(f, "(int-{op} ")?;
            fmt_expr(b, pool, decls, left, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, right, f)?;
            f.write_str(")")
        }
        ExprView::FloatNeg(e) => fmt_unary_op("float-neg", e, b, pool, decls, f),
        ExprView::FloatBinary { op, left, right } => {
            write!(f, "(float-{op} ")?;
            fmt_expr(b, pool, decls, left, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, right, f)?;
            f.write_str(")")
        }
        ExprView::ScalarEq(l, r) => fmt_bin_op("scalar-eq", l, r, b, pool, decls, f),
        ExprView::TemplateEq(l, r) => fmt_bin_op("template-eq", l, r, b, pool, decls, f),
        ExprView::ScalarLe(l, r) => fmt_bin_op("scalar-le", l, r, b, pool, decls, f),
        ExprView::ScalarLt(l, r) => fmt_bin_op("scalar-lt", l, r, b, pool, decls, f),
        ExprView::ScalarGt(l, r) => fmt_bin_op("scalar-gt", l, r, b, pool, decls, f),
        ExprView::ScalarGe(l, r) => fmt_bin_op("scalar-ge", l, r, b, pool, decls, f),
        ExprView::BitEq(l, r) => fmt_bin_op("bit-eq", l, r, b, pool, decls, f),
        ExprView::Not(e) => fmt_unary_op("not", e, b, pool, decls, f),
        ExprView::And(l, r) => fmt_bin_op("and", l, r, b, pool, decls, f),
        ExprView::Or(l, r) => fmt_bin_op("or", l, r, b, pool, decls, f),
        ExprView::UnaryConv { op, operand } => {
            fmt_unary_op(op.as_str(), operand, b, pool, decls, f)
        }
        ExprView::BitIndex(v, i) => fmt_bin_op("bit-index", v, i, b, pool, decls, f),
        ExprView::BitConcat(l, r) => fmt_bin_op("bit-concat", l, r, b, pool, decls, f),
        ExprView::BitSlice { value, start, end } => {
            f.write_str("(bit-slice ")?;
            fmt_expr(b, pool, decls, value, f)?;
            write!(f, " {start} {end})")
        }
        ExprView::BitWindow { value, start, end } => {
            f.write_str("(bit-window ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, start, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, end, f)?;
            f.write_str(")")
        }
        ExprView::BitAssign {
            place,
            storage_type,
            start,
            end,
            value,
        } => {
            f.write_str("(bit-assign ")?;
            fmt_place(place, decls, f)?;
            write!(f, " {} {start} {end} ", TypeRefDisplay(pool, storage_type))?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }
        ExprView::BitUpdate {
            place,
            storage_type,
            selections,
            value,
        } => {
            f.write_str("(bit-update ")?;
            fmt_place(place, decls, f)?;
            write!(f, " {} ", TypeRefDisplay(pool, storage_type))?;
            fmt_bit_selections(b, pool, decls, selections, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }
        ExprView::BitWritePtr {
            pointer,
            selections,
            value,
        } => {
            f.write_str("(bit-write-ptr ")?;
            fmt_expr(b, pool, decls, pointer, f)?;
            f.write_str(" ")?;
            fmt_bit_selections(b, pool, decls, selections, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }

        // --- F ---
        ExprView::AddressOf(e) => fmt_unary_op("address-of", e, b, pool, decls, f),
        ExprView::ConstAddress { declaration, value } => {
            f.write_str("(const-address ")?;
            decls.fmt_decl(declaration, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(")")
        }
        ExprView::StaticAddress(d) => {
            f.write_str("(static-address ")?;
            decls.fmt_decl(d, f)?;
            f.write_str(")")
        }
        ExprView::ReadPtr(e) => fmt_unary_op("read-ptr", e, b, pool, decls, f),
        ExprView::WritePtr { pointer, value } => {
            fmt_bin_op("write-ptr", pointer, value, b, pool, decls, f)
        }
        ExprView::PtrField {
            pointer,
            declaration,
            index,
        } => {
            f.write_str("(ptr-field ")?;
            fmt_expr(b, pool, decls, pointer, f)?;
            if let Some(d) = declaration.get() {
                f.write_str(" ")?;
                decls.fmt_decl(d, f)?;
            }
            write!(f, " {index})")
        }
        ExprView::PtrAnonField {
            pointer,
            name,
            index,
        } => {
            f.write_str("(ptr-anon-field ")?;
            fmt_expr(b, pool, decls, pointer, f)?;
            if let Some(s) = name.get() {
                f.write_str(" ")?;
                fmt_sym(pool, s, f)?;
            }
            write!(f, " {index})")
        }

        // --- G ---
        ExprView::TypeUnary { op, operand } => {
            fmt_unary_op(op.as_str(), operand, b, pool, decls, f)
        }
        ExprView::TraitObjectType {
            interface,
            arguments,
        } => {
            f.write_str("(trait-object-type ")?;
            decls.fmt_decl(interface, f)?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, a, f)?;
            }
            f.write_str(")")
        }
        ExprView::ClosureType {
            environment,
            signature,
        } => {
            f.write_str("(closure-type (env")?;
            for e in environment.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, e, f)?;
            }
            f.write_str(") ")?;
            fmt_expr(b, pool, decls, signature, f)?;
            f.write_str(")")
        }
        ExprView::FunctionType {
            comptime,
            comptime_parameters,
            parameters,
        } => {
            write!(f, "(fn-type (comptime {comptime})")?;
            for (is_ct, p) in comptime_parameters.iter().zip(parameters.iter()) {
                write!(f, " (param (comptime {is_ct}) ")?;
                fmt_expr(b, pool, decls, p, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::FunctionResultType { signature, result } => {
            fmt_bin_op("fn-result-type", signature, result, b, pool, decls, f)
        }
        ExprView::NominalType {
            declaration,
            arguments,
            order,
            ..
        } => {
            f.write_str("(nominal-type ")?;
            decls.fmt_decl(declaration, f)?;
            for (idx, a) in arguments.iter().enumerate() {
                let slot = order
                    .and_then(|o| o.get(idx))
                    .copied()
                    .unwrap_or(idx as u32);
                write!(f, " (slot {slot} ")?;
                fmt_nf_arg(b, pool, decls, a, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::WithTypeInputs {
            projections,
            parameters,
            arguments,
            body,
            ..
        } => {
            f.write_str("(with-type-inputs")?;
            if !projections.is_empty() {
                f.write_str(" (projections")?;
                for (slot, path) in projections.iter() {
                    write!(f, " (slot {slot}")?;
                    for &c in path {
                        if let Some(comp) = TypeComponent::from_u8(c as u8) {
                            write!(f, " {comp}")?;
                        }
                    }
                    f.write_str(")")?;
                }
                f.write_str(")")?;
            }
            f.write_str(" (params")?;
            for d in parameters.iter() {
                f.write_str(" ")?;
                decls.fmt_decl(d, f)?;
            }
            f.write_str(") (args")?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, a, f)?;
            }
            f.write_str(") ")?;
            fmt_expr(b, pool, decls, body, f)?;
            f.write_str(")")
        }
        ExprView::CheckTypeAlias {
            declaration,
            arguments,
            body,
            ..
        } => {
            f.write_str("(check-type-alias ")?;
            decls.fmt_decl(declaration, f)?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, a, f)?;
            }
            if body.is_some() {
                f.write_str(" (body ")?;
                fmt_expr(b, pool, decls, body, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::NormalFormType {
            head,
            arguments,
            plan,
        } => {
            f.write_str("(normal-form-type ")?;
            decls.fmt_decl(head, f)?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, a, f)?;
            }
            if let Some(p) = plan {
                fmt_nf_plan(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        ExprView::ApplyNormalForm {
            callee,
            input_ids,
            arguments,
            plan,
        } => {
            f.write_str("(apply-normal-form ")?;
            fmt_expr(b, pool, decls, callee, f)?;
            f.write_str(" (inputs")?;
            for d in input_ids.iter() {
                f.write_str(" ")?;
                decls.fmt_decl(d, f)?;
            }
            f.write_str(")")?;
            for a in arguments.iter() {
                f.write_str(" ")?;
                fmt_nf_arg(b, pool, decls, a, f)?;
            }
            if let Some(p) = plan {
                fmt_nf_plan(b, pool, decls, p, f)?;
            }
            f.write_str(")")
        }
        ExprView::TypeEqual(l, r) => fmt_bin_op("type-equal", l, r, b, pool, decls, f),

        // --- H ---
        ExprView::ReflectUnary { op, operand } => {
            fmt_unary_op(op.as_str(), operand, b, pool, decls, f)
        }
        ExprView::ImplicitQuery { kind, operand } => {
            write!(f, "(implicit-query {kind} ")?;
            fmt_expr(b, pool, decls, operand, f)?;
            f.write_str(")")
        }
        ExprView::EnumStructure { subject, query } => {
            write!(f, "(enum-structure {query} ")?;
            fmt_expr(b, pool, decls, subject, f)?;
            f.write_str(")")
        }
        ExprView::TypeKind { kind, operand } => {
            write!(f, "(type-kind {kind} ")?;
            fmt_expr(b, pool, decls, operand, f)?;
            f.write_str(")")
        }
        ExprView::TypeQualified { qualifier, operand } => {
            write!(f, "(type-qualified {qualifier} ")?;
            fmt_expr(b, pool, decls, operand, f)?;
            f.write_str(")")
        }
        ExprView::TypeLayout { query, operand } => {
            write!(f, "(type-layout {query} ")?;
            fmt_expr(b, pool, decls, operand, f)?;
            f.write_str(")")
        }
        ExprView::ObjectEdit { subject, operation } => {
            write!(f, "(object-edit {operation} ")?;
            fmt_expr(b, pool, decls, subject, f)?;
            f.write_str(")")
        }
        ExprView::ObjectQuery { subject, query } => {
            write!(f, "(object-query {query} ")?;
            fmt_expr(b, pool, decls, subject, f)?;
            f.write_str(")")
        }
        ExprView::TextQuery { subject, query } => {
            write!(f, "(text-query {query} ")?;
            fmt_expr(b, pool, decls, subject, f)?;
            f.write_str(")")
        }
        ExprView::TypeListIndex(l, i) => fmt_bin_op("type-list-index", l, i, b, pool, decls, f),
        ExprView::ListConcat(l, r) => fmt_bin_op("list-concat", l, r, b, pool, decls, f),
        ExprView::TypeHasField { subject, field } => {
            fmt_bin_op("type-has-field", subject, field, b, pool, decls, f)
        }
        ExprView::TypeFieldType { subject, field } => {
            fmt_bin_op("type-field-type", subject, field, b, pool, decls, f)
        }
        ExprView::StructFieldType { subject, field } => {
            fmt_bin_op("struct-field-type", subject, field, b, pool, decls, f)
        }
        ExprView::FieldPtr { pointer, field } => {
            fmt_bin_op("field-ptr", pointer, field, b, pool, decls, f)
        }
        ExprView::FieldValue { value, field } => {
            fmt_bin_op("field-value", value, field, b, pool, decls, f)
        }
        ExprView::ConstructStruct { fields } => {
            fmt_unary_op("construct-struct", fields, b, pool, decls, f)
        }
        ExprView::ConstructEnum { variant, fields } => {
            fmt_bin_op("construct-enum", variant, fields, b, pool, decls, f)
        }
        ExprView::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            f.write_str("(variant-field-type ")?;
            fmt_expr(b, pool, decls, subject, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, variant, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, field, f)?;
            f.write_str(")")
        }
        ExprView::ComptimeFieldEntry { value, field, ty } => {
            f.write_str("(comptime-field-entry ")?;
            fmt_expr(b, pool, decls, value, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, field, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, ty, f)?;
            f.write_str(")")
        }
        ExprView::EnumVariantFieldPtr {
            pointer,
            variant,
            field,
        } => {
            f.write_str("(enum-variant-field-ptr ")?;
            fmt_expr(b, pool, decls, pointer, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, variant, f)?;
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, field, f)?;
            f.write_str(")")
        }
        ExprView::CompileError(e) => fmt_unary_op("compile-error", e, b, pool, decls, f),
        ExprView::EmitDiagnostic(e) => fmt_unary_op("emit-diagnostic", e, b, pool, decls, f),
        ExprView::BuildNominal { kind, packet } => {
            fmt_unary_op(kind.as_str(), packet, b, pool, decls, f)
        }
        ExprView::PublishLocalDef { template, captures } => {
            f.write_str("(publish-local-def ")?;
            decls.fmt_decl(template, f)?;
            for (local, expr) in captures.iter() {
                write!(f, " ({local} ")?;
                fmt_expr(b, pool, decls, expr, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }

        // --- I ---
        ExprView::Predicate {
            kind,
            role,
            condition,
        } => {
            write!(f, "(predicate {kind}")?;
            if let Some(r) = role {
                write!(f, " (role {r})")?;
            }
            f.write_str(" ")?;
            fmt_expr(b, pool, decls, condition, f)?;
            f.write_str(")")
        }
        ExprView::MemoryViewRoot(root) => write!(f, "(mem-view-root {root})"),
        ExprView::MemoryViewEmpty => f.write_str("(mem-view-empty)"),
        ExprView::MemSpecUnary { op, operand } => {
            fmt_unary_op(op.as_str(), operand, b, pool, decls, f)
        }
        ExprView::MemRefCellView { target, range } => {
            f.write_str("(mem-ref-cell-view ")?;
            fmt_expr(b, pool, decls, target, f)?;
            if range.is_some() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, range, f)?;
            }
            f.write_str(")")
        }
        ExprView::MemViewUnion(views) => fmt_list_op("mem-view-union", views, b, pool, decls, f),
        ExprView::MemEffectAtomic { kind, view, target } => {
            write!(f, "(mem-effect {kind}")?;
            if view.is_some() {
                f.write_str(" (view ")?;
                fmt_expr(b, pool, decls, view, f)?;
                f.write_str(")")?;
            }
            if target.is_some() {
                f.write_str(" (target ")?;
                fmt_expr(b, pool, decls, target, f)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::MemEffectJoin(l, r) => fmt_bin_op("mem-effect-join", l, r, b, pool, decls, f),
        ExprView::MemSeparated(l, r) => fmt_bin_op("mem-separated", l, r, b, pool, decls, f),
        ExprView::MemSubView(l, r) => fmt_bin_op("mem-sub-view", l, r, b, pool, decls, f),
        ExprView::AssertReachability { value, targets } => {
            f.write_str("(assert-reachability ")?;
            fmt_expr(b, pool, decls, value, f)?;
            for t in targets.iter() {
                f.write_str(" ")?;
                fmt_expr(b, pool, decls, t, f)?;
            }
            f.write_str(")")
        }
        ExprView::QuoteExpr { fragment, ports } => {
            write!(f, "(quote-expr #{}", fragment.0)?;
            for p in ports.iter() {
                f.write_str(" (port ")?;
                fmt_sym(pool, p.port, f)?;
                if p.local != LocalIdx::NONE {
                    write!(f, " {}", p.local)?;
                }
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        ExprView::SpliceExpr { code, ports } => {
            f.write_str("(splice-expr ")?;
            fmt_expr(b, pool, decls, code, f)?;
            for p in ports.iter() {
                f.write_str(" (port ")?;
                fmt_sym(pool, p.port, f)?;
                write!(f, " {})", p.local)?;
            }
            f.write_str(")")
        }
        ExprView::Unknown(op, data) => write!(f, "(unknown-op {:#04x} {data:#x})", op.0),
    }
}

fn fmt_unary_op(
    name: &str,
    operand: ExprId,
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    write!(f, "({name} ")?;
    fmt_expr(b, pool, decls, operand, f)?;
    f.write_str(")")
}

fn fmt_bin_op(
    name: &str,
    left: ExprId,
    right: ExprId,
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    write!(f, "({name} ")?;
    fmt_expr(b, pool, decls, left, f)?;
    f.write_str(" ")?;
    fmt_expr(b, pool, decls, right, f)?;
    f.write_str(")")
}

fn fmt_list_op(
    name: &str,
    items: crate::ops::ExprSlice<'_>,
    b: BodyIrRef<'_>,
    pool: &SemanticPool,
    decls: &dyn DeclNameResolver,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    write!(f, "({name}")?;
    for e in items.iter() {
        f.write_str(" ")?;
        fmt_expr(b, pool, decls, e, f)?;
    }
    f.write_str(")")
}
