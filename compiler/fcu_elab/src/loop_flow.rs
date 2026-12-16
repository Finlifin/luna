//! Normal exits of a loop after label resolution and elaboration.
//! A loop has no value channel. Only a reachable break to its own label
//! can give it a normal successor.

use body_ir::{
    BodyIrBuilder, ExprId, ExprSlice, ExprView as E, LocalIdx, PatId, PatInlineLit, PatSlice,
    PatView as P, TermId,
};

pub(super) fn result_type(body: &BodyIrBuilder, root: ExprId, target: LocalIdx) -> TermId {
    let mut scan = Scan {
        body,
        target,
        budget: 16384,
    };
    if scan.flow(root, 0).exits {
        TermId::VOID
    } else {
        TermId::NEVER
    }
}

#[derive(Clone, Copy)]
struct Flow {
    /// A path may break to the loop under analysis.
    exits: bool,
    /// A path may reach the next expression in the current sequence.
    falls_through: bool,
}

const NEXT: Flow = Flow {
    exits: false,
    falls_through: true,
};

const STOP: Flow = Flow {
    exits: false,
    falls_through: false,
};

const UNKNOWN: Flow = Flow {
    exits: true,
    falls_through: true,
};

impl Flow {
    fn either(self, other: Self) -> Self {
        Self {
            exits: self.exits || other.exits,
            falls_through: self.falls_through || other.falls_through,
        }
    }
}

struct Scan<'a> {
    body: &'a BodyIrBuilder,
    target: LocalIdx,
    budget: usize,
}

impl Scan<'_> {
    fn sequence(&mut self, ids: impl Iterator<Item = ExprId>, depth: usize) -> Flow {
        for id in ids {
            let flow = self.flow(id, depth);
            if flow.exits || !flow.falls_through {
                return flow;
            }
        }
        NEXT
    }

    fn flow(&mut self, id: ExprId, depth: usize) -> Flow {
        if id.is_none() {
            return NEXT;
        }
        if depth >= 128 || self.budget == 0 {
            return UNKNOWN;
        }
        self.budget -= 1;
        let d = depth + 1;
        let body = self.body;
        let mut flow = match body.expr_view(id) {
            E::Break(label) => Flow {
                exits: label == self.target,
                falls_through: false,
            },
            E::Continue(_) => STOP,
            E::Return(value) => Flow {
                falls_through: false,
                ..self.flow(value, d)
            },
            E::Loop { body: inner, .. } => {
                // A break of the inner loop can reach the following statement.
                // Its already computed type accounts for those local jumps.
                Flow {
                    exits: self.flow(inner, d).exits,
                    falls_through: true,
                }
            }
            E::Block { statements, result } | E::CallPrep { statements, result } => {
                self.sequence(statements.iter().chain([result]), d)
            }
            E::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition_flow = self.flow(condition, d);
                if condition_flow.exits || !condition_flow.falls_through {
                    return condition_flow;
                }
                match truth(body, condition, 0) {
                    Some(true) => self.flow(then_branch, d),
                    Some(false) => self.flow(else_branch, d),
                    None => self.flow(then_branch, d).either(self.flow(else_branch, d)),
                }
            }
            E::And(left, right) | E::Or(left, right) => {
                let first = self.flow(left, d);
                if first.exits || !first.falls_through {
                    return first;
                }
                let short = matches!(body.expr_view(id), E::Or(..));
                match truth(body, left, 0) {
                    Some(b) if b == short => NEXT,
                    Some(_) => self.flow(right, d),
                    None => NEXT.either(self.flow(right, d)),
                }
            }
            E::Match {
                value, arms_raw, ..
            } => {
                let subject = self.flow(value, d);
                if subject.exits || !subject.falls_through {
                    return subject;
                }
                let mut paths = STOP;
                for arm in E::match_arms(arms_raw) {
                    if !pure(body, arm.pattern, 0) {
                        return UNKNOWN;
                    }
                    let matched = pattern(body, value, arm.pattern, 0);
                    if matched == Decision::No {
                        continue;
                    }
                    let guard = self.flow(arm.guard, d);
                    if guard.exits {
                        return UNKNOWN;
                    }
                    let passes = if arm.guard.is_none() {
                        Some(true)
                    } else {
                        truth(body, arm.guard, 0)
                    };
                    if guard.falls_through && passes != Some(false) {
                        paths = paths.either(self.flow(arm.body, d));
                    }
                    if matched == Decision::Yes && (!guard.falls_through || passes == Some(true)) {
                        return paths;
                    }
                }
                paths.either(NEXT)
            }
            E::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let exits = !pure(body, pattern, 0)
                    || [value, guard, otherwise]
                        .into_iter()
                        .any(|e| self.flow(e, d).exits);
                Flow {
                    exits,
                    falls_through: true,
                }
            }
            E::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let exits = self.flow(computation, d).exits
                    || handlers.iter().any(|handler| {
                        handler.arms().any(|arm| {
                            !pure(body, arm.pattern, 0)
                                || self.flow(arm.guard, d).exits
                                || self.flow(arm.body, d).exits
                        })
                    });
                Flow {
                    exits,
                    falls_through: true,
                }
            }
            E::Predicate { condition, .. } => Flow {
                exits: self.flow(condition, d).exits,
                falls_through: true,
            },
            E::EffectComputation { body: value, .. }
            | E::EffectRun {
                computation: value, ..
            }
            | E::EffectResume(value)
            | E::ErrorConvert { value, .. }
            | E::BitSlice { value, .. }
            | E::Let { value, .. }
            | E::AssignLocal { value, .. }
            | E::AssignPlace { value, .. }
            | E::BitAssign { value, .. }
            | E::Discard(value)
            | E::UnsafeScope(value)
            | E::Not(value)
            | E::IntNeg(value)
            | E::FloatNeg(value)
            | E::OptionalPresent(value)
            | E::AddressOf(value)
            | E::ReadPtr(value)
            | E::PtrField { pointer: value, .. }
            | E::PtrAnonField { pointer: value, .. }
            | E::Field { value, .. }
            | E::AnonField { value, .. }
            | E::NamedField { value, .. }
            | E::UnaryConv { operand: value, .. } => self.flow(value, d),
            E::IntBinary { left, right, .. }
            | E::FloatBinary { left, right, .. }
            | E::BitIndex(left, right)
            | E::BitEq(left, right)
            | E::BitConcat(left, right)
            | E::ScalarEq(left, right)
            | E::ScalarLe(left, right)
            | E::ScalarLt(left, right)
            | E::ScalarGt(left, right)
            | E::ScalarGe(left, right) => self.sequence([left, right].into_iter(), d),
            E::Tuple(fields)
            | E::Array(fields)
            | E::AnonRecord(fields)
            | E::Record { fields, .. }
            | E::Variant { fields, .. }
            | E::Intrinsic { inputs: fields, .. }
            | E::EffectRequest {
                arguments: fields, ..
            } => self.sequence(fields.iter(), d),
            E::BitUpdate {
                value, selections, ..
            } => self.sequence([value].into_iter().chain(selections.operands()), d),
            E::BitWritePtr {
                pointer,
                value,
                selections,
            } => self.sequence([pointer, value].into_iter().chain(selections.operands()), d),
            E::WritePtr { pointer, value } => Flow {
                exits: self.flow(pointer, d).exits || self.flow(value, d).exits,
                falls_through: true,
            },
            E::CallSimple { callee, arguments } => {
                self.sequence([callee].into_iter().chain(arguments.iter()), d)
            }
            E::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                // Labelled arguments may have a separate evaluation plan.
                let exits = [callee]
                    .into_iter()
                    .chain(arguments.iter().map(|a| a.value))
                    .chain(env_arguments.iter())
                    .any(|e| self.flow(e, d).exits);
                Flow {
                    exits,
                    falls_through: true,
                }
            }
            E::Unit
            | E::LitBool(_)
            | E::LitChar(_)
            | E::LitI64(_)
            | E::LitU64(_)
            | E::LitStr(_)
            | E::LitF16(_)
            | E::LitBf16(_)
            | E::LitF32(_)
            | E::LitF64(_)
            | E::LitPendingNum { .. }
            | E::LitTerm(_)
            | E::LitSym(_)
            | E::Function(_)
            | E::Local(_)
            | E::OptionalAbsent
            | E::VariantUnit { .. }
            | E::TraitMethod { .. }
            | E::AssociatedValue { .. }
            | E::FunctionInstance { .. }
            | E::StaticAddress(_)
            | E::TypeValue(_)
            | E::ComptimeValue(_)
            | E::StagedValue(_) => NEXT,
            // Unknown forms may contain jumps.
            _ => UNKNOWN,
        };
        if body.expr_ty(id).core == TermId::NEVER {
            flow.falls_through = false;
        }
        flow
    }
}

fn truth(body: &BodyIrBuilder, id: ExprId, depth: usize) -> Option<bool> {
    if depth >= 64 || id.is_none() {
        return None;
    }
    let eval = |x| truth(body, x, depth + 1);
    match body.expr_view(id) {
        E::LitBool(b) => Some(b),
        E::Not(x) => Some(!eval(x)?),
        E::And(a, b) => Some(eval(a)? && eval(b)?),
        E::Or(a, b) => Some(eval(a)? || eval(b)?),
        _ => None,
    }
}

#[derive(PartialEq)]
enum Decision {
    Yes,
    No,
    Maybe,
}

fn fields(
    body: &BodyIrBuilder,
    values: ExprSlice<'_>,
    pats: PatSlice<'_>,
    depth: usize,
) -> Decision {
    if values.len() != pats.len() {
        return Decision::Maybe;
    }
    let mut result = Decision::Yes;
    for (value, pat) in values.iter().zip(pats.iter()) {
        match pattern(body, value, pat, depth + 1) {
            Decision::Yes => (),
            Decision::Maybe => result = Decision::Maybe,
            other => return other,
        }
    }
    result
}

fn pattern(body: &BodyIrBuilder, value: ExprId, pat: PatId, depth: usize) -> Decision {
    use Decision::*;
    if depth >= 64 {
        return Maybe;
    }
    if pat.is_none() {
        return Yes;
    }
    let test = |b| if b { Yes } else { No };
    match (body.pat_view(pat), body.expr_view(value)) {
        (P::Wild, _) | (P::Unit, E::Unit) => Yes,
        (P::Binding { inner, .. } | P::Observe { inner, .. }, _) => {
            pattern(body, value, inner, depth + 1)
        }
        (P::LitInline(PatInlineLit::Bool(a)), E::LitBool(b)) => test(a == b),
        (P::LitInline(PatInlineLit::Char(a)), E::LitChar(b)) => test(a == b),
        (P::LitInline(PatInlineLit::I32(a)), E::LitI64(b)) => test(i64::from(a) == b),
        (P::LitInline(PatInlineLit::U32(a)), E::LitU64(b)) => test(u64::from(a) == b),
        // Nominal record patterns use declaration-ordered tuple projections.
        (P::Tuple(p), E::Tuple(v) | E::Record { fields: v, .. }) => fields(body, v, p, depth),
        (
            P::Record {
                declaration: a,
                fields: p,
            },
            E::Record {
                declaration: b,
                fields: v,
            },
        ) if a == b => fields(body, v, p, depth),
        (
            P::VariantUnit {
                declaration: a,
                index: i,
            },
            E::VariantUnit {
                declaration: b,
                index: j,
            }
            | E::Variant {
                declaration: b,
                index: j,
                ..
            },
        ) if a == b => test(i == j),
        (
            P::Variant {
                declaration: a,
                index: i,
                fields: p,
            },
            E::Variant {
                declaration: b,
                index: j,
                fields: v,
            },
        ) if a == b => {
            if i == j {
                fields(body, v, p, depth)
            } else {
                No
            }
        }
        (
            P::Variant {
                declaration: a,
                index: i,
                ..
            },
            E::VariantUnit {
                declaration: b,
                index: j,
            },
        ) if a == b && i != j => No,
        _ => Maybe,
    }
}

// Patterns containing guards or transformations can themselves transfer
// control. Never rule them out on the strength of the final pattern alone.
fn pure(body: &BodyIrBuilder, pat: PatId, depth: usize) -> bool {
    if pat.is_none() {
        return true;
    }
    if depth >= 64 {
        return false;
    }
    let nested = |p| pure(body, p, depth + 1);
    match body.pat_view(pat) {
        P::Wild
        | P::Unit
        | P::OptionalAbsent
        | P::VariantUnit { .. }
        | P::LitInline(_)
        | P::LitTerm(_)
        | P::LitPending { .. } => true,
        P::OptionalPresent(inner)
        | P::Binding { inner, .. }
        | P::Observe { inner, .. }
        | P::ErrorResult { inner, .. } => nested(inner),
        P::Tuple(parts)
        | P::Record { fields: parts, .. }
        | P::Variant { fields: parts, .. }
        | P::Or(parts) => parts.iter().all(nested),
        _ => false,
    }
}
