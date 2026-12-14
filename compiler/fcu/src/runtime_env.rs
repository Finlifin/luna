//! Recover the physical carriers of runtime holes from their declaring domains.
//! A local atom alone identifies storage, not whether to pass its address or value.

use semantic_pool::{TermData, ThreadId};

use crate::{Fcu, Sort, TermId};

pub fn quote_carrier(fcu: &Fcu, domain: TermId) -> TermId {
    let raw = match fcu.pool.view(domain) {
        TermData::Lift(inner) => inner,
        _ => domain,
    };
    if raw == TermId::ANY_TYPE
        || matches!(
            fcu.pool.view(raw),
            TermData::FieldType { .. } | TermData::AssociatedType { .. }
        )
    {
        TermId::TY_PTR_U8
    } else {
        raw
    }
}

/// Collect one carrier per referenced hole, in the same order for a specialized
/// body, its callers and drop glue. Global arguments need no physical slot.
pub fn collect_carried_runtime_holes(
    fcu: &Fcu,
    tid: ThreadId,
    term: TermId,
    out: &mut Vec<(u32, TermId)>,
) {
    let pool = &fcu.pool;
    let mut pending: smallvec::SmallVec<[TermId; 8]> = smallvec::smallvec![term];
    let mut seen = rustc_hash::FxHashSet::default();
    while let Some(term) = pending.pop() {
        if term.is_preinterned() || !seen.insert(term) {
            continue;
        }
        match pool.view(term) {
            TermData::Nominal { decl, args }
            | TermData::NormalForm {
                head: decl, args, ..
            } => {
                if let Some(sig) = fcu.decls.sigs.get(decl.0) {
                    // DeclSigData.type_params stores [sort, domain, default, name].
                    for (param, &arg) in pool
                        .extra_slice(sig.type_params)
                        .chunks_exact(4)
                        .zip(args.iter())
                    {
                        if param[0] == Sort::Runtime as u32
                            && let TermData::Hole {
                                index,
                                sort: Sort::Runtime,
                            } = pool.view(arg)
                            && !out.iter().any(|&(h, _)| h == u32::from(index))
                        {
                            let domain =
                                semantic_pool::subst_term(pool, tid, TermId(param[1]), 0, &args);
                            out.push((u32::from(index), quote_carrier(fcu, domain)));
                        }
                    }
                }
                pending.extend(args);
            }
            TermData::Tuple(elems) | TermData::ValTuple(elems) => pending.extend(elems),
            TermData::Record(fields) | TermData::ValRecord(fields) => {
                for (_, fty) in fields {
                    pending.push(fty);
                }
            }
            TermData::ValNominal { ty, fields, .. } => {
                pending.push(ty);
                pending.extend(fields);
            }
            TermData::ValListConcat { ty, parts } => {
                pending.push(ty);
                pending.extend(parts);
            }
            TermData::ValOptional { ty, value } => {
                pending.push(ty);
                if let Some(v) = value {
                    pending.push(v);
                }
            }
            TermData::ValError { ty, label, value } => {
                pending.push(ty);
                if let Some(l) = label {
                    pending.push(l);
                }
                pending.push(value);
            }
            TermData::Optional(inner)
            | TermData::Pointer(inner)
            | TermData::Lift(inner)
            | TermData::RuntimeField { base: inner, .. }
            | TermData::RefinedTrait { base: inner, .. }
            | TermData::Computation { result: inner, .. } => pending.push(inner),
            TermData::ErrorResult { errors, result } => {
                pending.extend(errors);
                pending.push(result);
            }
            TermData::DeferredErrorResult { errors, result, .. } => {
                pending.push(errors);
                pending.push(result);
            }
            _ => {}
        }
    }
}
