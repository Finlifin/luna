//! Volatile access through published bodies affects both LLVM attributes and
//! the caller's cached artifact, even when the callee ABI is unchanged.
use fcu::{DeclId, DeclKind, Fcu, SymId, TermId};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::TermData;

use crate::unit::IirUnit;

#[derive(Default)]
pub(crate) struct VolatileBodies(FxHashSet<DeclId>);

impl VolatileBodies {
    pub(crate) fn collect<'a>(fcu: &Fcu, units: impl IntoIterator<Item = &'a IirUnit>) -> Self {
        let mut pending: Vec<_> = units
            .into_iter()
            .flat_map(|unit| unit.callees.iter().map(|key| key.decl))
            .collect();
        let mut callers = FxHashMap::<DeclId, Vec<DeclId>>::default();
        let mut scanned = FxHashSet::default();
        let mut sources = Vec::new();
        while let Some(decl) = pending.pop() {
            if !scanned.insert(decl) {
                continue;
            }
            if scan(fcu, decl, |callee| {
                callers.entry(callee).or_default().push(decl);
                pending.push(callee);
            }) {
                sources.push(decl);
            }
        }

        // Propagate positive evidence only after discovering all reverse
        // edges. A back edge during discovery cannot prove a clean body.
        let mut volatile = FxHashSet::default();
        while let Some(decl) = sources.pop() {
            if volatile.insert(decl)
                && let Some(parents) = callers.remove(&decl)
            {
                sources.extend(parents);
            }
        }
        Self(volatile)
    }

    pub(crate) fn any_callee(&self, unit: &IirUnit) -> bool {
        unit.callees.iter().any(|key| self.0.contains(&key.decl))
    }
}

fn scan(fcu: &Fcu, decl: DeclId, mut visit: impl FnMut(DeclId)) -> bool {
    let body_handle = fcu.decls.bodies.get(decl.0);
    let Some(body) = fcu.body_store.get(body_handle) else {
        return false;
    };
    for loc in &body.locals {
        let core = match fcu.pool.view(loc.ty.core) {
            TermData::Pointer(inner) => inner,
            _ => loc.ty.core,
        };
        if term_contains_volatile(fcu, core) {
            return true;
        }
    }
    for i in 0..body.ops.len() {
        let eid = body_ir::ExprId(i as u32);
        match body.expr_view(eid) {
            body_ir::ExprView::StaticAddress(d) if fcu.decls.is_static_volatile(d) => {
                return true;
            }
            body_ir::ExprView::ReadPtr(p) | body_ir::ExprView::WritePtr { pointer: p, .. } => {
                if let TermData::Pointer(inner) = fcu.pool.view(body.ty(p).core)
                    && term_contains_volatile(fcu, inner)
                {
                    return true;
                }
            }
            body_ir::ExprView::PtrField {
                declaration, index, ..
            }
            | body_ir::ExprView::Field {
                declaration, index, ..
            } => {
                if let Some(d) = declaration.get()
                    && fcu.decls.is_field_volatile(&fcu.pool, d, index)
                {
                    return true;
                }
            }
            body_ir::ExprView::Intrinsic { variant, .. } => {
                let canon = fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                let op_short = canon.rsplit('.').next().unwrap_or(canon);
                if matches!(op_short, "volatile_read" | "volatile_write") {
                    return true;
                }
            }

            body_ir::ExprView::Function(target) => visit(target),
            body_ir::ExprView::ComptimeValue(tr) => {
                if let TermData::ValFunction { decl: target, .. } = fcu.pool.view(tr.core) {
                    visit(target);
                }
            }
            _ => {}
        }
    }
    false
}

/// Walk by-value components, stopping at pointer boundaries.
pub(crate) fn term_contains_volatile(fcu: &Fcu, ty: TermId) -> bool {
    let mut pending = vec![ty];
    let mut seen = FxHashSet::default();
    while let Some(term) = pending.pop() {
        if !seen.insert(term) {
            continue;
        }
        match fcu.pool.view(term) {
            TermData::Nominal { decl, args } => {
                if fcu.decls.has_any_volatile_field(&fcu.pool, decl) {
                    return true;
                }
                if let Some(hdr) = fcu.decls.nominals.get(decl.0)
                    && matches!(
                        hdr.kind,
                        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
                    )
                {
                    let args: Vec<_> = args.into_iter().collect();
                    for field in fcu.pool.extra_slice(hdr.fields).chunks_exact(2) {
                        let raw = TermId(field[1]);
                        pending.push(match fcu.pool.view(raw) {
                            TermData::Bound { index, .. } => {
                                args.get(index as usize).copied().unwrap_or(raw)
                            }
                            _ => raw,
                        });
                    }
                }
            }
            TermData::Optional(inner) => pending.push(inner),
            TermData::Tuple(items) => pending.extend(items),
            TermData::NormalForm { args, .. } => pending.extend(args),
            _ => {}
        }
    }
    false
}

/// Returns `true` when every by-value component of `ty` is provably pure immutable data
/// (primitives other than `Continuation`, fixed arrays, tuples, records, SIMD vectors,
/// optionals, and error results composed solely of those).
///
/// Fails closed (`false`) on all nominal types (including `Atomic*`, `Mutex`, `RwLock`,
/// `OnceLock`, volatile nominals, and user-defined interior-mutable structs) as well as
/// `MaybeUninit`/`ManuallyDrop`, pointers, closures, and trait objects, avoiding any
/// library-name special cases (`AGENTS.md` §5, DR-0016).
pub(crate) fn term_is_provably_pure_immutable_data(fcu: &Fcu, ty: TermId) -> bool {
    let mut pending = vec![ty];
    let mut seen = FxHashSet::default();
    while let Some(term) = pending.pop() {
        if !seen.insert(term) {
            continue;
        }
        match fcu.pool.view(term) {
            TermData::Primitive(p) if p != semantic_pool::Primitive::Continuation => {}
            TermData::ValInt(_)
            | TermData::ValBool(_)
            | TermData::ValChar(_)
            | TermData::ValUnit
            | TermData::ValFloat16(_)
            | TermData::ValBFloat16(_)
            | TermData::ValFloat32(_)
            | TermData::ValFloat64(_)
            | TermData::ValDecimal(_)
            | TermData::ValBitVec(_)
            | TermData::ValString(_)
            | TermData::ValSymbol(_) => {}
            TermData::ValTuple(items) => pending.extend(items),
            TermData::ValListConcat { parts, .. } => pending.extend(parts),
            TermData::Optional(inner)
            | TermData::Lift(inner)
            | TermData::Computation { result: inner, .. } => pending.push(inner),
            TermData::ErrorResult { errors, result } => {
                pending.push(result);
                pending.extend(errors);
            }
            TermData::Tuple(items) => pending.extend(items),
            TermData::Record(fields) => pending.extend(fields.into_iter().map(|(_, t)| t)),
            TermData::NormalForm { head, args, .. }
                if matches!(
                    crate::lower::classify_builtin_nf_head(fcu, head),
                    Some(
                        crate::lower::BuiltinNfLayoutKind::Array
                            | crate::lower::BuiltinNfLayoutKind::Tuple
                            | crate::lower::BuiltinNfLayoutKind::SimdStorage
                    )
                ) =>
            {
                pending.extend(args);
            }
            _ => return false,
        }
    }
    true
}

/// Returns `true` when `static` declaration `decl` of storage type `pointee_term` is provably
/// pure immutable data eligible for LLVM `constant` (`.rodata`) emission (DR-0016).
pub(crate) fn static_is_rodata_constant(fcu: &Fcu, decl: DeclId, pointee_term: TermId) -> bool {
    !fcu.decls.is_mutable_static(decl)
        && !fcu.decls.is_static_volatile(decl)
        && !term_contains_volatile(fcu, pointee_term)
        && term_is_provably_pure_immutable_data(fcu, pointee_term)
}
