//! Closed `inline effect` joint inlining and handler elimination pass over [`IirUnit`]s.
//!
//! Per `docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md`:
//! - When an `EffectHandle` handles one or more `Direct` + `is_inline` effect operations,
//!   this pass first inlines eligible `inline fn` (and small direct effect-performing)
//!   callees inside the handled computation, then checks whether each `Direct` + `is_inline`
//!   handler is closed over the computation.
//! - For every closed `Direct` + `is_inline` handler, each matching `EffectRequest` is
//!   replaced in-place with a hygienically cloned local `Match` over the handler arms:
//!   - Request arguments are evaluated once.
//!   - Arm-bound locals and inner loop labels receive fresh hygienic identities.
//!   - Outer local reads/writes directly access the enclosing function's stack slots.
//!   - `EffectResume(v)` exits only the inlined request site via a one-shot labeled loop.
//!   - `Return(v)` and outer `Break`/`Continue` jump directly to the enclosing function/loop.
//! - Once all handlers in an `EffectHandle` are eliminated, the `EffectHandle` node itself
//!   is replaced by the rewritten computation — leaving zero `EffectHandle`, zero
//!   `EffectRequest`, zero TLS accesses, and zero indirect calls.

use body_ir::{
    EffectAbi, ErrorConversion, ExtraSlice, LocalFlags, LocalIdx, MatchPlanIdx, OptSymId, PatId,
    PatView, PatternStore, SourceRange, pack_flags24, pack_sub, pack2,
};
use fcu::{DeclId, Fcu};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{TermData, TermId, TypeRef};
use smallvec::SmallVec;

use crate::mono::{DropGlueRoot, MonoKey};
use crate::unit::{
    CLEANUP_SCOPE_SYNTHETIC_BIT, CleanupActionKind, IirBitSelection, IirCapture, IirEffectHandler,
    IirId, IirInstView, IirLocalMeta, IirMatchArm, IirOp, IirUnit, InlineHint,
    encode_iir_bit_selections,
};

const MAX_INLINE_DEPTH: usize = 8;

const MAX_AUTO_INLINE_OPS: usize = 512;

/// Summary statistics from [`optimize_inline_effects`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InlineEffectsStats {
    pub callees_inlined: usize,
    pub requests_eliminated: usize,
    pub handlers_eliminated: usize,
}

type MonoLookupKey = (DeclId, Vec<u64>, crate::RuntimeEnvShapeId);

fn mono_lookup_key(fcu: &Fcu, key: MonoKey) -> MonoLookupKey {
    let args: Vec<u64> = fcu
        .pool
        .term_slice(key.type_args)
        .iter()
        .map(|&t| fcu.pool.stable_hash(t))
        .collect();
    (key.decl, args, key.env_shape)
}

/// Populate `unit.callee_effect_rows` for every unit in `units` so `IirToLlvmEmitter`
/// can pass Evidence Passing ABI parameters at `CallDirect` sites without cross-CGU lookups.
pub fn populate_callee_effect_rows(fcu: &Fcu, units: &mut [IirUnit]) {
    let mut mono_to_info: FxHashMap<MonoLookupKey, (TermId, bool)> =
        FxHashMap::with_capacity_and_hasher(units.len(), Default::default());
    for u in units.iter() {
        let row = if u.link_attrs.abi == crate::CallConv::FlurryFast {
            u.effect_row
        } else {
            TermId::EMPTY_ROW
        };
        let takes_ctx = crate::unit::unit_takes_exec_ctx(fcu, u);
        mono_to_info
            .entry(mono_lookup_key(fcu, u.key))
            .or_insert((row, takes_ctx));
    }
    for u in units.iter_mut() {
        let mut rows = Vec::with_capacity(u.callees.len());
        let mut ctxs = Vec::with_capacity(u.callees.len());
        for &k in &u.callees {
            let (row, takes_ctx) = mono_to_info
                .get(&mono_lookup_key(fcu, k))
                .copied()
                .unwrap_or((TermId::EMPTY_ROW, false));
            rows.push(row);
            ctxs.push(takes_ctx);
        }
        u.callee_effect_rows = rows;
        u.callee_takes_exec_ctx = ctxs;
    }
}

/// Run closed `inline effect` joint inlining and handler elimination across all lowered
/// monomorphized [`IirUnit`]s.
pub fn optimize_inline_effects(fcu: &Fcu, units: &mut [IirUnit]) -> InlineEffectsStats {
    let mut stats = InlineEffectsStats::default();
    if units.is_empty() || !units.iter().any(unit_has_inline_direct_handler) {
        return stats;
    }

    let mut mono_to_unit: FxHashMap<MonoLookupKey, usize> =
        FxHashMap::with_capacity_and_hasher(units.len(), Default::default());
    for (idx, u) in units.iter().enumerate() {
        mono_to_unit
            .entry(mono_lookup_key(fcu, u.key))
            .or_insert(idx);
    }

    // Snapshot read-only copies only for units that can be inlined or queried for effect rows.
    let unit_effect_rows: Vec<TermId> = units.iter().map(|u| u.effect_row).collect();
    let snapshots: Vec<IirUnit> = units.to_vec();

    for unit_idx in 0..units.len() {
        if !unit_has_inline_direct_handler(&units[unit_idx]) {
            continue;
        }
        let mut changed = false;
        let root = units[unit_idx].root;
        if root.is_some() {
            let mut initialized_locals: FxHashSet<LocalIdx> = FxHashSet::default();
            for p in &units[unit_idx].params {
                initialized_locals.insert(p.local);
            }
            for ep in &units[unit_idx].env_params {
                initialized_locals.insert(ep.local);
            }
            let mut ctx = RewriteCtx {
                fcu,
                unit: &mut units[unit_idx],
                snapshots: &snapshots,
                unit_effect_rows: &unit_effect_rows,
                mono_to_unit: &mono_to_unit,
                stats: &mut stats,
                changed: &mut changed,
                active_outer_drops: Vec::new(),
                active_callee_drops: Vec::new(),
                initialized_locals,
            };
            let new_root = ctx.rewrite_tree(root, &[], &mut vec![unit_idx]);
            ctx.unit.root = new_root;
        }
        if changed {
            units[unit_idx].recompute_hashes(fcu);
        }
    }

    stats
}

fn unit_has_inline_direct_handler(unit: &IirUnit) -> bool {
    for i in 0..unit.ops.len() {
        if IirOp::from_raw(unit.ops[i]) == Some(IirOp::EffectHandle)
            && let Some(IirInstView::EffectHandle { handlers, .. }) =
                unit.inst_view(IirId(i as u32))
            && handlers
                .iter()
                .any(|h| h.abi == EffectAbi::Direct && h.is_inline)
        {
            return true;
        }
    }
    false
}

fn effect_row_contains_decl(fcu: &Fcu, effect_row: TermId, target: DeclId) -> bool {
    if effect_row == TermId::EMPTY_ROW {
        return false;
    }
    let mut cur = effect_row;
    for _ in 0..8 {
        match fcu.pool.view(cur) {
            TermData::Computation { effects, result } => {
                for op in effects {
                    if op.decl == target {
                        return true;
                    }
                }
                cur = result;
            }
            TermData::ErrorResult { result, .. } => {
                cur = result;
            }
            _ => break,
        }
    }
    false
}

fn unwrap_computation_term(fcu: &Fcu, mut term: TermId) -> TermId {
    for _ in 0..8 {
        match fcu.pool.view(term) {
            TermData::Computation { result, .. } => term = result,
            _ => break,
        }
    }
    term
}

/// Coerce an inlined callee's return value (or fallthrough tail) into `dst_ty` when `dst_ty`
/// is a non-empty `ErrorResult` (Issue 0316): wraps non-error `T` (or bare `return;` `void`)
/// as `ErrorConversion::Success` and widens subset `ErrorResult`s via `ErrorConversion::Embed`.
fn coerce_error_return(
    fcu: &Fcu,
    unit: &mut IirUnit,
    val: IirId,
    dst_ty: TypeRef,
    span: SourceRange,
) -> IirId {
    let dst_core = unwrap_computation_term(fcu, dst_ty.core);
    let is_dst_err = matches!(
        fcu.pool.view(dst_core),
        TermData::ErrorResult { errors, .. } if !errors.is_empty()
    );
    if !is_dst_err {
        return val;
    }
    if val.is_none() {
        let unit_val = push_inst_view(
            unit,
            IirInstView::Unit,
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        return push_inst_view(
            unit,
            IirInstView::ErrorWrap {
                conversion: ErrorConversion::Success,
                value: unit_val,
            },
            dst_ty,
            span,
        );
    }
    let src_core = unwrap_computation_term(fcu, unit.tys[val.index()].core);
    if src_core == TermId::NEVER || src_core == dst_core {
        return val;
    }
    let conversion = match fcu.pool.view(src_core) {
        TermData::ErrorResult { errors, .. } if !errors.is_empty() => ErrorConversion::Embed,
        _ => ErrorConversion::Success,
    };
    push_inst_view(
        unit,
        IirInstView::ErrorWrap {
            conversion,
            value: val,
        },
        dst_ty,
        span,
    )
}

fn extract_root_local(unit: &IirUnit, ptr: IirId) -> Option<LocalIdx> {
    let mut cur = ptr;
    for _ in 0..8 {
        match unit.inst_view(cur) {
            Some(IirInstView::AddressOf(inner))
            | Some(IirInstView::PtrField { pointer: inner, .. })
            | Some(IirInstView::PtrAnonField { pointer: inner, .. }) => cur = inner,
            Some(IirInstView::Local(l)) => return Some(l),
            _ => return None,
        }
    }
    None
}

/// Returns `true` iff a drop instruction in a `CleanupScope.drops` list is safe to run at an
/// early exit given the set of locals initialized prior to the exit point (Issue 0312).
pub(crate) fn drop_inst_is_initialized(
    unit: &IirUnit,
    drop_id: IirId,
    initialized: &FxHashSet<LocalIdx>,
) -> bool {
    match unit.inst_view(drop_id) {
        Some(IirInstView::DropCall { local, .. })
        | Some(IirInstView::DropTraitObject { local, .. }) => initialized.contains(&local),
        Some(IirInstView::DropCallPtr { ptr, .. }) => {
            extract_root_local(unit, ptr).is_none_or(|l| initialized.contains(&l))
        }
        Some(IirInstView::If { cond, then_br, .. }) => {
            if let Some(IirInstView::Local(flag)) = unit.inst_view(cond)
                && let Some(meta) = unit.locals.get(flag.index())
                && meta.name.is_none()
                && meta.ty.core == TermId::BOOL
            {
                if meta.scope_depth == u16::MAX {
                    return drop_inst_is_initialized(unit, then_br, initialized);
                }
                // Zero-initialized dynamic drop flag (`false` until initialized at runtime).
                return true;
            }
            drop_inst_is_initialized(unit, then_br, initialized)
        }
        Some(IirInstView::AssignLocal { .. }) => false,
        _ => true,
    }
}

fn handler_is_exhaustive(unit: &IirUnit, hd: &IirEffectHandler) -> bool {
    hd.arms
        .iter()
        .any(|arm| arm.guard.is_none() && pat_is_irrefutable(&unit.patterns, arm.pattern))
}

/// Returns `true` iff `pat` binds or observes any droppable/non-Copy local so an arm already
/// takes ownership or borrows the scrutinee (Issue 0299).
fn pat_moves_or_observes_drop(fcu: &Fcu, unit: &IirUnit, pat: PatId) -> bool {
    if pat == PatId::NONE {
        return false;
    }
    match unit.patterns.view(pat) {
        PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
            let needs_drop = unit
                .locals
                .get(local.index())
                .is_some_and(|m| crate::lower::term_needs_drop_iir(fcu, m.ty.core, 0));
            needs_drop || pat_moves_or_observes_drop(fcu, unit, inner)
        }
        PatView::OptionalPresent(i)
        | PatView::ErrorResult { inner: i, .. }
        | PatView::Guard { pattern: i, .. }
        | PatView::Remap { pattern: i, .. } => pat_moves_or_observes_drop(fcu, unit, i),
        PatView::Variant { fields, .. }
        | PatView::Record { fields, .. }
        | PatView::Tuple(fields)
        | PatView::TypeTuple(fields)
        | PatView::NominalType { fields, .. }
        | PatView::NormalForm {
            arguments: fields, ..
        }
        | PatView::Or(fields) => fields
            .iter()
            .any(|p| pat_moves_or_observes_drop(fcu, unit, p)),
        PatView::AnonRecord(fields) => fields
            .iter()
            .any(|(_, p)| pat_moves_or_observes_drop(fcu, unit, p)),
        PatView::Then { first, next, .. } => {
            pat_moves_or_observes_drop(fcu, unit, first)
                || pat_moves_or_observes_drop(fcu, unit, next)
        }
        _ => false,
    }
}

fn effect_row_contains_any(fcu: &Fcu, effect_row: TermId, targets: &[DeclId]) -> bool {
    targets
        .iter()
        .any(|&d| effect_row_contains_decl(fcu, effect_row, d))
}

fn callee_type_may_perform(fcu: &Fcu, callee_ty: TermId, target: DeclId) -> bool {
    let mut cur = callee_ty;
    for _ in 0..8 {
        match fcu.pool.view(cur) {
            TermData::Function { result, .. } => {
                return effect_row_contains_decl(fcu, result, target);
            }
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::AbiFunction { inner, .. }
            | TermData::NormalFormFunction { inner, .. } => cur = inner,
            TermData::RefinedCallback { base, .. } => cur = base,
            TermData::Closure { signature, .. } | TermData::ContextualClosure { signature, .. } => {
                cur = signature
            }
            _ => return true, // conservative when callee type is opaque
        }
    }
    true
}

fn is_void_term(fcu: &Fcu, t: TermId) -> bool {
    let mut cur = unwrap_computation_term(fcu, t);
    for _ in 0..8 {
        match fcu.pool.view(cur) {
            TermData::ErrorResult { errors, result } if errors.is_empty() => {
                cur = unwrap_computation_term(fcu, result);
            }
            _ => break,
        }
    }
    cur == TermId::VOID
        || cur == TermId::NEVER
        || matches!(fcu.pool.view(cur), TermData::Tuple(elems) if elems.is_empty())
}

fn op_args_equal(fcu: &Fcu, a: ExtraSlice, b: ExtraSlice) -> bool {
    if a == b {
        return true;
    }
    let sa = fcu.pool.term_slice(a);
    let sb = fcu.pool.term_slice(b);
    if sa.len() != sb.len() {
        return false;
    }
    sa.iter()
        .zip(sb.iter())
        .all(|(&x, &y)| x == y || fcu.pool.stable_hash(x) == fcu.pool.stable_hash(y))
}

fn remap_type_ref_env(
    fcu: &Fcu,
    src: &IirUnit,
    dst_decl: DeclId,
    local_remap: &FxHashMap<LocalIdx, LocalIdx>,
    tr: TypeRef,
) -> TypeRef {
    if tr.env.is_empty() {
        return tr;
    }
    let atoms = fcu.pool.env_atoms(tr.env);
    let mut changed = false;
    let mut out: SmallVec<[semantic_pool::RuntimeAtom; 4]> = SmallVec::with_capacity(atoms.len());
    for atom in atoms {
        let mapped = match atom.as_entry() {
            semantic_pool::RuntimeAtomKind::Local { owner, slot } => {
                if (owner == src.key.decl.0 || owner == 0)
                    && let Some(&new_loc) = local_remap.get(&LocalIdx(slot))
                {
                    changed = true;
                    semantic_pool::RuntimeAtom::local(dst_decl.0, new_loc.0)
                } else {
                    atom
                }
            }
            semantic_pool::RuntimeAtomKind::Bound {
                depth: 0,
                param_index,
            } => {
                if let Some(ep) = src
                    .env_params
                    .iter()
                    .find(|ep| ep.hole_id == param_index)
                    .or_else(|| src.env_params.get(param_index as usize))
                    && let Some(&new_loc) = local_remap.get(&ep.local)
                {
                    changed = true;
                    semantic_pool::RuntimeAtom::local(dst_decl.0, new_loc.0)
                } else if let Some(entry) = src.env_delivery_plan.find_by_hole(param_index) {
                    match entry.source {
                        crate::EnvDeliverySource::DefaultAllocatorZeroSize => {
                            changed = true;
                            semantic_pool::RuntimeAtom::global(semantic_pool::GlobalRuntimeId(0))
                        }
                        crate::EnvDeliverySource::GlobalSingleton(gid) => {
                            changed = true;
                            semantic_pool::RuntimeAtom::global(gid)
                        }
                        crate::EnvDeliverySource::EnvParam(ep_idx) => {
                            if let Some(ep) = src.env_params.get(ep_idx as usize)
                                && let Some(&new_loc) = local_remap.get(&ep.local)
                            {
                                changed = true;
                                semantic_pool::RuntimeAtom::local(dst_decl.0, new_loc.0)
                            } else {
                                atom
                            }
                        }
                        _ => atom,
                    }
                } else {
                    atom
                }
            }
            semantic_pool::RuntimeAtomKind::Rigid(decl) => {
                if let Some(ep) = src.env_params.iter().find(|ep| ep.decl == decl)
                    && let Some(&new_loc) = local_remap.get(&ep.local)
                {
                    changed = true;
                    semantic_pool::RuntimeAtom::local(dst_decl.0, new_loc.0)
                } else {
                    atom
                }
            }
            _ => atom,
        };
        out.push(mapped);
    }
    if !changed {
        return tr;
    }
    let new_env = fcu.pool.intern_env(fcu::ThreadId(0), &out);
    TypeRef::new(tr.core, new_env)
}

struct RewriteCtx<'a> {
    fcu: &'a Fcu,
    unit: &'a mut IirUnit,
    snapshots: &'a [IirUnit],
    unit_effect_rows: &'a [TermId],
    mono_to_unit: &'a FxHashMap<MonoLookupKey, usize>,
    stats: &'a mut InlineEffectsStats,
    changed: &'a mut bool,
    active_outer_drops: Vec<SmallVec<[IirId; 4]>>,
    active_callee_drops: Vec<SmallVec<[IirId; 4]>>,
    initialized_locals: FxHashSet<LocalIdx>,
}

impl<'a> RewriteCtx<'a> {
    fn fresh_label(&mut self) -> LocalIdx {
        self.fresh_local(TypeRef::from_closed(TermId::VOID), false)
    }

    fn fresh_local(&mut self, ty: TypeRef, is_mutable: bool) -> LocalIdx {
        let idx = LocalIdx(self.unit.locals.len() as u32);
        self.unit.locals.push(IirLocalMeta {
            name: OptSymId::NONE,
            ty,
            flags: if is_mutable {
                LocalFlags::MUTABLE
            } else {
                LocalFlags::empty()
            },
            scope_depth: 0,
        });
        idx
    }

    fn intern_callee(&mut self, key: MonoKey) -> u32 {
        let lk = mono_lookup_key(self.fcu, key);
        for (i, existing) in self.unit.callees.iter().enumerate() {
            if mono_lookup_key(self.fcu, *existing) == lk {
                return i as u32;
            }
        }
        let idx = self.unit.callees.len() as u32;
        self.unit.callees.push(key);
        idx
    }

    fn intern_drop_glue(&mut self, dg: crate::mono::DropGlueRoot) -> u32 {
        if let Some(pos) = self.unit.drop_glues.iter().position(|x| *x == dg) {
            return pos as u32;
        }
        let idx = self.unit.drop_glues.len() as u32;
        self.unit.drop_glues.push(dg);
        idx
    }

    fn intern_vtable(&mut self, vt: crate::mono::DynVtableKey) -> u32 {
        if let Some(pos) = self.unit.vtables.iter().position(|x| *x == vt) {
            return pos as u32;
        }
        let idx = self.unit.vtables.len() as u32;
        self.unit.vtables.push(vt);
        idx
    }

    /// Recursively rewrite `id`, inlining eligible callees whenever `active_inline_ops` is
    /// non-empty, and eliminating closed `Direct` + `is_inline` `EffectHandle`s.
    fn rewrite_tree(
        &mut self,
        id: IirId,
        active_inline_ops: &[DeclId],
        inline_stack: &mut Vec<usize>,
    ) -> IirId {
        if !id.is_some() {
            return id;
        }
        let Some(view) = self.unit.inst_view(id) else {
            return id;
        };
        let ty = self.unit.tys[id.index()];
        let span = self.unit.spans[id.index()];

        match view {
            IirInstView::CleanupScope {
                body,
                drops,
                synthetic,
            } => {
                if !synthetic {
                    self.active_outer_drops.push(drops.clone());
                }
                let new_body = self.rewrite_tree(body, active_inline_ops, inline_stack);
                if !synthetic {
                    self.active_outer_drops.pop();
                }
                let new_drops: SmallVec<[IirId; 4]> = drops
                    .into_iter()
                    .map(|d| self.rewrite_tree(d, active_inline_ops, inline_stack))
                    .collect();
                push_inst_view(
                    self.unit,
                    IirInstView::CleanupScope {
                        body: new_body,
                        drops: new_drops,
                        synthetic,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                let base_init = self.initialized_locals.clone();

                // First, rewrite all handler arm bodies (and embedded pat_exprs) with the outer active inline ops.
                let mut new_handlers: Vec<IirEffectHandler> = Vec::with_capacity(handlers.len());
                for mut hd in handlers {
                    for arm in &mut hd.arms {
                        self.initialized_locals = base_init.clone();
                        self.rewrite_pat_exprs(arm.pattern, &mut |this, child| {
                            this.rewrite_tree(child, active_inline_ops, inline_stack)
                        });
                        collect_pat_locals(
                            &self.unit.patterns,
                            arm.pattern,
                            &mut self.initialized_locals,
                        );
                        arm.guard = self.rewrite_tree(arm.guard, active_inline_ops, inline_stack);
                        arm.body = self.rewrite_tree(arm.body, active_inline_ops, inline_stack);
                    }
                    new_handlers.push(hd);
                }

                // Gather all Direct + is_inline ops handled at this site.
                let mut combined_ops: SmallVec<[DeclId; 4]> =
                    active_inline_ops.iter().copied().collect();
                for hd in &new_handlers {
                    if hd.abi == EffectAbi::Direct
                        && hd.is_inline
                        && !combined_ops.contains(&hd.op_decl)
                    {
                        combined_ops.push(hd.op_decl);
                    }
                }

                // Rewrite computation with combined_ops so callees performing inline effects are inlined!
                self.initialized_locals = base_init.clone();
                let mut comp_id = self.rewrite_tree(computation, &combined_ops, inline_stack);
                let post_comp_init = self.initialized_locals.clone();

                // Check closedness for all candidate handlers against the ORIGINAL `comp_id`
                // before splicing any handler arm (Issues 0227 & 0229).
                let mut eliminated_handlers: Vec<IirEffectHandler> = Vec::new();
                let mut remaining_handlers: Vec<IirEffectHandler> =
                    Vec::with_capacity(new_handlers.len());
                for hd in new_handlers {
                    if hd.abi == EffectAbi::Direct
                        && hd.is_inline
                        && self.is_handler_closed(comp_id, hd.op_decl, hd.op_args)
                    {
                        eliminated_handlers.push(hd);
                    } else {
                        remaining_handlers.push(hd);
                    }
                }

                // If any sibling handlers remain wrapping `comp_id`, ensure no eliminated
                // handler's arm can perform a remaining sibling's effect (which would be
                // hijacked by the remaining sibling instead of reaching an outer handler).
                while !remaining_handlers.is_empty() && !eliminated_handlers.is_empty() {
                    let mut demoted = false;
                    let mut next_elim = Vec::with_capacity(eliminated_handlers.len());
                    for hd in eliminated_handlers {
                        let conflicts = remaining_handlers.iter().any(|rem| {
                            hd.arms.iter().any(|arm| {
                                let mut pat_conflict = false;
                                visit_pat_expr_insts(self.unit, arm.pattern, &mut |pe| {
                                    if !pat_conflict
                                        && self.inst_may_perform(pe, rem.op_decl, rem.op_args)
                                    {
                                        pat_conflict = true;
                                    }
                                });
                                pat_conflict
                                    || self.inst_may_perform(arm.guard, rem.op_decl, rem.op_args)
                                    || self.inst_may_perform(arm.body, rem.op_decl, rem.op_args)
                            })
                        });
                        if conflicts {
                            remaining_handlers.push(hd);
                            demoted = true;
                        } else {
                            next_elim.push(hd);
                        }
                    }
                    eliminated_handlers = next_elim;
                    if !demoted {
                        break;
                    }
                }

                if !eliminated_handlers.is_empty() {
                    // Eliminate all selected handlers simultaneously in a single pass so sibling
                    // handler arms spliced into `comp_id` are never hijacked by each other (Issue 0229).
                    self.initialized_locals = base_init;
                    comp_id = self.eliminate_handlers_requests(comp_id, &eliminated_handlers);
                    self.stats.handlers_eliminated += eliminated_handlers.len();
                    *self.changed = true;
                } else {
                    self.initialized_locals = post_comp_init;
                }

                if remaining_handlers.is_empty() {
                    comp_id
                } else {
                    push_inst_view(
                        self.unit,
                        IirInstView::EffectHandle {
                            computation: comp_id,
                            handlers: remaining_handlers,
                            outer,
                        },
                        ty,
                        span,
                    )
                }
            }

            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                callsite_behavior_idx,
            } => {
                let new_args: SmallVec<[IirId; 8]> = args
                    .into_iter()
                    .map(|a| self.rewrite_tree(a, active_inline_ops, inline_stack))
                    .collect();
                let new_env_args: SmallVec<[IirId; 2]> = env_args
                    .into_iter()
                    .map(|a| self.rewrite_tree(a, active_inline_ops, inline_stack))
                    .collect();

                if !active_inline_ops.is_empty() && inline_stack.len() < MAX_INLINE_DEPTH {
                    if let Some(callee_key) = self.unit.callees.get(callee_idx as usize).copied() {
                        let lk = mono_lookup_key(self.fcu, callee_key);
                        if let Some(&target_idx) = self.mono_to_unit.get(&lk) {
                            if !inline_stack.contains(&target_idx) {
                                let target = &self.snapshots[target_idx];
                                let should_inline = target.root.is_some()
                                    && !target.uses_capturing_continuations(self.fcu)
                                    && crate::llvm_emit::target_features_inline_compatible(
                                        &self.fcu.target_features,
                                        self.fcu
                                            .decls
                                            .target_features(self.unit.key.decl)
                                            .as_deref(),
                                        self.fcu.decls.target_features(target.key.decl).as_deref(),
                                    )
                                    && (target.link_attrs.inline_hint == InlineHint::Always
                                        || (target.ops.len() <= MAX_AUTO_INLINE_OPS
                                            && effect_row_contains_any(
                                                self.fcu,
                                                target.effect_row,
                                                active_inline_ops,
                                            )));
                                if should_inline {
                                    inline_stack.push(target_idx);
                                    let inlined = self.inline_callee(
                                        target_idx,
                                        &new_args,
                                        &new_env_args,
                                        ty,
                                        span,
                                    );
                                    self.stats.callees_inlined += 1;
                                    *self.changed = true;
                                    // Continue rewriting inside the inlined body for chained inline calls!
                                    let rewritten =
                                        self.rewrite_tree(inlined, active_inline_ops, inline_stack);
                                    inline_stack.pop();
                                    return rewritten;
                                }
                            }
                        }
                    }
                }

                push_inst_view(
                    self.unit,
                    IirInstView::CallDirect {
                        callee_idx,
                        args: new_args,
                        env_args: new_env_args,
                        callsite_behavior_idx,
                    },
                    ty,
                    span,
                )
            }

            other => self.rewrite_children(id, other, ty, span, |this, child| {
                this.rewrite_tree(child, active_inline_ops, inline_stack)
            }),
        }
    }

    /// Check whether `(op_decl, op_args)` can escape through any un-inlined call inside `root`
    /// (respecting inner `EffectHandle` shadowing with generic `op_args` and embedded pattern exprs;
    /// Issues 0227 & 0277).
    fn is_handler_closed(&self, root: IirId, op_decl: DeclId, op_args: ExtraSlice) -> bool {
        if !root.is_some() {
            return true;
        }
        let Some(view) = self.unit.inst_view(root) else {
            return false;
        };
        match view {
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                ..
            } => {
                if !args
                    .iter()
                    .all(|&a| self.is_handler_closed(a, op_decl, op_args))
                    || !env_args
                        .iter()
                        .all(|&a| self.is_handler_closed(a, op_decl, op_args))
                {
                    return false;
                }
                if let Some(&callee_key) = self.unit.callees.get(callee_idx as usize) {
                    let lk = mono_lookup_key(self.fcu, callee_key);
                    if let Some(&target_idx) = self.mono_to_unit.get(&lk) {
                        return !effect_row_contains_decl(
                            self.fcu,
                            self.unit_effect_rows[target_idx],
                            op_decl,
                        );
                    }
                }
                // External declaration not in `units` (e.g. C runtime / libc): pure wrt Flurry effects.
                true
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                if !self.is_handler_closed(callee, op_decl, op_args)
                    || !args
                        .iter()
                        .all(|&a| self.is_handler_closed(a, op_decl, op_args))
                    || !env_args
                        .iter()
                        .all(|&a| self.is_handler_closed(a, op_decl, op_args))
                {
                    return false;
                }
                let callee_ty = self.unit.tys[callee.index()].core;
                !callee_type_may_perform(self.fcu, callee_ty, op_decl)
            }
            IirInstView::DynCall { .. } => false,
            IirInstView::Closure { captures, .. } => {
                // Only capture initializers run synchronously here.
                captures
                    .iter()
                    .all(|c| self.is_handler_closed(c.initializer, op_decl, op_args))
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let matching_inner = handlers
                    .iter()
                    .find(|h| h.op_decl == op_decl && op_args_equal(self.fcu, h.op_args, op_args));
                if let Some(inner_hd) = matching_inner {
                    // A partial inner handler still forwards unmatched requests to the outer handler.
                    if !handler_is_exhaustive(self.unit, inner_hd) {
                        return false;
                    }
                } else if !self.is_handler_closed(computation, op_decl, op_args) {
                    return false;
                }
                // Handler arms execute in the enclosing context, so check them too (including pat_exprs)!
                for h in &handlers {
                    for arm in &h.arms {
                        let mut pat_ok = true;
                        visit_pat_expr_insts(self.unit, arm.pattern, &mut |pe| {
                            if pat_ok && !self.is_handler_closed(pe, op_decl, op_args) {
                                pat_ok = false;
                            }
                        });
                        if !pat_ok
                            || !self.is_handler_closed(arm.guard, op_decl, op_args)
                            || !self.is_handler_closed(arm.body, op_decl, op_args)
                        {
                            return false;
                        }
                    }
                }
                true
            }
            other => {
                let mut ok = true;
                visit_inst_children_with_pat_exprs(self.unit, &other, &mut |child| {
                    if ok && !self.is_handler_closed(child, op_decl, op_args) {
                        ok = false;
                    }
                });
                ok
            }
        }
    }

    /// Returns `true` if `root` may perform `(op_decl, op_args)` either via a direct
    /// unshadowed `EffectRequest` or via an un-inlined call (Issue 0229).
    fn inst_may_perform(&self, root: IirId, op_decl: DeclId, op_args: ExtraSlice) -> bool {
        if !root.is_some() {
            return false;
        }
        let Some(view) = self.unit.inst_view(root) else {
            return true;
        };
        match view {
            IirInstView::EffectRequest {
                op_decl: rd,
                op_args: ra,
                args,
                ..
            } => {
                (rd == op_decl && op_args_equal(self.fcu, ra, op_args))
                    || args
                        .iter()
                        .any(|&a| self.inst_may_perform(a, op_decl, op_args))
            }
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                ..
            } => {
                if args
                    .iter()
                    .any(|&a| self.inst_may_perform(a, op_decl, op_args))
                    || env_args
                        .iter()
                        .any(|&a| self.inst_may_perform(a, op_decl, op_args))
                {
                    return true;
                }
                if let Some(&callee_key) = self.unit.callees.get(callee_idx as usize) {
                    let lk = mono_lookup_key(self.fcu, callee_key);
                    if let Some(&target_idx) = self.mono_to_unit.get(&lk) {
                        return effect_row_contains_decl(
                            self.fcu,
                            self.unit_effect_rows[target_idx],
                            op_decl,
                        );
                    }
                }
                false
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                ..
            } => {
                self.inst_may_perform(callee, op_decl, op_args)
                    || args
                        .iter()
                        .any(|&a| self.inst_may_perform(a, op_decl, op_args))
                    || env_args
                        .iter()
                        .any(|&a| self.inst_may_perform(a, op_decl, op_args))
                    || callee_type_may_perform(
                        self.fcu,
                        self.unit.tys[callee.index()].core,
                        op_decl,
                    )
            }
            IirInstView::DynCall { .. } => true,
            IirInstView::Closure { captures, .. } => captures
                .iter()
                .any(|c| self.inst_may_perform(c.initializer, op_decl, op_args)),
            IirInstView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                let shadowed = handlers.iter().any(|h| {
                    h.op_decl == op_decl
                        && op_args_equal(self.fcu, h.op_args, op_args)
                        && handler_is_exhaustive(self.unit, h)
                });
                if !shadowed && self.inst_may_perform(computation, op_decl, op_args) {
                    return true;
                }
                for h in &handlers {
                    for arm in &h.arms {
                        let mut pat_hit = false;
                        visit_pat_expr_insts(self.unit, arm.pattern, &mut |pe| {
                            if !pat_hit && self.inst_may_perform(pe, op_decl, op_args) {
                                pat_hit = true;
                            }
                        });
                        if pat_hit
                            || self.inst_may_perform(arm.guard, op_decl, op_args)
                            || self.inst_may_perform(arm.body, op_decl, op_args)
                        {
                            return true;
                        }
                    }
                }
                false
            }
            other => {
                let mut hit = false;
                visit_inst_children_with_pat_exprs(self.unit, &other, &mut |child| {
                    if !hit && self.inst_may_perform(child, op_decl, op_args) {
                        hit = true;
                    }
                });
                hit
            }
        }
    }

    /// Inline `self.snapshots[target_idx]` into `self.unit` with the given evaluated arguments.
    fn inline_callee(
        &mut self,
        target_idx: usize,
        args: &[IirId],
        env_args: &[IirId],
        call_ty: TypeRef,
        call_span: SourceRange,
    ) -> IirId {
        let callee = &self.snapshots[target_idx];

        // 1. Remap all locals of `callee` to fresh locals in `self.unit`.
        let mut local_remap: FxHashMap<LocalIdx, LocalIdx> =
            FxHashMap::with_capacity_and_hasher(callee.locals.len(), Default::default());
        let first_new_local = self.unit.locals.len();
        for (i, loc) in callee.locals.iter().enumerate() {
            let new_idx = LocalIdx(self.unit.locals.len() as u32);
            self.unit.locals.push(*loc);
            local_remap.insert(LocalIdx(i as u32), new_idx);
        }
        let dst_decl = self.unit.key.decl;
        for loc in &mut self.unit.locals[first_new_local..] {
            loc.ty = remap_type_ref_env(self.fcu, callee, dst_decl, &local_remap, loc.ty);
        }

        // 2. Remap loop labels defined in `callee`.
        let mut label_remap: FxHashMap<LocalIdx, LocalIdx> = FxHashMap::default();
        for i in 0..callee.ops.len() {
            if let Some(IirInstView::Loop { label, .. }) = callee.inst_view(IirId(i as u32)) {
                label_remap
                    .entry(label)
                    .or_insert_with(|| self.fresh_label());
            }
        }

        // 3. Remap callees, drop glues, vtables, match plans, statics.
        let callee_remap: Vec<u32> = callee
            .callees
            .iter()
            .map(|&k| self.intern_callee(k))
            .collect();
        let drop_remap: Vec<u32> = callee
            .drop_glues
            .iter()
            .map(|&dg| self.intern_drop_glue(dg))
            .collect();
        let vtable_remap: Vec<u32> = callee
            .vtables
            .iter()
            .map(|&vt| self.intern_vtable(vt))
            .collect();
        let mp_base = self.unit.match_plans.len() as u32;
        self.unit
            .match_plans
            .extend(callee.match_plans.iter().map(|mp| {
                let mut cloned = mp.clone();
                cloned.scrutinee_ty = remap_type_ref_env(
                    self.fcu,
                    callee,
                    dst_decl,
                    &local_remap,
                    cloned.scrutinee_ty,
                );
                cloned
            }));
        for &st in &callee.statics {
            if !self.unit.statics.contains(&st) {
                self.unit.statics.push(st);
            }
        }
        for &nom in &callee.nominals {
            if !self.unit.nominals.contains(&nom) {
                self.unit.nominals.push(nom);
            }
        }

        // 4. Check if `callee` has any `Return` instruction.
        let has_return = inst_tree_contains_return(callee, callee.root);
        let ret_is_void = is_void_term(self.fcu, call_ty.core);
        let (ret_label, ret_slot) = if has_return {
            let lbl = self.fresh_label();
            let slot = if ret_is_void {
                None
            } else {
                Some(self.fresh_local(call_ty, true))
            };
            (Some(lbl), slot)
        } else {
            (None, None)
        };

        // 5. Bind regular params and env params via `Let`.
        let mut stmts: SmallVec<[IirId; 8]> =
            SmallVec::with_capacity(args.len() + env_args.len() + 2);
        for (p, &arg_id) in callee.params.iter().zip(args.iter()) {
            let new_loc = local_remap[&p.local];
            let let_id = push_inst_view(
                self.unit,
                IirInstView::Let {
                    binding: new_loc,
                    value: arg_id,
                },
                TypeRef::from_closed(TermId::VOID),
                call_span,
            );
            stmts.push(let_id);
        }
        for (ep, &env_id) in callee.env_params.iter().zip(env_args.iter()) {
            let new_loc = local_remap[&ep.local];
            let let_id = push_inst_view(
                self.unit,
                IirInstView::Let {
                    binding: new_loc,
                    value: env_id,
                },
                TypeRef::from_closed(TermId::VOID),
                call_span,
            );
            stmts.push(let_id);
        }

        // 6. Clone `callee.root` into `self.unit`, rewriting `Return` -> assign + break!
        let mut cloner = UnitCloner {
            src: callee,
            dst: self.unit,
            fcu: self.fcu,
            local_remap: &local_remap,
            label_remap: &label_remap,
            callee_remap: Some(&callee_remap),
            drop_remap: Some(&drop_remap),
            vtable_remap: Some(&vtable_remap),
            mp_base,
            return_target: ret_label.map(|lbl| (lbl, ret_slot, call_ty)),
            resume_target: None,
            arm_drops: Vec::new(),
            arm_initialized_locals: FxHashSet::default(),
            callee_drops: &[],
            outer_drops: &[],
            in_handler_arm: false,
            pending_callee_drops_for_break: false,
        };
        let cloned_body = cloner.clone_inst(callee.root);
        for (mp_off, src_mp) in callee.match_plans.iter().enumerate() {
            if src_mp.view_calls.is_empty() {
                continue;
            }
            let dst_idx = mp_base as usize + mp_off;
            let mut remapped = Vec::with_capacity(src_mp.view_calls.len());
            for vc in &src_mp.view_calls {
                let mut cloned_vc = *vc;
                cloned_vc.observe_local = cloner.map_local(vc.observe_local);
                let src_inst = IirId(vc.call_expr_raw);
                cloned_vc.call_expr_raw = if src_inst.is_some() {
                    cloner.clone_inst(src_inst).0
                } else {
                    IirId::NONE.0
                };
                remapped.push(cloned_vc);
            }
            cloner.dst.match_plans[dst_idx].view_calls = remapped;
        }

        let coerced_body =
            coerce_error_return(self.fcu, self.unit, cloned_body, call_ty, call_span);

        if let Some(lbl) = ret_label {
            let mut loop_stmts: SmallVec<[IirId; 8]> = SmallVec::new();
            if let Some(slot) = ret_slot {
                let store = push_inst_view(
                    self.unit,
                    IirInstView::AssignLocal {
                        root: slot,
                        value: coerced_body,
                    },
                    TypeRef::from_closed(TermId::VOID),
                    call_span,
                );
                loop_stmts.push(store);
            } else {
                loop_stmts.push(coerced_body);
            }
            let brk = push_inst_view(
                self.unit,
                IirInstView::Break(lbl),
                TypeRef::from_closed(TermId::NEVER),
                call_span,
            );
            let loop_body = push_inst_view(
                self.unit,
                IirInstView::Block {
                    stmts: loop_stmts,
                    result: brk,
                },
                TypeRef::from_closed(TermId::VOID),
                call_span,
            );
            let loop_inst = push_inst_view(
                self.unit,
                IirInstView::Loop {
                    label: lbl,
                    body: loop_body,
                },
                TypeRef::from_closed(TermId::VOID),
                call_span,
            );
            stmts.push(loop_inst);
            let res = if let Some(slot) = ret_slot {
                push_inst_view(self.unit, IirInstView::Local(slot), call_ty, call_span)
            } else {
                push_inst_view(self.unit, IirInstView::Unit, call_ty, call_span)
            };
            push_inst_view(
                self.unit,
                IirInstView::Block { stmts, result: res },
                call_ty,
                call_span,
            )
        } else if stmts.is_empty() {
            coerced_body
        } else {
            push_inst_view(
                self.unit,
                IirInstView::Block {
                    stmts,
                    result: coerced_body,
                },
                call_ty,
                call_span,
            )
        }
    }

    /// Replace every `EffectRequest` matching any handler in `handlers` inside `root`
    /// simultaneously in a single pass (respecting inner shadowing by `(op_decl, op_args)`
    /// and never rewriting spliced handler arms against sibling handlers; Issues 0227, 0229, 0277, 0312).
    fn eliminate_handlers_requests(
        &mut self,
        root: IirId,
        active_handlers: &[IirEffectHandler],
    ) -> IirId {
        if !root.is_some() || active_handlers.is_empty() {
            return root;
        }
        let Some(view) = self.unit.inst_view(root) else {
            return root;
        };
        let ty = self.unit.tys[root.index()];
        let span = self.unit.spans[root.index()];

        match view {
            IirInstView::CleanupScope {
                body,
                drops,
                synthetic,
            } => {
                if !synthetic {
                    self.active_callee_drops.push(drops.clone());
                }
                let new_body = self.eliminate_handlers_requests(body, active_handlers);
                if !synthetic {
                    self.active_callee_drops.pop();
                }
                let new_drops: SmallVec<[IirId; 4]> = drops
                    .into_iter()
                    .map(|d| self.eliminate_handlers_requests(d, active_handlers))
                    .collect();
                push_inst_view(
                    self.unit,
                    IirInstView::CleanupScope {
                        body: new_body,
                        drops: new_drops,
                        synthetic,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::EffectRequest {
                op_decl,
                op_args,
                abi,
                allowed_index,
                signature,
                args,
            } => {
                let new_args: SmallVec<[IirId; 4]> = args
                    .into_iter()
                    .map(|a| self.eliminate_handlers_requests(a, active_handlers))
                    .collect();

                if let Some(hd) = active_handlers.iter().find(|hd| {
                    hd.op_decl == op_decl && op_args_equal(self.fcu, op_args, hd.op_args)
                }) {
                    self.stats.requests_eliminated += 1;
                    return self.inline_request_with_handler(
                        &new_args,
                        hd,
                        (op_decl, op_args, abi, allowed_index, signature),
                        ty,
                        span,
                    );
                }

                push_inst_view(
                    self.unit,
                    IirInstView::EffectRequest {
                        op_decl,
                        op_args,
                        abi,
                        allowed_index,
                        signature,
                        args: new_args,
                    },
                    ty,
                    span,
                )
            }

            IirInstView::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                let base_init = self.initialized_locals.clone();
                // Filter out only outer handlers shadowed by an inner handler with identical
                // `(op_decl, op_args)` (Issue 0227).
                let unshadowed: Vec<IirEffectHandler> = active_handlers
                    .iter()
                    .filter(|outer_hd| {
                        !handlers.iter().any(|inner_h| {
                            inner_h.op_decl == outer_hd.op_decl
                                && op_args_equal(self.fcu, inner_h.op_args, outer_hd.op_args)
                        })
                    })
                    .cloned()
                    .collect();
                let new_comp = if unshadowed.is_empty() {
                    computation
                } else {
                    self.eliminate_handlers_requests(computation, &unshadowed)
                };
                // Arms of inner handlers execute in the outer context, so eliminate there too!
                let mut new_handlers = Vec::with_capacity(handlers.len());
                for mut h in handlers {
                    for arm in &mut h.arms {
                        self.initialized_locals = base_init.clone();
                        self.rewrite_pat_exprs(arm.pattern, &mut |this, child| {
                            this.eliminate_handlers_requests(child, active_handlers)
                        });
                        collect_pat_locals(
                            &self.unit.patterns,
                            arm.pattern,
                            &mut self.initialized_locals,
                        );
                        arm.guard = self.eliminate_handlers_requests(arm.guard, active_handlers);
                        arm.body = self.eliminate_handlers_requests(arm.body, active_handlers);
                    }
                    new_handlers.push(h);
                }
                self.initialized_locals = base_init;
                push_inst_view(
                    self.unit,
                    IirInstView::EffectHandle {
                        computation: new_comp,
                        handlers: new_handlers,
                        outer,
                    },
                    ty,
                    span,
                )
            }

            other => self.rewrite_children(root, other, ty, span, |this, child| {
                this.eliminate_handlers_requests(child, active_handlers)
            }),
        }
    }

    fn inline_request_with_handler(
        &mut self,
        args: &[IirId],
        hd: &IirEffectHandler,
        req_meta: (DeclId, ExtraSlice, EffectAbi, u32, TypeRef),
        req_ty: TypeRef,
        req_span: SourceRange,
    ) -> IirId {
        let is_exhaustive = hd
            .arms
            .iter()
            .any(|arm| arm.guard.is_none() && pat_is_irrefutable(&self.unit.patterns, arm.pattern));

        // When the handler is partial, bind each request argument to a fresh local once so
        // both the `Match` scrutinee and the fallback `EffectRequest` reuse the evaluated args.
        let mut prefix_stmts: SmallVec<[IirId; 8]> = SmallVec::new();
        let mut eval_args: SmallVec<[IirId; 4]> = SmallVec::with_capacity(args.len());
        if !is_exhaustive {
            for &a in args {
                let a_ty = self.unit.tys[a.index()];
                let loc = self.fresh_local(a_ty, false);
                let let_inst = push_inst_view(
                    self.unit,
                    IirInstView::Let {
                        binding: loc,
                        value: a,
                    },
                    TypeRef::from_closed(TermId::VOID),
                    req_span,
                );
                prefix_stmts.push(let_inst);
                eval_args.push(push_inst_view(
                    self.unit,
                    IirInstView::Local(loc),
                    a_ty,
                    req_span,
                ));
            }
        } else {
            eval_args.extend_from_slice(args);
        }

        // Build scrutinee value from evaluated request arguments (each evaluated once).
        let scrutinee = if eval_args.is_empty() {
            push_inst_view(
                self.unit,
                IirInstView::Unit,
                TypeRef::from_closed(TermId::VOID),
                req_span,
            )
        } else if eval_args.len() == 1 {
            eval_args[0]
        } else {
            let elem_terms: SmallVec<[TermId; 4]> = eval_args
                .iter()
                .map(|a| self.unit.tys[a.index()].core)
                .collect();
            let tuple_core = self.fcu.pool.intern_term(
                fcu::ThreadId(0),
                &semantic_pool::TermKey::Tuple(&elem_terms),
            );
            let tuple_ty = TypeRef::from_closed(tuple_core);
            push_inst_view(
                self.unit,
                IirInstView::Tuple(eval_args.clone()),
                tuple_ty,
                req_span,
            )
        };

        // Check if any arm (body, guard, or embedded pat_exprs) contains `EffectResume` (Issue 0277).
        let has_resume = hd.arms.iter().any(|arm| {
            let mut pat_has = false;
            visit_pat_expr_insts(self.unit, arm.pattern, &mut |pe| {
                if !pat_has && inst_tree_contains_resume(self.unit, pe) {
                    pat_has = true;
                }
            });
            pat_has
                || inst_tree_contains_resume(self.unit, arm.guard)
                || inst_tree_contains_resume(self.unit, arm.body)
        });
        let req_is_void = is_void_term(self.fcu, req_ty.core);
        let (resume_label, resume_slot) = if has_resume {
            let lbl = self.fresh_label();
            let slot = if req_is_void {
                None
            } else {
                Some(self.fresh_local(req_ty, true))
            };
            (Some(lbl), slot)
        } else {
            (None, None)
        };

        // Clone `self.unit` snapshot minimally by cloning only the arms from a frozen snapshot
        // of the current unit.
        let src_snapshot = self.unit.clone();

        // Collect all arm-bound locals and arm-internal loop labels for hygienic renaming.
        let mut arm_bound_locals: FxHashSet<LocalIdx> = FxHashSet::default();
        let mut arm_inner_labels: FxHashSet<LocalIdx> = FxHashSet::default();
        for arm in &hd.arms {
            collect_pat_locals(&src_snapshot.patterns, arm.pattern, &mut arm_bound_locals);
            visit_pat_expr_insts(&src_snapshot, arm.pattern, &mut |pe| {
                collect_bound_locals_and_loops(
                    &src_snapshot,
                    pe,
                    &mut arm_bound_locals,
                    &mut arm_inner_labels,
                );
            });
            collect_bound_locals_and_loops(
                &src_snapshot,
                arm.guard,
                &mut arm_bound_locals,
                &mut arm_inner_labels,
            );
            collect_bound_locals_and_loops(
                &src_snapshot,
                arm.body,
                &mut arm_bound_locals,
                &mut arm_inner_labels,
            );
        }

        let mut local_remap: FxHashMap<LocalIdx, LocalIdx> = FxHashMap::default();
        for &loc in &arm_bound_locals {
            if let Some(meta) = src_snapshot.locals.get(loc.index()).copied() {
                let fresh = LocalIdx(self.unit.locals.len() as u32);
                self.unit.locals.push(meta);
                local_remap.insert(loc, fresh);
            }
        }
        let mut label_remap: FxHashMap<LocalIdx, LocalIdx> = FxHashMap::default();
        for &lbl in &arm_inner_labels {
            label_remap.insert(lbl, self.fresh_label());
        }

        let scrut_ty = self.unit.tys[scrutinee.index()];
        let scrut_drop_glue = if !is_void_term(self.fcu, scrut_ty.core)
            && crate::lower::term_needs_drop_iir(self.fcu, scrut_ty.core, 0)
        {
            self.unit
                .drop_glues
                .iter()
                .position(|g| g.ty == scrut_ty.core)
                .map(|i| i as u32)
                .or_else(|| {
                    Some(self.intern_drop_glue(DropGlueRoot::new(
                        scrut_ty.core,
                        crate::RuntimeEnvShapeId::EMPTY,
                    )))
                })
        } else {
            None
        };

        let mut cloned_arms: Vec<IirMatchArm> =
            Vec::with_capacity(hd.arms.len() + usize::from(!is_exhaustive));
        // Filter `active_callee_drops` to ONLY locals already initialized at this request site (Issue 0312).
        let callee_drops_snap: Vec<SmallVec<[IirId; 4]>> = self
            .active_callee_drops
            .iter()
            .filter_map(|scope| {
                let filtered: SmallVec<[IirId; 4]> = scope
                    .iter()
                    .copied()
                    .filter(|&d| drop_inst_is_initialized(self.unit, d, &self.initialized_locals))
                    .collect();
                if filtered.is_empty() {
                    None
                } else {
                    Some(filtered)
                }
            })
            .collect();
        let outer_drops_snap = self.active_outer_drops.clone();
        {
            let mut cloner = UnitCloner {
                src: &src_snapshot,
                dst: self.unit,
                fcu: self.fcu,
                local_remap: &local_remap,
                label_remap: &label_remap,
                callee_remap: None,
                drop_remap: None,
                vtable_remap: None,
                mp_base: 0,
                return_target: None,
                resume_target: resume_label.map(|lbl| (lbl, resume_slot)),
                arm_drops: Vec::new(),
                arm_initialized_locals: FxHashSet::default(),
                callee_drops: &callee_drops_snap,
                outer_drops: &outer_drops_snap,
                in_handler_arm: true,
                pending_callee_drops_for_break: false,
            };
            for arm in &hd.arms {
                cloner.arm_initialized_locals.clear();
                collect_pat_locals(
                    &src_snapshot.patterns,
                    arm.pattern,
                    &mut cloner.arm_initialized_locals,
                );
                let new_pat = cloner.clone_pat(arm.pattern);
                let new_guard = cloner.clone_inst(arm.guard);
                let new_body = cloner.clone_inst(arm.body);
                cloned_arms.push(IirMatchArm {
                    pattern: new_pat,
                    guard: new_guard,
                    body: new_body,
                });
            }
        }

        // Issue 0299: When an effect argument is moved by value into the handler and an arm's
        // pattern discards it without binding/observing any droppable value (e.g. `op(_) => {}`
        // or the synthetic wildcard fallback of `for pat if guard in iter`), bind the scrutinee
        // to a fresh local and drop it before executing the arm body.
        if let Some(dg_idx) = scrut_drop_glue {
            for arm in &mut cloned_arms {
                if !pat_moves_or_observes_drop(self.fcu, self.unit, arm.pattern) {
                    let discard_loc = self.fresh_local(scrut_ty, false);
                    arm.pattern = self.unit.patterns.push_binding(discard_loc, arm.pattern);
                    let drop_call = push_inst_view(
                        self.unit,
                        IirInstView::DropCall {
                            local: discard_loc,
                            action: CleanupActionKind::ScopeExitDrop,
                            drop_ty: scrut_ty.core,
                            drop_glue_idx: dg_idx,
                        },
                        TypeRef::from_closed(TermId::VOID),
                        req_span,
                    );
                    let body_ty = self.unit.tys[arm.body.index()];
                    arm.body = push_inst_view(
                        self.unit,
                        IirInstView::Block {
                            stmts: smallvec::smallvec![drop_call],
                            result: arm.body,
                        },
                        body_ty,
                        req_span,
                    );
                }
            }
        }

        // Partial inline handler: forward unmatched requests to any enclosing outer handler.
        if !is_exhaustive {
            let (op_decl, op_args, abi, allowed_index, signature) = req_meta;
            let fwd_args: SmallVec<[IirId; 4]> = eval_args
                .iter()
                .map(|&a| {
                    if let Some(IirInstView::Local(loc)) = self.unit.inst_view(a) {
                        push_inst_view(
                            self.unit,
                            IirInstView::Local(loc),
                            self.unit.tys[a.index()],
                            req_span,
                        )
                    } else {
                        a
                    }
                })
                .collect();
            let fwd_req = push_inst_view(
                self.unit,
                IirInstView::EffectRequest {
                    op_decl,
                    op_args,
                    abi,
                    allowed_index,
                    signature,
                    args: fwd_args,
                },
                req_ty,
                req_span,
            );
            let wild_pat = self.unit.patterns.push_wild();
            cloned_arms.push(IirMatchArm {
                pattern: wild_pat,
                guard: IirId::NONE,
                body: fwd_req,
            });
        }

        let match_id = push_inst_view(
            self.unit,
            IirInstView::Match {
                value: scrutinee,
                match_plan: MatchPlanIdx::NONE,
                arms: cloned_arms,
            },
            req_ty,
            req_span,
        );

        let body_id = if let Some(lbl) = resume_label {
            let mut loop_stmts: SmallVec<[IirId; 8]> = SmallVec::new();
            if let Some(slot) = resume_slot {
                let store = push_inst_view(
                    self.unit,
                    IirInstView::AssignLocal {
                        root: slot,
                        value: match_id,
                    },
                    TypeRef::from_closed(TermId::VOID),
                    req_span,
                );
                loop_stmts.push(store);
            } else {
                loop_stmts.push(match_id);
            }
            let brk = push_inst_view(
                self.unit,
                IirInstView::Break(lbl),
                TypeRef::from_closed(TermId::NEVER),
                req_span,
            );
            let loop_body = push_inst_view(
                self.unit,
                IirInstView::Block {
                    stmts: loop_stmts,
                    result: brk,
                },
                TypeRef::from_closed(TermId::VOID),
                req_span,
            );
            let loop_inst = push_inst_view(
                self.unit,
                IirInstView::Loop {
                    label: lbl,
                    body: loop_body,
                },
                TypeRef::from_closed(TermId::VOID),
                req_span,
            );
            let res = if let Some(slot) = resume_slot {
                push_inst_view(self.unit, IirInstView::Local(slot), req_ty, req_span)
            } else {
                push_inst_view(self.unit, IirInstView::Unit, req_ty, req_span)
            };
            push_inst_view(
                self.unit,
                IirInstView::Block {
                    stmts: smallvec::smallvec![loop_inst],
                    result: res,
                },
                req_ty,
                req_span,
            )
        } else {
            match_id
        };

        if prefix_stmts.is_empty() {
            body_id
        } else {
            push_inst_view(
                self.unit,
                IirInstView::Block {
                    stmts: prefix_stmts,
                    result: body_id,
                },
                req_ty,
                req_span,
            )
        }
    }

    fn rewrite_pat_exprs<F>(&mut self, pat: PatId, f: &mut F)
    where
        F: FnMut(&mut Self, IirId) -> IirId,
    {
        if pat == PatId::NONE {
            return;
        }
        let mut pat_ids: SmallVec<[PatId; 8]> = SmallVec::new();
        collect_pat_ids(&self.unit.patterns, pat, &mut pat_ids);
        for p in pat_ids {
            if let Some(idx) = self.unit.pat_exprs.iter().position(|&(pid, _)| pid == p) {
                let pe = self.unit.pat_exprs[idx].1;
                let new_pe = f(self, pe);
                self.unit.pat_exprs[idx].1 = new_pe;
            }
        }
    }

    fn rewrite_children<F>(
        &mut self,
        orig_id: IirId,
        view: IirInstView,
        ty: TypeRef,
        span: SourceRange,
        mut f: F,
    ) -> IirId
    where
        F: FnMut(&mut Self, IirId) -> IirId,
    {
        match view {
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
            | IirInstView::LitConstTerm(_)
            | IirInstView::Local(_)
            | IirInstView::FnRef { .. }
            | IirInstView::StaticAddr(_)
            | IirInstView::VariantUnit { .. }
            | IirInstView::OptionalAbsent
            | IirInstView::Break(_)
            | IirInstView::Continue(_)
            | IirInstView::DropCall { .. }
            | IirInstView::DropTraitObject { .. }
            | IirInstView::AbortOom => orig_id,

            IirInstView::ConstAddr { decl, value } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::ConstAddr { decl, value: nv },
                    ty,
                    span,
                )
            }
            IirInstView::Block { stmts, result } => {
                let mut changed = false;
                let mut ns: SmallVec<[IirId; 8]> = SmallVec::with_capacity(stmts.len());
                for s in stmts {
                    let n = f(self, s);
                    if n != s {
                        changed = true;
                    }
                    ns.push(n);
                }
                let nr = f(self, result);
                if !changed && nr == result {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::Block {
                        stmts: ns,
                        result: nr,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::Let { binding, value } => {
                let nv = f(self, value);
                self.initialized_locals.insert(binding);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Let { binding, value: nv }, ty, span)
            }
            IirInstView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
                drop_wilds,
            } => {
                let nv = f(self, value);
                let base_init = self.initialized_locals.clone();
                self.rewrite_pat_exprs(pattern, &mut f);
                collect_pat_locals(&self.unit.patterns, pattern, &mut self.initialized_locals);
                let ng = f(self, guard);
                let post_pat_init = self.initialized_locals.clone();
                self.initialized_locals = base_init;
                let no = f(self, otherwise);
                self.initialized_locals = post_pat_init;
                if nv == value && ng == guard && no == otherwise {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::LetPattern {
                        pattern,
                        value: nv,
                        guard: ng,
                        otherwise: no,
                        drop_wilds,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::AssignLocal { root, value } => {
                let nv = f(self, value);
                self.initialized_locals.insert(root);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::AssignLocal { root, value: nv },
                    ty,
                    span,
                )
            }
            IirInstView::AssignPlace {
                root,
                fields,
                value,
            } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::AssignPlace {
                        root,
                        fields,
                        value: nv,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                let nc = f(self, cond);
                let base_init = self.initialized_locals.clone();
                let nt = f(self, then_br);
                self.initialized_locals = base_init.clone();
                let ne = f(self, else_br);
                self.initialized_locals = base_init;
                if nc == cond && nt == then_br && ne == else_br {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::If {
                        cond: nc,
                        then_br: nt,
                        else_br: ne,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::Match {
                value,
                match_plan,
                arms,
            } => {
                let nv = f(self, value);
                let mut changed = nv != value;
                let base_init = self.initialized_locals.clone();
                let mut na = Vec::with_capacity(arms.len());
                for arm in arms {
                    self.initialized_locals = base_init.clone();
                    self.rewrite_pat_exprs(arm.pattern, &mut f);
                    collect_pat_locals(
                        &self.unit.patterns,
                        arm.pattern,
                        &mut self.initialized_locals,
                    );
                    let ng = f(self, arm.guard);
                    let nb = f(self, arm.body);
                    if ng != arm.guard || nb != arm.body {
                        changed = true;
                    }
                    na.push(IirMatchArm {
                        pattern: arm.pattern,
                        guard: ng,
                        body: nb,
                    });
                }
                self.initialized_locals = base_init;
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::Match {
                        value: nv,
                        match_plan,
                        arms: na,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::ErrorElim {
                value,
                match_plan,
                arms,
            } => {
                let nv = f(self, value);
                let mut changed = nv != value;
                let base_init = self.initialized_locals.clone();
                let mut na = Vec::with_capacity(arms.len());
                for arm in arms {
                    self.initialized_locals = base_init.clone();
                    self.rewrite_pat_exprs(arm.pattern, &mut f);
                    collect_pat_locals(
                        &self.unit.patterns,
                        arm.pattern,
                        &mut self.initialized_locals,
                    );
                    let ng = f(self, arm.guard);
                    let nb = f(self, arm.body);
                    if ng != arm.guard || nb != arm.body {
                        changed = true;
                    }
                    na.push(IirMatchArm {
                        pattern: arm.pattern,
                        guard: ng,
                        body: nb,
                    });
                }
                self.initialized_locals = base_init;
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::ErrorElim {
                        value: nv,
                        match_plan,
                        arms: na,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::Loop { label, body } => {
                let nb = f(self, body);
                if nb == body {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Loop { label, body: nb }, ty, span)
            }
            IirInstView::Return(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Return(nv), ty, span)
            }
            IirInstView::Discard(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Discard(nv), ty, span)
            }
            IirInstView::UnsafeScope(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::UnsafeScope(nv), ty, span)
            }
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                callsite_behavior_idx,
            } => {
                let mut changed = false;
                let na: SmallVec<[IirId; 8]> = args
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                let ne: SmallVec<[IirId; 2]> = env_args
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::CallDirect {
                        callee_idx,
                        args: na,
                        env_args: ne,
                        callsite_behavior_idx,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                callsite_behavior_idx,
            } => {
                let nc = f(self, callee);
                let mut changed = nc != callee;
                let na: SmallVec<[IirId; 8]> = args
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                let ne: SmallVec<[IirId; 2]> = env_args
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::CallIndirect {
                        callee: nc,
                        args: na,
                        env_args: ne,
                        callsite_behavior_idx,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => {
                let mut changed = false;
                let ni: SmallVec<[IirId; 4]> = inputs
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::Intrinsic {
                        family,
                        variant,
                        binding,
                        inputs: ni,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::DynCast {
                value,
                vtable_idx,
                by_pointer,
                env_args,
                method_callees,
                drop_glue_idx,
            } => {
                let nv = f(self, value);
                let mut changed = nv != value;
                let ne: SmallVec<[IirId; 2]> = env_args
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::DynCast {
                        value: nv,
                        vtable_idx,
                        by_pointer,
                        env_args: ne,
                        method_callees,
                        drop_glue_idx,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::DynCall {
                receiver,
                interface,
                member,
                by_value_receiver,
                args,
            } => {
                let nr = f(self, receiver);
                let mut changed = nr != receiver;
                let na: SmallVec<[IirId; 8]> = args
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::DynCall {
                        receiver: nr,
                        interface,
                        member,
                        by_value_receiver,
                        args: na,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::Tuple(items) => {
                let mut changed = false;
                let ni: SmallVec<[IirId; 4]> = items
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Tuple(ni), ty, span)
            }
            IirInstView::Array(items) => {
                let mut changed = false;
                let ni: SmallVec<[IirId; 4]> = items
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Array(ni), ty, span)
            }
            IirInstView::Record { decl, fields } => {
                let mut changed = false;
                let nf: SmallVec<[IirId; 4]> = fields
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::Record { decl, fields: nf },
                    ty,
                    span,
                )
            }
            IirInstView::AnonRecord(fields) => {
                let mut changed = false;
                let nf: SmallVec<[IirId; 4]> = fields
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::AnonRecord(nf), ty, span)
            }
            IirInstView::Variant {
                decl,
                index,
                fields,
            } => {
                let mut changed = false;
                let nf: SmallVec<[IirId; 4]> = fields
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::Variant {
                        decl,
                        index,
                        fields: nf,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::UnionInit {
                decl,
                field_index,
                value,
            } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::UnionInit {
                        decl,
                        field_index,
                        value: nv,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::Field { value, decl, index } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::Field {
                        value: nv,
                        decl,
                        index,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::AnonField { value, index } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::AnonField { value: nv, index },
                    ty,
                    span,
                )
            }
            IirInstView::Closure {
                body,
                params,
                captures,
                is_oneshot,
            } => {
                let mut changed = false;
                let mut nc = Vec::with_capacity(captures.len());
                for c in captures {
                    let ni = f(self, c.initializer);
                    if ni != c.initializer {
                        changed = true;
                    }
                    nc.push(IirCapture {
                        binding: c.binding,
                        ty: c.ty,
                        initializer: ni,
                    });
                }
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::Closure {
                        body,
                        params,
                        captures: nc,
                        is_oneshot,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::IntNeg(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::IntNeg(nv), ty, span)
            }
            IirInstView::IntBinary { op, left, right } => {
                let nl = f(self, left);
                let nr = f(self, right);
                if nl == left && nr == right {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::IntBinary {
                        op,
                        left: nl,
                        right: nr,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::FloatNeg(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::FloatNeg(nv), ty, span)
            }
            IirInstView::FloatBinary { op, left, right } => {
                let nl = f(self, left);
                let nr = f(self, right);
                if nl == left && nr == right {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::FloatBinary {
                        op,
                        left: nl,
                        right: nr,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::ScalarCmp { op, left, right } => {
                let nl = f(self, left);
                let nr = f(self, right);
                if nl == left && nr == right {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::ScalarCmp {
                        op,
                        left: nl,
                        right: nr,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::BitEq(l, r) => {
                let nl = f(self, l);
                let nr = f(self, r);
                if nl == l && nr == r {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::BitEq(nl, nr), ty, span)
            }
            IirInstView::Not(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Not(nv), ty, span)
            }
            IirInstView::And(l, r) => {
                let nl = f(self, l);
                let nr = f(self, r);
                if nl == l && nr == r {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::And(nl, nr), ty, span)
            }
            IirInstView::Or(l, r) => {
                let nl = f(self, l);
                let nr = f(self, r);
                if nl == l && nr == r {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::Or(nl, nr), ty, span)
            }
            IirInstView::UnaryConv { op, operand } => {
                let no = f(self, operand);
                if no == operand {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::UnaryConv { op, operand: no },
                    ty,
                    span,
                )
            }
            IirInstView::BitIndex(v, i) => {
                let nv = f(self, v);
                let ni = f(self, i);
                if nv == v && ni == i {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::BitIndex(nv, ni), ty, span)
            }
            IirInstView::BitConcat(l, r) => {
                let nl = f(self, l);
                let nr = f(self, r);
                if nl == l && nr == r {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::BitConcat(nl, nr), ty, span)
            }
            IirInstView::BitSlice { value, start, end } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::BitSlice {
                        value: nv,
                        start,
                        end,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::BitWindow { value, start, end } => {
                let nv = f(self, value);
                let ns = f(self, start);
                let ne = f(self, end);
                if nv == value && ns == start && ne == end {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::BitWindow {
                        value: nv,
                        start: ns,
                        end: ne,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::BitAssign {
                root,
                fields,
                storage_type,
                start,
                end,
                value,
            } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::BitAssign {
                        root,
                        fields,
                        storage_type,
                        start,
                        end,
                        value: nv,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::BitUpdate {
                root,
                fields,
                storage_type,
                selections,
                value,
            } => {
                let nv = f(self, value);
                let mut changed = nv != value;
                let ns: Vec<IirBitSelection> = selections
                    .into_iter()
                    .map(|s| match s {
                        IirBitSelection::Static { .. } => s,
                        IirBitSelection::Index(i) => {
                            let ni = f(self, i);
                            if ni != i {
                                changed = true;
                            }
                            IirBitSelection::Index(ni)
                        }
                        IirBitSelection::Window { start, end, width } => {
                            let ns = f(self, start);
                            let ne = f(self, end);
                            if ns != start || ne != end {
                                changed = true;
                            }
                            IirBitSelection::Window {
                                start: ns,
                                end: ne,
                                width,
                            }
                        }
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::BitUpdate {
                        root,
                        fields,
                        storage_type,
                        selections: ns,
                        value: nv,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::BitWritePtr {
                pointer,
                selections,
                value,
            } => {
                let np = f(self, pointer);
                let nv = f(self, value);
                let mut changed = np != pointer || nv != value;
                let ns: Vec<IirBitSelection> = selections
                    .into_iter()
                    .map(|s| match s {
                        IirBitSelection::Static { .. } => s,
                        IirBitSelection::Index(i) => {
                            let ni = f(self, i);
                            if ni != i {
                                changed = true;
                            }
                            IirBitSelection::Index(ni)
                        }
                        IirBitSelection::Window { start, end, width } => {
                            let ns = f(self, start);
                            let ne = f(self, end);
                            if ns != start || ne != end {
                                changed = true;
                            }
                            IirBitSelection::Window {
                                start: ns,
                                end: ne,
                                width,
                            }
                        }
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::BitWritePtr {
                        pointer: np,
                        selections: ns,
                        value: nv,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::AddressOf(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::AddressOf(nv), ty, span)
            }
            IirInstView::ReadPtr(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::ReadPtr(nv), ty, span)
            }
            IirInstView::WritePtr { pointer, value } => {
                let np = f(self, pointer);
                let nv = f(self, value);
                if np == pointer && nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::WritePtr {
                        pointer: np,
                        value: nv,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::PtrField {
                pointer,
                decl,
                index,
            } => {
                let np = f(self, pointer);
                if np == pointer {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::PtrField {
                        pointer: np,
                        decl,
                        index,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::PtrAnonField { pointer, index } => {
                let np = f(self, pointer);
                if np == pointer {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::PtrAnonField { pointer: np, index },
                    ty,
                    span,
                )
            }
            IirInstView::PtrElem { pointer, index } => {
                let np = f(self, pointer);
                let ni = f(self, index);
                if np == pointer && ni == index {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::PtrElem {
                        pointer: np,
                        index: ni,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::EnumVariantIndex { pointer } => {
                let np = f(self, pointer);
                if np == pointer {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::EnumVariantIndex { pointer: np },
                    ty,
                    span,
                )
            }
            IirInstView::OptionalPresent(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::OptionalPresent(nv), ty, span)
            }
            IirInstView::ErrorWrap { conversion, value } => {
                let nv = f(self, value);
                if nv == value {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::ErrorWrap {
                        conversion,
                        value: nv,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::EffectComputation { body, effects } => {
                let nb = f(self, body);
                if nb == body {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::EffectComputation { body: nb, effects },
                    ty,
                    span,
                )
            }
            IirInstView::EffectRun { computation, slots } => {
                let nc = f(self, computation);
                if nc == computation {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::EffectRun {
                        computation: nc,
                        slots,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::EffectRequest {
                op_decl,
                op_args,
                abi,
                allowed_index,
                signature,
                args,
            } => {
                let mut changed = false;
                let na: SmallVec<[IirId; 4]> = args
                    .into_iter()
                    .map(|a| {
                        let n = f(self, a);
                        if n != a {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::EffectRequest {
                        op_decl,
                        op_args,
                        abi,
                        allowed_index,
                        signature,
                        args: na,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                let nc = f(self, computation);
                let mut changed = nc != computation;
                let mut nh = Vec::with_capacity(handlers.len());
                for mut h in handlers {
                    for arm in &mut h.arms {
                        let ng = f(self, arm.guard);
                        let nb = f(self, arm.body);
                        if ng != arm.guard || nb != arm.body {
                            changed = true;
                        }
                        arm.guard = ng;
                        arm.body = nb;
                    }
                    nh.push(h);
                }
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::EffectHandle {
                        computation: nc,
                        handlers: nh,
                        outer,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::EffectResume(v) => {
                let nv = f(self, v);
                if nv == v {
                    return orig_id;
                }
                push_inst_view(self.unit, IirInstView::EffectResume(nv), ty, span)
            }
            IirInstView::CleanupScope {
                body,
                drops,
                synthetic,
            } => {
                let nb = f(self, body);
                let mut changed = nb != body;
                let nd: SmallVec<[IirId; 4]> = drops
                    .into_iter()
                    .map(|d| {
                        let n = f(self, d);
                        if n != d {
                            changed = true;
                        }
                        n
                    })
                    .collect();
                if !changed {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::CleanupScope {
                        body: nb,
                        drops: nd,
                        synthetic,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::DropCallPtr {
                ptr,
                action,
                drop_ty,
                drop_glue_idx,
            } => {
                let np = f(self, ptr);
                if np == ptr {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::DropCallPtr {
                        ptr: np,
                        action,
                        drop_ty,
                        drop_glue_idx,
                    },
                    ty,
                    span,
                )
            }
            IirInstView::RuntimeCheck { condition } => {
                let nc = f(self, condition);
                if nc == condition {
                    return orig_id;
                }
                push_inst_view(
                    self.unit,
                    IirInstView::RuntimeCheck { condition: nc },
                    ty,
                    span,
                )
            }
        }
    }
}

/// Clones instructions and patterns from `src` into `dst`, applying hygienic local/label/callee
/// remappings and optional `Return` / `EffectResume` lowering to labeled `Break`.
struct UnitCloner<'a> {
    src: &'a IirUnit,
    dst: &'a mut IirUnit,
    fcu: &'a Fcu,
    local_remap: &'a FxHashMap<LocalIdx, LocalIdx>,
    label_remap: &'a FxHashMap<LocalIdx, LocalIdx>,
    callee_remap: Option<&'a [u32]>,
    drop_remap: Option<&'a [u32]>,
    vtable_remap: Option<&'a [u32]>,
    mp_base: u32,
    return_target: Option<(LocalIdx, Option<LocalIdx>, TypeRef)>,
    resume_target: Option<(LocalIdx, Option<LocalIdx>)>,
    arm_drops: Vec<SmallVec<[IirId; 4]>>,
    arm_initialized_locals: FxHashSet<LocalIdx>,
    callee_drops: &'a [SmallVec<[IirId; 4]>],
    #[allow(dead_code)]
    outer_drops: &'a [SmallVec<[IirId; 4]>],
    in_handler_arm: bool,
    pending_callee_drops_for_break: bool,
}

impl<'a> UnitCloner<'a> {
    fn is_outer_drop_inst(&self, inst: IirId) -> bool {
        match self.src.inst_view(inst) {
            Some(IirInstView::DropCall { local, .. })
            | Some(IirInstView::DropTraitObject { local, .. }) => {
                !self.local_remap.contains_key(&local)
            }
            Some(IirInstView::DropCallPtr { ptr, .. }) => {
                let mut cur = ptr;
                for _ in 0..8 {
                    match self.src.inst_view(cur) {
                        Some(IirInstView::AddressOf(inner))
                        | Some(IirInstView::PtrField { pointer: inner, .. })
                        | Some(IirInstView::PtrAnonField { pointer: inner, .. }) => cur = inner,
                        Some(IirInstView::Local(l)) => return !self.local_remap.contains_key(&l),
                        _ => return false,
                    }
                }
                false
            }
            Some(IirInstView::If { then_br, .. }) => self.is_outer_drop_inst(then_br),
            _ => false,
        }
    }

    fn push_dst_drops_lifo(
        &mut self,
        scopes: &[SmallVec<[IirId; 4]>],
        out: &mut SmallVec<[IirId; 8]>,
    ) {
        for scope in scopes.iter().rev() {
            for &d in scope {
                // `d` already refers to locals in `self.dst`; duplicate the drop instruction directly.
                if let Some(view) = self.dst.inst_view(d) {
                    let ty = self.dst.tys[d.index()];
                    let sp = self.dst.spans[d.index()];
                    out.push(push_inst_view(self.dst, view, ty, sp));
                }
            }
        }
    }

    fn map_local(&self, l: LocalIdx) -> LocalIdx {
        self.local_remap.get(&l).copied().unwrap_or(l)
    }

    fn map_label(&self, l: LocalIdx) -> LocalIdx {
        self.label_remap.get(&l).copied().unwrap_or(l)
    }

    fn map_callee(&self, idx: u32) -> u32 {
        self.callee_remap
            .and_then(|m| m.get(idx as usize).copied())
            .unwrap_or(idx)
    }

    fn map_drop(&self, idx: u32) -> u32 {
        self.drop_remap
            .and_then(|m| m.get(idx as usize).copied())
            .unwrap_or(idx)
    }

    fn map_vtable(&self, idx: u32) -> u32 {
        self.vtable_remap
            .and_then(|m| m.get(idx as usize).copied())
            .unwrap_or(idx)
    }

    fn map_mp(&self, mp: MatchPlanIdx) -> MatchPlanIdx {
        if mp == MatchPlanIdx::NONE {
            MatchPlanIdx::NONE
        } else {
            MatchPlanIdx(mp.0 + self.mp_base)
        }
    }

    fn clone_pat(&mut self, pat: PatId) -> PatId {
        if pat == PatId::NONE {
            return PatId::NONE;
        }
        let cloned = match self.src.patterns.view(pat) {
            PatView::Wild => self.dst.patterns.push_wild(),
            PatView::Unit => self.dst.patterns.push_unit(),
            PatView::OptionalAbsent => self.dst.patterns.push_optional_absent(),
            PatView::OptionalPresent(inner) => {
                let ni = self.clone_pat(inner);
                self.dst.patterns.push_optional_present(ni)
            }
            PatView::Binding { local, inner } => {
                let ni = self.clone_pat(inner);
                self.dst.patterns.push_binding(self.map_local(local), ni)
            }
            PatView::Observe { local, inner } => {
                let ni = self.clone_pat(inner);
                self.dst.patterns.push_observe(self.map_local(local), ni)
            }
            PatView::ErrorResult { label, inner } => {
                let ni = self.clone_pat(inner);
                self.dst.patterns.push_error_result(label, ni)
            }
            PatView::LitInline(lit) => self.dst.patterns.push_lit_inline(lit),
            PatView::LitTerm(t) => self.dst.patterns.push_lit_term(t),
            PatView::LitPending {
                is_float,
                negative,
                spelling,
            } => self
                .dst
                .patterns
                .push_lit_pending(is_float, negative, spelling),
            PatView::VariantUnit { declaration, index } => {
                self.dst.patterns.push_variant(declaration, index, &[])
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                let nf: Vec<PatId> = fields.iter().map(|p| self.clone_pat(p)).collect();
                self.dst.patterns.push_variant(declaration, index, &nf)
            }
            PatView::Record {
                declaration,
                fields,
            } => {
                let nf: Vec<PatId> = fields.iter().map(|p| self.clone_pat(p)).collect();
                self.dst.patterns.push_record(declaration, &nf)
            }
            PatView::AnonRecord(fields) => {
                let nf: Vec<_> = fields
                    .iter()
                    .map(|(sym, p)| (sym, self.clone_pat(p)))
                    .collect();
                self.dst.patterns.push_anon_record(&nf)
            }
            PatView::Tuple(fields) => {
                let nf: Vec<PatId> = fields.iter().map(|p| self.clone_pat(p)).collect();
                self.dst.patterns.push_tuple(&nf)
            }
            PatView::TypeTuple(fields) => {
                let nf: Vec<PatId> = fields.iter().map(|p| self.clone_pat(p)).collect();
                self.dst.patterns.push_type_tuple(&nf)
            }
            PatView::NominalType {
                declaration,
                fields,
            } => {
                let nf: Vec<PatId> = fields.iter().map(|p| self.clone_pat(p)).collect();
                self.dst.patterns.push_nominal_type(declaration, &nf)
            }
            PatView::NormalForm { head, arguments } => {
                let na: Vec<PatId> = arguments.iter().map(|p| self.clone_pat(p)).collect();
                self.dst.patterns.push_normal_form(head, &na)
            }
            PatView::Or(pats) => {
                let np: Vec<PatId> = pats.iter().map(|p| self.clone_pat(p)).collect();
                self.dst.patterns.push_or(&np)
            }
            PatView::Guard { pattern, condition } => {
                let np = self.clone_pat(pattern);
                self.dst.patterns.push_guard(np, condition)
            }
            PatView::Then { first, value, next } => {
                let nf = self.clone_pat(first);
                let nn = self.clone_pat(next);
                self.dst.patterns.push_then(nf, value, nn)
            }
            PatView::Remap { pattern, bindings } => {
                let np = self.clone_pat(pattern);
                let nb: Vec<(LocalIdx, LocalIdx)> = bindings
                    .iter()
                    .map(|(a, b)| (self.map_local(a), self.map_local(b)))
                    .collect();
                self.dst.patterns.push_remap(np, &nb)
            }
            PatView::CodeEvidence(outs) => {
                let dst_decl = self.dst.key.decl;
                let no: Vec<(LocalIdx, TypeRef)> = outs
                    .iter()
                    .map(|(l, t)| {
                        (
                            self.map_local(l),
                            remap_type_ref_env(self.fcu, self.src, dst_decl, self.local_remap, t),
                        )
                    })
                    .collect();
                self.dst.patterns.push_code_evidence(&no)
            }
            PatView::Unknown(..) => self.dst.patterns.push_wild(),
        };
        // Clone any lowered pat_expr attached to `pat`.
        if let Some(&(_, pe)) = self.src.pat_exprs.iter().find(|&&(p, _)| p == pat) {
            let new_pe = self.clone_inst(pe);
            self.dst.pat_exprs.push((cloned, new_pe));
        }
        cloned
    }

    fn clone_inst(&mut self, id: IirId) -> IirId {
        if !id.is_some() {
            return IirId::NONE;
        }
        let Some(view) = self.src.inst_view(id) else {
            return IirId::NONE;
        };
        let dst_decl = self.dst.key.decl;
        let ty = remap_type_ref_env(
            self.fcu,
            self.src,
            dst_decl,
            self.local_remap,
            self.src.tys[id.index()],
        );
        let span = self.src.spans[id.index()];

        let new_view = match view {
            IirInstView::Unit => IirInstView::Unit,
            IirInstView::LitBool(b) => IirInstView::LitBool(b),
            IirInstView::LitChar(c) => IirInstView::LitChar(c),
            IirInstView::LitF16(v) => IirInstView::LitF16(v),
            IirInstView::LitBf16(v) => IirInstView::LitBf16(v),
            IirInstView::LitF32(v) => IirInstView::LitF32(v),
            IirInstView::LitF64(v) => IirInstView::LitF64(v),
            IirInstView::LitI64(v) => IirInstView::LitI64(v),
            IirInstView::LitU64(v) => IirInstView::LitU64(v),
            IirInstView::LitStr(s) => IirInstView::LitStr(s),
            IirInstView::LitSym(s) => IirInstView::LitSym(s),
            IirInstView::LitConstTerm(t) => IirInstView::LitConstTerm(t),
            IirInstView::Local(l) => IirInstView::Local(self.map_local(l)),
            IirInstView::FnRef { callee_idx } => IirInstView::FnRef {
                callee_idx: self.map_callee(callee_idx),
            },
            IirInstView::StaticAddr(d) => IirInstView::StaticAddr(d),
            IirInstView::ConstAddr { decl, value } => IirInstView::ConstAddr {
                decl,
                value: self.clone_inst(value),
            },
            IirInstView::Block { stmts, result } => {
                // If this handler-arm block ends in an outer `Break(lbl)` or `Continue(lbl)`
                // (jumping out of or continuing an enclosing loop outside the inlined handler)
                // and the inlined callee has live `CleanupScope` drops, splice `callee_drops` in
                // LIFO order right between arm-local drops and outer-loop drops so destruction
                // order is strictly LIFO.
                let is_outer_loop_jump = self.in_handler_arm
                    && !self.callee_drops.is_empty()
                    && !self.pending_callee_drops_for_break
                    && match self.src.inst_view(result) {
                        Some(IirInstView::Break(l) | IirInstView::Continue(l)) => {
                            !self.label_remap.contains_key(&l)
                        }
                        Some(IirInstView::Return(v)) => v.is_none() && self.return_target.is_none(),
                        _ => false,
                    };
                if is_outer_loop_jump {
                    self.pending_callee_drops_for_break = true;
                    let mut new_stmts: SmallVec<[IirId; 8]> =
                        stmts.into_iter().map(|s| self.clone_inst(s)).collect();
                    if self.pending_callee_drops_for_break {
                        self.pending_callee_drops_for_break = false;
                        self.push_dst_drops_lifo(self.callee_drops, &mut new_stmts);
                    }
                    let mapped_jmp = match self.src.inst_view(result) {
                        Some(IirInstView::Break(l)) => push_inst_view(
                            self.dst,
                            IirInstView::Break(self.map_label(l)),
                            TypeRef::from_closed(TermId::NEVER),
                            span,
                        ),
                        Some(IirInstView::Continue(l)) => push_inst_view(
                            self.dst,
                            IirInstView::Continue(self.map_label(l)),
                            TypeRef::from_closed(TermId::NEVER),
                            span,
                        ),
                        Some(IirInstView::Return(_)) => push_inst_view(
                            self.dst,
                            IirInstView::Return(IirId::NONE),
                            TypeRef::from_closed(TermId::NEVER),
                            span,
                        ),
                        _ => self.clone_inst(result),
                    };
                    IirInstView::Block {
                        stmts: new_stmts,
                        result: mapped_jmp,
                    }
                } else {
                    IirInstView::Block {
                        stmts: stmts.into_iter().map(|s| self.clone_inst(s)).collect(),
                        result: self.clone_inst(result),
                    }
                }
            }
            IirInstView::Let { binding, value } => {
                let nv = self.clone_inst(value);
                if self.in_handler_arm {
                    self.arm_initialized_locals.insert(binding);
                }
                IirInstView::Let {
                    binding: self.map_local(binding),
                    value: nv,
                }
            }
            IirInstView::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
                drop_wilds,
            } => {
                let nv = self.clone_inst(value);
                let base_init = self.arm_initialized_locals.clone();
                let np = self.clone_pat(pattern);
                if self.in_handler_arm {
                    collect_pat_locals(
                        &self.src.patterns,
                        pattern,
                        &mut self.arm_initialized_locals,
                    );
                }
                let ng = self.clone_inst(guard);
                let post_pat_init = self.arm_initialized_locals.clone();
                self.arm_initialized_locals = base_init;
                let no = self.clone_inst(otherwise);
                self.arm_initialized_locals = post_pat_init;
                IirInstView::LetPattern {
                    pattern: np,
                    value: nv,
                    guard: ng,
                    otherwise: no,
                    drop_wilds,
                }
            }
            IirInstView::AssignLocal { root, value } => {
                let nv = self.clone_inst(value);
                if self.in_handler_arm {
                    self.arm_initialized_locals.insert(root);
                }
                IirInstView::AssignLocal {
                    root: self.map_local(root),
                    value: nv,
                }
            }
            IirInstView::AssignPlace {
                root,
                fields,
                value,
            } => IirInstView::AssignPlace {
                root: self.map_local(root),
                fields,
                value: self.clone_inst(value),
            },
            IirInstView::If {
                cond,
                then_br,
                else_br,
            } => {
                let nc = self.clone_inst(cond);
                let base_init = self.arm_initialized_locals.clone();
                let nt = self.clone_inst(then_br);
                self.arm_initialized_locals = base_init.clone();
                let ne = self.clone_inst(else_br);
                self.arm_initialized_locals = base_init;
                IirInstView::If {
                    cond: nc,
                    then_br: nt,
                    else_br: ne,
                }
            }
            IirInstView::Match {
                value,
                match_plan,
                arms,
            } => {
                let nv = self.clone_inst(value);
                let base_init = self.arm_initialized_locals.clone();
                let mut new_arms = Vec::with_capacity(arms.len());
                for a in arms {
                    self.arm_initialized_locals = base_init.clone();
                    let np = self.clone_pat(a.pattern);
                    if self.in_handler_arm {
                        collect_pat_locals(
                            &self.src.patterns,
                            a.pattern,
                            &mut self.arm_initialized_locals,
                        );
                    }
                    let ng = self.clone_inst(a.guard);
                    let nb = self.clone_inst(a.body);
                    new_arms.push(IirMatchArm {
                        pattern: np,
                        guard: ng,
                        body: nb,
                    });
                }
                self.arm_initialized_locals = base_init;
                IirInstView::Match {
                    value: nv,
                    match_plan: self.map_mp(match_plan),
                    arms: new_arms,
                }
            }
            IirInstView::ErrorElim {
                value,
                match_plan,
                arms,
            } => {
                let nv = self.clone_inst(value);
                let base_init = self.arm_initialized_locals.clone();
                let mut new_arms = Vec::with_capacity(arms.len());
                for a in arms {
                    self.arm_initialized_locals = base_init.clone();
                    let np = self.clone_pat(a.pattern);
                    if self.in_handler_arm {
                        collect_pat_locals(
                            &self.src.patterns,
                            a.pattern,
                            &mut self.arm_initialized_locals,
                        );
                    }
                    let ng = self.clone_inst(a.guard);
                    let nb = self.clone_inst(a.body);
                    new_arms.push(IirMatchArm {
                        pattern: np,
                        guard: ng,
                        body: nb,
                    });
                }
                self.arm_initialized_locals = base_init;
                IirInstView::ErrorElim {
                    value: nv,
                    match_plan: self.map_mp(match_plan),
                    arms: new_arms,
                }
            }
            IirInstView::Loop { label, body } => IirInstView::Loop {
                label: self.map_label(label),
                body: self.clone_inst(body),
            },
            IirInstView::Break(l) => {
                if self.in_handler_arm
                    && !self.callee_drops.is_empty()
                    && !self.label_remap.contains_key(&l)
                {
                    let mut stmts: SmallVec<[IirId; 8]> = SmallVec::new();
                    self.push_dst_drops_lifo(self.callee_drops, &mut stmts);
                    let brk = push_inst_view(
                        self.dst,
                        IirInstView::Break(self.map_label(l)),
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                    return push_inst_view(
                        self.dst,
                        IirInstView::Block { stmts, result: brk },
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                }
                IirInstView::Break(self.map_label(l))
            }
            IirInstView::Continue(l) => {
                if self.in_handler_arm
                    && !self.callee_drops.is_empty()
                    && !self.label_remap.contains_key(&l)
                {
                    let mut stmts: SmallVec<[IirId; 8]> = SmallVec::new();
                    self.push_dst_drops_lifo(self.callee_drops, &mut stmts);
                    let cont = push_inst_view(
                        self.dst,
                        IirInstView::Continue(self.map_label(l)),
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                    return push_inst_view(
                        self.dst,
                        IirInstView::Block {
                            stmts,
                            result: cont,
                        },
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                }
                IirInstView::Continue(self.map_label(l))
            }
            IirInstView::Return(v) => {
                // Issue 0377: `affine_cleanup` now attaches exact-liveness LIFO drops for ALL
                // scopes (`[arm_drops..., outer_drops...]`) directly to `Return`'s `CleanupScope`,
                // so never run stale block-exit `self.outer_drops`. Instead, splice `callee_drops`
                // between arm-local drops and outer drops inside the `Return`'s `CleanupScope`
                // (or directly before `Return` when no outer drop was attached).
                let want_callee_splice = self.in_handler_arm
                    && self.return_target.is_none()
                    && !self.callee_drops.is_empty()
                    && !self.pending_callee_drops_for_break;
                if want_callee_splice && v.is_some() {
                    self.pending_callee_drops_for_break = true;
                }
                let nv = self.clone_inst(v);
                if let Some((lbl, slot_opt, ret_ty)) = self.return_target {
                    let mut stmts: SmallVec<[IirId; 8]> = SmallVec::new();
                    if let Some(slot) = slot_opt {
                        let coerced = coerce_error_return(self.fcu, self.dst, nv, ret_ty, span);
                        let assign_val = if coerced.is_some() {
                            coerced
                        } else {
                            push_inst_view(
                                self.dst,
                                IirInstView::Unit,
                                TypeRef::from_closed(TermId::VOID),
                                span,
                            )
                        };
                        stmts.push(push_inst_view(
                            self.dst,
                            IirInstView::AssignLocal {
                                root: slot,
                                value: assign_val,
                            },
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        ));
                    } else if nv.is_some() {
                        stmts.push(nv);
                    }
                    let brk = push_inst_view(
                        self.dst,
                        IirInstView::Break(lbl),
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                    return push_inst_view(
                        self.dst,
                        IirInstView::Block { stmts, result: brk },
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                }
                let still_unspliced = if want_callee_splice && v.is_some() {
                    let rem = self.pending_callee_drops_for_break;
                    self.pending_callee_drops_for_break = false;
                    rem
                } else {
                    want_callee_splice && v.is_none()
                };
                if still_unspliced {
                    let mut stmts: SmallVec<[IirId; 8]> = SmallVec::new();
                    let ret_val =
                        if nv.is_some() && !is_void_term(self.fcu, self.dst.tys[nv.index()].core) {
                            let v_ty = self.dst.tys[nv.index()];
                            let tmp = LocalIdx(self.dst.locals.len() as u32);
                            self.dst.locals.push(IirLocalMeta {
                                name: semantic_pool::OptSymId::NONE,
                                ty: v_ty,
                                flags: body_ir::LocalFlags::empty(),
                                scope_depth: 0,
                            });
                            stmts.push(push_inst_view(
                                self.dst,
                                IirInstView::Let {
                                    binding: tmp,
                                    value: nv,
                                },
                                TypeRef::from_closed(TermId::VOID),
                                span,
                            ));
                            push_inst_view(self.dst, IirInstView::Local(tmp), v_ty, span)
                        } else {
                            if nv.is_some() {
                                stmts.push(nv);
                            }
                            IirId::NONE
                        };
                    self.push_dst_drops_lifo(self.callee_drops, &mut stmts);
                    let ret = push_inst_view(
                        self.dst,
                        IirInstView::Return(ret_val),
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                    return push_inst_view(
                        self.dst,
                        IirInstView::Block { stmts, result: ret },
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                }
                IirInstView::Return(nv)
            }
            IirInstView::EffectResume(v) => {
                let nv = self.clone_inst(v);
                if let Some((lbl, slot_opt)) = self.resume_target {
                    let mut stmts: SmallVec<[IirId; 8]> = SmallVec::new();
                    if let Some(slot) = slot_opt {
                        let assign_val = if nv.is_some() {
                            nv
                        } else {
                            push_inst_view(
                                self.dst,
                                IirInstView::Unit,
                                TypeRef::from_closed(TermId::VOID),
                                span,
                            )
                        };
                        stmts.push(push_inst_view(
                            self.dst,
                            IirInstView::AssignLocal {
                                root: slot,
                                value: assign_val,
                            },
                            TypeRef::from_closed(TermId::VOID),
                            span,
                        ));
                    } else if nv.is_some() {
                        stmts.push(nv);
                    }
                    // Run handler-arm-local `CleanupScope` drops in LIFO order before resuming,
                    // filtering out locals declared AFTER this `EffectResume` site (Issue 0312).
                    let arm_drops_copy = self.arm_drops.clone();
                    let arm_init_snap = self.arm_initialized_locals.clone();
                    for scope in arm_drops_copy.iter().rev() {
                        for &d in scope {
                            if drop_inst_is_initialized(self.src, d, &arm_init_snap) {
                                stmts.push(self.clone_inst(d));
                            }
                        }
                    }
                    let brk = push_inst_view(
                        self.dst,
                        IirInstView::Break(lbl),
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                    return push_inst_view(
                        self.dst,
                        IirInstView::Block { stmts, result: brk },
                        TypeRef::from_closed(TermId::NEVER),
                        span,
                    );
                }
                IirInstView::EffectResume(nv)
            }
            IirInstView::Discard(v) => IirInstView::Discard(self.clone_inst(v)),
            IirInstView::UnsafeScope(v) => IirInstView::UnsafeScope(self.clone_inst(v)),
            IirInstView::CallDirect {
                callee_idx,
                args,
                env_args,
                callsite_behavior_idx: _,
            } => IirInstView::CallDirect {
                callee_idx: self.map_callee(callee_idx),
                args: args.into_iter().map(|a| self.clone_inst(a)).collect(),
                env_args: env_args.into_iter().map(|a| self.clone_inst(a)).collect(),
                callsite_behavior_idx: None,
            },
            IirInstView::CallIndirect {
                callee,
                args,
                env_args,
                callsite_behavior_idx: _,
            } => IirInstView::CallIndirect {
                callee: self.clone_inst(callee),
                args: args.into_iter().map(|a| self.clone_inst(a)).collect(),
                env_args: env_args.into_iter().map(|a| self.clone_inst(a)).collect(),
                callsite_behavior_idx: None,
            },
            IirInstView::Intrinsic {
                family,
                variant,
                binding,
                inputs,
            } => IirInstView::Intrinsic {
                family,
                variant,
                binding,
                inputs: inputs.into_iter().map(|a| self.clone_inst(a)).collect(),
            },
            IirInstView::DynCast {
                value,
                vtable_idx,
                by_pointer,
                env_args,
                method_callees,
                drop_glue_idx,
            } => IirInstView::DynCast {
                value: self.clone_inst(value),
                vtable_idx: self.map_vtable(vtable_idx),
                by_pointer,
                env_args: env_args.into_iter().map(|a| self.clone_inst(a)).collect(),
                method_callees: method_callees
                    .into_iter()
                    .map(|c| self.map_callee(c))
                    .collect(),
                drop_glue_idx: drop_glue_idx.map(|d| self.map_drop(d)),
            },
            IirInstView::DynCall {
                receiver,
                interface,
                member,
                by_value_receiver,
                args,
            } => IirInstView::DynCall {
                receiver: self.clone_inst(receiver),
                interface,
                member,
                by_value_receiver,
                args: args.into_iter().map(|a| self.clone_inst(a)).collect(),
            },
            IirInstView::Tuple(items) => {
                IirInstView::Tuple(items.into_iter().map(|a| self.clone_inst(a)).collect())
            }
            IirInstView::Array(items) => {
                IirInstView::Array(items.into_iter().map(|a| self.clone_inst(a)).collect())
            }
            IirInstView::Record { decl, fields } => IirInstView::Record {
                decl,
                fields: fields.into_iter().map(|a| self.clone_inst(a)).collect(),
            },
            IirInstView::AnonRecord(fields) => {
                IirInstView::AnonRecord(fields.into_iter().map(|a| self.clone_inst(a)).collect())
            }
            IirInstView::VariantUnit { decl, index } => IirInstView::VariantUnit { decl, index },
            IirInstView::Variant {
                decl,
                index,
                fields,
            } => IirInstView::Variant {
                decl,
                index,
                fields: fields.into_iter().map(|a| self.clone_inst(a)).collect(),
            },
            IirInstView::UnionInit {
                decl,
                field_index,
                value,
            } => IirInstView::UnionInit {
                decl,
                field_index,
                value: self.clone_inst(value),
            },
            IirInstView::Field { value, decl, index } => IirInstView::Field {
                value: self.clone_inst(value),
                decl,
                index,
            },
            IirInstView::AnonField { value, index } => IirInstView::AnonField {
                value: self.clone_inst(value),
                index,
            },
            IirInstView::Closure {
                body,
                params,
                captures,
                is_oneshot,
            } => {
                // Inside a closure, Return/Resume/Break/Continue belong to the closure,
                // NOT the outer inlined fn or enclosing handler arm (Issue 0228)!
                let saved_ret = self.return_target.take();
                let saved_res = self.resume_target.take();
                let saved_in_arm = self.in_handler_arm;
                let saved_pending = self.pending_callee_drops_for_break;
                let saved_arm_drops = std::mem::take(&mut self.arm_drops);
                let saved_arm_init = std::mem::take(&mut self.arm_initialized_locals);
                self.in_handler_arm = false;
                self.pending_callee_drops_for_break = false;
                let new_body = self.clone_inst(body);
                self.return_target = saved_ret;
                self.resume_target = saved_res;
                self.in_handler_arm = saved_in_arm;
                self.pending_callee_drops_for_break = saved_pending;
                self.arm_drops = saved_arm_drops;
                self.arm_initialized_locals = saved_arm_init;
                IirInstView::Closure {
                    body: new_body,
                    params: params.into_iter().map(|l| self.map_local(l)).collect(),
                    captures: captures
                        .into_iter()
                        .map(|c| IirCapture {
                            binding: self.map_local(c.binding),
                            ty: c.ty,
                            initializer: self.clone_inst(c.initializer),
                        })
                        .collect(),
                    is_oneshot,
                }
            }
            IirInstView::IntNeg(v) => IirInstView::IntNeg(self.clone_inst(v)),
            IirInstView::IntBinary { op, left, right } => IirInstView::IntBinary {
                op,
                left: self.clone_inst(left),
                right: self.clone_inst(right),
            },
            IirInstView::FloatNeg(v) => IirInstView::FloatNeg(self.clone_inst(v)),
            IirInstView::FloatBinary { op, left, right } => IirInstView::FloatBinary {
                op,
                left: self.clone_inst(left),
                right: self.clone_inst(right),
            },
            IirInstView::ScalarCmp { op, left, right } => IirInstView::ScalarCmp {
                op,
                left: self.clone_inst(left),
                right: self.clone_inst(right),
            },
            IirInstView::BitEq(l, r) => IirInstView::BitEq(self.clone_inst(l), self.clone_inst(r)),
            IirInstView::Not(v) => IirInstView::Not(self.clone_inst(v)),
            IirInstView::And(l, r) => IirInstView::And(self.clone_inst(l), self.clone_inst(r)),
            IirInstView::Or(l, r) => IirInstView::Or(self.clone_inst(l), self.clone_inst(r)),
            IirInstView::UnaryConv { op, operand } => IirInstView::UnaryConv {
                op,
                operand: self.clone_inst(operand),
            },
            IirInstView::BitIndex(v, i) => {
                IirInstView::BitIndex(self.clone_inst(v), self.clone_inst(i))
            }
            IirInstView::BitConcat(l, r) => {
                IirInstView::BitConcat(self.clone_inst(l), self.clone_inst(r))
            }
            IirInstView::BitSlice { value, start, end } => IirInstView::BitSlice {
                value: self.clone_inst(value),
                start,
                end,
            },
            IirInstView::BitWindow { value, start, end } => IirInstView::BitWindow {
                value: self.clone_inst(value),
                start: self.clone_inst(start),
                end: self.clone_inst(end),
            },
            IirInstView::BitAssign {
                root,
                fields,
                storage_type,
                start,
                end,
                value,
            } => IirInstView::BitAssign {
                root: self.map_local(root),
                fields,
                storage_type,
                start,
                end,
                value: self.clone_inst(value),
            },
            IirInstView::BitUpdate {
                root,
                fields,
                storage_type,
                selections,
                value,
            } => IirInstView::BitUpdate {
                root: self.map_local(root),
                fields,
                storage_type,
                selections: selections
                    .into_iter()
                    .map(|s| match s {
                        IirBitSelection::Static { .. } => s,
                        IirBitSelection::Index(i) => IirBitSelection::Index(self.clone_inst(i)),
                        IirBitSelection::Window { start, end, width } => IirBitSelection::Window {
                            start: self.clone_inst(start),
                            end: self.clone_inst(end),
                            width,
                        },
                    })
                    .collect(),
                value: self.clone_inst(value),
            },
            IirInstView::BitWritePtr {
                pointer,
                selections,
                value,
            } => IirInstView::BitWritePtr {
                pointer: self.clone_inst(pointer),
                selections: selections
                    .into_iter()
                    .map(|s| match s {
                        IirBitSelection::Static { .. } => s,
                        IirBitSelection::Index(i) => IirBitSelection::Index(self.clone_inst(i)),
                        IirBitSelection::Window { start, end, width } => IirBitSelection::Window {
                            start: self.clone_inst(start),
                            end: self.clone_inst(end),
                            width,
                        },
                    })
                    .collect(),
                value: self.clone_inst(value),
            },
            IirInstView::AddressOf(v) => IirInstView::AddressOf(self.clone_inst(v)),
            IirInstView::ReadPtr(v) => IirInstView::ReadPtr(self.clone_inst(v)),
            IirInstView::WritePtr { pointer, value } => IirInstView::WritePtr {
                pointer: self.clone_inst(pointer),
                value: self.clone_inst(value),
            },
            IirInstView::PtrField {
                pointer,
                decl,
                index,
            } => IirInstView::PtrField {
                pointer: self.clone_inst(pointer),
                decl,
                index,
            },
            IirInstView::PtrAnonField { pointer, index } => IirInstView::PtrAnonField {
                pointer: self.clone_inst(pointer),
                index,
            },
            IirInstView::PtrElem { pointer, index } => IirInstView::PtrElem {
                pointer: self.clone_inst(pointer),
                index: self.clone_inst(index),
            },
            IirInstView::EnumVariantIndex { pointer } => IirInstView::EnumVariantIndex {
                pointer: self.clone_inst(pointer),
            },
            IirInstView::OptionalPresent(v) => IirInstView::OptionalPresent(self.clone_inst(v)),
            IirInstView::OptionalAbsent => IirInstView::OptionalAbsent,
            IirInstView::ErrorWrap { conversion, value } => IirInstView::ErrorWrap {
                conversion,
                value: self.clone_inst(value),
            },
            IirInstView::EffectComputation { body, effects } => IirInstView::EffectComputation {
                body: self.clone_inst(body),
                effects,
            },
            IirInstView::EffectRun { computation, slots } => IirInstView::EffectRun {
                computation: self.clone_inst(computation),
                slots,
            },
            IirInstView::EffectRequest {
                op_decl,
                op_args,
                abi,
                allowed_index,
                signature,
                args,
            } => IirInstView::EffectRequest {
                op_decl,
                op_args,
                abi,
                allowed_index,
                signature,
                args: args.into_iter().map(|a| self.clone_inst(a)).collect(),
            },
            IirInstView::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                let comp = self.clone_inst(computation);
                // Inside an inner handler's arms, EffectResume belongs to that inner handler!
                let saved_res = self.resume_target.take();
                let mut new_handlers = Vec::with_capacity(handlers.len());
                for h in handlers {
                    let arms = h
                        .arms
                        .into_iter()
                        .map(|a| IirMatchArm {
                            pattern: self.clone_pat(a.pattern),
                            guard: self.clone_inst(a.guard),
                            body: self.clone_inst(a.body),
                        })
                        .collect();
                    new_handlers.push(IirEffectHandler { arms, ..h });
                }
                self.resume_target = saved_res;
                IirInstView::EffectHandle {
                    computation: comp,
                    handlers: new_handlers,
                    outer,
                }
            }
            IirInstView::CleanupScope {
                body,
                drops,
                synthetic,
            } => {
                if self.in_handler_arm && !synthetic {
                    self.arm_drops.push(drops.clone());
                }
                let saved_pending = self.pending_callee_drops_for_break;
                self.pending_callee_drops_for_break = false;
                let new_body = self.clone_inst(body);
                self.pending_callee_drops_for_break = saved_pending;
                if self.in_handler_arm && !synthetic {
                    self.arm_drops.pop();
                }
                let mut new_drops: SmallVec<[IirId; 4]> = SmallVec::with_capacity(drops.len());
                for d in drops {
                    if self.pending_callee_drops_for_break && self.is_outer_drop_inst(d) {
                        self.pending_callee_drops_for_break = false;
                        let mut spliced: SmallVec<[IirId; 8]> = SmallVec::new();
                        self.push_dst_drops_lifo(self.callee_drops, &mut spliced);
                        new_drops.extend(spliced);
                    }
                    new_drops.push(self.clone_inst(d));
                }
                IirInstView::CleanupScope {
                    body: new_body,
                    drops: new_drops,
                    synthetic,
                }
            }
            IirInstView::DropCall {
                local,
                action,
                drop_ty,
                drop_glue_idx,
            } => IirInstView::DropCall {
                local: self.map_local(local),
                action,
                drop_ty,
                drop_glue_idx: self.map_drop(drop_glue_idx),
            },
            IirInstView::DropCallPtr {
                ptr,
                action,
                drop_ty,
                drop_glue_idx,
            } => IirInstView::DropCallPtr {
                ptr: self.clone_inst(ptr),
                action,
                drop_ty,
                drop_glue_idx: self.map_drop(drop_glue_idx),
            },
            IirInstView::DropTraitObject { local, interface } => IirInstView::DropTraitObject {
                local: self.map_local(local),
                interface,
            },
            IirInstView::RuntimeCheck { condition } => IirInstView::RuntimeCheck {
                condition: self.clone_inst(condition),
            },
            IirInstView::AbortOom => IirInstView::AbortOom,
        };
        let _ = self.fcu;
        push_inst_view(self.dst, new_view, ty, span)
    }
}

fn collect_pat_ids(store: &PatternStore, pat: PatId, out: &mut SmallVec<[PatId; 8]>) {
    if pat == PatId::NONE {
        return;
    }
    out.push(pat);
    match store.view(pat) {
        PatView::Binding { inner, .. }
        | PatView::Observe { inner, .. }
        | PatView::OptionalPresent(inner)
        | PatView::ErrorResult { inner, .. }
        | PatView::Guard { pattern: inner, .. }
        | PatView::Remap { pattern: inner, .. } => collect_pat_ids(store, inner, out),
        PatView::Variant { fields, .. }
        | PatView::Record { fields, .. }
        | PatView::Tuple(fields)
        | PatView::TypeTuple(fields)
        | PatView::NominalType { fields, .. }
        | PatView::NormalForm {
            arguments: fields, ..
        }
        | PatView::Or(fields) => {
            for p in fields.iter() {
                collect_pat_ids(store, p, out);
            }
        }
        PatView::AnonRecord(fields) => {
            for (_, p) in fields.iter() {
                collect_pat_ids(store, p, out);
            }
        }
        PatView::Then { first, next, .. } => {
            collect_pat_ids(store, first, out);
            collect_pat_ids(store, next, out);
        }
        PatView::Wild
        | PatView::Unit
        | PatView::OptionalAbsent
        | PatView::LitInline(_)
        | PatView::LitTerm(_)
        | PatView::LitPending { .. }
        | PatView::VariantUnit { .. }
        | PatView::CodeEvidence(_)
        | PatView::Unknown(..) => {}
    }
}

pub(crate) fn visit_pat_expr_insts(unit: &IirUnit, pat: PatId, f: &mut impl FnMut(IirId)) {
    if pat == PatId::NONE || unit.pat_exprs.is_empty() {
        return;
    }
    let mut pat_ids: SmallVec<[PatId; 8]> = SmallVec::new();
    collect_pat_ids(&unit.patterns, pat, &mut pat_ids);
    for p in pat_ids {
        if let Some(&(_, pe)) = unit.pat_exprs.iter().find(|&&(pid, _)| pid == p) {
            f(pe);
        }
    }
}

fn visit_inst_children_with_pat_exprs(
    unit: &IirUnit,
    view: &IirInstView,
    f: &mut impl FnMut(IirId),
) {
    visit_inst_children(view, f);
    match view {
        IirInstView::LetPattern { pattern, .. } => {
            visit_pat_expr_insts(unit, *pattern, f);
        }
        IirInstView::Match { arms, .. } | IirInstView::ErrorElim { arms, .. } => {
            for a in arms {
                visit_pat_expr_insts(unit, a.pattern, f);
            }
        }
        IirInstView::EffectHandle { handlers, .. } => {
            for h in handlers {
                for a in &h.arms {
                    visit_pat_expr_insts(unit, a.pattern, f);
                }
            }
        }
        _ => {}
    }
}

fn inst_tree_contains_return(unit: &IirUnit, root: IirId) -> bool {
    if !root.is_some() {
        return false;
    }
    let Some(view) = unit.inst_view(root) else {
        return false;
    };
    match view {
        IirInstView::Return(_) => true,
        IirInstView::Closure { captures, .. } => captures
            .iter()
            .any(|c| inst_tree_contains_return(unit, c.initializer)),
        other => {
            let mut found = false;
            visit_inst_children_with_pat_exprs(unit, &other, &mut |c| {
                if !found && inst_tree_contains_return(unit, c) {
                    found = true;
                }
            });
            found
        }
    }
}

fn inst_tree_contains_resume(unit: &IirUnit, root: IirId) -> bool {
    if !root.is_some() {
        return false;
    }
    let Some(view) = unit.inst_view(root) else {
        return false;
    };
    match view {
        IirInstView::EffectResume(_) => true,
        IirInstView::Closure { captures, .. } => captures
            .iter()
            .any(|c| inst_tree_contains_resume(unit, c.initializer)),
        IirInstView::EffectHandle { computation, .. } => {
            inst_tree_contains_resume(unit, computation)
        }
        other => {
            let mut found = false;
            visit_inst_children_with_pat_exprs(unit, &other, &mut |c| {
                if !found && inst_tree_contains_resume(unit, c) {
                    found = true;
                }
            });
            found
        }
    }
}

fn pat_is_irrefutable(store: &PatternStore, pat: PatId) -> bool {
    if !pat.is_some() {
        return true;
    }
    match store.view(pat) {
        PatView::Wild => true,
        PatView::Binding { inner, .. } | PatView::Observe { inner, .. } => {
            !inner.is_some() || pat_is_irrefutable(store, inner)
        }
        PatView::Tuple(elems) => elems.iter().all(|p| pat_is_irrefutable(store, p)),
        _ => false,
    }
}

fn collect_pat_locals(store: &PatternStore, pat: PatId, out: &mut FxHashSet<LocalIdx>) {
    if pat == PatId::NONE {
        return;
    }
    match store.view(pat) {
        PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
            out.insert(local);
            collect_pat_locals(store, inner, out);
        }
        PatView::OptionalPresent(i)
        | PatView::ErrorResult { inner: i, .. }
        | PatView::Guard { pattern: i, .. } => collect_pat_locals(store, i, out),
        PatView::Variant { fields, .. }
        | PatView::Record { fields, .. }
        | PatView::Tuple(fields)
        | PatView::TypeTuple(fields)
        | PatView::NominalType { fields, .. }
        | PatView::NormalForm {
            arguments: fields, ..
        }
        | PatView::Or(fields) => {
            for p in fields.iter() {
                collect_pat_locals(store, p, out);
            }
        }
        PatView::AnonRecord(fields) => {
            for (_, p) in fields.iter() {
                collect_pat_locals(store, p, out);
            }
        }
        PatView::Then { first, next, .. } => {
            collect_pat_locals(store, first, out);
            collect_pat_locals(store, next, out);
        }
        PatView::Remap { pattern, bindings } => {
            collect_pat_locals(store, pattern, out);
            for (a, b) in bindings.iter() {
                out.insert(a);
                out.insert(b);
            }
        }
        PatView::CodeEvidence(outs) => {
            for (l, _) in outs.iter() {
                out.insert(l);
            }
        }
        PatView::Wild
        | PatView::Unit
        | PatView::OptionalAbsent
        | PatView::LitInline(_)
        | PatView::LitTerm(_)
        | PatView::LitPending { .. }
        | PatView::VariantUnit { .. }
        | PatView::Unknown(..) => {}
    }
}

fn collect_bound_locals_and_loops(
    unit: &IirUnit,
    root: IirId,
    locals: &mut FxHashSet<LocalIdx>,
    labels: &mut FxHashSet<LocalIdx>,
) {
    if !root.is_some() {
        return;
    }
    let Some(view) = unit.inst_view(root) else {
        return;
    };
    match &view {
        IirInstView::Let { binding, .. } => {
            locals.insert(*binding);
        }
        IirInstView::LetPattern { pattern, .. } => {
            collect_pat_locals(&unit.patterns, *pattern, locals);
        }
        IirInstView::Match { arms, .. } | IirInstView::ErrorElim { arms, .. } => {
            for a in arms {
                collect_pat_locals(&unit.patterns, a.pattern, locals);
            }
        }
        IirInstView::Loop { label, .. } => {
            labels.insert(*label);
        }
        IirInstView::Closure { params, .. } => {
            for &p in params {
                locals.insert(p);
            }
        }
        _ => {}
    }
    visit_inst_children_with_pat_exprs(unit, &view, &mut |c| {
        collect_bound_locals_and_loops(unit, c, locals, labels);
    });
}

pub(crate) fn visit_inst_children(view: &IirInstView, f: &mut impl FnMut(IirId)) {
    match view {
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
        | IirInstView::LitConstTerm(_)
        | IirInstView::Local(_)
        | IirInstView::FnRef { .. }
        | IirInstView::StaticAddr(_)
        | IirInstView::VariantUnit { .. }
        | IirInstView::OptionalAbsent
        | IirInstView::Break(_)
        | IirInstView::Continue(_)
        | IirInstView::DropCall { .. }
        | IirInstView::DropTraitObject { .. }
        | IirInstView::AbortOom => {}

        IirInstView::ConstAddr { value, .. }
        | IirInstView::Let { value, .. }
        | IirInstView::AssignLocal { value, .. }
        | IirInstView::AssignPlace { value, .. }
        | IirInstView::Loop { body: value, .. }
        | IirInstView::Return(value)
        | IirInstView::Discard(value)
        | IirInstView::UnsafeScope(value)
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
        | IirInstView::EffectResume(value)
        | IirInstView::DropCallPtr { ptr: value, .. }
        | IirInstView::RuntimeCheck { condition: value } => f(*value),

        IirInstView::Block { stmts, result } => {
            for &s in stmts {
                f(s);
            }
            f(*result);
        }
        IirInstView::LetPattern {
            value,
            guard,
            otherwise,
            ..
        } => {
            f(*value);
            f(*guard);
            f(*otherwise);
        }
        IirInstView::If {
            cond,
            then_br,
            else_br,
        } => {
            f(*cond);
            f(*then_br);
            f(*else_br);
        }
        IirInstView::Match { value, arms, .. } | IirInstView::ErrorElim { value, arms, .. } => {
            f(*value);
            for a in arms {
                f(a.guard);
                f(a.body);
            }
        }
        IirInstView::CallDirect { args, env_args, .. } => {
            for &a in args {
                f(a);
            }
            for &e in env_args {
                f(e);
            }
        }
        IirInstView::CallIndirect {
            callee,
            args,
            env_args,
            ..
        } => {
            f(*callee);
            for &a in args {
                f(a);
            }
            for &e in env_args {
                f(e);
            }
        }
        IirInstView::Intrinsic { inputs, .. } => {
            for &i in inputs {
                f(i);
            }
        }
        IirInstView::DynCast {
            value, env_args, ..
        } => {
            f(*value);
            for &e in env_args {
                f(e);
            }
        }
        IirInstView::DynCall { receiver, args, .. } => {
            f(*receiver);
            for &a in args {
                f(a);
            }
        }
        IirInstView::Tuple(items)
        | IirInstView::Array(items)
        | IirInstView::Record { fields: items, .. }
        | IirInstView::AnonRecord(items)
        | IirInstView::Variant { fields: items, .. }
        | IirInstView::EffectRequest { args: items, .. } => {
            for &i in items {
                f(i);
            }
        }
        IirInstView::UnionInit { value, .. } | IirInstView::EnumVariantIndex { pointer: value } => {
            f(*value)
        }
        IirInstView::Closure { body, captures, .. } => {
            for c in captures {
                f(c.initializer);
            }
            f(*body);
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
        }
        | IirInstView::PtrElem {
            pointer: left,
            index: right,
        } => {
            f(*left);
            f(*right);
        }
        IirInstView::BitWindow { value, start, end } => {
            f(*value);
            f(*start);
            f(*end);
        }
        IirInstView::BitUpdate {
            selections, value, ..
        } => {
            f(*value);
            for s in selections {
                match s {
                    IirBitSelection::Static { .. } => {}
                    IirBitSelection::Index(i) => f(*i),
                    IirBitSelection::Window { start, end, .. } => {
                        f(*start);
                        f(*end);
                    }
                }
            }
        }
        IirInstView::BitWritePtr {
            pointer,
            selections,
            value,
        } => {
            f(*pointer);
            f(*value);
            for s in selections {
                match s {
                    IirBitSelection::Static { .. } => {}
                    IirBitSelection::Index(i) => f(*i),
                    IirBitSelection::Window { start, end, .. } => {
                        f(*start);
                        f(*end);
                    }
                }
            }
        }
        IirInstView::EffectHandle {
            computation,
            handlers,
            ..
        } => {
            f(*computation);
            for h in handlers {
                for a in &h.arms {
                    f(a.guard);
                    f(a.body);
                }
            }
        }
        IirInstView::CleanupScope { body, drops, .. } => {
            f(*body);
            for &d in drops {
                f(d);
            }
        }
    }
}

/// Encode any [`IirInstView`] back into `unit`'s SoA instruction stream.
pub(crate) fn push_inst_view(
    unit: &mut IirUnit,
    view: IirInstView,
    ty: TypeRef,
    span: SourceRange,
) -> IirId {
    match view {
        IirInstView::Unit => unit.push_inst(IirOp::Unit, 0, ty, span),
        IirInstView::LitBool(b) => unit.push_inst(IirOp::LitBool, b as u64, ty, span),
        IirInstView::LitChar(c) => unit.push_inst(IirOp::LitChar, c as u64, ty, span),
        IirInstView::LitF16(v) => unit.push_inst(IirOp::LitF16, v as u64, ty, span),
        IirInstView::LitBf16(v) => unit.push_inst(IirOp::LitBf16, v as u64, ty, span),
        IirInstView::LitF32(v) => unit.push_inst(IirOp::LitF32, v as u64, ty, span),
        IirInstView::LitF64(v) => unit.push_inst(IirOp::LitF64, v, ty, span),
        IirInstView::LitI64(v) => unit.push_inst(IirOp::LitI64, v as u64, ty, span),
        IirInstView::LitU64(v) => unit.push_inst(IirOp::LitU64, v, ty, span),
        IirInstView::LitStr(s) => unit.push_inst(IirOp::LitStr, s.0 as u64, ty, span),
        IirInstView::LitSym(s) => unit.push_inst(IirOp::LitSym, s.0 as u64, ty, span),
        IirInstView::LitConstTerm(t) => unit.push_inst(IirOp::LitConstTerm, t.0 as u64, ty, span),
        IirInstView::Local(l) => unit.push_inst(IirOp::Local, l.0 as u64, ty, span),
        IirInstView::FnRef { callee_idx } => {
            unit.push_inst(IirOp::FnRef, callee_idx as u64, ty, span)
        }
        IirInstView::StaticAddr(d) => unit.push_inst(IirOp::StaticAddr, d.0 as u64, ty, span),
        IirInstView::ConstAddr { decl, value } => {
            unit.push_inst(IirOp::ConstAddr, pack2(decl.0, value.0), ty, span)
        }
        IirInstView::Block { stmts, result } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(stmts.len() as u32);
            for s in stmts {
                unit.extra.push(s.0);
            }
            unit.push_inst(IirOp::Block, pack2(result.0, idx), ty, span)
        }
        IirInstView::Let { binding, value } => {
            unit.push_inst(IirOp::Let, pack2(binding.0, value.0), ty, span)
        }
        IirInstView::LetPattern {
            pattern,
            value,
            guard,
            otherwise,
            drop_wilds,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra
                .extend_from_slice(&[value.0, guard.0, otherwise.0, u32::from(drop_wilds)]);
            unit.push_inst(IirOp::LetPattern, pack2(pattern.0, idx), ty, span)
        }
        IirInstView::AssignLocal { root, value } => {
            unit.push_inst(IirOp::AssignLocal, pack2(root.0, value.0), ty, span)
        }
        IirInstView::AssignPlace {
            root,
            fields,
            value,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(root.0);
            unit.extra.push(fields.len() as u32);
            for f in fields {
                unit.extra.push(f.owner.to_raw());
                unit.extra.push(f.index);
            }
            unit.push_inst(IirOp::AssignPlace, pack2(value.0, idx), ty, span)
        }
        IirInstView::If {
            cond,
            then_br,
            else_br,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[then_br.0, else_br.0]);
            unit.push_inst(IirOp::If, pack2(cond.0, idx), ty, span)
        }
        IirInstView::Match {
            value,
            match_plan,
            arms,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(match_plan.0);
            unit.extra.push(arms.len() as u32);
            for a in arms {
                unit.extra
                    .extend_from_slice(&[a.pattern.0, a.guard.0, a.body.0]);
            }
            unit.push_inst(IirOp::Match, pack2(value.0, idx), ty, span)
        }
        IirInstView::ErrorElim {
            value,
            match_plan,
            arms,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(match_plan.0);
            unit.extra.push(arms.len() as u32);
            for a in arms {
                unit.extra
                    .extend_from_slice(&[a.pattern.0, a.guard.0, a.body.0]);
            }
            unit.push_inst(IirOp::ErrorElim, pack2(value.0, idx), ty, span)
        }
        IirInstView::Loop { label, body } => {
            unit.push_inst(IirOp::Loop, pack2(label.0, body.0), ty, span)
        }
        IirInstView::Break(l) => unit.push_inst(IirOp::Break, l.0 as u64, ty, span),
        IirInstView::Continue(l) => unit.push_inst(IirOp::Continue, l.0 as u64, ty, span),
        IirInstView::Return(v) => unit.push_inst(IirOp::Return, v.0 as u64, ty, span),
        IirInstView::Discard(v) => unit.push_inst(IirOp::Discard, v.0 as u64, ty, span),
        IirInstView::UnsafeScope(v) => unit.push_inst(IirOp::UnsafeScope, v.0 as u64, ty, span),
        IirInstView::CallDirect {
            callee_idx,
            args,
            env_args,
            callsite_behavior_idx,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(args.len() as u32);
            unit.extra.push(env_args.len() as u32);
            unit.extra.push(callsite_behavior_idx.unwrap_or(u32::MAX));
            for a in args {
                unit.extra.push(a.0);
            }
            for e in env_args {
                unit.extra.push(e.0);
            }
            unit.push_inst(IirOp::CallDirect, pack2(callee_idx, idx), ty, span)
        }
        IirInstView::CallIndirect {
            callee,
            args,
            env_args,
            callsite_behavior_idx,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(args.len() as u32);
            unit.extra.push(env_args.len() as u32);
            unit.extra.push(callsite_behavior_idx.unwrap_or(u32::MAX));
            for a in args {
                unit.extra.push(a.0);
            }
            for e in env_args {
                unit.extra.push(e.0);
            }
            unit.push_inst(IirOp::CallIndirect, pack2(callee.0, idx), ty, span)
        }
        IirInstView::Intrinsic {
            family,
            variant,
            binding,
            inputs,
        } => {
            let idx = unit.extra.len() as u32;
            let (flags, op_id, sig_term_raw) = match binding {
                Some(b) => {
                    let fl = 1u8 | ((b.comptime as u8) << 1) | ((b.sig_kind as u8 & 0x3) << 2);
                    (fl, b.operation_id, b.sig_term.0)
                }
                None => (0, 0, TermId::VOID.0),
            };
            unit.extra
                .extend_from_slice(&[family.0, variant, sig_term_raw, inputs.len() as u32]);
            for i in inputs {
                unit.extra.push(i.0);
            }
            unit.push_inst(IirOp::Intrinsic, pack_flags24(flags, op_id, idx), ty, span)
        }
        IirInstView::DynCast {
            value,
            vtable_idx,
            by_pointer,
            env_args,
            method_callees,
            drop_glue_idx,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra
                .extend_from_slice(&[vtable_idx, by_pointer as u32, env_args.len() as u32]);
            for e in env_args {
                unit.extra.push(e.0);
            }
            unit.extra.push(method_callees.len() as u32);
            for mc in method_callees {
                unit.extra.push(mc);
            }
            unit.extra.push(drop_glue_idx.map_or(0, |d| d + 1));
            unit.push_inst(IirOp::DynCast, pack2(value.0, idx), ty, span)
        }
        IirInstView::DynCall {
            receiver,
            interface,
            member,
            by_value_receiver,
            args,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[
                interface.0,
                member.0,
                by_value_receiver as u32,
                args.len() as u32,
            ]);
            for a in args {
                unit.extra.push(a.0);
            }
            unit.push_inst(IirOp::DynCall, pack2(receiver.0, idx), ty, span)
        }
        IirInstView::Tuple(items) => {
            let idx = unit.extra.len() as u32;
            let len = items.len() as u32;
            for i in items {
                unit.extra.push(i.0);
            }
            unit.push_inst(IirOp::Tuple, pack2(len, idx), ty, span)
        }
        IirInstView::Array(items) => {
            let idx = unit.extra.len() as u32;
            let len = items.len() as u32;
            for i in items {
                unit.extra.push(i.0);
            }
            unit.push_inst(IirOp::Array, pack2(len, idx), ty, span)
        }
        IirInstView::AnonRecord(items) => {
            let idx = unit.extra.len() as u32;
            let len = items.len() as u32;
            for i in items {
                unit.extra.push(i.0);
            }
            unit.push_inst(IirOp::AnonRecord, pack2(len, idx), ty, span)
        }
        IirInstView::Record { decl, fields } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(fields.len() as u32);
            for f in fields {
                unit.extra.push(f.0);
            }
            unit.push_inst(IirOp::Record, pack2(decl.0, idx), ty, span)
        }
        IirInstView::VariantUnit { decl, index } => {
            unit.push_inst(IirOp::VariantUnit, pack2(decl.0, index), ty, span)
        }
        IirInstView::Variant {
            decl,
            index,
            fields,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(index);
            unit.extra.push(fields.len() as u32);
            for f in fields {
                unit.extra.push(f.0);
            }
            unit.push_inst(IirOp::Variant, pack2(decl.0, idx), ty, span)
        }
        IirInstView::UnionInit {
            decl,
            field_index,
            value,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(field_index);
            unit.extra.push(value.0);
            unit.push_inst(IirOp::UnionInit, pack2(decl.0, idx), ty, span)
        }
        IirInstView::Field { value, decl, index } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[decl.0, index]);
            unit.push_inst(IirOp::Field, pack2(value.0, idx), ty, span)
        }
        IirInstView::AnonField { value, index } => {
            unit.push_inst(IirOp::AnonField, pack2(value.0, index), ty, span)
        }
        IirInstView::Closure {
            body,
            params,
            captures,
            is_oneshot,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(params.len() as u32);
            let clen_word = (captures.len() as u32) | if is_oneshot { 1u32 << 31 } else { 0 };
            unit.extra.push(clen_word);
            for p in params {
                unit.extra.push(p.0);
            }
            for c in captures {
                unit.extra.extend_from_slice(&[
                    c.binding.0,
                    c.ty.core.0,
                    c.ty.env.0,
                    c.initializer.0,
                ]);
            }
            unit.push_inst(IirOp::Closure, pack2(body.0, idx), ty, span)
        }
        IirInstView::IntNeg(v) => unit.push_inst(IirOp::IntNeg, v.0 as u64, ty, span),
        IirInstView::IntBinary { op, left, right } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[left.0, right.0]);
            unit.push_inst(IirOp::IntBinary, pack_sub(op as u8, idx), ty, span)
        }
        IirInstView::FloatNeg(v) => unit.push_inst(IirOp::FloatNeg, v.0 as u64, ty, span),
        IirInstView::FloatBinary { op, left, right } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[left.0, right.0]);
            let sub = op.to_raw_op().0 - body_ir::RawOp::FLOAT_ADD.0;
            unit.push_inst(IirOp::FloatBinary, pack_sub(sub, idx), ty, span)
        }
        IirInstView::ScalarCmp { op, left, right } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[left.0, right.0]);
            unit.push_inst(IirOp::ScalarCmp, pack_sub(op as u8, idx), ty, span)
        }
        IirInstView::BitEq(l, r) => unit.push_inst(IirOp::BitEq, pack2(l.0, r.0), ty, span),
        IirInstView::Not(v) => unit.push_inst(IirOp::Not, v.0 as u64, ty, span),
        IirInstView::And(l, r) => unit.push_inst(IirOp::And, pack2(l.0, r.0), ty, span),
        IirInstView::Or(l, r) => unit.push_inst(IirOp::Or, pack2(l.0, r.0), ty, span),
        IirInstView::UnaryConv { op, operand } => {
            unit.push_inst(IirOp::UnaryConv, pack_sub(op as u8, operand.0), ty, span)
        }
        IirInstView::BitIndex(v, i) => unit.push_inst(IirOp::BitIndex, pack2(v.0, i.0), ty, span),
        IirInstView::BitConcat(l, r) => unit.push_inst(IirOp::BitConcat, pack2(l.0, r.0), ty, span),
        IirInstView::BitSlice { value, start, end } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[start, end]);
            unit.push_inst(IirOp::BitSlice, pack2(value.0, idx), ty, span)
        }
        IirInstView::BitWindow { value, start, end } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[start.0, end.0]);
            unit.push_inst(IirOp::BitWindow, pack2(value.0, idx), ty, span)
        }
        IirInstView::BitAssign {
            root,
            fields,
            storage_type,
            start,
            end,
            value,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[
                storage_type.core.0,
                storage_type.env.0,
                start,
                end,
                root.0,
                fields.len() as u32,
            ]);
            for f in fields {
                unit.extra.push(f.owner.to_raw());
                unit.extra.push(f.index);
            }
            unit.push_inst(IirOp::BitAssign, pack2(value.0, idx), ty, span)
        }
        IirInstView::BitUpdate {
            root,
            fields,
            storage_type,
            selections,
            value,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[
                storage_type.core.0,
                storage_type.env.0,
                root.0,
                fields.len() as u32,
                selections.len() as u32,
            ]);
            for f in fields {
                unit.extra.push(f.owner.to_raw());
                unit.extra.push(f.index);
            }
            encode_iir_bit_selections(&mut unit.extra, &selections);
            unit.push_inst(IirOp::BitUpdate, pack2(value.0, idx), ty, span)
        }
        IirInstView::BitWritePtr {
            pointer,
            selections,
            value,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(value.0);
            unit.extra.push(selections.len() as u32);
            encode_iir_bit_selections(&mut unit.extra, &selections);
            unit.push_inst(IirOp::BitWritePtr, pack2(pointer.0, idx), ty, span)
        }
        IirInstView::AddressOf(v) => unit.push_inst(IirOp::AddressOf, v.0 as u64, ty, span),
        IirInstView::ReadPtr(v) => unit.push_inst(IirOp::ReadPtr, v.0 as u64, ty, span),
        IirInstView::WritePtr { pointer, value } => {
            unit.push_inst(IirOp::WritePtr, pack2(pointer.0, value.0), ty, span)
        }
        IirInstView::PtrField {
            pointer,
            decl,
            index,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[decl.0, index]);
            unit.push_inst(IirOp::PtrField, pack2(pointer.0, idx), ty, span)
        }
        IirInstView::PtrAnonField { pointer, index } => {
            unit.push_inst(IirOp::PtrAnonField, pack2(pointer.0, index), ty, span)
        }
        IirInstView::PtrElem { pointer, index } => {
            unit.push_inst(IirOp::PtrElem, pack2(pointer.0, index.0), ty, span)
        }
        IirInstView::EnumVariantIndex { pointer } => {
            unit.push_inst(IirOp::EnumVariantIndex, pointer.0 as u64, ty, span)
        }
        IirInstView::OptionalPresent(v) => {
            unit.push_inst(IirOp::OptionalPresent, v.0 as u64, ty, span)
        }
        IirInstView::OptionalAbsent => unit.push_inst(IirOp::OptionalAbsent, 0, ty, span),
        IirInstView::ErrorWrap { conversion, value } => unit.push_inst(
            IirOp::ErrorWrap,
            pack_sub(conversion as u8, value.0),
            ty,
            span,
        ),
        IirInstView::EffectComputation { body, effects } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(effects.len() as u32);
            for (d, s) in effects {
                unit.extra.extend_from_slice(&[d.0, s.start, s.len]);
            }
            unit.push_inst(IirOp::EffectComputation, pack2(body.0, idx), ty, span)
        }
        IirInstView::EffectRun { computation, slots } => {
            let idx = unit.extra.len() as u32;
            unit.extra.push(slots.len() as u32);
            for s in slots {
                unit.extra.push(s);
            }
            unit.push_inst(IirOp::EffectRun, pack2(computation.0, idx), ty, span)
        }
        IirInstView::EffectRequest {
            op_decl,
            op_args,
            abi,
            allowed_index,
            signature,
            args,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra.extend_from_slice(&[
                op_decl.0,
                op_args.start,
                op_args.len,
                signature.core.0,
                signature.env.0,
                args.len() as u32,
            ]);
            for a in args {
                unit.extra.push(a.0);
            }
            unit.push_inst(
                IirOp::EffectRequest,
                pack_flags24(abi as u8, allowed_index, idx),
                ty,
                span,
            )
        }
        IirInstView::EffectHandle {
            computation,
            handlers,
            outer,
        } => {
            let mut h_offs: Vec<u32> = Vec::with_capacity(handlers.len());
            for hd in handlers {
                let off = unit.extra.len() as u32;
                let abi_word = (hd.abi as u32) | ((hd.is_inline as u32) << 8);
                unit.extra.extend_from_slice(&[
                    hd.op_decl.0,
                    hd.op_args.start,
                    hd.op_args.len,
                    abi_word,
                    hd.fallback.unwrap_or(u32::MAX),
                    hd.signature.core.0,
                    hd.signature.env.0,
                    hd.arms.len() as u32,
                ]);
                for a in hd.arms {
                    unit.extra
                        .extend_from_slice(&[a.pattern.0, a.guard.0, a.body.0]);
                }
                h_offs.push(off);
            }
            let idx = unit.extra.len() as u32;
            unit.extra.push(h_offs.len() as u32);
            unit.extra.push(outer.len() as u32);
            unit.extra.extend_from_slice(&h_offs);
            for (d, s) in outer {
                unit.extra.extend_from_slice(&[d.0, s.start, s.len]);
            }
            unit.push_inst(IirOp::EffectHandle, pack2(computation.0, idx), ty, span)
        }
        IirInstView::EffectResume(v) => unit.push_inst(IirOp::EffectResume, v.0 as u64, ty, span),
        IirInstView::CleanupScope {
            body,
            drops,
            synthetic,
        } => {
            let idx = unit.extra.len() as u32;
            let raw_len = (drops.len() as u32)
                | if synthetic {
                    CLEANUP_SCOPE_SYNTHETIC_BIT
                } else {
                    0
                };
            unit.extra.push(raw_len);
            for d in drops {
                unit.extra.push(d.0);
            }
            unit.push_inst(IirOp::CleanupScope, pack2(body.0, idx), ty, span)
        }
        IirInstView::DropCall {
            local,
            action,
            drop_ty,
            drop_glue_idx,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra
                .extend_from_slice(&[local.0, drop_ty.0, drop_glue_idx]);
            unit.push_inst(IirOp::DropCall, pack_sub(action as u8, idx), ty, span)
        }
        IirInstView::DropCallPtr {
            ptr,
            action,
            drop_ty,
            drop_glue_idx,
        } => {
            let idx = unit.extra.len() as u32;
            unit.extra
                .extend_from_slice(&[ptr.0, drop_ty.0, drop_glue_idx]);
            unit.push_inst(IirOp::DropCallPtr, pack_sub(action as u8, idx), ty, span)
        }
        IirInstView::DropTraitObject { local, interface } => unit.push_inst(
            IirOp::DropTraitObject,
            pack2(local.0, interface.0),
            ty,
            span,
        ),
        IirInstView::RuntimeCheck { condition } => {
            unit.push_inst(IirOp::RuntimeCheck, condition.0 as u64, ty, span)
        }
        IirInstView::AbortOom => unit.push_inst(IirOp::AbortOom, 0, ty, span),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lower::lower_mono_unit;
    use crate::unit::{IirLocalMeta, IirUnit};
    use crate::verify::verify_iir_unit;
    use body_ir::{
        AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, FunctionPhase,
        SafetyLevel as BodySafety,
    };
    use fcu::{
        ContractBoundary, DeclAttrBits, DeclFlags, DeclKind, DeclMeta, DeclSigData, ExtraSlice,
        Fcu, FileId, FnVerificationSummary, MemoryEffect, ModuleId, OptDeclId, OptSymId, PackageId,
        PurityTier, SafetyLevel, StableDefHash128, SummaryInput, ThreadId, VerifyFlags,
    };
    use semantic_pool::{EffectOpRef, GlobalRuntimeId, RuntimeAtom, RuntimeEnvId, TermKey};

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

    fn empty_unit(fcu: &Fcu, decl: DeclId) -> IirUnit {
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            sp(0, 1),
        );
        let u = b.emit_unit(TypeRef::from_closed(TermId::VOID), sp(0, 1));
        let body = b.finish(u);
        let id = fcu.summaries.publish(&SummaryInput {
            flags: VerifyFlags(0),
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P1,
            memory_effect: MemoryEffect::Unknown,
            boundary: ContractBoundary::Public,
            ..SummaryInput::default()
        });
        let sum: FnVerificationSummary = *fcu.summaries.get(id).expect("summary");
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        lower_mono_unit(
            &mut pt,
            crate::MonoKey::monomorphic(decl),
            body.as_ref(),
            &sum,
        )
        .expect("lower empty unit")
    }

    #[test]
    fn gc_sms_inline_return_void_computation_and_bare_return() {
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let op = reg_decl(&fcu, "issue", DeclKind::EffectOp);
        let comp_void = fcu.pool.intern_term(
            tid,
            &TermKey::Computation {
                effects: &[EffectOpRef {
                    decl: op,
                    args: &[],
                }],
                result: TermId::VOID,
            },
        );
        let err_empty_comp_void = fcu.pool.intern_term(
            tid,
            &TermKey::ErrorResult {
                errors: &[],
                result: comp_void,
            },
        );
        assert!(is_void_term(&fcu, comp_void));
        assert!(is_void_term(&fcu, err_empty_comp_void));
        assert!(!is_void_term(&fcu, TermId::U32));

        // Verify UnitCloner converts bare Return(IirId::NONE) safely without creating AssignLocal(_, NONE).
        let caller_decl = reg_decl(&fcu, "caller", DeclKind::Function);
        let callee_decl = reg_decl(&fcu, "callee", DeclKind::Function);
        let span = sp(0, 1);

        let mut callee = empty_unit(&fcu, callee_decl);
        callee.root = push_inst_view(
            &mut callee,
            IirInstView::Return(IirId::NONE),
            TypeRef::from_closed(TermId::NEVER),
            span,
        );

        let mut caller = empty_unit(&fcu, caller_decl);
        let ret_slot = LocalIdx(caller.locals.len() as u32);
        caller.locals.push(IirLocalMeta {
            ty: TypeRef::from_closed(TermId::VOID),
            name: OptSymId::NONE,
            flags: body_ir::LocalFlags::MUTABLE,
            scope_depth: 0,
        });
        let exit_lbl = LocalIdx(0);
        let local_remap = FxHashMap::default();
        let label_remap = FxHashMap::default();
        let mut cloner = UnitCloner {
            fcu: &fcu,
            src: &callee,
            dst: &mut caller,
            local_remap: &local_remap,
            label_remap: &label_remap,
            callee_remap: None,
            drop_remap: None,
            vtable_remap: None,
            mp_base: 0,
            return_target: Some((exit_lbl, Some(ret_slot), TypeRef::from_closed(TermId::VOID))),
            resume_target: None,
            arm_drops: Vec::new(),
            arm_initialized_locals: FxHashSet::default(),
            callee_drops: &[],
            outer_drops: &[],
            in_handler_arm: false,
            pending_callee_drops_for_break: false,
        };
        let cloned_root = cloner.clone_inst(callee.root);
        let brk_exit = push_inst_view(
            &mut caller,
            IirInstView::Break(exit_lbl),
            TypeRef::from_closed(TermId::NEVER),
            span,
        );
        let loop_body = push_inst_view(
            &mut caller,
            IirInstView::Block {
                stmts: smallvec::smallvec![cloned_root],
                result: brk_exit,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        let loop_inst = push_inst_view(
            &mut caller,
            IirInstView::Loop {
                label: exit_lbl,
                body: loop_body,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        let unit_res = push_inst_view(
            &mut caller,
            IirInstView::Unit,
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        caller.root = push_inst_view(
            &mut caller,
            IirInstView::Block {
                stmts: smallvec::smallvec![loop_inst],
                result: unit_res,
            },
            TypeRef::from_closed(TermId::VOID),
            span,
        );
        verify_iir_unit(&fcu, &caller).expect("bare return inlining must verify cleanly");
    }

    #[test]
    fn gc_blossom_inline_owner_remaps_runtime_env_atoms() {
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let src_decl = reg_decl(&fcu, "callee_owner", DeclKind::Function);
        let dst_decl = reg_decl(&fcu, "caller_owner", DeclKind::Function);

        let mut src = empty_unit(&fcu, src_decl);
        src.locals.push(IirLocalMeta {
            ty: TypeRef::from_closed(TermId::TY_PTR_VOID),
            name: OptSymId::NONE,
            flags: body_ir::LocalFlags::PARAM,
            scope_depth: 0,
        });
        src.env_params.push(crate::IirEnvParam {
            decl: src_decl,
            local: LocalIdx(0),
            hole_id: 0,
            ty: TypeRef::from_closed(TermId::TY_PTR_VOID),
            delivery_kind: crate::EnvSlotDeliveryKind::RuntimePointer,
            global_id: None,
        });

        let mut local_remap = FxHashMap::default();
        local_remap.insert(LocalIdx(0), LocalIdx(7));

        let env_local = fcu
            .pool
            .intern_env(tid, &[RuntimeAtom::local(src_decl.0, 0)]);
        let mapped_local = remap_type_ref_env(
            &fcu,
            &src,
            dst_decl,
            &local_remap,
            TypeRef::new(TermId::U64, env_local),
        );
        assert_eq!(
            fcu.pool.env_atoms(mapped_local.env).as_slice(),
            &[RuntimeAtom::local(dst_decl.0, 7)]
        );

        let env_bound = fcu.pool.intern_env(tid, &[RuntimeAtom::bound(0, 0)]);
        let mapped_bound = remap_type_ref_env(
            &fcu,
            &src,
            dst_decl,
            &local_remap,
            TypeRef::new(TermId::U64, env_bound),
        );
        assert_eq!(
            fcu.pool.env_atoms(mapped_bound.env).as_slice(),
            &[RuntimeAtom::local(dst_decl.0, 7)]
        );

        let env_rigid = fcu.pool.intern_env(tid, &[RuntimeAtom::rigid(src_decl)]);
        let mapped_rigid = remap_type_ref_env(
            &fcu,
            &src,
            dst_decl,
            &local_remap,
            TypeRef::new(TermId::U64, env_rigid),
        );
        assert_eq!(
            fcu.pool.env_atoms(mapped_rigid.env).as_slice(),
            &[RuntimeAtom::local(dst_decl.0, 7)]
        );

        // Global atoms stay untouched.
        let g = RuntimeAtom::global(GlobalRuntimeId(42));
        let env_global = fcu.pool.intern_env(tid, &[g]);
        let mapped_global = remap_type_ref_env(
            &fcu,
            &src,
            dst_decl,
            &local_remap,
            TypeRef::new(TermId::U64, env_global),
        );
        assert_eq!(mapped_global.env, env_global);
        assert_eq!(
            remap_type_ref_env(
                &fcu,
                &src,
                dst_decl,
                &local_remap,
                TypeRef::new(TermId::U64, RuntimeEnvId::EMPTY),
            )
            .env,
            RuntimeEnvId::EMPTY
        );
    }
}
