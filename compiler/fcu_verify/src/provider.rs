//! `VerifyBodyProvider`, `FcuVerifyProvider`, `CalleeOracle`, and `SemanticPool` / `Fcu`
//! semantic query helpers for `FnVerify` (zero `nir::Package`).

use std::sync::Arc;

use body_ir::{BodyFlags, BodyIr, BodyIrRef, ExprId, ExprView, IntrinsicBinding};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    BodyIrHandle, ContractBoundary, ContractData, DeclFlags, DeclId, DeclKind, DeclMeta,
    DeclSigData, DiagId, Fcu, FnVerificationSummary, MemoryEffect, OpenInstanceId, PerThread,
    PurityTier, SafetyLevel, StackBoundKind, TermId, VerifyFlags, VerifyKey,
};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{Primitive, TermData};
use smallvec::SmallVec;

use crate::codec::{
    AffineParamDisposition, FootprintEntry, FootprintKind, FootprintRootKind, ParamContractEntry,
    PointerParamAttrs, ReachabilityEdge, SeparatedPair, SummaryDraft, TextRegionEntry,
    convert_boundary, convert_safety,
};

/// Default maximum Kleene iteration rounds for a local Tarjan SCC before conservative top fallback.
pub const DEFAULT_MAX_SCC_ROUNDS: usize = 16;

/// Default maximum widening rounds for loops inside a single function body.
pub const DEFAULT_MAX_LOOP_ROUNDS: usize = 8;

/// Verification configuration options.
#[derive(Clone, Copy, Debug)]
pub struct VerifyOptions {
    /// When `true` (`luna check`), opaque runtime `BodyIr`s are dropped from `Fcu::body_store`
    /// immediately once their `FnVerificationSummary` is published, reclaiming `BodyIrBudget`.
    pub check_mode: bool,
    /// Maximum Kleene fixed-point rounds for cyclic private SCCs before `CONSERVATIVE_FALLBACK`.
    pub max_scc_rounds: usize,
    /// Maximum abstract-interpretation rounds for loops.
    pub max_loop_rounds: usize,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        Self {
            check_mode: false,
            max_scc_rounds: DEFAULT_MAX_SCC_ROUNDS,
            max_loop_rounds: DEFAULT_MAX_LOOP_ROUNDS,
        }
    }
}

/// Abstract callee contract viewed by the three `FnVerify` sub-verifiers.
///
/// For `Public` / `CaseDef` / `TraitMethod` (or cross-module) callees, this is synthesized
/// **strictly** from declared `DeclSigData` / `ContractData` / `DeclMeta` without ever inspecting
/// or waiting on the callee's body. For same-module `Private` callees, it is derived from the
/// callee's `FnVerificationSummary` or active SCC Kleene lattice `SummaryDraft`.
#[derive(Clone, Debug)]
pub struct CalleeContractView {
    pub flags: VerifyFlags,
    pub safety_level: SafetyLevel,
    pub purity_tier: PurityTier,
    pub memory_effect: MemoryEffect,
    pub boundary: ContractBoundary,
    pub stack_bytes: u32,
    pub stack_bound_kind: StackBoundKind,
    pub error_row: TermId,
    pub effect_row: TermId,
    pub footprint: Vec<FootprintEntry>,
    pub reachability: Vec<ReachabilityEdge>,
    pub param_contracts: Vec<ParamContractEntry>,
    pub separated_pairs: Vec<SeparatedPair>,
    pub text_regions: Vec<TextRegionEntry>,
    /// True if this contract came from a body-independent public/interface signature rather than
    /// a private body summary.
    pub from_interface_only: bool,
}

impl CalleeContractView {
    pub fn from_draft(draft: &SummaryDraft) -> Self {
        Self {
            flags: draft.flags,
            safety_level: draft.safety_level,
            purity_tier: draft.purity_tier,
            memory_effect: draft.memory_effect,
            boundary: draft.boundary,
            stack_bytes: draft.stack_bytes,
            stack_bound_kind: draft.stack_bound_kind,
            error_row: draft.error_row,
            effect_row: draft.effect_row,
            footprint: draft.footprint.clone(),
            reachability: draft.reachability.clone(),
            param_contracts: draft.param_contracts.clone(),
            separated_pairs: draft.separated_pairs.clone(),
            text_regions: draft.text_regions.clone(),
            from_interface_only: false,
        }
    }

    pub fn from_published(fcu: &Fcu, summary: &FnVerificationSummary) -> Self {
        let draft = SummaryDraft::from_published(fcu, summary);
        Self::from_draft(&draft)
    }

    /// Mechanically derive an interface-only callee contract from `DeclMeta` / `DeclSigData` /
    /// `ContractData` without touching the callee's `BodyIr` (`docs/resource-management/memory-effects.md`).
    pub fn from_interface_signature(
        fcu: &Fcu,
        meta: Option<DeclMeta>,
        sig: Option<DeclSigData>,
        contract: Option<ContractData>,
    ) -> Self {
        let boundary = contract
            .map(|c| c.boundary)
            .or_else(|| meta.map(|m| m.boundary))
            .unwrap_or(ContractBoundary::Public);
        let safety_level = contract
            .map(|c| c.safety_level)
            .or_else(|| sig.map(|s| s.safety_level))
            .unwrap_or(SafetyLevel::Safe);
        let declared_purity = sig.and_then(|s| s.attrs.declared_purity_tier());
        let is_pure = meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_PURE))
            || sig.is_some_and(|s| s.attrs.contains(fcu::DeclAttrBits::PURE_COMPTIME))
            || declared_purity.is_some_and(|t| (t as u8) >= (PurityTier::P4 as u8));
        let is_comptime = meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_COMPTIME))
            || sig.is_some_and(|s| is_comptime_fn_signature(fcu, s.sig));
        let is_unsafe = safety_level == SafetyLevel::Unsafe
            || meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_UNSAFE));

        let (param_tys, error_row, effect_row, sig_is_pure, sig_is_unsafe) = sig
            .map(|s| inspect_fn_signature(fcu, s.sig))
            .unwrap_or_else(|| {
                (
                    Vec::new(),
                    TermId::EMPTY_ROW,
                    TermId::EMPTY_ROW,
                    false,
                    false,
                )
            });

        // A `comptime fn` executes strictly inside the deterministic comptime VM and cannot
        // perform runtime `system()` I/O or mutate runtime global statics.
        let is_pure = is_pure || sig_is_pure || is_comptime;
        let is_unsafe = is_unsafe || sig_is_unsafe;
        let has_explicit_outcomes = contract.is_some_and(|c| !c.outcomes.is_empty());

        let mut flags = VerifyFlags::EMPTY;
        if is_pure {
            flags = flags
                .with(VerifyFlags::IS_PURE)
                .with(VerifyFlags::NO_SYNC)
                .with(VerifyFlags::NO_FREE);
        }
        if declared_purity == Some(PurityTier::P5) {
            flags = flags
                .with(VerifyFlags::TERMINATES)
                .with(VerifyFlags::NO_TRAP_OR_UNWIND);
        }
        if is_unsafe {
            flags = flags.with(VerifyFlags::IS_UNSAFE);
        }

        let guarantees = sig
            .map(|s| fcu.pool.extra_slice(s.result_guarantees))
            .unwrap_or_default();
        let abstract_views = SignatureGuarantee::decode(guarantees).any(|g| {
            matches!(
                g,
                SignatureGuarantee::ReadView(..) | SignatureGuarantee::WriteView(..)
            )
        });
        let has_poly_outcomes = SignatureGuarantee::decode(guarantees).any(|g| {
            matches!(
                g,
                SignatureGuarantee::CallOutcomesParam(..)
                    | SignatureGuarantee::DropOutcomesParam(..)
            )
        });
        let has_trait_effect = SignatureGuarantee::decode(guarantees).any(|g| {
            matches!(
                g,
                SignatureGuarantee::TraitEffect(_) | SignatureGuarantee::BoundTraitEffect(..)
            )
        });
        let precise_accesses = abstract_views
            || has_poly_outcomes
            || SignatureGuarantee::decode(guarantees).any(|g| {
                matches!(
                    g,
                    SignatureGuarantee::Read(..)
                        | SignatureGuarantee::Write(..)
                        | SignatureGuarantee::ReadRegion(_)
                        | SignatureGuarantee::WriteRegion(_)
                        | SignatureGuarantee::ReadEnv(_)
                        | SignatureGuarantee::WriteEnv(_)
                )
            });
        let mut footprint = Vec::new();
        let mut param_contracts = Vec::with_capacity(param_tys.len());
        let mut has_ptr_param = false;
        let mut mentions_str = false;

        for (i, &pty) in param_tys.iter().enumerate() {
            if type_contains_str(fcu, pty) {
                mentions_str = true;
            }
            let is_ptr = type_is_pointer(fcu, pty);
            if is_ptr {
                has_ptr_param = true;
            }
            let disposition = if is_ptr {
                if is_pure {
                    AffineParamDisposition::BorrowRead
                } else {
                    AffineParamDisposition::BorrowMut
                }
            } else if default_is_copy_type(fcu, pty) {
                AffineParamDisposition::Copy
            } else {
                AffineParamDisposition::Move
            };
            let mut ptr_attrs = if is_ptr && is_pure {
                PointerParamAttrs::READONLY
            } else {
                PointerParamAttrs::empty()
            };
            let is_repeatable_param = fcu
                .pool
                .has_callback_guarantee(pty, semantic_pool::callback_guarantee::REPEATABLE)
                || SignatureGuarantee::decode(guarantees)
                    .any(|g| matches!(g, SignatureGuarantee::Repeatable(slot) if slot == i as u32));
            if is_repeatable_param {
                ptr_attrs |= PointerParamAttrs::CALLABLE_MULTI;
            }
            let is_nonescaping_param = fcu
                .pool
                .has_callback_guarantee(pty, semantic_pool::callback_guarantee::NONESCAPING_ARGS)
                || SignatureGuarantee::decode(guarantees).any(
                    |g| matches!(g, SignatureGuarantee::NonescapingArgs(slot) if slot == i as u32),
                );
            if is_nonescaping_param {
                ptr_attrs |= PointerParamAttrs::CALLABLE_NONESCAPING_ARGS;
            }
            param_contracts.push(ParamContractEntry {
                param_index: i as u16,
                disposition,
                ptr_attrs,
            });
            // A bound hook may additionally mutate the operands it receives.
            let hook_input = has_trait_effect && SignatureGuarantee::decode(guarantees).any(|g| {
                matches!(g, SignatureGuarantee::BoundTraitEffect(_, _, slots) if slots.contains(&(i as u32)))
            });
            if is_ptr && (!precise_accesses || hook_input) {
                footprint.push(FootprintEntry {
                    kind: FootprintKind::Read,
                    root_kind: FootprintRootKind::Param,
                    slot: i as u32,
                    field_or_target: FootprintEntry::WHOLE_SLOT,
                });
                if !is_pure {
                    footprint.push(FootprintEntry {
                        kind: FootprintKind::Write,
                        root_kind: FootprintRootKind::Param,
                        slot: i as u32,
                        field_or_target: FootprintEntry::WHOLE_SLOT,
                    });
                }
            }
        }

        if mentions_str {
            flags = flags.with(VerifyFlags::HAS_TEXT_PROVENANCE);
        }

        let mut reachability = Vec::new();
        let mut separated_pairs = Vec::new();
        let mut sig_declares_system = false;
        let mut sig_declares_empty = false;
        let ret_ty = sig.and_then(|s| inspect_fn_signature_return_ty(fcu, s.sig));
        let is_canonical_clone = is_canonical_clone_method(fcu, meta, &param_tys, ret_ty);
        for g in SignatureGuarantee::decode(guarantees) {
            match g {
                SignatureGuarantee::Separated(a, b) => {
                    if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16)
                        && !separated_pairs.contains(&pair)
                    {
                        separated_pairs.push(pair);
                    }
                }
                SignatureGuarantee::SeparatedCarried(a, b, mask) if a != b => {
                    if let Some(pair) = SeparatedPair::canonical(a as u16, b as u16)
                        && !separated_pairs.contains(&pair)
                    {
                        separated_pairs.push(pair);
                    }
                    if (mask & 1) != 0
                        && let Some(pc) = param_contracts.get_mut(a as usize)
                    {
                        pc.ptr_attrs |= PointerParamAttrs::CARRIED_SEPARATED;
                    }
                    if (mask & 2) != 0
                        && let Some(pc) = param_contracts.get_mut(b as usize)
                    {
                        pc.ptr_attrs |= PointerParamAttrs::CARRIED_SEPARATED;
                    }
                }
                SignatureGuarantee::System => sig_declares_system = true,
                SignatureGuarantee::Empty => sig_declares_empty = true,
                _ => {
                    footprint.extend(FootprintEntry::from_guarantee(g));
                    if let Some(mut edge) = ReachabilityEdge::from_guarantee(g) {
                        if is_canonical_clone
                            && edge.param_slot == 0
                            && edge.field_index == ReachabilityEdge::WHOLE_SLOT
                        {
                            edge.field_index = crate::memory_effects::DEREF_VALUE_PROVENANCE_FIELD;
                        }
                        reachability.push(edge);
                    }
                }
            }
        }

        if let Some(s) = sig {
            crate::memory_effects::append_parametric_reachability(fcu, &s, &mut reachability);
        }

        let (purity_tier, memory_effect) = if is_pure {
            // `pure fn` / `^attrs.purity.p4` promises P4; `^attrs.purity.p5` promises P5.
            if sig_declares_empty {
                footprint.clear();
            }
            let mem = if has_ptr_param && !sig_declares_empty {
                MemoryEffect::ArgMemRead
            } else {
                MemoryEffect::None
            };
            let tier = if declared_purity == Some(PurityTier::P5) {
                PurityTier::P5
            } else {
                PurityTier::P4
            };
            (tier, mem)
        } else if sig_declares_system {
            footprint.push(FootprintEntry {
                kind: FootprintKind::System,
                root_kind: FootprintRootKind::RootRegion,
                slot: body_ir::MemoryRootKind::External as u32,
                field_or_target: FootprintEntry::WHOLE_SLOT,
            });
            (PurityTier::P0, MemoryEffect::Unknown)
        } else if sig_declares_empty {
            flags = flags
                .with(VerifyFlags::IS_PURE)
                .with(VerifyFlags::NO_SYNC)
                .with(VerifyFlags::NO_FREE);
            footprint.clear();
            (PurityTier::P4, MemoryEffect::None)
        } else if (precise_accesses || has_explicit_outcomes) && !has_trait_effect {
            // Only emit `ArgMemRead`/`ArgMemReadWrite` when every non-connect footprint
            // directly accesses a flat pointer parameter (no nested pointer deref, no
            // interior buffer kill, and no non-param root; Issue 0032).
            let all_direct_param_mem = !abstract_views
                && footprint.iter().all(|fp| {
                    fp.kind == FootprintKind::Connect
                        || (fp.root_kind == FootprintRootKind::Param
                            && !fp.field_or_target.is_deref_value()
                            && fp.field_or_target != crate::codec::Projection::Interior
                            && param_tys.get(fp.slot as usize).is_some_and(|&pt| {
                                matches!(
                                    fcu.pool.view(pt),
                                    TermData::Pointer(inner)
                                        if !matches!(fcu.pool.view(inner), TermData::Pointer(_))
                                )
                            }))
                });
            let all_reads = precise_accesses
                && !has_poly_outcomes
                && footprint
                    .iter()
                    .all(|fp| matches!(fp.kind, FootprintKind::Read));
            let mem = if all_reads {
                // Explicit read-only `outcomes` (no `system()`, no `write`, no `kill`, no
                // volatile access) soundly guarantees `NO_SYNC` and `NO_FREE`.
                flags = flags.with(VerifyFlags::NO_SYNC).with(VerifyFlags::NO_FREE);
                if all_direct_param_mem && has_ptr_param {
                    MemoryEffect::ArgMemRead
                } else {
                    MemoryEffect::ReadOnly
                }
            } else if precise_accesses || has_ptr_param {
                if all_direct_param_mem && has_ptr_param {
                    MemoryEffect::ArgMemReadWrite
                } else {
                    MemoryEffect::Unknown
                }
            } else {
                MemoryEffect::None
            };
            (PurityTier::P2, mem)
        } else {
            // Unannotated non-pure public boundary: conservative mechanical upper bound
            // permitting `system()` and arbitrary external memory effects.
            footprint.push(FootprintEntry {
                kind: FootprintKind::System,
                root_kind: FootprintRootKind::RootRegion,
                slot: body_ir::MemoryRootKind::External as u32,
                field_or_target: FootprintEntry::WHOLE_SLOT,
            });
            (PurityTier::P0, MemoryEffect::Unknown)
        };

        // Interface signatures without body-proven stack/termination annotations are conservative.
        Self {
            flags,
            safety_level: if is_unsafe {
                SafetyLevel::Unsafe
            } else {
                safety_level
            },
            purity_tier,
            memory_effect,
            boundary,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::Unbounded,
            error_row,
            effect_row,
            footprint,
            reachability,
            param_contracts,
            separated_pairs,
            text_regions: Vec::new(),
            from_interface_only: true,
        }
    }
}

/// Identifies the canonical `builtin.Clone` value-cloning method strictly by protocol `DeclId`
/// (`fcu.protocols.clone_trait`) and structural signature (`(*Self) -> Self`, non-`spec`),
/// without any string matching on trait or method names (`AGENTS.md` §1/§5).
fn is_canonical_clone_method(
    fcu: &Fcu,
    meta: Option<DeclMeta>,
    param_tys: &[TermId],
    ret_ty: Option<TermId>,
) -> bool {
    let Some(clone_trait) = fcu.protocols.clone_trait else {
        return false;
    };
    let Some(m) = meta else {
        return false;
    };
    let Some(ret_ty) = ret_ty else {
        return false;
    };
    if m.flags.contains(DeclFlags::IS_SPEC) || param_tys.len() != 1 {
        return false;
    }
    let parent_is_clone = m.parent.get().is_some_and(|p| {
        p == clone_trait
            || fcu
                .decls
                .impls
                .get(p.0)
                .is_some_and(|imp| imp.trait_decl == clone_trait)
    });
    if !parent_is_clone {
        return false;
    }
    matches!(fcu.pool.view(param_tys[0]), TermData::Pointer(inner) if inner == ret_ty)
}

/// Issue 0120: Returns `Some(interface_decl)` when `callee` is a method belonging to a generic or
/// blanket trait `impl` (`impl Trait for T`, `impl Trait for Box<T>`, etc.) that can be overridden
/// by a more specific specialization at monomorphization time.
///
/// Callers MUST NOT inline the blanket impl's private body summary (e.g. `memory(none)`,
/// `NO_TRAP_OR_UNWIND`, `TERMINATES`, `NO_FREE`, `NO_SYNC`), because a specialized impl for a
/// concrete type (`impl Trait for u64`) may mutate memory, call atomics, trap, or diverge.
/// Instead, callers resolve the corresponding trait method's interface contract (or fall back to
/// `callee`'s interface signature when the trait header is unavailable).
pub(crate) fn overridable_trait_impl_method_target(
    fcu: &Fcu,
    callee: DeclId,
    meta: Option<DeclMeta>,
) -> Option<DeclId> {
    let m = meta?;
    // DR-0013 (#0120): a trait method declaration (including default method bodies) is always
    // overridable by concrete impls; never inline its private/SCC draft body summary.
    if m.boundary == ContractBoundary::TraitMethod {
        return Some(callee);
    }
    let parent = m.parent.get()?;
    let imp = fcu.decls.impls.get(parent.0)?;
    let trait_decl = imp.trait_decl;
    if trait_decl.0 == DeclId::NONE_RAW {
        return None;
    }
    let is_trait_impl = fcu.decls.traits.get(trait_decl.0).is_some()
        || fcu
            .decls
            .meta(trait_decl)
            .is_some_and(|tm| tm.kind == fcu::DeclKind::Trait);
    if !is_trait_impl {
        return None;
    }
    let is_generic_or_blanket =
        !imp.type_params.is_empty() || term_contains_type_var(fcu, imp.subject, 0);
    if !is_generic_or_blanket {
        return None;
    }
    if let Some(tr) = fcu.decls.traits.get(trait_decl.0) {
        for &w in fcu.pool.extra_slice(tr.members) {
            let member = DeclId(w);
            if fcu.decls.meta(member).is_some_and(|mm| mm.name == m.name) {
                return Some(member);
            }
        }
    }
    Some(callee)
}

/// Reconcile an overridable generic/blanket trait impl's interface view against the trait
/// declaration's contract so callers never inherit stronger behavioral guarantees (`pure`,
/// `memory(none)`, `willreturn`, empty footprint, or stricter `PointerParamAttrs`) from a
/// blanket impl that a specialization may override (DR-0013 / Issue 0120).
pub(crate) fn reconcile_overridable_trait_contract(
    view: &mut CalleeContractView,
    iface_view: &CalleeContractView,
) {
    view.flags = VerifyFlags(view.flags.0 & iface_view.flags.0);
    view.purity_tier = crate::codec::join_purity_tier(view.purity_tier, iface_view.purity_tier);
    view.memory_effect =
        crate::codec::join_memory_effect(view.memory_effect, iface_view.memory_effect);
    view.stack_bound_kind =
        crate::codec::join_stack_bound_kind(view.stack_bound_kind, iface_view.stack_bound_kind);
    for fp in &iface_view.footprint {
        if !view.footprint.contains(fp) {
            view.footprint.push(fp.clone());
        }
    }
    for (dst, src) in view
        .param_contracts
        .iter_mut()
        .zip(iface_view.param_contracts.iter())
    {
        dst.ptr_attrs &= src.ptr_attrs;
    }
    for pair in &iface_view.separated_pairs {
        if !view.separated_pairs.contains(pair) {
            view.separated_pairs.push(*pair);
        }
    }
}

fn term_contains_type_var(fcu: &Fcu, ty: TermId, depth: u32) -> bool {
    if depth > 12 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Bound { .. } | TermData::Rigid { .. } => true,
        TermData::Pointer(inner)
        | TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::Computation { result: inner, .. } => {
            term_contains_type_var(fcu, inner, depth + 1)
        }
        TermData::Nominal { args, .. } | TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| term_contains_type_var(fcu, a, depth + 1)),
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .any(|&e| term_contains_type_var(fcu, e, depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .any(|&(_, ft)| term_contains_type_var(fcu, ft, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            term_contains_type_var(fcu, result, depth + 1)
                || errors
                    .iter()
                    .any(|&e| term_contains_type_var(fcu, e, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            term_contains_type_var(fcu, result, depth + 1)
                || term_contains_type_var(fcu, errors, depth + 1)
        }
        _ => false,
    }
}

/// Fail-closed check whether `ty` is completely ground (contains no type variables, holes,
/// domain markers, or unevaluated projections) so static trait dispatch to a concrete impl
/// cannot be overridden by a specialization at monomorphization time.
pub(crate) fn term_is_ground_for_trait_dispatch(fcu: &Fcu, ty: TermId, depth: u32) -> bool {
    if depth > 12 || ty == TermId::ANY_TYPE || ty == TermId::VOID {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(_)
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
        | TermData::RuntimeGlobal(_) => true,
        TermData::Pointer(inner)
        | TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::NormalFormFunction { inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            term_is_ground_for_trait_dispatch(fcu, inner, depth + 1)
        }
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. } => args
            .iter()
            .all(|&a| term_is_ground_for_trait_dispatch(fcu, a, depth + 1)),
        TermData::RefinedTrait { base, args, .. } => {
            term_is_ground_for_trait_dispatch(fcu, base, depth + 1)
                && args
                    .iter()
                    .all(|&a| term_is_ground_for_trait_dispatch(fcu, a, depth + 1))
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .all(|&e| term_is_ground_for_trait_dispatch(fcu, e, depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .all(|&(_, ft)| term_is_ground_for_trait_dispatch(fcu, ft, depth + 1)),
        TermData::ValNominal { ty, fields, .. } => {
            term_is_ground_for_trait_dispatch(fcu, ty, depth + 1)
                && fields
                    .iter()
                    .all(|&f| term_is_ground_for_trait_dispatch(fcu, f, depth + 1))
        }
        TermData::ValListConcat { ty, parts } => {
            term_is_ground_for_trait_dispatch(fcu, ty, depth + 1)
                && parts
                    .iter()
                    .all(|&p| term_is_ground_for_trait_dispatch(fcu, p, depth + 1))
        }
        TermData::ValOptional { ty, value } => {
            term_is_ground_for_trait_dispatch(fcu, ty, depth + 1)
                && value.is_none_or(|v| term_is_ground_for_trait_dispatch(fcu, v, depth + 1))
        }
        TermData::ErrorResult { errors, result } => {
            term_is_ground_for_trait_dispatch(fcu, result, depth + 1)
                && errors
                    .iter()
                    .all(|&e| term_is_ground_for_trait_dispatch(fcu, e, depth + 1))
        }
        TermData::Function { params, result } => {
            term_is_ground_for_trait_dispatch(fcu, result, depth + 1)
                && params
                    .iter()
                    .all(|p| term_is_ground_for_trait_dispatch(fcu, p.ty, depth + 1))
        }
        TermData::TypeCore { holes, body } => {
            holes.is_empty() && term_is_ground_for_trait_dispatch(fcu, body, depth + 1)
        }
        _ => false,
    }
}

/// Returns `true` when `callee_expr` is a fully ground `FunctionInstance` calling a method of a
/// parameterized trait `impl` (e.g. `impl Index<usize> for Array<T, N>` instantiated at
/// `Array<u32, 4>`). At such ground call sites, the impl method's own declared interface contract
/// (`DeclSig` / `ContractData`, e.g. `where outcomes read(self)`) is authoritative and need not
/// be downgraded to the unannotated trait declaration.
pub(crate) fn callee_callsite_is_ground_trait_impl(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    callee_expr: ExprId,
    callee_decl: DeclId,
) -> bool {
    if callee_expr.is_none() || callee_expr.index() >= body.node_count() {
        return false;
    }
    let Some(meta) = fcu.decls.meta(callee_decl).copied() else {
        return false;
    };
    if meta.boundary == ContractBoundary::TraitMethod {
        return false;
    }
    if overridable_trait_impl_method_target(fcu, callee_decl, Some(meta)).is_none() {
        return false;
    }
    match body.expr_view(callee_expr) {
        ExprView::FunctionInstance {
            declaration,
            arguments,
        } if declaration == callee_decl => {
            let args = fcu.pool.term_slice(arguments);
            !args.is_empty()
                && args
                    .iter()
                    .all(|&a| term_is_ground_for_trait_dispatch(fcu, a, 0))
        }
        _ => false,
    }
}

/// If `callee_expr` is an `ExprView::TraitMethod` whose subject and interface/method arguments are
/// all ground, resolve the most specific matching trait `impl` method declaration so verification
/// can consult that concrete impl method's declared interface contract.
pub(crate) fn resolve_ground_trait_method_impl(
    fcu: &Fcu,
    body: BodyIrRef<'_>,
    callee_expr: ExprId,
) -> Option<DeclId> {
    if callee_expr.is_none() || callee_expr.index() >= body.node_count() {
        return None;
    }
    let ExprView::TraitMethod {
        interface,
        member,
        interface_arguments,
        method_arguments,
        subject,
    } = body.expr_view(callee_expr)
    else {
        return None;
    };
    if !term_is_ground_for_trait_dispatch(fcu, subject.core, 0) {
        return None;
    }
    let iface_args = fcu.pool.term_slice(interface_arguments);
    if !iface_args
        .iter()
        .all(|&a| term_is_ground_for_trait_dispatch(fcu, a, 0))
    {
        return None;
    }
    let meth_args = fcu.pool.term_slice(method_arguments);
    if !meth_args
        .iter()
        .all(|&a| term_is_ground_for_trait_dispatch(fcu, a, 0))
    {
        return None;
    }
    let imp_decl =
        fcu.find_matching_trait_impl_with_args(interface, subject.core, &iface_args, &[], &[])?;
    let member_name = fcu.decls.meta(member)?.name;
    let imp = fcu.decls.impls.get(imp_decl.0)?;
    for &w in fcu.pool.extra_slice(imp.methods) {
        let override_decl = DeclId(w);
        if fcu
            .decls
            .meta(override_decl)
            .is_some_and(|m| m.name == member_name)
        {
            return Some(override_decl);
        }
    }
    None
}

/// Returns `true` if `ty` (or a directly-pointed nominal) itself carries nominal-level
/// `^attrs.mem.volatile` (`DeclFlags::VOLATILE` or `nominal_volatile`).
pub(crate) fn is_nominal_volatile_ty(fcu: &Fcu, mut ty: TermId) -> bool {
    for _ in 0..8 {
        match fcu.pool.view(ty) {
            TermData::Pointer(inner) => ty = inner,
            TermData::Nominal { decl, .. } => return fcu.decls.is_nominal_volatile(decl),
            _ => return false,
        }
    }
    false
}

/// Linked lexical binding environment for resolving `TermData::Bound { index, .. }` across
/// arbitrary generic wrapper nesting levels without mutating or interning into `SemanticPool`
/// (Issue 0157).
#[derive(Clone, Copy)]
pub(crate) struct BoundEnv<'a> {
    pub(crate) args: &'a [TermId],
    pub(crate) parent: Option<&'a BoundEnv<'a>>,
}

/// Resolve a chain of top-level `TermData::Bound` variables against `env`, returning the
/// innermost non-`Bound` term together with the environment in which its own free `Bound`
/// variables live.
pub(crate) fn resolve_bound_in_env<'a>(
    fcu: &Fcu,
    mut ty: TermId,
    mut env: Option<&'a BoundEnv<'a>>,
) -> (TermId, Option<&'a BoundEnv<'a>>) {
    for _ in 0..32 {
        let Some(cur) = env else {
            break;
        };
        let TermData::Bound { index, .. } = fcu.pool.view(ty) else {
            break;
        };
        let Some(&resolved) = cur.args.get(index as usize) else {
            break;
        };
        ty = resolved;
        env = cur.parent;
    }
    (ty, env)
}

/// Check whether `ty` (whose free `Bound` variables live in `env`) satisfies `trait_decl`.
pub(crate) fn satisfies_trait_in_env(
    fcu: &Fcu,
    trait_decl: DeclId,
    ty: TermId,
    env: Option<&BoundEnv<'_>>,
    proven_copy_rigids: &[TermId],
    proven_linear_rigids: &[TermId],
) -> bool {
    let (ty, env) = resolve_bound_in_env(fcu, ty, env);
    let Some(e) = env else {
        return fcu
            .find_matching_trait_impl(trait_decl, ty, proven_copy_rigids, proven_linear_rigids)
            .is_some();
    };
    if e.parent.is_none() && proven_copy_rigids.is_empty() && proven_linear_rigids.is_empty() {
        return fcu.type_satisfies_trait_impl_with_env(trait_decl, ty, e.args);
    }
    let flat_args: SmallVec<[TermId; 8]> = e
        .args
        .iter()
        .map(|&a| resolve_bound_in_env(fcu, a, e.parent).0)
        .collect();
    fcu.type_satisfies_trait_impl_with_env(trait_decl, ty, &flat_args)
}

/// Returns `true` if `ty` is a volatile nominal (`^attrs.mem.volatile` struct/newtype)
/// or transitively contains a field-level `^attrs.mem.volatile` member.
/// Aligned with `fcu_iir::llvm_emit::term_contains_volatile`.
pub(crate) fn type_contains_volatile(fcu: &Fcu, ty: TermId, depth: u32) -> bool {
    type_contains_volatile_env(fcu, ty, None, depth)
}

fn type_contains_volatile_env(
    fcu: &Fcu,
    ty: TermId,
    env: Option<&BoundEnv<'_>>,
    depth: u32,
) -> bool {
    if depth > 8 {
        return false;
    }
    let (ty, env) = resolve_bound_in_env(fcu, ty, env);
    match fcu.pool.view(ty) {
        TermData::Nominal { decl, args } => {
            if fcu.decls.has_any_volatile_field(&fcu.pool, decl) {
                return true;
            }
            if let Some(hdr) = fcu.decls.nominals.get(decl.0)
                && matches!(
                    hdr.kind,
                    DeclKind::Struct
                        | DeclKind::SyntheticStruct
                        | DeclKind::Union
                        | DeclKind::Newtype
                )
            {
                let child_env = if args.is_empty() {
                    None
                } else {
                    Some(BoundEnv {
                        args: &args,
                        parent: env,
                    })
                };
                let words = fcu.pool.extra_slice(hdr.fields);
                for chunk in words.chunks_exact(2) {
                    let raw_ft = TermId(chunk[1]);
                    if raw_ft != ty
                        && type_contains_volatile_env(fcu, raw_ft, child_env.as_ref(), depth + 1)
                    {
                        return true;
                    }
                }
            }
            false
        }
        TermData::Optional(inner) | TermData::Lift(inner) => {
            type_contains_volatile_env(fcu, inner, env, depth + 1)
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_contains_volatile_env(fcu, e, env, depth + 1)),
        TermData::Record(fields) => fields
            .iter()
            .any(|&(_, fty)| type_contains_volatile_env(fcu, fty, env, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            type_contains_volatile_env(fcu, result, env, depth + 1)
                || errors
                    .iter()
                    .any(|&e| type_contains_volatile_env(fcu, e, env, depth + 1))
        }
        TermData::NormalForm { args, .. } => args
            .iter()
            .any(|&a| type_contains_volatile_env(fcu, a, env, depth + 1)),
        _ => false,
    }
}

/// Returns `true` iff `ty` may contain interior-mutable or opaque/volatile storage that can
/// change behind an immutable `static` binding (DR-0016, Issue 0182).
///
/// Without a language-level interior-mutability marker, only primitives, function pointers,
/// and structural aggregates composed strictly of them (fixed `Array`, `Tuple`, anonymous
/// `Record`, `Optional`, `ErrorResult`) are provably free of interior mutability; all nominal
/// types (including `Atomic*`, `Mutex`, `OnceLock`, and user structs) fail closed (`true`).
pub(crate) fn type_has_interior_mutability(fcu: &Fcu, ty: TermId) -> bool {
    type_has_interior_mutability_env(fcu, ty, None, 0)
}

fn type_has_interior_mutability_env(
    fcu: &Fcu,
    ty: TermId,
    env: Option<&BoundEnv<'_>>,
    depth: u32,
) -> bool {
    if depth > 12 {
        return true;
    }
    let (ty, env) = resolve_bound_in_env(fcu, ty, env);
    match fcu.pool.view(ty) {
        TermData::Primitive(
            semantic_pool::Primitive::Bool
            | semantic_pool::Primitive::I8
            | semantic_pool::Primitive::I16
            | semantic_pool::Primitive::I32
            | semantic_pool::Primitive::I64
            | semantic_pool::Primitive::I128
            | semantic_pool::Primitive::Isize
            | semantic_pool::Primitive::U8
            | semantic_pool::Primitive::U16
            | semantic_pool::Primitive::U32
            | semantic_pool::Primitive::U64
            | semantic_pool::Primitive::U128
            | semantic_pool::Primitive::Usize
            | semantic_pool::Primitive::F16
            | semantic_pool::Primitive::Bf16
            | semantic_pool::Primitive::F32
            | semantic_pool::Primitive::F64
            | semantic_pool::Primitive::BitVec(_)
            | semantic_pool::Primitive::SizedInt { .. }
            | semantic_pool::Primitive::Char
            | semantic_pool::Primitive::Str
            | semantic_pool::Primitive::Symbol
            | semantic_pool::Primitive::Unit
            | semantic_pool::Primitive::Void
            | semantic_pool::Primitive::Never
            | semantic_pool::Primitive::Type,
        )
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::AbiFunction { .. }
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
        | TermData::ValSymbol(_) => false,

        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::TypeCore { body: inner, .. }
        | TermData::RefinedTrait { base: inner, .. }
        | TermData::RefinedCallback { base: inner, .. } => {
            type_has_interior_mutability_env(fcu, inner, env, depth + 1)
        }
        TermData::Tuple(elems) | TermData::ValTuple(elems) => elems
            .iter()
            .any(|&e| type_has_interior_mutability_env(fcu, e, env, depth + 1)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&e| type_has_interior_mutability_env(fcu, e, env, depth + 1)),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .iter()
            .any(|&(_, fty)| type_has_interior_mutability_env(fcu, fty, env, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            type_has_interior_mutability_env(fcu, result, env, depth + 1)
                || errors
                    .iter()
                    .any(|&e| type_has_interior_mutability_env(fcu, e, env, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_has_interior_mutability_env(fcu, result, env, depth + 1)
                || type_has_interior_mutability_env(fcu, errors, env, depth + 1)
        }
        TermData::NormalForm { head, args, .. }
            if fcu.protocols.array_nf_decl == Some(head)
                || fcu.protocols.tuple_nf_decl == Some(head) =>
        {
            args.iter()
                .any(|&a| type_has_interior_mutability_env(fcu, a, env, depth + 1))
        }
        // Fail closed on all nominals (Atomic*, Mutex, OnceLock, user structs), opaque
        // normal forms, pointers, closures, trait objects, continuations, rigids/bounds, etc.
        _ => true,
    }
}

struct NoncarryingProof<'a> {
    view_traits: &'a [DeclId],
    stack: SmallVec<[DeclId; 8]>,
}

/// Issue #0413 & #0423: returns `true` iff values of type `ty` are statically proven to carry
/// zero external memory/storage dependencies (`value'reach == empty_view()`).
///
/// Covers concrete non-borrowing scalars, plain function pointers, tuples/records/arrays/optionals/
/// error-results/non-capturing closures over non-carrying types, and concrete `struct`/`enum`/`union`/
/// `newtype` nominals (with no `quote` runtime parameters) whose fields and variant payloads are
/// all recursively non-carrying. Fails closed (`false`) on pointers, `str`, `MemoryView`, opaque or
/// recursive nominals, nominals with `quote` runtime parameters, trait objects, abstract type/closure
/// variables, and unknown normal forms.
pub(crate) fn type_is_proven_noncarrying(
    fcu: &Fcu,
    ty: semantic_pool::TypeRef,
    view_traits: &[DeclId],
) -> bool {
    if !ty.env.is_empty() {
        return false;
    }
    let mut visiting = NoncarryingProof {
        view_traits,
        stack: SmallVec::new(),
    };
    type_is_proven_noncarrying_env(fcu, ty.core, None, &mut visiting, 0)
}

/// A by-value capture may carry a canonical runtime singleton whose
/// delivery requires no caller storage. Check the actual argument bound
/// to every telescope slot, not just the nominal declaration. Include
/// type arguments as well as inline fields because transported elements
/// can reside out of line. Do not generalize this to arbitrary statics.
pub(crate) fn closed_capture_excludes_target(
    pt: &PerThread<'_>,
    ty: semantic_pool::TypeRef,
    target: DeclId,
    view_traits: &[DeclId],
) -> bool {
    let fcu = pt.fcu;
    if !ty.is_closed() || !excludes_inline_nominal(pt, ty.core, target) {
        return false;
    }
    let TermData::Nominal { decl, args } = fcu.pool.view(ty.core) else {
        return false;
    };
    let Some(header) = fcu.decls.nominals.get(decl.0) else {
        return false;
    };
    if header.kind != DeclKind::Struct {
        return false;
    }
    let params = fcu_tyres::decode_param_decls(&fcu.pool, header.type_params);
    if params.len() != args.len() || !params.iter().any(|p| p.sort == fcu::Sort::Runtime) {
        return false;
    }
    let mut visiting = NoncarryingProof {
        view_traits,
        stack: SmallVec::new(),
    };
    visiting.stack.push(decl);
    for (param, &arg) in params.iter().zip(&args) {
        match param.sort {
            fcu::Sort::Runtime => {
                let TermData::RuntimeGlobal(id) = fcu.pool.view(arg) else {
                    return false;
                };
                if fcu.runtime_origins.origin(id)
                    != Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                {
                    return false;
                }
            }
            fcu::Sort::Type => {
                if !type_is_proven_noncarrying_env(fcu, arg, None, &mut visiting, 1)
                    || !excludes_inline_nominal(pt, arg, target)
                {
                    return false;
                }
            }
            fcu::Sort::ComptimeValue => return false,
        }
    }
    let env = BoundEnv {
        args: &args,
        parent: None,
    };
    let words = fcu.pool.extra_slice(header.fields);
    words.len() % 2 == 0
        && words.chunks_exact(2).all(|pair| {
            type_is_proven_noncarrying_env(fcu, TermId(pair[1]), Some(&env), &mut visiting, 1)
        })
}

fn error_row_term_is_proven_noncarrying_env(
    fcu: &Fcu,
    errors: TermId,
    env: Option<&BoundEnv<'_>>,
    visiting: &mut NoncarryingProof<'_>,
    depth: u32,
) -> bool {
    if depth > 16 {
        return false;
    }
    let (errors, env) = resolve_bound_in_env(fcu, errors, env);
    match fcu.pool.view(errors) {
        TermData::ValTuple(elems) | TermData::Tuple(elems) => elems
            .iter()
            .all(|&e| type_is_proven_noncarrying_env(fcu, e, env, visiting, depth + 1)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .all(|&p| error_row_term_is_proven_noncarrying_env(fcu, p, env, visiting, depth + 1)),
        TermData::ValNominal {
            variant: None,
            fields,
            ..
        } => fields
            .iter()
            .all(|&e| type_is_proven_noncarrying_env(fcu, e, env, visiting, depth + 1)),
        _ => false,
    }
}

fn type_is_proven_noncarrying_env(
    fcu: &Fcu,
    ty: TermId,
    env: Option<&BoundEnv<'_>>,
    visiting: &mut NoncarryingProof<'_>,
    depth: u32,
) -> bool {
    if depth > 16 || ty == TermId::ANY_TYPE {
        return false;
    }
    let (ty, env) = resolve_bound_in_env(fcu, ty, env);
    match fcu.pool.view(ty) {
        TermData::Primitive(p) => matches!(
            p,
            Primitive::Bool
                | Primitive::Char
                | Primitive::Integer
                | Primitive::Float
                | Primitive::Unit
                | Primitive::Void
                | Primitive::Never
                | Primitive::Symbol
                | Primitive::I8
                | Primitive::I16
                | Primitive::I32
                | Primitive::I64
                | Primitive::I128
                | Primitive::Isize
                | Primitive::U8
                | Primitive::U16
                | Primitive::U32
                | Primitive::U64
                | Primitive::U128
                | Primitive::Usize
                | Primitive::F16
                | Primitive::Bf16
                | Primitive::F32
                | Primitive::F64
                | Primitive::BitVec(_)
                | Primitive::SizedInt { .. }
        ),
        TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::ComptimeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::NormalFormFunction { .. } => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::RefinedCallback { base: inner, .. } => {
            type_is_proven_noncarrying_env(fcu, inner, env, visiting, depth + 1)
        }
        TermData::TypeCore { holes, body } => {
            holes.is_empty() && type_is_proven_noncarrying_env(fcu, body, env, visiting, depth + 1)
        }
        TermData::Tuple(elems) | TermData::ClosureContextValue(elems) => elems
            .iter()
            .all(|&e| type_is_proven_noncarrying_env(fcu, e, env, visiting, depth + 1)),
        TermData::Record(fields) => fields
            .iter()
            .all(|&(_, fty)| type_is_proven_noncarrying_env(fcu, fty, env, visiting, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            type_is_proven_noncarrying_env(fcu, result, env, visiting, depth + 1)
                && errors
                    .iter()
                    .all(|&e| type_is_proven_noncarrying_env(fcu, e, env, visiting, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            type_is_proven_noncarrying_env(fcu, result, env, visiting, depth + 1)
                && error_row_term_is_proven_noncarrying_env(fcu, errors, env, visiting, depth + 1)
        }
        TermData::Closure { environment, .. } => environment
            .iter()
            .all(|&e| type_is_proven_noncarrying_env(fcu, e, env, visiting, depth + 1)),
        TermData::ContextualClosure { signature, context } => {
            let (sig_res, _) = resolve_bound_in_env(fcu, signature, env);
            let is_fn_sig = matches!(
                fcu.pool.view(sig_res),
                TermData::Function { .. }
                    | TermData::PureFunction(_)
                    | TermData::UnsafeFunction(_)
                    | TermData::ComptimeFunction(_)
                    | TermData::AbiFunction { .. }
                    | TermData::NormalFormFunction { .. }
                    | TermData::RefinedCallback { .. }
            );
            if !is_fn_sig {
                return false;
            }
            let (ctx_res, ctx_env) = resolve_bound_in_env(fcu, context, env);
            match fcu.pool.view(ctx_res) {
                TermData::Primitive(Primitive::Unit) => true,
                TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => elems
                    .iter()
                    .all(|&e| type_is_proven_noncarrying_env(fcu, e, ctx_env, visiting, depth + 1)),
                _ => false,
            }
        }
        TermData::NormalForm { head, args, .. } => {
            if fcu.protocols.array_nf_decl == Some(head) {
                let &[elem, count] = args.as_slice() else {
                    return false;
                };
                let (count, _) = resolve_bound_in_env(fcu, count, env);
                if matches!(
                    semantic_pool::layout::extract_array_nf(&fcu.pool, &[elem, count]),
                    Some((_, 0))
                ) {
                    return true;
                }
                type_is_proven_noncarrying_env(fcu, elem, env, visiting, depth + 1)
            } else if fcu.protocols.tuple_nf_decl == Some(head) {
                let resolved;
                let (targs, tenv) = if let &[arg] = args.as_slice() {
                    let (arg, outer) = resolve_bound_in_env(fcu, arg, env);
                    resolved = [arg];
                    (resolved.as_slice(), outer)
                } else {
                    (args.as_slice(), env)
                };
                if let &[arg] = targs
                    && let TermData::ValTuple(items) = fcu.pool.view(arg)
                {
                    return items.iter().all(|&e| {
                        type_is_proven_noncarrying_env(fcu, e, tenv, visiting, depth + 1)
                    });
                }
                let Some(fields) = semantic_pool::layout::tuple_storage_fields(
                    &mut PublishedLayoutWorld(fcu),
                    targs,
                ) else {
                    return false;
                };
                fields
                    .iter()
                    .all(|&e| type_is_proven_noncarrying_env(fcu, e, tenv, visiting, depth + 1))
            } else {
                false
            }
        }
        TermData::Nominal { decl, args } => {
            // View carriers can represent their address as an integer, so
            // recursively inspecting only physical fields is insufficient.
            if visiting.stack.contains(&decl)
                || crate::memory_effects::nominal_implements_memory_view_protocol(
                    fcu,
                    decl,
                    visiting.view_traits,
                )
            {
                return false;
            }
            let Some(nh) = fcu.decls.nominals.get(decl.0) else {
                return false;
            };
            let tp_decls = fcu_tyres::decode_param_decls(&fcu.pool, nh.type_params);
            let has_runtime_param = tp_decls.iter().any(|p| p.sort == fcu::Sort::Runtime);
            if has_runtime_param {
                // Only stateless `DefaultAllocator` runtime parameters carry no borrowed views;
                // custom allocators and instance owners (`quote owner: *T`) remain view-carrying.
                // Also verify every non-allocator type argument (e.g. `T` in `Vec<T, A, alloc>`)
                // is non-carrying, because containers store elements behind raw `usize` addresses.
                let mut i = 0usize;
                while i < tp_decls.len() {
                    let Some(&raw_arg) = args.get(i) else {
                        return false;
                    };
                    let (resolved, resolved_env) = resolve_bound_in_env(fcu, raw_arg, env);
                    if tp_decls[i].sort == fcu::Sort::Runtime {
                        let is_default_alloc = matches!(
                            fcu.pool.view(resolved),
                            TermData::RuntimeGlobal(gid)
                                if fcu.runtime_origins.origin(gid)
                                    == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                        );
                        if !is_default_alloc {
                            return false;
                        }
                        i += 1;
                    } else if tp_decls[i].sort == fcu::Sort::Type {
                        // Skip the allocator type param paired directly with a `DefaultAllocator`
                        // runtime parameter; verify all element/payload type arguments.
                        let next_is_default_alloc = i + 1 < tp_decls.len()
                            && tp_decls[i + 1].sort == fcu::Sort::Runtime
                            && args.get(i + 1).is_some_and(|&na| {
                                let (nr, _) = resolve_bound_in_env(fcu, na, env);
                                matches!(
                                    fcu.pool.view(nr),
                                    TermData::RuntimeGlobal(gid)
                                        if fcu.runtime_origins.origin(gid)
                                            == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                                )
                            });
                        if !next_is_default_alloc
                            && !type_is_proven_noncarrying_env(
                                fcu,
                                resolved,
                                resolved_env,
                                visiting,
                                depth + 1,
                            )
                        {
                            return false;
                        }
                        i += 1;
                    } else {
                        i += 1;
                    }
                }
            }
            let child_env = if args.is_empty() {
                None
            } else {
                Some(BoundEnv {
                    args: &args,
                    parent: env,
                })
            };
            visiting.stack.push(decl);
            let ok = match nh.kind {
                DeclKind::Struct
                | DeclKind::SyntheticStruct
                | DeclKind::Newtype
                | DeclKind::Union => {
                    let words = fcu.pool.extra_slice(nh.fields);
                    words.len() % 2 == 0
                        && words.chunks_exact(2).all(|pair| {
                            type_is_proven_noncarrying_env(
                                fcu,
                                TermId(pair[1]),
                                child_env.as_ref(),
                                visiting,
                                depth + 1,
                            )
                        })
                }
                DeclKind::Enum | DeclKind::SyntheticEnum => {
                    let words = fcu.pool.extra_slice(nh.variants);
                    let mut all_ok = !words.is_empty();
                    if all_ok {
                        let count = words[0] as usize;
                        let mut cursor = 1usize;
                        'variants: for _ in 0..count {
                            if cursor + 3 > words.len() {
                                all_ok = false;
                                break;
                            }
                            let field_count = words[cursor + 2] as usize;
                            cursor += 3;
                            for _ in 0..field_count {
                                if cursor + 2 > words.len() {
                                    all_ok = false;
                                    break 'variants;
                                }
                                let fty = TermId(words[cursor + 1]);
                                cursor += 2;
                                if !type_is_proven_noncarrying_env(
                                    fcu,
                                    fty,
                                    child_env.as_ref(),
                                    visiting,
                                    depth + 1,
                                ) {
                                    all_ok = false;
                                    break 'variants;
                                }
                            }
                        }
                    }
                    all_ok
                }
                _ => false,
            };
            visiting.stack.pop();
            ok
        }
        _ => false,
    }
}

/// Extract the unwrapped value return type from a function signature `TermId`.
pub(crate) fn inspect_fn_signature_return_ty(fcu: &Fcu, mut sig: TermId) -> Option<TermId> {
    loop {
        match fcu.pool.view(sig) {
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::NormalFormFunction { inner, .. }
            | TermData::AbiFunction { inner, .. }
            | TermData::RefinedCallback { base: inner, .. } => sig = inner,
            TermData::Function { mut result, .. } => {
                while let TermData::Computation { result: inner, .. } = fcu.pool.view(result) {
                    result = inner;
                }
                return Some(result);
            }
            _ => return None,
        }
    }
}

/// Oracle interface bridging sub-verifiers to either single-flight `PerThread::ensure_fn_verify`
/// or an in-progress local Tarjan SCC Kleene table.
pub trait CalleeOracle {
    /// Resolve the contract for a direct call to `callee` from `caller_module`.
    ///
    /// - If `callee` is `Public` / `CaseDef` / `TraitMethod` or in a different module:
    ///   returns an interface-only `CalleeContractView` strictly from `DeclSig`/`ContractData`.
    /// - If `callee` is a same-module `Private` helper:
    ///   reads from the active SCC Kleene table or demands `pt.ensure_fn_verify(Decl(callee))`.
    fn resolve_callee(
        &mut self,
        pt: &mut PerThread<'_>,
        caller_module: fcu::ModuleId,
        callee: DeclId,
    ) -> Result<CalleeContractView, DiagId>;

    /// Resolve the declared interface contract (`DeclSig` / `ContractData`) of a concrete trait
    /// `impl` method dispatched at a fully ground call site, without weakening it against an
    /// unannotated trait declaration and without inlining any private body summary.
    fn resolve_concrete_trait_impl_callee(
        &mut self,
        pt: &mut PerThread<'_>,
        caller_module: fcu::ModuleId,
        callee: DeclId,
    ) -> Result<CalleeContractView, DiagId> {
        self.resolve_callee(pt, caller_module, callee)
    }

    /// Verify or fetch the `DropGlue(ty)` summary for a non-Copy type requiring cleanup.
    fn resolve_drop_glue(
        &mut self,
        pt: &mut PerThread<'_>,
        ty: TermId,
    ) -> Result<CalleeContractView, DiagId>;

    /// Returns `true` if the current verification pass is a non-final SCC Kleene iteration
    /// (suppresses duplicate diagnostic emission until the final converged pass).
    fn suppress_diagnostics(&self) -> bool;

    /// Returns `true` if the unit being verified belongs to a cyclic Tarjan SCC
    /// (forces `StackBoundKind::Unbounded`).
    fn is_in_cyclic_scc(&self) -> bool;

    /// Returns `true` if the unit belongs to a **mutually** recursive cyclic SCC (`|SCC| > 1`).
    /// Direct single-function self-recursion (`|SCC| == 1`) may certify `TERMINATES` when
    /// `flow_behavior` proves a well-founded strictly decreasing `decreases` measure, while
    /// keeping `StackBoundKind::Unbounded` because call depth depends on runtime inputs.
    fn is_mutual_cyclic_scc(&self) -> bool {
        self.is_in_cyclic_scc()
    }
}

/// Body and semantic metadata provider for `FnVerify`.
///
/// Implemented by downstream compilation drivers and tests; every method has a sensible
/// default backed directly by `Fcu`'s lock-free slabs so callers only override what they need.
pub trait VerifyBodyProvider: Sync {
    /// Actual target layout of one stack slot. Standalone verification can
    /// consume a published layout. Elaboration can also instantiate it.
    fn stack_layout(
        &self,
        pt: &mut PerThread<'_>,
        ty: TermId,
    ) -> Option<semantic_pool::TypeLayout> {
        published_type_layout(pt.fcu, ty)
    }

    /// Retrieve the `BodyIr` for `key` (returning `Ok(None)` for body-less declarations such as
    /// externs or trivial `DropGlue`).
    fn body_for(
        &self,
        pt: &mut PerThread<'_>,
        key: VerifyKey,
    ) -> Result<Option<Arc<BodyIr>>, DiagId> {
        let handle = self.body_handle(pt.fcu, key);
        Ok(handle.and_then(|h| pt.fcu.body_store.get(h)))
    }

    /// Return the `BodyIrHandle` in `Fcu::body_store` associated with `key`, if any.
    fn body_handle(&self, fcu: &Fcu, key: VerifyKey) -> Option<BodyIrHandle> {
        match key {
            VerifyKey::Decl(d) => {
                let h = fcu.decls.bodies.get(d.0);
                h.is_live().then_some(h)
            }
            VerifyKey::Instance(_) | VerifyKey::DropGlue(_) => None,
        }
    }

    /// Elaborate or fetch a specialized `BodyIr` for a generic or `derive fn` `spec fn`
    /// instantiated at ground `type_args` (used to evaluate trait `spec fn` effect contracts
    /// such as `Self.as(Eq).eq_effect(self, other)`).
    fn specialized_spec_body(
        &self,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        type_args: &[TermId],
    ) -> Option<Arc<BodyIr>> {
        let _ = (pt, decl, type_args);
        None
    }

    /// Verification options (`check_mode`, bounded iteration caps).
    fn options(&self) -> VerifyOptions {
        VerifyOptions::default()
    }

    /// Returns `true` iff `key`'s body is an opaque runtime body eligible for immediate streaming
    /// drop after `FnVerify` succeeds in `check_mode`.
    fn is_opaque_body(&self, fcu: &Fcu, key: VerifyKey, body: &BodyIr) -> bool {
        // The generation pass needs the dispatch obligations even for an
        // uncalled, otherwise opaque template.
        if body.ops.contains(&body_ir::RawOp::PENDING_MEMBER_CALL) {
            return false;
        }
        if body.header.flags.contains(BodyFlags::TRANSPARENT_BODY) {
            return false;
        }
        if !body.contracts.preconditions.is_empty() || !body.contracts.postconditions.is_empty() {
            return false;
        }
        // Slot-pair and coarse interior summaries omit the exact regions.
        // Preserve the checked declarations for callers after SCC eviction.
        if let VerifyKey::Decl(decl) = key
            && let Some(sig) = fcu.decls.sigs.get(decl.0)
            && SignatureGuarantee::decode(fcu.pool.extra_slice(sig.result_guarantees)).any(|g| {
                match g {
                    SignatureGuarantee::KillInterior(_)
                    | SignatureGuarantee::KillAllocation(_)
                    | SignatureGuarantee::KillInteriorPath(..)
                    | SignatureGuarantee::KillAllocationPath(..) => {
                        body.contracts.outcomes.is_some()
                    }
                    // An opaque receiver-level return guarantee can hide
                    // a nested allocation path. Keep the checked target for
                    // the same field refinement after cold SCC publication
                    // that callers get from a loaded package image.
                    SignatureGuarantee::Reach(_, []) => {
                        !body.contracts.result_reachability.is_empty()
                    }
                    SignatureGuarantee::Separated(..)
                    | SignatureGuarantee::SeparatedCarried(..) => {
                        body.header.flags.contains(BodyFlags::HAS_SPEC_OPS)
                    }
                    _ => false,
                }
            })
        {
            return false;
        }
        if body.header.phase() != Some(body_ir::FunctionPhase::Runtime) {
            return false;
        }
        match key {
            VerifyKey::Decl(d) => {
                if let Some(meta) = fcu.decls.meta(d) {
                    !meta.flags.intersects(
                        // Local verification can still need the checked view
                        // projection after the spec itself has been verified.
                        DeclFlags::IS_TRANSPARENT
                            | DeclFlags::IS_SPEC
                            | DeclFlags::IS_COMPTIME
                            | DeclFlags::IS_INLINE
                            | DeclFlags::IS_GENERIC
                            | DeclFlags::IS_OPEN,
                    )
                } else {
                    true
                }
            }
            VerifyKey::Instance(_) => true,
            VerifyKey::DropGlue(_) => true,
        }
    }

    /// Classify whether `ty` satisfies `Copy` (false => affine `Once` by default, `AGENTS.md` §5).
    fn is_copy_type(&self, pt: &mut PerThread<'_>, ty: TermId) -> bool {
        default_is_copy_type_with_tid(pt, ty)
    }

    /// Classify whether `ty` requires non-trivial cleanup (`Drop` glue) when going out of scope.
    fn needs_drop_type(&self, pt: &mut PerThread<'_>, ty: TermId) -> bool {
        default_needs_drop_type_with_tid(pt, ty)
    }

    /// Fetch declaration metadata for `decl`.
    fn resolve_meta(&self, fcu: &Fcu, decl: DeclId) -> Option<DeclMeta> {
        fcu.decls.meta(decl).copied()
    }

    /// Fetch declaration signature data for `decl`.
    fn resolve_decl_sig(&self, pt: &mut PerThread<'_>, decl: DeclId) -> Option<DeclSigData> {
        pt.fcu.decls.sigs.get(decl.0).copied()
    }

    /// Fetch declaration contract data for `decl`.
    fn resolve_contract(&self, pt: &mut PerThread<'_>, decl: DeclId) -> Option<ContractData> {
        pt.fcu.decls.contracts.get(decl.0).copied()
    }

    /// Optional body handle for an `OpenInstanceId` (used when `VerifyKey::Instance` is verified).
    fn instance_body_handle(&self, _fcu: &Fcu, _id: OpenInstanceId) -> Option<BodyIrHandle> {
        None
    }

    /// Classify whether an intrinsic performs external `system()` I/O or OS side effects.
    fn is_system_intrinsic(
        &self,
        _family: DeclId,
        _variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        false
    }

    /// Classify whether an intrinsic performs heap allocation.
    fn is_alloc_intrinsic(
        &self,
        _family: DeclId,
        _variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        false
    }

    /// Classify whether an intrinsic frees memory (clears LLVM `nofree`).
    fn is_free_intrinsic(
        &self,
        _family: DeclId,
        _variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        false
    }

    /// Classify whether an intrinsic performs atomic/synchronization operations (clears LLVM `nosync`).
    fn is_sync_intrinsic(
        &self,
        _family: DeclId,
        _variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        false
    }

    /// Classify whether an intrinsic may trap, abort, or unwind (clears LLVM `nounwind`).
    fn is_abort_or_trap_intrinsic(
        &self,
        _family: DeclId,
        _variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        false
    }
}

/// Ready-to-use `VerifyBodyProvider` backed directly by `Fcu`'s concurrent slabs, with optional
/// configuration for `check_mode`, intrinsic classifications, and custom `Copy`/`Drop` type sets.
#[derive(Clone, Debug, Default)]
pub struct FcuVerifyProvider {
    pub options: VerifyOptions,
    pub copy_types: FxHashSet<TermId>,
    pub non_copy_types: FxHashSet<TermId>,
    pub drop_types: FxHashSet<TermId>,
    pub instance_handles: FxHashMap<OpenInstanceId, BodyIrHandle>,
    pub drop_glue_bodies: FxHashMap<TermId, BodyIrHandle>,
    pub system_intrinsics: FxHashSet<(DeclId, u32)>,
    pub alloc_intrinsics: FxHashSet<(DeclId, u32)>,
    pub free_intrinsics: FxHashSet<(DeclId, u32)>,
    pub sync_intrinsics: FxHashSet<(DeclId, u32)>,
    pub trap_intrinsics: FxHashSet<(DeclId, u32)>,
}

impl FcuVerifyProvider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_check_mode(mut self, check_mode: bool) -> Self {
        self.options.check_mode = check_mode;
        self
    }

    pub fn with_max_scc_rounds(mut self, max_scc_rounds: usize) -> Self {
        self.options.max_scc_rounds = max_scc_rounds;
        self
    }

    pub fn mark_copy(&mut self, ty: TermId) {
        self.non_copy_types.remove(&ty);
        self.copy_types.insert(ty);
    }

    pub fn mark_affine_drop(&mut self, ty: TermId) {
        self.copy_types.remove(&ty);
        self.non_copy_types.insert(ty);
        self.drop_types.insert(ty);
    }

    pub fn register_instance_body(&mut self, id: OpenInstanceId, handle: BodyIrHandle) {
        self.instance_handles.insert(id, handle);
    }

    pub fn register_drop_glue_body(&mut self, ty: TermId, handle: BodyIrHandle) {
        self.drop_types.insert(ty);
        self.drop_glue_bodies.insert(ty, handle);
    }
}

impl VerifyBodyProvider for FcuVerifyProvider {
    fn body_handle(&self, fcu: &Fcu, key: VerifyKey) -> Option<BodyIrHandle> {
        match key {
            VerifyKey::Decl(d) => {
                let h = fcu.decls.bodies.get(d.0);
                h.is_live().then_some(h)
            }
            VerifyKey::Instance(id) => self
                .instance_handles
                .get(&id)
                .copied()
                .filter(|h| h.is_live()),
            VerifyKey::DropGlue(ty) => self
                .drop_glue_bodies
                .get(&ty)
                .copied()
                .filter(|h| h.is_live()),
        }
    }

    fn options(&self) -> VerifyOptions {
        self.options
    }

    fn is_copy_type(&self, pt: &mut PerThread<'_>, ty: TermId) -> bool {
        if self.copy_types.contains(&ty) {
            return true;
        }
        if self.non_copy_types.contains(&ty) {
            return false;
        }
        default_is_copy_type_with_tid(pt, ty)
    }

    fn needs_drop_type(&self, pt: &mut PerThread<'_>, ty: TermId) -> bool {
        if self.drop_types.contains(&ty) {
            return true;
        }
        if self.copy_types.contains(&ty) {
            return false;
        }
        default_needs_drop_type_with_tid(pt, ty)
    }

    fn instance_body_handle(&self, _fcu: &Fcu, id: OpenInstanceId) -> Option<BodyIrHandle> {
        self.instance_handles.get(&id).copied()
    }

    fn is_system_intrinsic(
        &self,
        family: DeclId,
        variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        self.system_intrinsics.contains(&(family, variant))
    }

    fn is_alloc_intrinsic(
        &self,
        family: DeclId,
        variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        self.alloc_intrinsics.contains(&(family, variant))
    }

    fn is_free_intrinsic(
        &self,
        family: DeclId,
        variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        self.free_intrinsics.contains(&(family, variant))
    }

    fn is_sync_intrinsic(
        &self,
        family: DeclId,
        variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        self.sync_intrinsics.contains(&(family, variant))
    }

    fn is_abort_or_trap_intrinsic(
        &self,
        family: DeclId,
        variant: u32,
        _binding: Option<IntrinsicBinding>,
    ) -> bool {
        self.trap_intrinsics.contains(&(family, variant))
    }
}

// ── SemanticPool & Fcu Type / Signature Inspection Helpers ──────────────────

const TYPE_PROP_COPY_KNOWN: u8 = 1 << 0;

const TYPE_PROP_COPY_VAL: u8 = 1 << 1;

const TYPE_PROP_NEEDS_DROP_KNOWN: u8 = 1 << 4;

const TYPE_PROP_NEEDS_DROP_VAL: u8 = 1 << 5;

/// Default `Copy` classification directly over `SemanticPool` + `Fcu::impl_index`.
///
/// Every non-`Copy` type is affine (`Once`) by default (`AGENTS.md` §5: `impl Once for T where T {}`).
pub fn default_is_copy_type(fcu: &Fcu, ty: TermId) -> bool {
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => return false,
        TermData::Primitive(_) | TermData::Pointer(_) => return true,
        _ => {}
    }
    if let Some(cached) = fcu.cached_type_prop(ty, TYPE_PROP_COPY_KNOWN, TYPE_PROP_COPY_VAL) {
        return cached;
    }
    default_is_copy_rec(fcu, ty, None, 0)
}

/// Full-substitution `Copy` classification using `PerThread::tid` so arbitrary nested generic
/// wrapper fields instantiate cleanly before trait-impl lookup (Issue 0157).
pub fn default_is_copy_type_with_tid(pt: &mut PerThread<'_>, ty: TermId) -> bool {
    match pt.fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => return false,
        TermData::Primitive(_) | TermData::Pointer(_) => return true,
        _ => {}
    }
    if let Some(cached) = pt
        .fcu
        .cached_type_prop(ty, TYPE_PROP_COPY_KNOWN, TYPE_PROP_COPY_VAL)
    {
        return cached;
    }
    let pre_epoch = pt.fcu.type_props_epoch();
    let res = default_is_copy_tid_rec(pt, ty, 0);
    pt.fcu
        .cache_type_prop(pre_epoch, ty, TYPE_PROP_COPY_KNOWN, TYPE_PROP_COPY_VAL, res);
    res
}

fn default_is_copy_rec(fcu: &Fcu, ty: TermId, env: Option<&BoundEnv<'_>>, depth: u32) -> bool {
    if depth > 32 {
        return false;
    }
    let ty = fcu.pool.callback_base(ty);
    let (ty, env) = resolve_bound_in_env(fcu, ty, env);
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => false,
        TermData::Primitive(_)
        | TermData::Pointer(_)
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::CodeExpr { .. }
        | TermData::CodePattern { .. }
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
        | TermData::Rigid {
            sort: semantic_pool::Sort::ComptimeValue,
            ..
        }
        | TermData::Bound {
            sort: semantic_pool::Sort::ComptimeValue,
            ..
        } => true,
        TermData::Optional(inner) => default_is_copy_rec(fcu, inner, env, depth + 1),
        TermData::Computation { result, .. } => default_is_copy_rec(fcu, result, env, depth + 1),
        TermData::Tuple(elems) => elems
            .iter()
            .all(|&e| default_is_copy_rec(fcu, e, env, depth + 1)),
        TermData::Record(fields) => fields
            .iter()
            .all(|&(_, fty)| default_is_copy_rec(fcu, fty, env, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            default_is_copy_rec(fcu, result, env, depth + 1)
                && errors
                    .iter()
                    .all(|&e| default_is_copy_rec(fcu, e, env, depth + 1))
        }
        TermData::Nominal { .. } => {
            if default_is_linear_in_env(fcu, ty, env) {
                return false;
            }
            if let Some(copy_trait) = fcu.protocols.copy_trait {
                if satisfies_trait_in_env(fcu, copy_trait, ty, env, &[], &[]) {
                    return true;
                }
            }
            false
        }
        TermData::NormalForm { args, .. } => {
            if args.len() == 1 {
                let (arg0, arg0_env) = resolve_bound_in_env(fcu, args[0], env);
                match fcu.pool.view(arg0) {
                    TermData::ValTuple(elems) => {
                        return elems
                            .iter()
                            .all(|&e| default_is_copy_rec(fcu, e, arg0_env, depth + 1));
                    }
                    TermData::ValListConcat { parts, .. } => {
                        return parts
                            .iter()
                            .all(|&e| default_is_copy_rec(fcu, e, arg0_env, depth + 1));
                    }
                    TermData::ValNominal {
                        variant: None,
                        fields,
                        ..
                    } => {
                        return fields
                            .iter()
                            .all(|&e| default_is_copy_rec(fcu, e, arg0_env, depth + 1));
                    }
                    _ => {}
                }
            }
            !args.is_empty()
                && args
                    .iter()
                    .all(|&e| default_is_copy_rec(fcu, e, env, depth + 1))
        }
        _ => false,
    }
}

fn default_is_copy_tid_rec(pt: &mut PerThread<'_>, ty: TermId, depth: u32) -> bool {
    if depth > 32 {
        return false;
    }
    let fcu = pt.fcu;
    let ty = fcu.pool.callback_base(ty);
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => false,
        TermData::Primitive(_)
        | TermData::Pointer(_)
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::CodeExpr { .. }
        | TermData::CodePattern { .. }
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
        | TermData::Rigid {
            sort: semantic_pool::Sort::ComptimeValue,
            ..
        }
        | TermData::Bound {
            sort: semantic_pool::Sort::ComptimeValue,
            ..
        } => true,
        TermData::Optional(inner) => default_is_copy_tid_rec(pt, inner, depth + 1),
        TermData::Computation { result, .. } => default_is_copy_tid_rec(pt, result, depth + 1),
        TermData::Tuple(elems) => {
            let es: SmallVec<[TermId; 8]> = elems.iter().copied().collect();
            es.into_iter()
                .all(|e| default_is_copy_tid_rec(pt, e, depth + 1))
        }
        TermData::Record(fields) => {
            let fts: SmallVec<[TermId; 8]> = fields.iter().map(|&(_, ft)| ft).collect();
            fts.into_iter()
                .all(|ft| default_is_copy_tid_rec(pt, ft, depth + 1))
        }
        TermData::ErrorResult { errors, result } => {
            let errs: SmallVec<[TermId; 4]> = errors.iter().copied().collect();
            default_is_copy_tid_rec(pt, result, depth + 1)
                && errs
                    .into_iter()
                    .all(|e| default_is_copy_tid_rec(pt, e, depth + 1))
        }
        TermData::Nominal { .. } => {
            if default_is_linear_type_with_tid(pt, ty, &[]) {
                return false;
            }
            if let Some(copy_trait) = pt.fcu.protocols.copy_trait {
                if pt
                    .fcu
                    .find_matching_trait_impl(copy_trait, ty, &[], &[])
                    .is_some()
                {
                    return true;
                }
            }
            false
        }
        TermData::NormalForm { args, .. } => {
            if args.len() == 1 {
                match fcu.pool.view(args[0]) {
                    TermData::ValTuple(elems) => {
                        let es: SmallVec<[TermId; 8]> = elems.iter().copied().collect();
                        return es
                            .into_iter()
                            .all(|e| default_is_copy_tid_rec(pt, e, depth + 1));
                    }
                    TermData::ValListConcat { parts, .. } => {
                        let ps: SmallVec<[TermId; 8]> = parts.iter().copied().collect();
                        return ps
                            .into_iter()
                            .all(|e| default_is_copy_tid_rec(pt, e, depth + 1));
                    }
                    TermData::ValNominal {
                        variant: None,
                        fields,
                        ..
                    } => {
                        let fs: SmallVec<[TermId; 8]> = fields.iter().copied().collect();
                        return fs
                            .into_iter()
                            .all(|e| default_is_copy_tid_rec(pt, e, depth + 1));
                    }
                    _ => {}
                }
            }
            let as_: SmallVec<[TermId; 8]> = args.iter().copied().collect();
            !as_.is_empty()
                && as_
                    .into_iter()
                    .all(|e| default_is_copy_tid_rec(pt, e, depth + 1))
        }
        _ => false,
    }
}

/// Whether a concrete value must be consumed explicitly.
pub fn default_is_linear_type(fcu: &Fcu, ty: TermId) -> bool {
    fcu.requires_exact_use(ty, &[])
}

fn default_is_linear_in_env(fcu: &Fcu, ty: TermId, env: Option<&BoundEnv<'_>>) -> bool {
    let Some(frame) = env else {
        return default_is_linear_type(fcu, ty);
    };
    fn build_and_eval(
        fcu: &Fcu,
        ty: TermId,
        frames: &[&[TermId]],
        parent: Option<&fcu::ExactUseArgs<'_>>,
    ) -> bool {
        match frames.split_last() {
            None => fcu.requires_exact_use_with_args(ty, &[], parent),
            Some((&outermost, rest)) => {
                let node = fcu::ExactUseArgs {
                    values: outermost,
                    parent,
                };
                build_and_eval(fcu, ty, rest, Some(&node))
            }
        }
    }
    let mut frames: SmallVec<[&[TermId]; 8]> = SmallVec::new();
    let mut cur = Some(frame);
    while let Some(f) = cur {
        frames.push(f.args);
        cur = f.parent;
    }
    build_and_eval(fcu, ty, &frames, None)
}

/// Full-substitution `is_linear` classification using `PerThread::tid` so arbitrary nested
/// generic wrapper fields instantiate recursively before `Linear` checking (Issue 0157).
pub fn default_is_linear_type_with_tid(
    pt: &mut PerThread<'_>,
    ty: TermId,
    proven_linear_rigids: &[TermId],
) -> bool {
    if proven_linear_rigids.is_empty() {
        return default_is_linear_type(pt.fcu, ty);
    }
    pt.fcu.requires_exact_use(ty, proven_linear_rigids)
}

/// Default `needs_drop` classification over `SemanticPool` + `Fcu::impl_index`.
pub fn default_needs_drop_type(fcu: &Fcu, ty: TermId) -> bool {
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => return true,
        TermData::Primitive(_) | TermData::Pointer(_) => return false,
        _ => {}
    }
    if let Some(cached) =
        fcu.cached_type_prop(ty, TYPE_PROP_NEEDS_DROP_KNOWN, TYPE_PROP_NEEDS_DROP_VAL)
    {
        return cached;
    }
    default_needs_drop_rec(fcu, ty, None, 0)
}

/// Full-substitution `needs_drop` classification using `PerThread::tid` so arbitrary nested
/// generic wrapper fields (`BinaryHeap<T>`, `HoldOpt<MutexGuard<T>>`, `GenHolder<Vec<T, A, a>>`,
/// `BoxWrap<T>`, `Outer<Mid<T>>`) instantiate recursively before `Drop` lookup (Issue 0157).
pub fn default_needs_drop_type_with_tid(pt: &mut PerThread<'_>, ty: TermId) -> bool {
    match pt.fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => return true,
        TermData::Primitive(_) | TermData::Pointer(_) => return false,
        _ => {}
    }
    if let Some(cached) =
        pt.fcu
            .cached_type_prop(ty, TYPE_PROP_NEEDS_DROP_KNOWN, TYPE_PROP_NEEDS_DROP_VAL)
    {
        return cached;
    }
    let pre_epoch = pt.fcu.type_props_epoch();
    let res = default_needs_drop_tid_rec(pt, ty, 0);
    pt.fcu.cache_type_prop(
        pre_epoch,
        ty,
        TYPE_PROP_NEEDS_DROP_KNOWN,
        TYPE_PROP_NEEDS_DROP_VAL,
        res,
    );
    res
}

fn error_row_term_needs_drop(
    fcu: &Fcu,
    errors: TermId,
    env: Option<&BoundEnv<'_>>,
    depth: u32,
) -> bool {
    let (errors, env) = resolve_bound_in_env(fcu, errors, env);
    match fcu.pool.view(errors) {
        TermData::ValTuple(elems) | TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| default_needs_drop_rec(fcu, e, env, depth + 1)),
        TermData::ValListConcat { parts, .. } => parts
            .iter()
            .any(|&p| error_row_term_needs_drop(fcu, p, env, depth + 1)),
        TermData::ValNominal {
            variant: None,
            fields,
            ..
        } => fields
            .iter()
            .any(|&e| default_needs_drop_rec(fcu, e, env, depth + 1)),
        _ => true,
    }
}

/// Ownership is a property of the registered storage representation, not of
/// every type mentioned by a normal-form application. Array multiplicity
/// matters here only for zero length. Unknown lengths may be nonzero.
pub(crate) fn owned_nf_elements<'a>(
    fcu: &Fcu,
    head: DeclId,
    args: &[TermId],
    env: Option<&'a BoundEnv<'a>>,
) -> (SmallVec<[TermId; 8]>, Option<&'a BoundEnv<'a>>) {
    let mut elements = SmallVec::new();
    if fcu.protocols.array_nf_decl == Some(head) {
        if let &[elem, count] = args {
            let (count, _) = resolve_bound_in_env(fcu, count, env);
            if !matches!(
                semantic_pool::layout::extract_array_nf(&fcu.pool, &[elem, count]),
                Some((_, 0))
            ) {
                elements.push(elem);
            }
        }
    } else if fcu.protocols.tuple_nf_decl == Some(head) {
        let resolved;
        let (args, env) = if let &[arg] = args {
            let (arg, outer) = resolve_bound_in_env(fcu, arg, env);
            resolved = [arg];
            (resolved.as_slice(), outer)
        } else {
            (args, env)
        };
        // Older body IR can carry a tuple of field types instead of a list.
        if let &[arg] = args
            && let TermData::ValTuple(items) = fcu.pool.view(arg)
        {
            elements.extend(items);
        } else {
            elements =
                semantic_pool::layout::tuple_storage_fields(&mut PublishedLayoutWorld(fcu), args)
                    .unwrap_or_else(|| SmallVec::from_slice(args));
        }
        return (elements, env);
    }
    (elements, env)
}

fn default_needs_drop_rec(fcu: &Fcu, ty: TermId, env: Option<&BoundEnv<'_>>, depth: u32) -> bool {
    if depth > 32 {
        return true;
    }
    let (ty, env) = resolve_bound_in_env(fcu, ty, env);
    if default_is_copy_rec(fcu, ty, env, depth) {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(semantic_pool::Primitive::Continuation) => true,
        TermData::Primitive(_) | TermData::Pointer(_) => false,
        TermData::Optional(inner) => default_needs_drop_rec(fcu, inner, env, depth + 1),
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| default_needs_drop_rec(fcu, e, env, depth + 1)),
        TermData::Record(fields) => fields
            .iter()
            .any(|&(_, fty)| default_needs_drop_rec(fcu, fty, env, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            default_needs_drop_rec(fcu, result, env, depth + 1)
                || errors
                    .iter()
                    .any(|&e| default_needs_drop_rec(fcu, e, env, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            default_needs_drop_rec(fcu, result, env, depth + 1)
                || error_row_term_needs_drop(fcu, errors, env, depth + 1)
        }
        TermData::Nominal { decl, args } => {
            if let Some(drop_trait) = fcu.protocols.drop_trait {
                if satisfies_trait_in_env(fcu, drop_trait, ty, env, &[], &[]) {
                    return true;
                }
            }
            // Without an explicit `impl Drop`, a nominal struct/newtype/enum requires drop glue
            // only if at least one of its fields or variant payloads requires drop.
            if let Some(nh) = fcu.decls.nominals.get(decl.0) {
                let child_env = if args.is_empty() {
                    None
                } else {
                    Some(BoundEnv {
                        args: &args,
                        parent: env,
                    })
                };
                match nh.kind {
                    DeclKind::Union => return false,
                    DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype => {
                        let words = fcu.pool.extra_slice(nh.fields);
                        for pair in words.chunks_exact(2) {
                            let fty = TermId(pair[1]);
                            if default_needs_drop_rec(fcu, fty, child_env.as_ref(), depth + 1) {
                                return true;
                            }
                        }
                        return false;
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => {
                        let words = fcu.pool.extra_slice(nh.variants);
                        if !words.is_empty() {
                            let count = words[0] as usize;
                            let mut cursor = 1usize;
                            for _ in 0..count {
                                if cursor + 3 > words.len() {
                                    break;
                                }
                                let field_count = words[cursor + 2] as usize;
                                cursor += 3;
                                for _ in 0..field_count {
                                    if cursor + 2 > words.len() {
                                        break;
                                    }
                                    let fty = TermId(words[cursor + 1]);
                                    cursor += 2;
                                    if default_needs_drop_rec(
                                        fcu,
                                        fty,
                                        child_env.as_ref(),
                                        depth + 1,
                                    ) {
                                        return true;
                                    }
                                }
                            }
                        }
                        return false;
                    }
                    _ => {}
                }
            }
            // Any opaque/unelaborated non-Copy nominal defaults to requiring cleanup tracking.
            true
        }
        TermData::RefinedCallback { base, .. } => default_needs_drop_rec(fcu, base, env, depth + 1),
        TermData::Closure { environment, .. } => environment
            .iter()
            .any(|&e| default_needs_drop_rec(fcu, e, env, depth + 1)),
        TermData::ContextualClosure { signature, context } => {
            let (sig_res, _) = resolve_bound_in_env(fcu, signature, env);
            if matches!(fcu.pool.view(sig_res), TermData::TraitObject { .. }) {
                return true;
            }
            if matches!(fcu.pool.view(sig_res), TermData::PureFunction(_)) {
                return false;
            }
            let (ctx_res, ctx_env) = resolve_bound_in_env(fcu, context, env);
            match fcu.pool.view(ctx_res) {
                TermData::Primitive(Primitive::Unit) => false,
                TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => elems
                    .iter()
                    .any(|&e| default_needs_drop_rec(fcu, e, ctx_env, depth + 1)),
                _ => true,
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let (elements, env) = owned_nf_elements(fcu, head, &args, env);
            elements
                .into_iter()
                .any(|elem| default_needs_drop_rec(fcu, elem, env, depth + 1))
        }
        _ => true,
    }
}

fn error_row_term_needs_drop_tid(pt: &mut PerThread<'_>, errors: TermId, depth: u32) -> bool {
    match pt.fcu.pool.view(errors) {
        TermData::ValTuple(elems) | TermData::Tuple(elems) => {
            let es: SmallVec<[TermId; 8]> = elems.iter().copied().collect();
            es.into_iter()
                .any(|e| default_needs_drop_tid_rec(pt, e, depth + 1))
        }
        TermData::ValListConcat { parts, .. } => {
            let ps: SmallVec<[TermId; 8]> = parts.iter().copied().collect();
            ps.into_iter()
                .any(|p| error_row_term_needs_drop_tid(pt, p, depth + 1))
        }
        TermData::ValNominal {
            variant: None,
            fields,
            ..
        } => {
            let fs: SmallVec<[TermId; 8]> = fields.iter().copied().collect();
            fs.into_iter()
                .any(|e| default_needs_drop_tid_rec(pt, e, depth + 1))
        }
        _ => true,
    }
}

/// Physical by-value fields, with the enclosing application's arguments
/// substituted. A type argument alone does not imply ownership of its value.
pub(crate) fn nominal_owned_fields(
    pt: &PerThread<'_>,
    decl: DeclId,
    args: &[TermId],
) -> Option<SmallVec<[TermId; 8]>> {
    let header = pt.fcu.decls.nominals.get(decl.0)?;
    let pool = &pt.fcu.pool;
    let mut fields = SmallVec::new();
    let mut append = |words: &[u32]| {
        for pair in words.chunks_exact(2) {
            let raw = TermId(pair[1]);
            fields.push(if args.is_empty() {
                raw
            } else {
                semantic_pool::subst_term(pool, pt.tid, raw, 0, args)
            });
        }
    };
    match header.kind {
        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype => {
            append(pool.extra_slice(header.fields))
        }
        DeclKind::Enum | DeclKind::SyntheticEnum => {
            let words = pool.extra_slice(header.variants);
            if let Some((&count, mut rest)) = words.split_first() {
                for _ in 0..count {
                    let len = (*rest.get(2)? as usize).checked_mul(2)?;
                    rest = rest.get(3..)?;
                    append(rest.get(..len)?);
                    rest = rest.get(len..)?;
                }
            }
        }
        _ => return None,
    }
    Some(fields)
}

/// A pointer to a nominal can designate part of an independent stack
/// allocation only if that allocation contains such a subobject inline.
/// Inspect actual field substitutions, including all enum arms. Do not
/// cross indirections or decide opaque/unresolved layouts by exclusion.
pub(crate) fn excludes_inline_nominal(pt: &PerThread<'_>, slot: TermId, target: DeclId) -> bool {
    let mut pending = vec![slot];
    let mut seen = FxHashSet::default();
    while let Some(ty) = pending.pop() {
        if !seen.insert(ty) {
            continue;
        }
        if seen.len() > 1024 || ty == TermId::ANY_TYPE {
            return false;
        }
        match pt.fcu.pool.view(ty) {
            TermData::Primitive(_) | TermData::Pointer(_) | TermData::Function { .. } => {}
            TermData::Optional(inner) => pending.push(inner),
            TermData::Tuple(fields) => pending.extend(fields),
            TermData::Record(fields) => pending.extend(fields.into_iter().map(|(_, t)| t)),
            TermData::NormalForm { head, args, .. }
                if pt.fcu.protocols.array_nf_decl == Some(head) =>
            {
                let Some((elem, count)) =
                    semantic_pool::layout::extract_array_nf(&pt.fcu.pool, &args)
                else {
                    return false;
                };
                if count != 0 {
                    pending.push(elem);
                }
            }
            TermData::Nominal { decl, args } => {
                if decl == target {
                    return false;
                }
                let Some(fields) = nominal_owned_fields(pt, decl, &args) else {
                    return false;
                };
                pending.extend(fields);
            }
            _ => return false,
        }
    }
    true
}

/// Enumerate potential user destructor dependencies, not runtime cleanup
/// instructions. The runtime still selects the active payload and drops
/// initialized fields in reverse order, after the enclosing destructor.
pub(crate) fn cleanup_summary_types(pt: &PerThread<'_>, root: TermId) -> Option<Vec<TermId>> {
    let mut types = vec![root];
    if pt.fcu.protocols.drop_trait.is_none() {
        return Some(types);
    }
    let mut pending = vec![(root, 0usize)];
    let mut seen = FxHashSet::default();
    while let Some((ty, depth)) = pending.pop() {
        if !seen.insert(ty) {
            continue;
        }
        if ty != root && nominal_drop_method(pt.fcu, ty, &[], &[]).is_some() {
            types.push(ty);
        }
        // Malformed recursive instantiations can grow without repeating a term.
        // Fail verification rather than certifying a truncated effect set.
        if depth > 128 {
            return None;
        }
        let mut add = |child| pending.push((child, depth + 1));
        match pt.fcu.pool.view(ty) {
            TermData::NormalForm { head, args, .. } => {
                owned_nf_elements(pt.fcu, head, &args, None)
                    .0
                    .into_iter()
                    .for_each(add);
            }
            TermData::Nominal { decl, args } => {
                if let Some(fields) = nominal_owned_fields(pt, decl, &args) {
                    fields.into_iter().for_each(add);
                }
            }
            TermData::Tuple(items)
            | TermData::ClosureContextValue(items)
            | TermData::Closure {
                environment: items, ..
            } => items.into_iter().for_each(add),
            TermData::Record(fields) => fields.into_iter().for_each(|(_, ty)| add(ty)),
            TermData::Optional(inner)
            | TermData::RefinedCallback { base: inner, .. }
            | TermData::ContextualClosure { context: inner, .. } => add(inner),
            TermData::ErrorResult { result, errors } => {
                add(result);
                errors.into_iter().for_each(add);
            }
            TermData::DeferredErrorResult { result, errors } => {
                add(result);
                add(errors);
            }
            TermData::ValTuple(items)
            | TermData::ValListConcat { parts: items, .. }
            | TermData::ValNominal {
                variant: None,
                fields: items,
                ..
            } => items.into_iter().for_each(add),
            _ => {}
        }
    }
    Some(types)
}

fn default_needs_drop_tid_rec(pt: &mut PerThread<'_>, ty: TermId, depth: u32) -> bool {
    if depth > 32 {
        return true;
    }
    if default_is_copy_tid_rec(pt, ty, depth) {
        return false;
    }
    let fcu = pt.fcu;
    match fcu.pool.view(ty) {
        TermData::Primitive(semantic_pool::Primitive::Continuation) => true,
        TermData::Primitive(_) | TermData::Pointer(_) => false,
        TermData::Optional(inner) => default_needs_drop_tid_rec(pt, inner, depth + 1),
        TermData::Tuple(elems) => {
            let es: SmallVec<[TermId; 8]> = elems.iter().copied().collect();
            es.into_iter()
                .any(|e| default_needs_drop_tid_rec(pt, e, depth + 1))
        }
        TermData::Record(fields) => {
            let fts: SmallVec<[TermId; 8]> = fields.iter().map(|&(_, ft)| ft).collect();
            fts.into_iter()
                .any(|ft| default_needs_drop_tid_rec(pt, ft, depth + 1))
        }
        TermData::ErrorResult { errors, result } => {
            let errs: SmallVec<[TermId; 4]> = errors.iter().copied().collect();
            default_needs_drop_tid_rec(pt, result, depth + 1)
                || errs
                    .into_iter()
                    .any(|e| default_needs_drop_tid_rec(pt, e, depth + 1))
        }
        TermData::DeferredErrorResult { errors, result } => {
            default_needs_drop_tid_rec(pt, result, depth + 1)
                || error_row_term_needs_drop_tid(pt, errors, depth + 1)
        }
        TermData::Nominal { decl, args } => {
            if let Some(drop_trait) = fcu.protocols.drop_trait {
                if fcu
                    .find_matching_trait_impl(drop_trait, ty, &[], &[])
                    .is_some()
                {
                    return true;
                }
            }
            nominal_owned_fields(pt, decl, &args).is_none_or(|fields| {
                fields
                    .into_iter()
                    .any(|ft| default_needs_drop_tid_rec(pt, ft, depth + 1))
            })
        }
        TermData::RefinedCallback { base, .. } => default_needs_drop_tid_rec(pt, base, depth + 1),
        TermData::Closure { environment, .. } => {
            let env_es: SmallVec<[TermId; 8]> = environment.iter().copied().collect();
            env_es
                .into_iter()
                .any(|e| default_needs_drop_tid_rec(pt, e, depth + 1))
        }
        TermData::ContextualClosure { signature, context } => {
            if matches!(fcu.pool.view(signature), TermData::TraitObject { .. }) {
                return true;
            }
            if matches!(fcu.pool.view(signature), TermData::PureFunction(_)) {
                return false;
            }
            match fcu.pool.view(context) {
                TermData::Primitive(Primitive::Unit) => false,
                TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => {
                    let es: SmallVec<[TermId; 8]> = elems.iter().copied().collect();
                    es.into_iter()
                        .any(|e| default_needs_drop_tid_rec(pt, e, depth + 1))
                }
                _ => true,
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let (elements, _) = owned_nf_elements(fcu, head, &args, None);
            elements
                .into_iter()
                .any(|elem| default_needs_drop_tid_rec(pt, elem, depth + 1))
        }
        _ => true,
    }
}

/// Returns `true` if `ty` is a runtime pointer type (`*T`).
#[inline]
pub fn type_is_pointer(fcu: &Fcu, ty: TermId) -> bool {
    matches!(fcu.pool.view(ty), TermData::Pointer(_))
}

/// Returns `true` if `ty` is a tagged/niche sum type (`enum`, `?T`, or `!E T`)
/// whose payload views require `LayoutStable` tracking (Issue 0251).
#[inline]
pub fn type_is_enum(fcu: &Fcu, ty: TermId) -> bool {
    match fcu.pool.view(ty) {
        TermData::Nominal { decl, .. } => {
            if let Some(nh) = fcu.decls.nominals.get(decl.0) {
                matches!(nh.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
            } else if let Some(meta) = fcu.decls.meta(decl) {
                matches!(meta.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
            } else {
                false
            }
        }
        TermData::Optional(_) | TermData::DeferredErrorResult { .. } => true,
        TermData::ErrorResult { errors, .. } => !errors.is_empty(),
        _ => false,
    }
}

/// Returns `true` if `ty` is or structurally mentions `builtin.str`.
pub fn type_contains_str(fcu: &Fcu, ty: TermId) -> bool {
    type_contains_str_rec(fcu, ty, 0)
}

fn type_contains_str_rec(fcu: &Fcu, ty: TermId, depth: u32) -> bool {
    if depth > 16 {
        return false;
    }
    if ty == TermId::STR {
        return true;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Str) => true,
        TermData::Optional(inner) | TermData::Pointer(inner) | TermData::Lift(inner) => {
            type_contains_str_rec(fcu, inner, depth + 1)
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_contains_str_rec(fcu, e, depth + 1)),
        TermData::Record(fields) => fields
            .iter()
            .any(|&(_, fty)| type_contains_str_rec(fcu, fty, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            type_contains_str_rec(fcu, result, depth + 1)
                || errors
                    .iter()
                    .any(|&e| type_contains_str_rec(fcu, e, depth + 1))
        }
        TermData::Computation { result, .. } => type_contains_str_rec(fcu, result, depth + 1),
        _ => false,
    }
}

/// Inspect a function type `TermId`, returning `(param_tys, error_row, effect_row, is_pure, is_unsafe)`.
///
/// Enforces `AGENTS.md` §5: error row (`ErrorResult`) and algebraic effect row (`Computation`)
/// are extracted and kept strictly separate!
pub fn is_comptime_fn_signature(fcu: &Fcu, mut sig: TermId) -> bool {
    loop {
        match fcu.pool.view(sig) {
            TermData::ComptimeFunction(_) | TermData::NormalFormFunction { .. } => return true,
            TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::AbiFunction { inner, .. } => sig = inner,
            _ => return false,
        }
    }
}

pub fn inspect_fn_signature(
    fcu: &Fcu,
    mut sig: TermId,
) -> (Vec<TermId>, TermId, TermId, bool, bool) {
    let mut is_pure = false;
    let mut is_unsafe = false;
    loop {
        match fcu.pool.view(sig) {
            TermData::PureFunction(inner) => {
                is_pure = true;
                sig = inner;
            }
            TermData::UnsafeFunction(inner) => {
                is_unsafe = true;
                sig = inner;
            }
            TermData::ComptimeFunction(inner) => {
                sig = inner;
            }
            TermData::NormalFormFunction { inner, .. }
            | TermData::AbiFunction { inner, .. }
            | TermData::RefinedCallback { base: inner, .. } => {
                sig = inner;
            }
            _ => break,
        }
    }

    match fcu.pool.view(sig) {
        TermData::Function { params, result } => {
            let param_tys = params.iter().map(|p| p.ty).collect();
            let (error_row, effect_row) = extract_result_rows(fcu, result);
            (param_tys, error_row, effect_row, is_pure, is_unsafe)
        }
        _ => (
            Vec::new(),
            TermId::EMPTY_ROW,
            TermId::EMPTY_ROW,
            is_pure,
            is_unsafe,
        ),
    }
}

/// Extract `(error_row, effect_row)` from a return type `TermId`, strictly separating error rows
/// from algebraic effect rows (`AGENTS.md` §5).
pub fn extract_result_rows(fcu: &Fcu, mut ty: TermId) -> (TermId, TermId) {
    let mut error_row = TermId::EMPTY_ROW;
    let mut effect_row = TermId::EMPTY_ROW;
    loop {
        match fcu.pool.view(ty) {
            TermData::Computation { effects, result } => {
                if !effects.is_empty() && effect_row == TermId::EMPTY_ROW {
                    effect_row = ty;
                }
                ty = result;
            }
            TermData::ErrorResult { errors, result } => {
                if !errors.is_empty() && error_row == TermId::EMPTY_ROW {
                    error_row = ty;
                }
                ty = result;
            }
            TermData::DeferredErrorResult { errors, result } => {
                if error_row == TermId::EMPTY_ROW {
                    error_row = errors;
                }
                ty = result;
            }
            _ => break,
        }
    }
    (error_row, effect_row)
}

/// Standalone verification can answer structural layouts without a source
/// executor. A nested nominal with no concrete definition remains unknown.
struct PublishedLayoutWorld<'a>(&'a Fcu);

impl semantic_pool::LayoutWorld for PublishedLayoutWorld<'_> {
    fn pool(&self) -> &semantic_pool::SemanticPool {
        &self.0.pool
    }

    fn target(&self) -> Option<semantic_pool::TargetData> {
        semantic_pool::TargetData::new(self.0.target_pointer_bits).ok()
    }

    fn normal_form_role(&mut self, head: DeclId) -> Option<semantic_pool::NormalFormRole> {
        use semantic_pool::NormalFormRole;
        let protocols = &self.0.protocols;
        if protocols.list_nf_decl == Some(head) {
            Some(NormalFormRole::List)
        } else if protocols.tuple_nf_decl == Some(head) {
            Some(NormalFormRole::Tuple)
        } else if protocols.array_nf_decl == Some(head) {
            Some(NormalFormRole::Array)
        } else {
            None
        }
    }

    fn nominal_kind(&mut self, _decl: DeclId) -> Option<semantic_pool::NominalKind> {
        None
    }

    fn nominal_layout(
        &mut self,
        _ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<semantic_pool::NominalLayoutIds>, semantic_pool::LayoutError> {
        Ok(None)
    }
}

fn published_type_layout(fcu: &Fcu, ty: TermId) -> Option<semantic_pool::TypeLayout> {
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Unit) => {
            Some(semantic_pool::TypeLayout { size: 0, align: 1 })
        }
        TermData::Nominal { decl, args } if args.is_empty() => {
            let layout = fcu.decls.layouts.get(decl.0)?;
            (layout.is_formed_nullary && layout.align_bytes.is_power_of_two()).then_some(
                semantic_pool::TypeLayout {
                    size: layout.size_bytes,
                    align: layout.align_bytes,
                },
            )
        }
        _ => semantic_pool::compute_layout(&mut PublishedLayoutWorld(fcu), ty, &mut 4096).ok(),
    }
}

/// Estimate a known layout, including aggregate padding. Never narrow a size
/// that cannot be represented in a verification summary.
pub fn estimate_type_size_bytes(fcu: &Fcu, ty: TermId) -> Option<u32> {
    u32::try_from(published_type_layout(fcu, ty)?.size).ok()
}

/// Stack slots start on at least an eight-byte boundary. A stronger alignment
/// than the stack ABI guarantees requires a dynamic realignment plan.
pub(crate) fn stack_slot_bytes(
    pt: &mut PerThread<'_>,
    provider: &dyn VerifyBodyProvider,
    types: impl IntoIterator<Item = TermId>,
) -> Option<u32> {
    let mut bytes = 0u32;
    for ty in types {
        let ty = match pt.fcu.pool.view(ty) {
            TermData::Computation { result, .. } => result,
            _ => ty,
        };
        if matches!(
            pt.fcu.pool.view(ty),
            TermData::Primitive(Primitive::Unit | Primitive::Void | Primitive::Never)
        ) {
            continue;
        }
        let layout = provider.stack_layout(pt, ty)?;
        let align = u32::try_from(layout.align).ok()?;
        if !align.is_power_of_two() || align > fcu::ContinuationStackLayout::ALIGNMENT {
            return None;
        }
        bytes = bytes
            .checked_next_multiple_of(align.max(8))?
            .checked_add(u32::try_from(layout.size).ok()?)?
            .checked_next_multiple_of(8)?;
    }
    Some(bytes)
}

/// Extract the direct callee `DeclId` from a call target expression, if statically known.
#[inline]
pub fn extract_direct_callee_decl(body: BodyIrRef<'_>, callee: ExprId) -> Option<DeclId> {
    if callee.is_none() || callee.index() >= body.node_count() {
        return None;
    }
    match body.expr_view(callee) {
        ExprView::Function(decl) => Some(decl),
        ExprView::FunctionInstance { declaration, .. } => Some(declaration),
        ExprView::ComptimeFnInstance { declaration, .. } => Some(declaration),
        ExprView::PlannedFnInstance { declaration, .. } => Some(declaration),
        ExprView::TraitMethod { member, .. } => Some(member),
        _ => None,
    }
}

/// Select the explicit destructor used by nominal drop glue. The same
/// selection must drive dependency discovery, cleanup and partial moves.
pub(crate) fn nominal_drop_method(
    fcu: &Fcu,
    ty: TermId,
    copy_rigids: &[TermId],
    linear_rigids: &[TermId],
) -> Option<DeclId> {
    if !matches!(fcu.pool.view(ty), TermData::Nominal { .. }) {
        return None;
    }
    let imp =
        fcu.find_matching_trait_impl(fcu.protocols.drop_trait?, ty, copy_rigids, linear_rigids)?;
    let methods = fcu.decls.impls.get(imp.0)?.methods;
    fcu.pool
        .extra_slice(methods)
        .iter()
        .copied()
        .map(DeclId)
        .find(|&method| {
            fcu.decls
                .meta(method)
                .is_some_and(|meta| fcu.pool.sym_str(meta.name) == "drop")
        })
}

/// Resolve the actual runtime-environment term supplied by `ty` for the `env_slot`-th
/// logical `quote` runtime parameter of `impl Drop for ty`.
pub(crate) fn drop_env_param_term(fcu: &Fcu, ty: TermId, env_slot: u32) -> Option<TermId> {
    if !matches!(fcu.pool.view(ty), TermData::Nominal { .. }) {
        return None;
    }
    let (imp, subst) =
        fcu.find_matching_trait_impl_with_subst(fcu.protocols.drop_trait?, ty, &[], &[])?;
    let hdr = fcu.decls.impls.get(imp.0)?;
    let (param_idx, _) = fcu_tyres::decode_param_decls(&fcu.pool, hdr.type_params)
        .iter()
        .enumerate()
        .filter(|(_, p)| p.sort == fcu::Sort::Runtime)
        .nth(env_slot as usize)?;
    subst.get(param_idx).copied().flatten()
}

/// Lightweight O(|nodes|) scan of all direct `DeclId` callees and function-value references
/// in `body`. Used by Tarjan SCC discovery (`scc.rs`) over same-module private functions.
pub fn collect_direct_callees(body: BodyIrRef<'_>) -> Vec<DeclId> {
    let mut callees = Vec::new();
    // Most nodes are unrelated to dispatch. Inspect the dense opcode
    // column before touching operand payloads or decoding an ExprView.
    use body_ir::RawOp;
    for (i, &op) in body.ops.iter().enumerate() {
        if matches!(
            op,
            RawOp::FUNCTION
                | RawOp::FUNCTION_INSTANCE
                | RawOp::COMPTIME_FN_INSTANCE
                | RawOp::PLANNED_FN_INSTANCE
                | RawOp::TRAIT_METHOD
        ) && let Some(decl) = extract_direct_callee_decl(body, ExprId::new(i as u32))
        {
            callees.push(decl);
        }
    }
    callees.sort_unstable();
    callees.dedup();
    callees
}

/// Resolve the effective `(ContractBoundary, SafetyLevel, is_spec)` for a body + optional `DeclMeta`.
pub fn resolve_body_contract_header(
    body: BodyIrRef<'_>,
    meta: Option<DeclMeta>,
    contract: Option<ContractData>,
) -> (ContractBoundary, SafetyLevel, bool) {
    let body_boundary = body
        .header
        .boundary()
        .map(convert_boundary)
        .unwrap_or(ContractBoundary::Private);
    let boundary = contract
        .map(|c| c.boundary)
        .or_else(|| meta.map(|m| m.boundary))
        .unwrap_or(body_boundary);

    let (body_safety, body_spec) = body
        .header
        .safety()
        .map(convert_safety)
        .unwrap_or((SafetyLevel::Safe, false));
    let safety = contract.map(|c| c.safety_level).unwrap_or(body_safety);
    let is_spec = body_spec || meta.is_some_and(|m| m.flags.contains(DeclFlags::IS_SPEC));
    (boundary, safety, is_spec)
}

impl std::fmt::Display for VerifyOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(verify-options :check-mode {} :max-scc {} :max-loop {})",
            self.check_mode, self.max_scc_rounds, self.max_loop_rounds
        )
    }
}

impl std::fmt::Display for CalleeContractView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(callee-contract :safety {:?} :purity {:?} :mem {:?} :flags 0x{:x})",
            self.safety_level, self.purity_tier, self.memory_effect, self.flags.0
        )
    }
}

impl std::fmt::Display for FcuVerifyProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "(fcu-verify-provider {})", self.options)
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use fcu::{Sort, ThreadId};
    use semantic_pool::TermKey;

    #[test]
    fn needs_drop_follows_storage_bindings_within_one_compilation() {
        let mut fcu = Fcu::new(1);
        let array = DeclId(1);
        let tuple = DeclId(2);
        let list = DeclId(3);
        let nf = |head, args: &[TermId]| {
            fcu.pool.intern_term(
                ThreadId::MAIN,
                &TermKey::NormalForm {
                    head,
                    sort: Sort::Type,
                    args,
                },
            )
        };
        let owned = nf(array, &[TermId::CONTINUATION, TermId::VAL_INT_1]);
        let empty = nf(array, &[TermId::CONTINUATION, TermId::VAL_INT_0]);
        let tuple_ty = nf(tuple, &[TermId::CONTINUATION]);
        let list_ty = nf(list, &[TermId::TYPE]);
        let elements = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::ValNominal {
                ty: list_ty,
                variant: None,
                fields: &[empty],
            },
        );
        let tuple_of_empty = nf(tuple, &[elements]);
        let check =
            |fc: &Fcu, ty| default_needs_drop_type_with_tid(&mut fc.per_thread(ThreadId::MAIN), ty);

        assert!(!check(&fcu, owned));
        let stale = fcu.type_props_epoch();
        fcu.protocols.array_nf_decl = Some(array);
        fcu.cache_type_prop(
            stale,
            owned,
            TYPE_PROP_NEEDS_DROP_KNOWN,
            TYPE_PROP_NEEDS_DROP_VAL,
            false,
        );
        assert!(check(&fcu, owned));
        assert!(!check(&fcu, empty));

        assert!(!check(&fcu, tuple_ty));
        fcu.protocols.tuple_nf_decl = Some(tuple);
        assert!(check(&fcu, tuple_ty));
        assert!(check(&fcu, tuple_of_empty));
        fcu.protocols.list_nf_decl = Some(list);
        assert!(!check(&fcu, tuple_of_empty));

        fcu.protocols.array_nf_decl = None;
        assert!(!check(&fcu, owned));
        fcu.protocols.tuple_nf_decl = None;
        assert!(!check(&fcu, tuple_ty));
    }
}
