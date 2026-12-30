//! Concrete effects that constrain LLVM attributes after monomorphization.
//!
//! Keep these edges separate from the termination graph. This conservative
//! scan covers the whole emitted body, including lifted code, and includes
//! self calls even when their termination was proved.

use body_ir::{EffectAbi, IntegerOp};
use fcu::{DeclId, Fcu, MemoryEffect, SymId, TermId};
use rustc_hash::FxHashMap;
use semantic_pool::TermData;

use crate::concrete_calls::{Instance, instance};
use crate::llvm_emit::unwrap_value_term;
use crate::unit::{IirId, IirInstView, IirOp, IirUnit};

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Safety: u8 {
        const TRAP = 1;
        const OPAQUE = 2;
        const FREE = 4;
        const SYNC = 8;
        const ARG_READ = 16;
        const ARG_WRITE = 32;
        const OTHER_READ = 64;
        const UNKNOWN_MEMORY = Self::ARG_READ.bits() | Self::ARG_WRITE.bits() | Self::OTHER_READ.bits();
    }
}

impl Safety {
    fn memory(effect: MemoryEffect) -> Self {
        match effect {
            MemoryEffect::None => Self::empty(),
            MemoryEffect::ArgMemRead => Self::ARG_READ,
            MemoryEffect::ArgMemReadWrite => Self::ARG_READ | Self::ARG_WRITE,
            MemoryEffect::ReadOnly => Self::ARG_READ | Self::OTHER_READ,
            MemoryEffect::Unknown => Self::UNKNOWN_MEMORY,
        }
    }

    pub(crate) fn memory_effect(self) -> MemoryEffect {
        match (
            self.contains(Self::ARG_WRITE),
            self.contains(Self::OTHER_READ),
        ) {
            (true, true) => MemoryEffect::Unknown,
            (true, false) => MemoryEffect::ArgMemReadWrite,
            (false, true) => MemoryEffect::ReadOnly,
            (false, false) if self.contains(Self::ARG_READ) => MemoryEffect::ArgMemRead,
            _ => MemoryEffect::None,
        }
    }
}

#[derive(Default)]
struct Local {
    // The root's own declared behavior is checked separately by the emitter.
    common: Safety,
    as_callee: Safety,
    targets: Vec<usize>,
}

pub(crate) fn analyze(
    fcu: &Fcu,
    units: &[IirUnit],
    by_key: &FxHashMap<Instance, usize>,
    by_symbol: &FxHashMap<&str, usize>,
    roots: impl IntoIterator<Item = usize>,
) -> Vec<Option<Safety>> {
    solve(units.len(), roots, |idx| {
        scan(fcu, &units[idx], by_key, by_symbol)
    })
}

/// Iterative Tarjan traversal. A unit is scanned once, even if every caller
/// lives in a different CGU. The frontier owns only unresolved edge lists.
/// Completed components expose a single union to all their callers.
fn solve(
    count: usize,
    roots: impl IntoIterator<Item = usize>,
    mut scan: impl FnMut(usize) -> Local,
) -> Vec<Option<Safety>> {
    struct Frame {
        slot: usize,
        low: usize,
        next_edge: usize,
    }
    let mut active = Vec::<(usize, Local)>::new();
    let mut frames = Vec::<Frame>::new();
    let mut slots = vec![usize::MAX; count];
    let mut result = vec![None; count];
    let mut inherited = vec![Safety::empty(); count];

    for root in roots {
        if result[root].is_some() {
            continue;
        }
        let mut discover = Some(root);
        loop {
            if let Some(i) = discover.take() {
                let slot = active.len();
                slots[i] = slot;
                active.push((i, scan(i)));
                frames.push(Frame {
                    slot,
                    low: slot,
                    next_edge: 0,
                });
            }
            let Some(frame) = frames.last_mut() else {
                break;
            };
            if let Some(&j) = active[frame.slot].1.targets.get(frame.next_edge) {
                frame.next_edge += 1;
                if slots[j] == usize::MAX {
                    discover = Some(j);
                } else if result[j].is_none() {
                    frame.low = frame.low.min(slots[j]);
                }
                continue;
            }
            let frame = frames.pop().unwrap();
            if let Some(parent) = frames.last_mut() {
                parent.low = parent.low.min(frame.low);
            }
            if frame.low != frame.slot {
                continue;
            }
            // Every member reaches every other member. A private callee
            // effect counts for the root only when another member supplies
            // it as well. Edges inside this component have empty inherited
            // facts until the entire component is resolved.
            let component = &active[frame.slot..];
            let mut common = Safety::empty();
            let mut extra = Safety::empty();
            for (_, local) in component {
                common |= local.common | (extra & local.as_callee);
                extra |= local.as_callee;
                for &to in &local.targets {
                    common |= inherited[to];
                }
            }
            for (i, local) in component {
                result[*i] = Some(common | (extra - local.as_callee));
                inherited[*i] = common | extra;
            }
            active.truncate(frame.slot);
        }
    }
    result
}

fn scan(
    fcu: &Fcu,
    unit: &IirUnit,
    unit_by_key: &FxHashMap<Instance, usize>,
    unit_by_symbol: &FxHashMap<&str, usize>,
) -> Local {
    let mut local = Local::default();
    let b = &unit.behavior;
    local
        .as_callee
        .set(Safety::TRAP, !b.no_trap_or_unwind() || !b.terminates());
    local.as_callee.set(Safety::FREE, !b.no_free());
    local.as_callee.set(Safety::SYNC, !b.no_sync());
    local.as_callee |= Safety::memory(b.memory_effect);
    // This scan may run before a CGU is validated. Leave malformed
    // instruction diagnostics to verify_iir_unit, in normal emission order.
    let value_type = |idx: usize| {
        unit.tys
            .get(idx)
            .map(|ty| unwrap_value_term(fcu, ty.core))
            .unwrap_or(TermId::NEVER)
    };
    let mut local_handled_ops: smallvec::SmallVec<[DeclId; 4]> = smallvec::SmallVec::new();
    for idx in 0..unit.ops.len() {
        if unit.ops[idx].0 == IirOp::EffectHandle as u8
            && let Some(IirInstView::EffectHandle { handlers, .. }) =
                unit.inst_view(IirId::from_usize(idx))
        {
            for hd in handlers {
                if !local_handled_ops.contains(&hd.op_decl) {
                    local_handled_ops.push(hd.op_decl);
                }
            }
        }
    }
    let open_effect_ops: smallvec::SmallVec<[DeclId; 4]> =
        crate::unit::effect_operations(fcu, unit.effect_row)
            .map(|op| op.decl)
            .collect();

    for idx in 0..unit.ops.len() {
        let id = IirId::from_usize(idx);
        let view = unit.inst_view(id);
        if value_type(idx) == TermId::NEVER
            && !matches!(
                view,
                Some(
                    IirInstView::Break(_)
                        | IirInstView::Continue(_)
                        | IirInstView::Return(_)
                        | IirInstView::Block { .. }
                        | IirInstView::If { .. }
                        | IirInstView::Match { .. }
                        | IirInstView::Loop { .. }
                        | IirInstView::UnsafeScope(_)
                        | IirInstView::CleanupScope { .. }
                        | IirInstView::Discard(_)
                )
            )
        {
            local.common |= Safety::TRAP;
        }
        match view {
            Some(
                IirInstView::RuntimeCheck { .. }
                | IirInstView::AbortOom
                | IirInstView::BitIndex(_, _)
                | IirInstView::BitWindow { .. },
            ) => {
                local.common |= Safety::TRAP;
            }
            Some(
                IirInstView::BitUpdate { ref selections, .. }
                | IirInstView::BitWritePtr { ref selections, .. },
            ) => {
                if matches!(view, Some(IirInstView::BitWritePtr { .. })) {
                    local.as_callee |= Safety::memory(MemoryEffect::ArgMemReadWrite);
                }
                if selections.iter().any(|s| {
                    matches!(
                        s,
                        crate::unit::IirBitSelection::Index(_)
                            | crate::unit::IirBitSelection::Window { .. }
                    )
                }) {
                    local.common |= Safety::TRAP;
                }
            }
            Some(IirInstView::BitSlice { value, start, end }) => {
                let vty = value_type(value.index());
                if let TermData::Primitive(semantic_pool::Primitive::BitVec(w)) = fcu.pool.view(vty)
                    && (start > end || end > w)
                {
                    local.common |= Safety::TRAP;
                }
            }
            Some(IirInstView::IntBinary {
                op:
                    IntegerOp::DivideTrunc | IntegerOp::WrappingDivideTrunc | IntegerOp::RemainderTrunc,
                right,
                ..
            }) => {
                let rhs_ty = value_type(right.index());
                let is_unsigned = matches!(
                    fcu.pool.view(rhs_ty),
                    TermData::Primitive(
                        semantic_pool::Primitive::U8
                            | semantic_pool::Primitive::U16
                            | semantic_pool::Primitive::U32
                            | semantic_pool::Primitive::U64
                            | semantic_pool::Primitive::U128
                            | semantic_pool::Primitive::Usize
                    )
                );
                let provably_safe_divisor = match unit.inst_view(right) {
                    Some(IirInstView::LitU64(v)) => v != 0 && (is_unsigned || v != u64::MAX),
                    Some(IirInstView::LitI64(v)) => v != 0 && (is_unsigned || v != -1),
                    _ => false,
                };
                if !provably_safe_divisor {
                    local.common |= Safety::TRAP;
                }
            }
            Some(IirInstView::Intrinsic { variant, .. }) => {
                let canon = fcu.pool.try_sym_str(SymId(variant)).unwrap_or("");
                let op_short = canon.rsplit('.').next().unwrap_or(canon);
                if matches!(
                    op_short,
                    "abort"
                        | "panic"
                        | "resume_raw"
                        | "abort_raw"
                        | "cont_drop_abort"
                        | "trap"
                        | "representation_byte"
                        | "simd_div"
                        | "simd_rem"
                ) {
                    local.common |= Safety::TRAP;
                }
                if op_short.starts_with("atomic_")
                    || op_short.contains("fence")
                    || op_short.starts_with("volatile_")
                {
                    local.common |= Safety::SYNC;
                    local.common |= Safety::UNKNOWN_MEMORY;
                }
            }
            Some(IirInstView::CallDirect { callee_idx, .. }) => {
                let callee_key = unit.callees.get(callee_idx as usize);
                let summary_opt = callee_key
                    .and_then(|k| fcu.decls.verify_summaries.get(k.decl.0))
                    .and_then(|&sid| fcu.summaries.get(sid));
                match summary_opt {
                    None => {
                        // External FFI / unsummarized / synthetic callee: conservatively
                        // assume it may trap, diverge, free, sync, or mutate memory.
                        local.common = Safety::all();
                    }
                    Some(summary) => {
                        if !summary.flags.contains(fcu::VerifyFlags::NO_TRAP_OR_UNWIND)
                            || !summary.flags.contains(fcu::VerifyFlags::TERMINATES)
                        {
                            local.common |= Safety::TRAP;
                        }
                        if !summary.flags.contains(fcu::VerifyFlags::NO_FREE) {
                            local.common |= Safety::FREE;
                        }
                        if !summary.flags.contains(fcu::VerifyFlags::NO_SYNC) {
                            local.common |= Safety::SYNC;
                        }
                        local.common |= Safety::memory(summary.memory_effect_enum());
                    }
                }
                if let Some(&ui) = callee_key.and_then(|k| unit_by_key.get(&instance(fcu, *k))) {
                    local.targets.push(ui);
                }
            }
            Some(
                IirInstView::DropCall { drop_glue_idx, .. }
                | IirInstView::DropCallPtr { drop_glue_idx, .. },
            ) => {
                // DR-0013 / Issue 0120: Follow concrete monomorphized drop glue units
                // so specialized `Drop` impls on generic `T` override stale generic
                // summaries on callers.
                if let Some(root) = unit.drop_glues.get(drop_glue_idx as usize) {
                    let sym = crate::mono::mangle_drop_glue_symbol(fcu, root);
                    if let Some(&ui) = unit_by_symbol.get(sym.as_str()) {
                        local.targets.push(ui);
                    } else if crate::lower::term_needs_drop_iir(fcu, root.ty, 0) {
                        local.common = Safety::all();
                    }
                }
            }
            Some(IirInstView::WritePtr { .. }) => {
                local.as_callee |= Safety::memory(MemoryEffect::ArgMemReadWrite);
            }
            Some(IirInstView::StaticAddr(_)) => {
                local.as_callee |= Safety::memory(MemoryEffect::ReadOnly);
            }
            Some(
                IirInstView::CallIndirect { .. }
                | IirInstView::DynCall { .. }
                | IirInstView::DropTraitObject { .. },
            ) => {
                // Indirect function-pointer / closure / vtable calls invoke unknown targets
                // that may trap, diverge, free, sync, or write arbitrary memory.
                local.common = Safety::all();
            }
            Some(IirInstView::EffectRequest { op_decl, abi, .. }) => {
                if matches!(abi, EffectAbi::Capturing | EffectAbi::Async)
                    || open_effect_ops.contains(&op_decl)
                    || !local_handled_ops.contains(&op_decl)
                {
                    local.common = Safety::all();
                }
            }
            _ => {}
        }
        if local.common == Safety::all() {
            // No descendant can further constrain this body.
            local.targets.clear();
            break;
        }
    }
    local
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_match_independent_root_traversals() {
        // Exhaust all directed graphs over three nodes, including self
        // loops. Root-specific write and read flags must not leak back
        // around cycles, even when another member supplies the same bit.
        let common = [Safety::empty(), Safety::TRAP, Safety::SYNC];
        let extra = [
            Safety::memory(MemoryEffect::ArgMemReadWrite),
            Safety::memory(MemoryEffect::ReadOnly),
            Safety::memory(MemoryEffect::ArgMemRead) | Safety::FREE,
        ];
        for edges in 0usize..512 {
            let targets = |i: usize| (0usize..3).filter(move |&j| edges & (1 << (i * 3 + j)) != 0);
            let mut scans = [0usize; 3];
            let effects = solve(3, [1, 0, 2, 0], |i| {
                scans[i] += 1;
                Local {
                    common: common[i],
                    as_callee: extra[i],
                    targets: targets(i).collect(),
                }
            });
            assert_eq!(scans, [1; 3]);
            for root in 0..3 {
                let mut seen = [false; 3];
                let mut pending = vec![root];
                let mut expected = Safety::empty();
                while let Some(i) = pending.pop() {
                    if std::mem::replace(&mut seen[i], true) {
                        continue;
                    }
                    expected |= common[i];
                    if i != root {
                        expected |= extra[i];
                    }
                    pending.extend(targets(i));
                }
                assert_eq!(effects[root], Some(expected), "edges {edges}, root {root}");
            }
        }
        assert_eq!((extra[0] | extra[1]).memory_effect(), MemoryEffect::Unknown);
        assert_eq!(
            (extra[1] | extra[2]).memory_effect(),
            MemoryEffect::ReadOnly
        );
        assert_eq!(
            (extra[0] | extra[2]).memory_effect(),
            MemoryEffect::ArgMemReadWrite
        );
    }

    #[test]
    fn deep_shared_graph_scans_only_reachable_units_once() {
        let depth = 10_000;
        let mut scans = 0;
        let effects = solve(depth + 1, (0..depth).step_by(2), |idx| {
            scans += 1;
            if idx + 1 == depth {
                Local {
                    common: Safety::all(),
                    ..Local::default()
                }
            } else {
                Local {
                    targets: vec![idx + 1, idx + 1],
                    ..Local::default()
                }
            }
        });
        assert_eq!(scans, depth);
        assert_eq!(effects[depth], None);
        assert!(effects[..depth].iter().all(|e| *e == Some(Safety::all())));
    }
}
