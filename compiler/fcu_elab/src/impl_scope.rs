//! Local implementations are definitions with stable declaration identities.
//! Only this elaboration's lexical overlay makes them visible as candidates.

use fcu::{
    DeclFlags, DeclId, DeclKind, Dependee, ElabError, ElabResult, Fcu, ImplHeaderData, ImplPhase,
    SourceSpan, SymId, TermId,
};
use fcu_ptc::FcuPtcWorld;
use fcu_tyres::{Budget, FcuPtcAdapter, QueryPhase, decode_decl_slice, type_head_key_of_term};
use semantic_pool::InferTermId;
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::norm_cont::term_contains_symbolic_binder;
use crate::undo::UnitModalFlags;
use crate::unit_elab::UnitElab;

/// The same sentinel as ImplHeaderData::trait_decl for an inherent implementation.
pub(crate) const INHERENT: DeclId = DeclId(u32::MAX);

fn members(fcu: &Fcu, hdr: &ImplHeaderData) -> impl Iterator<Item = DeclId> {
    decode_decl_slice(&fcu.pool, hdr.methods)
        .into_iter()
        .chain(decode_decl_slice(&fcu.pool, hdr.assoc_recipes))
}

fn phase(fcu: &Fcu, member: DeclId, hdr: Option<&ImplHeaderData>) -> ImplPhase {
    if fcu
        .decls
        .meta(member)
        .is_some_and(|meta| meta.flags.contains(DeclFlags::IS_COMPTIME))
    {
        ImplPhase::Comptime
    } else {
        hdr.map_or(ImplPhase::Runtime, |h| h.phase)
    }
}

fn conflict(elab: &mut UnitElab<'_, '_, '_>, span: SourceSpan, message: String) -> ElabError {
    if elab.undo.in_speculative_probe() {
        return ElabError::TransitiveFail;
    }
    ElabError::Failed(elab.emit_error(span, Some(2601), message))
}

fn duplicate(fcu: &Fcu, name: SymId) -> String {
    format!(
        "[COHERENCE_OVERLAP] multiple equally specific inherent definitions of `{}`",
        fcu.pool.sym_str(name)
    )
}

/// Check even uncalled members, using the normalized subject rather than the
/// spelling of an alias. An impl can extend an existing subject with new names.
#[derive(Default)]
pub(crate) struct InherentSlots {
    slots: rustc_hash::FxHashMap<(TermId, SymId), Vec<(DeclId, ImplPhase)>>,
}

impl InherentSlots {
    pub(crate) fn insert(&mut self, fcu: &Fcu, hdr: &ImplHeaderData) -> Result<(), String> {
        if hdr.named_impl.is_some() || hdr.subject == TermId::ANY_TYPE {
            return Ok(());
        }
        for member in members(fcu, hdr) {
            let Some(meta) = fcu.decls.meta(member) else {
                continue;
            };
            let member_phase = phase(fcu, member, Some(hdr));
            // Built members may have been committed while reducing the
            // subject, so they need not appear among the source roots.
            let head = fcu.canonicalize_type_head(type_head_key_of_term(&fcu.pool, hdr.subject));
            for other in fcu.inherent_index.lookup(head, meta.name) {
                if other != member
                    && let Some(parent) = impl_parent(fcu, other)
                    && fcu
                        .decls
                        .meta(parent)
                        .is_some_and(|m| m.flags.contains(DeclFlags::IS_SYNTHETIC))
                    && let Some(other_hdr) = fcu.decls.impls.get(parent.0)
                    && other_hdr.subject == hdr.subject
                    && QueryPhase::phases_overlap(phase(fcu, other, Some(other_hdr)), member_phase)
                {
                    return Err(duplicate(fcu, meta.name));
                }
            }
            let seen = self.slots.entry((hdr.subject, meta.name)).or_default();
            if seen.iter().any(|&(decl, old_phase)| {
                decl != member && QueryPhase::phases_overlap(old_phase, member_phase)
            }) {
                return Err(duplicate(fcu, meta.name));
            }
            seen.push((member, member_phase));
        }
        Ok(())
    }
}

/// Use the unit's consecutive site numbers across calls. A successful batch
/// only installs its own lexical extensions, never those of a closed block.
pub(crate) fn commit_generated(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    start: comptime_vm::SynthCheckpoint,
    value: TermId,
    span: SourceSpan,
) -> ElabResult<TermId> {
    if elab.staged_synth.checkpoint() == start || elab.undo.in_speculative_probe() {
        return Ok(value);
    }
    let commit = elab.staged_synth.commit_to_fcu(elab.pt.fcu, elab.tid());
    let mark = elab.local_impl_overlay.checkpoint();
    for (key, decl) in &commit.committed {
        if key.site_seq >= start.next_seq
            && key.kind == comptime_vm::SynthDeclKind::LocalImpl
            && elab
                .pt
                .fcu
                .decls
                .meta(*decl)
                .is_some_and(|m| m.flags.contains(DeclFlags::IS_LOCAL_IMPL))
            && let Err(err) = install(exec, elab, *decl, span)
        {
            elab.local_impl_overlay.rollback(mark);
            elab.staged_synth.rollback(start);
            return Err(err);
        }
    }
    Ok(crate::executor::remap_staged_decls_in_term(
        elab.pool(),
        elab.tid(),
        value,
        &commit.staged_to_committed,
    ))
}

fn header(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
) -> ElabResult<ImplHeaderData> {
    // Synthetic definitions have a published header but no source to drive.
    if elab
        .pt
        .fcu
        .decls
        .meta(decl)
        .is_some_and(|m| m.flags.contains(DeclFlags::IS_SYNTHETIC))
        && let Some(hdr) = elab.pt.fcu.decls.impls.get(decl.0)
    {
        return Ok(*hdr);
    }
    elab.pt.ensure_impl_header(decl, exec).copied()
}

pub(crate) fn install(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    decl: DeclId,
    span: SourceSpan,
) -> ElabResult<()> {
    let hdr = header(exec, elab, decl)?;
    let trait_id = hdr.trait_decl;
    let head = elab
        .pt
        .fcu
        .canonicalize_type_head(type_head_key_of_term(elab.pool(), hdr.subject));
    let mut visible = elab.local_impl_overlay.candidates(trait_id, head);
    if hdr.named_impl.is_some() || visible.contains(&decl) {
        return Ok(());
    }
    if trait_id == INHERENT {
        for member in members(elab.pt.fcu, &hdr) {
            let Some(meta) = elab.pt.fcu.decls.meta(member) else {
                continue;
            };
            let name = meta.name;
            elab.pt.record_dep(Dependee::InherentSet { head, name });
            for other in elab.pt.fcu.inherent_index.lookup(head, name) {
                if let Some(parent) = impl_parent(elab.pt.fcu, other) {
                    visible.push(parent);
                }
            }
        }
        visible.sort_unstable_by_key(|d| d.0);
        visible.dedup();
        let mut slots = InherentSlots::default();
        for other in visible.into_iter().chain([decl]) {
            let other_hdr = header(exec, elab, other)?;
            if let Err(message) = slots.insert(elab.pt.fcu, &other_hdr) {
                return Err(conflict(elab, span, message));
            }
        }
    } else {
        visible.extend(elab.pt.ensure_impl_bucket(trait_id, head, exec)?);
        visible.extend(
            elab.pt
                .fcu
                .impl_index
                .lookup_negative_bucket(trait_id, head),
        );
        visible.extend(elab.pt.fcu.impl_index.lookup_blankets(trait_id));
        visible.extend(elab.pt.fcu.impl_index.lookup_negative_blankets(trait_id));
        visible.push(decl);
        visible.sort_unstable_by_key(|d| d.0);
        visible.dedup();
        for &other in &visible {
            header(exec, elab, other)?;
        }
        let mut world = FcuPtcWorld::new(elab.pt.fcu);
        let mut adapter = FcuPtcAdapter::new(&elab.ptc, &mut world, elab.tid());
        let report = fcu_tyres::check_bucket_coherence(
            elab.pt.fcu,
            elab.tid(),
            &visible,
            &mut adapter,
            &mut Budget::default(),
        );
        if let Some(err) = report.conflicts.first() {
            return Err(conflict(elab, span, err.to_string()));
        }
    }
    elab.push_local_impl(trait_id, head, decl);
    Ok(())
}

fn impl_parent(fcu: &Fcu, member: DeclId) -> Option<DeclId> {
    let parent = fcu.decls.meta(member)?.parent.get()?;
    fcu.decls
        .meta(parent)
        .is_some_and(|m| m.kind == DeclKind::Impl)
        .then_some(parent)
}

/// Recover the same clause bindings used to select a type-qualified
/// member. The owner pattern can reorder or nest the subject arguments.
pub(crate) fn member_bindings(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    member: DeclId,
    subject: TermId,
) -> ElabResult<SmallVec<[TermId; 8]>> {
    let mut args = SmallVec::new();
    if let Some(parent) = impl_parent(elab.pt.fcu, member) {
        let hdr = header(exec, elab, parent)?;
        if !crate::sigs::match_impl_subject_with_variadic(
            exec,
            elab.pt,
            hdr.subject,
            subject,
            &mut args,
        ) {
            args.clear();
        }
    }
    Ok(args)
}

pub(crate) fn inherent_members(
    elab: &mut UnitElab<'_, '_, '_>,
    subject: InferTermId,
    name: SymId,
) -> Vec<DeclId> {
    let mut result = fcu_tyres::resolve_inherent_members(elab.pt, &elab.inf, subject, name);
    let head = fcu_tyres::type_head_key_of_infer(&elab.inf, elab.pool(), subject);
    for decl in elab.local_impl_overlay.candidates(INHERENT, head) {
        let Some(hdr) = elab.pt.fcu.decls.impls.get(decl.0) else {
            continue;
        };
        for member in members(elab.pt.fcu, hdr) {
            if elab
                .pt
                .fcu
                .decls
                .meta(member)
                .is_some_and(|m| m.name == name)
            {
                result.push(member);
            }
        }
    }
    result
}

/// Determine applicability before choosing a winner. Equal best matches from
/// different definitions are ambiguous, independent of publication order.
pub(crate) fn select_inherent_member(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    candidates: &[DeclId],
    subject_ty: TermId,
    span: SourceSpan,
) -> ElabResult<Option<DeclId>> {
    select_inherent_member_inner(exec, elab, candidates, subject_ty, false, span)
}

/// Like [`select_inherent_member`], but restricts selection to candidates whose phase satisfies
/// the active elaboration context (so comptime contexts let comptime trait methods take priority
/// over runtime inherent methods of the same name).
pub(crate) fn select_inherent_member_matching_phase(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    candidates: &[DeclId],
    subject_ty: TermId,
    span: SourceSpan,
) -> ElabResult<Option<DeclId>> {
    select_inherent_member_inner(exec, elab, candidates, subject_ty, true, span)
}

fn select_inherent_member_inner(
    exec: &FcuElabExecutor,
    elab: &mut UnitElab<'_, '_, '_>,
    candidates: &[DeclId],
    subject_ty: TermId,
    require_phase_match: bool,
    span: SourceSpan,
) -> ElabResult<Option<DeclId>> {
    let in_comptime = elab.modal.contains(UnitModalFlags::IN_COMPTIME)
        || matches!(
            elab.body.header.phase(),
            Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
        );
    let query = if in_comptime {
        QueryPhase::Comptime
    } else {
        QueryPhase::Runtime
    };
    let mut best = None;
    let mut winners = SmallVec::<[DeclId; 2]>::new();
    for &member in candidates {
        let hdr = impl_parent(elab.pt.fcu, member)
            .map(|p| header(exec, elab, p))
            .transpose()?;
        let member_phase = phase(elab.pt.fcu, member, hdr.as_ref());
        let phase_ok = query.satisfied_by(member_phase);
        if require_phase_match && !phase_ok {
            continue;
        }
        let depth = match hdr.as_ref() {
            None => u32::MAX,
            Some(h) if h.subject == subject_ty => u32::MAX,
            Some(h)
                if crate::sigs::match_impl_subject_with_variadic(
                    exec,
                    elab.pt,
                    h.subject,
                    subject_ty,
                    &mut SmallVec::new(),
                ) =>
            {
                fcu_tyres::compute_structural_precision(
                    elab.pool(),
                    h.subject,
                    &mut Budget::default(),
                )
                .map_err(|_| {
                    conflict(
                        elab,
                        span,
                        "inherent member selection budget exhausted".into(),
                    )
                })?
                .depth
            }
            Some(_)
                if subject_ty == TermId::ANY_TYPE
                    || term_contains_symbolic_binder(elab.pool(), subject_ty, 0) =>
            {
                0
            }
            Some(_) => continue,
        };
        let rank = (phase_ok, depth);
        if best.is_none_or(|b| b < rank) {
            best = Some(rank);
            winners.clear();
        }
        if best == Some(rank) && !winners.contains(&member) {
            winners.push(member);
        }
    }
    if winners.len() > 1
        && let Some(meta) = elab.pt.fcu.decls.meta(winners[0])
    {
        return Err(conflict(elab, span, duplicate(elab.pt.fcu, meta.name)));
    }
    Ok(winners.first().copied())
}
