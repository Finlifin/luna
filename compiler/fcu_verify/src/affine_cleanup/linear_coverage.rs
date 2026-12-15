//! Coverage of the inputs that carry a linear obligation on let-else failure.
//!
//! Specialize all alternatives together. A column marked Linear ranges only
//! over values carrying a resource. Its siblings still range over *all*
//! values, since a mismatch in any sibling discards the whole product.
use super::{AffineChecker, is_linear_with_proven_rigids, pattern_is_irrefutable};
use body_ir::{ExprId, ExprView, PatId, PatView};
use fcu::TermId;
use semantic_pool::TermData;

#[derive(Clone, Copy, PartialEq)]
enum Domain {
    All,
    Linear,
}

#[derive(Clone, Copy)]
enum Case {
    Product,
    Variant(fcu::DeclId, u32),
    Present,
    Absent,
    Result(Option<TermId>),
    Bool(bool),
    Opaque,
}

type Row = Vec<PatId>;

impl Case {
    // Keep each candidate's remaining columns together. Taking the union of
    // columns independently would incorrectly accept (true,true) or (false,false).
    fn specialize(
        self,
        body: body_ir::BodyIrRef<'_>,
        pool: &semantic_pool::SemanticPool,
        rows: &[Row],
        arity: usize,
        budget: &mut usize,
    ) -> Option<Vec<Row>> {
        *budget = budget.checked_sub(rows.len().checked_mul(arity + rows[0].len())?)?;
        let mut specialized = Vec::new();
        for row in rows {
            let mut sub = Vec::new();
            if row[0].is_none() {
                sub.resize(arity, PatId::NONE);
            } else {
                match (self, body.pat_view(row[0])) {
                    (Case::Product, PatView::Tuple(fs) | PatView::Record { fields: fs, .. }) => {
                        sub.extend(fs.iter())
                    }
                    (Case::Product, PatView::AnonRecord(fs)) => {
                        sub.extend(fs.iter().map(|(_, p)| p))
                    }
                    (
                        Case::Variant(d, i),
                        PatView::Variant {
                            declaration,
                            index,
                            fields,
                        },
                    ) if (d, i) == (declaration, index) => sub.extend(fields.iter()),
                    (Case::Variant(d, i), PatView::VariantUnit { declaration, index })
                        if (d, i) == (declaration, index) => {}
                    (Case::Present, PatView::OptionalPresent(p)) => sub.push(p),
                    (Case::Absent, PatView::OptionalAbsent) => {}
                    (Case::Result(tag), PatView::ErrorResult { label, inner })
                        if label.get() == tag
                            || (tag.is_some() && label.get() == Some(TermId::ANY_TYPE)) =>
                    {
                        sub.push(inner)
                    }
                    (Case::Bool(b), PatView::LitInline(body_ir::PatInlineLit::Bool(v)))
                        if b == v => {}
                    (Case::Bool(b), PatView::LitTerm(t)) if matches!(pool.view(t), TermData::ValBool(v) if b == v) =>
                        {}
                    _ => continue,
                }
                if sub.len() != arity {
                    continue;
                }
            }
            sub.extend_from_slice(&row[1..]);
            specialized.push(sub);
        }
        Some(specialized)
    }
}

impl AffineChecker<'_, '_> {
    pub(super) fn unmatched_pattern_discards_linear(
        &self,
        pat: PatId,
        ty: TermId,
        guard: ExprId,
    ) -> bool {
        if !self.carries_linear(ty) {
            return false;
        }
        if guard.is_some() && !matches!(self.body.expr_view(guard), ExprView::LitBool(true)) {
            return true;
        }
        let mut budget = 65_536;
        !self.covers_inputs(&[(ty, Domain::Linear)], &[vec![pat]], &mut budget, 0)
    }

    fn carries_linear(&self, ty: TermId) -> bool {
        is_linear_with_proven_rigids(self.pt.fcu, ty, &self.proven_linear_rigids, 0)
    }

    // A failed proof cannot authorize discarding a resource. Bound both
    // nested decomposition and expansion of correlated or-patterns.
    fn covers_inputs(
        &self,
        columns: &[(TermId, Domain)],
        rows: &[Row],
        budget: &mut usize,
        depth: usize,
    ) -> bool {
        if rows.is_empty() {
            return false;
        }
        if columns.is_empty() {
            return true;
        }
        if depth >= 128 {
            return false;
        }
        let mut expanded = Vec::new();
        for row in rows {
            let mut pending = vec![row[0]];
            while let Some(pat) = pending.pop() {
                let Some(left) = budget.checked_sub(row.len()) else {
                    return false;
                };
                *budget = left;
                let head = if pat.is_none() {
                    PatId::NONE
                } else {
                    match self.body.pat_view(pat) {
                        PatView::Wild | PatView::Unit => PatId::NONE,
                        PatView::Observe { inner, .. }
                        | PatView::Binding { inner, .. }
                        | PatView::Remap { pattern: inner, .. } => {
                            pending.push(inner);
                            continue;
                        }
                        PatView::Or(alts) => {
                            pending.extend(alts.iter());
                            continue;
                        }
                        PatView::Guard { pattern, condition } => {
                            if matches!(self.body.expr_view(condition), ExprView::LitBool(true)) {
                                pending.push(pattern);
                            }
                            continue;
                        }
                        PatView::Then { first, value, next } => {
                            if self.covers_inputs(
                                &[(self.body.ty(value).core, Domain::All)],
                                &[vec![next]],
                                budget,
                                depth + 1,
                            ) {
                                pending.push(first);
                            }
                            continue;
                        }
                        _ => pat,
                    }
                };
                if head.is_none()
                    && row[1..]
                        .iter()
                        .all(|p| p.is_none() || pattern_is_irrefutable(self.body, *p))
                {
                    return true;
                }
                let mut alt = row.clone();
                alt[0] = head;
                expanded.push(alt);
            }
        }
        if expanded.is_empty() {
            return false;
        }
        let (ty, domain) = columns[0];
        let fcu = self.pt.fcu;
        let mut check = |case: Case, fields: &[TermId], intrinsic: bool| {
            let Some(specialized) =
                case.specialize(self.body, &fcu.pool, &expanded, fields.len(), budget)
            else {
                return false;
            };
            let mut next: Vec<_> = fields.iter().map(|&ft| (ft, Domain::All)).collect();
            next.extend_from_slice(&columns[1..]);
            if domain == Domain::All || intrinsic {
                return self.covers_inputs(&next, &specialized, budget, depth + 1);
            }
            // Structural linearity is the union of products in which at
            // least one field carries a live obligation.
            for (i, &ft) in fields.iter().enumerate() {
                if self.carries_linear(ft) {
                    next[i].1 = Domain::Linear;
                    if !self.covers_inputs(&next, &specialized, budget, depth + 1) {
                        return false;
                    }
                    next[i].1 = Domain::All;
                }
            }
            true
        };
        if expanded.iter().all(|row| row[0].is_none()) {
            return check(Case::Opaque, &[], true);
        }
        match fcu.pool.view(ty) {
            TermData::Optional(t) => {
                check(Case::Present, &[t], false) && check(Case::Absent, &[], false)
            }
            TermData::ErrorResult { errors, result } => {
                check(Case::Result(None), &[result], false)
                    && errors
                        .iter()
                        .all(|&e| check(Case::Result(Some(e)), &[e], false))
            }
            TermData::DeferredErrorResult { errors, result } => {
                if !check(Case::Result(None), &[result], false) {
                    return false;
                }
                // A deferred row can still contain concrete portions. Keep
                // their labels distinct and require coverage of any open tail.
                let mut pending = vec![errors];
                while let Some(part) = pending.pop() {
                    let labels = match fcu.pool.view(part) {
                        TermData::ValTuple(ts) | TermData::Tuple(ts) => ts,
                        TermData::ValNominal {
                            variant: None,
                            fields,
                            ..
                        } => fields,
                        TermData::ValListConcat { parts, .. } => {
                            pending.extend(parts.iter().copied());
                            continue;
                        }
                        _ => {
                            if !check(
                                Case::Result(Some(TermId::ANY_TYPE)),
                                &[TermId::ANY_TYPE],
                                true,
                            ) {
                                return false;
                            }
                            continue;
                        }
                    };
                    if !labels
                        .iter()
                        .all(|&e| check(Case::Result(Some(e)), &[e], false))
                    {
                        return false;
                    }
                }
                true
            }
            TermData::Nominal { decl, args } => {
                let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                    return false;
                };
                let direct = fcu.protocols.linear_trait.is_some_and(|lt| {
                    crate::provider::satisfies_trait_in_env(
                        fcu,
                        lt,
                        ty,
                        None,
                        &self.proven_copy_rigids,
                        &self.proven_linear_rigids,
                    )
                });
                if matches!(hdr.kind, fcu::DeclKind::Enum | fcu::DeclKind::SyntheticEnum) {
                    let Some((&count, mut words)) =
                        fcu.pool.extra_slice(hdr.variants).split_first()
                    else {
                        return false;
                    };
                    for i in 0..count {
                        let Some(&n) = words.get(2) else {
                            return false;
                        };
                        let end = 3 + 2 * n as usize;
                        let Some(payload) = words.get(3..end) else {
                            return false;
                        };
                        let fields: Vec<_> = payload
                            .chunks_exact(2)
                            .map(|pair| {
                                let raw = TermId(pair[1]);
                                if args.is_empty() {
                                    raw
                                } else {
                                    semantic_pool::subst_term(&fcu.pool, self.pt.tid, raw, 0, &args)
                                }
                            })
                            .collect();
                        if !check(Case::Variant(decl, i), &fields, direct) {
                            return false;
                        }
                        words = &words[end..];
                    }
                    true
                } else {
                    let fields: Vec<_> = self
                        .extract_aggregate_field_tys(ty)
                        .0
                        .iter()
                        .map(|&(_, t)| t)
                        .collect();
                    check(Case::Product, &fields, direct || fields.is_empty())
                }
            }
            _ if ty == TermId::BOOL => {
                check(Case::Bool(true), &[], true) && check(Case::Bool(false), &[], true)
            }
            _ => {
                let fields: Vec<_> = self
                    .extract_aggregate_field_tys(ty)
                    .0
                    .iter()
                    .map(|&(_, t)| t)
                    .collect();
                if fields.is_empty() {
                    check(Case::Opaque, &[], true)
                } else {
                    check(Case::Product, &fields, false)
                }
            }
        }
    }
}
