//! Attribute expressions belong to one FCU unit per declaration. Readers
//! share the committed result, including failures and evaluation dependencies.
//! Member expressions belong to the enclosing nominal-header unit.

use crate::executor::FcuElabExecutor;
use crate::hir_repr::{OwnedAttr, OwnedExprId, OwnedExprKind, OwnedFileHir, OwnedItemKind};
use crate::sigs::{TypeEvalScope, sig_error};
use fcu::{
    AnalUnit, DeclAttrBits, DeclId, DeclKind, Dependee, ElabError, ElabResult, PerThread,
    SourceSpan, SymId, TermId,
};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{TermData, TermKey};

type Entry = (SymId, TermId, TermId);

/// Only lexical modules contribute defaults. A child may tighten the nearest
/// frame bound. Module queries recursively check the rest of the chain.
fn module_policy(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    target: &OwnedItemKind,
) -> ElabResult<Option<(DeclId, TermId)>> {
    if !matches!(
        target,
        OwnedItemKind::Mod { .. } | OwnedItemKind::Fn(..) | OwnedItemKind::FnDeclaration(_)
    ) {
        return Ok(None);
    }
    let Some(meta) = pt.fcu.decls.meta(decl) else {
        return Ok(None);
    };
    let mut module = if meta.kind == DeclKind::Module {
        pt.fcu.modules.parent(meta.module)
    } else {
        Some(meta.module)
    };
    while let Some(owner) = module {
        let candidate = pt.fcu.decls.module_attributes.read().get(&owner).copied();
        if let Some(parent) = candidate {
            pt.record_dep(Dependee::DeclAttributes(parent));
            pt.drive_unit(AnalUnit::decl_attributes(parent), exec)?;
            if let Some(&(object, _, _)) = pt.fcu.decls.attributes.get(parent.0)
                && let Some(values) = pt.fcu.pool.view_typed_record(object)
                && values
                    .iter()
                    .any(|entry| pt.fcu.pool.sym_str(entry.0) == "__flurry_codegen_max_frame")
            {
                return Ok(Some((parent, object)));
            }
        }
        module = pt.fcu.modules.parent(owner);
    }
    Ok(None)
}

/// HIR records configuration in source order, then prefixes nearest first.
/// Retain the last named occurrence in its original position (Object.merged).
fn reflected_entries(entries: &[Entry]) -> Vec<Entry> {
    let mut seen = FxHashSet::default();
    let mut winners: Vec<_> = entries
        .iter()
        .rev()
        .copied()
        .filter(|(key, _, _)| *key == SymId::EMPTY || seen.insert(*key))
        .collect();
    winners.reverse();
    winners
}

pub(crate) fn ensure(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
) -> ElabResult<Option<(TermId, TermId, DeclAttrBits)>> {
    pt.record_dep(Dependee::SrcHeaderHash(decl));
    let local = file
        .decl_to_item
        .get(&decl)
        .is_some_and(|idx| file.item_attrs.contains_key(idx));
    if !local && pt.fcu.decls.module_attributes.read().is_empty() {
        return Ok(None);
    }
    pt.record_dep(Dependee::DeclAttributes(decl));
    let unit = AnalUnit::decl_attributes(decl);
    pt.drive_unit(unit, exec)?;
    Ok(pt.fcu.decls.attributes.get(decl.0).copied())
}

pub(crate) fn evaluate_decl(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    let unit = pt.active_unit;
    pt.record_dep(Dependee::SrcHeaderHash(decl));
    let (file, item) = exec
        .load_decl_hir(pt.fcu, decl)
        .ok_or(ElabError::MissingData(unit))?;
    let attrs = file
        .decl_to_item
        .get(&decl)
        .and_then(|idx| file.item_attrs.get(idx))
        .map_or(&[][..], Vec::as_slice);
    let (entries, spans) = evaluate_entries(exec, pt, &file, decl, attrs, None)?;
    crate::sigs::validate_evaluated_attributes(pt, &file, decl, &item, &entries, &spans)?;
    let inherited = module_policy(exec, pt, decl, &item.kind)?;
    let pool = &pt.fcu.pool;
    let local = pool.intern_term(
        pt.tid,
        &TermKey::ValTypedRecord(&reflected_entries(&entries)),
    );
    let ordered = pool.intern_term(pt.tid, &TermKey::ValTypedRecord(&entries));
    let mut features = Vec::new();
    for &(key, _, value) in &entries {
        if pool.sym_str(key) == "__flurry_target_feature" {
            crate::sigs::extract_target_feature_strings(pool, value, &mut features);
        }
    }
    if !features.is_empty() {
        let mut enabled = FxHashSet::default();
        let mut disabled = FxHashSet::default();
        let mut seen = FxHashSet::default();
        for raw in &features {
            if let Ok((name, enable)) = crate::sigs::normalize_target_feature_name(raw) {
                if enable {
                    crate::sigs::expand_target_feature_implications(
                        &pt.fcu.target_arch,
                        name,
                        &mut enabled,
                    );
                } else {
                    disabled.insert(name.to_owned());
                }
            }
        }
        if let Some(name) = enabled.intersection(&disabled).min() {
            return Err(sig_error(
                pt.fcu,
                unit,
                file.file_id,
                item.span,
                format!("conflicting target feature requirements for `{name}`"),
            ));
        }
        features.retain(|feature| seen.insert(feature.trim_start_matches('+').to_owned()));
        pt.fcu.decls.set_target_features(decl, features.join(","));
    }
    if let Some((parent, parent_object)) = inherited {
        let parent_entries = pool
            .view_typed_record(parent_object)
            .ok_or(ElabError::MissingData(unit))?;
        let find = |source: &[Entry], key: &str| {
            source
                .iter()
                .find(|e| pool.sym_str(e.0) == key)
                .map(|e| e.2)
        };
        if let Some(limit) = find(&parent_entries, "__flurry_codegen_max_frame")
            && let TermData::ValInt(prev) = pool.view(limit)
            && let Some(index) = entries
                .iter()
                .position(|e| pool.sym_str(e.0) == "__flurry_codegen_max_frame")
            && let TermData::ValInt(next) = pool.view(entries[index].2)
            && let (Some(cap), Some(request)) = (prev.to_u64(), next.to_u64())
            && request > cap
        {
            let parent_meta = pt
                .fcu
                .decls
                .meta(parent)
                .ok_or(ElabError::MissingData(unit))?;
            let notes = pt
                .fcu
                .decls
                .cold_diag
                .get(parent.0)
                .map(|d| fcu::DiagNote {
                    span: d.span,
                    file: parent_meta.file,
                    message: format!("inherited frame limit of {cap} bytes"),
                })
                .into_iter()
                .collect();
            return Err(ElabError::Failed(pt.fcu.diags.emit_with_notes(
                unit,
                file.file_id,
                spans[index],
                fcu::Severity::Error,
                Some(2001),
                format!(
                    "max_frame({request}) on `{}` exceeds inherited limit {cap}",
                    item.name
                ),
                notes,
            )));
        }
    }
    let bits = crate::sigs::attribute_bits(pt, decl, local);
    if crate::nominals::attr_object_has_true_bool(pool, local, "__flurry_intrinsic_enum") {
        pt.fcu.decls.set_intrinsic_enum(decl);
    }
    pt.fcu
        .decls
        .attributes
        .publish(decl.0, (local, ordered, bits));
    exec.comptime_services
        .register_decl_attr_object(decl, local);
    pt.fcu.deps.set_fingerprint(
        Dependee::DeclAttributes(decl),
        u128::from(pool.stable_hash(local)) << 64 | u128::from(pool.stable_hash(ordered)),
    );
    Ok(decl.0)
}

pub(crate) fn member(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
    attrs: &[OwnedAttr],
    scope: &TypeEvalScope,
) -> ElabResult<TermId> {
    let (entries, spans) = evaluate_entries(exec, pt, file, decl, attrs, Some(scope))?;
    for (&(key, _, _), &span) in entries.iter().zip(&spans) {
        let name = pt.fcu.pool.sym_str(key);
        if name.starts_with("__flurry_")
            && !matches!(
                name,
                "__flurry_metadata"
                    | "__flurry_volatile"
                    | "__flurry_align"
                    | "__flurry_deprecated"
                    | "__flurry_deprecated_reason"
                    | "__flurry_deprecated_since"
                    | "__flurry_experimental"
                    | "__flurry_stable"
                    | "__flurry_stable_since"
            )
        {
            return Err(sig_error(
                pt.fcu,
                pt.active_unit,
                file.file_id,
                span,
                format!(
                    "official attribute `{name}` is not valid on a struct field or enum variant"
                ),
            ));
        }
    }
    Ok(pt.fcu.pool.intern_term(
        pt.tid,
        &TermKey::ValTypedRecord(&reflected_entries(&entries)),
    ))
}

/// Consume a prefix chain as one attachment. Neither the name nor the shape
/// of a constructor determines whether the target carries a foreign ABI.
pub(crate) fn attributed_target(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    expr: OwnedExprId,
    scope: &TypeEvalScope,
) -> ElabResult<(OwnedExprId, Option<semantic_pool::AbiKind>)> {
    let owner = file
        .owner_to_decl
        .get(&file.expr(expr).owner_raw)
        .copied()
        .unwrap_or(DeclId(pt.active_unit.id));
    let mut target = expr;
    let mut attrs = Vec::new();
    while let OwnedExprKind::Attributed(prefix, inner) = &file.expr(target).kind {
        attrs.push(OwnedAttr {
            expression: String::new(),
            value: *prefix,
            config_key: None,
            span: file.expr(*prefix).span,
        });
        target = *inner;
    }
    attrs.reverse();
    let (entries, spans) = evaluate_entries(exec, pt, file, owner, &attrs, Some(scope))?;
    let mut abi = None;
    for ((key, _, value), span) in entries.into_iter().zip(spans) {
        let name = pt.fcu.pool.sym_str(key);
        if name == "__flurry_abi" {
            let convention = match pt.fcu.pool.view(value) {
                TermData::ValSymbol(sym) => {
                    semantic_pool::AbiKind::from_sym_str(pt.fcu.pool.sym_str(sym))
                }
                _ => None,
            }
            .ok_or_else(|| {
                sig_error(
                    pt.fcu,
                    pt.active_unit,
                    file.file_id,
                    span,
                    "unsupported calling convention on a function type",
                )
            })?;
            abi = Some(convention);
        } else if name.starts_with("__flurry_") && name != "__flurry_metadata" {
            return Err(sig_error(
                pt.fcu,
                pt.active_unit,
                file.file_id,
                span,
                format!("official attribute `{name}` is not valid on this expression or type"),
            ));
        }
    }
    Ok((target, abi))
}

fn evaluate_entries(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
    attrs: &[OwnedAttr],
    member_scope: Option<&TypeEvalScope>,
) -> ElabResult<(Vec<Entry>, Vec<SourceSpan>)> {
    let mut entries = Vec::new();
    let mut spans = Vec::new();
    let mut first = FxHashMap::default();
    let mut anchor = None;
    for attr in attrs {
        let (ty, val) = evaluate_expression(exec, pt, file, decl, attr, member_scope)?;
        let pool = &pt.fcu.pool;
        let err =
            |message: String| sig_error(pt.fcu, pt.active_unit, file.file_id, attr.span, message);
        if let Some(key) = &attr.config_key {
            comptime_vm::reflection::check_object_write(key)
                .map_err(|e| err(crate::type_display::format_vm_error(pt.fcu, &e)))?;
            entries.push((pool.intern_sym(pt.tid, key), ty, val));
            spans.push(attr.span);
            continue;
        }
        if let TermData::ValBuiltinAttr { id, .. } = pool.view(val) {
            if member_scope.is_some()
                || !pt
                    .fcu
                    .protocols
                    .builtin_implementation_packages
                    .contains(&file.pkg)
            {
                return Err(err(
                    "exclusive declaration bindings require a builtin package declaration".into(),
                ));
            }
            if id.is_intrinsic_family()
                && !pt
                    .fcu
                    .decls
                    .meta(decl)
                    .is_some_and(|m| m.kind == DeclKind::Enum)
            {
                return Err(err(
                    "builtin intrinsic family anchor is only valid on enum declarations".into(),
                ));
            }
            if anchor.replace(id).is_some()
                || pt
                    .fcu
                    .decls
                    .builtin_anchor(decl)
                    .is_some_and(|prior| prior != id)
            {
                return Err(err("conflicting builtin declaration anchors".into()));
            }
            continue;
        }
        let (Some(record), _) = comptime_vm::reflection::extract_object_entries(pool, pt.tid, val)
        else {
            return Err(err(
                "attribute expression must evaluate to an `Object`".into()
            ));
        };
        for (key, domain, value) in record {
            let name = pool.sym_str(key);
            if name.starts_with("__flurry_") {
                if !comptime_vm::reflection::OFFICIAL_ATTRIBUTE_KEYS.contains(&name) {
                    return Err(err(format!("unknown reserved attribute key `{name}`")));
                }
                if !matches!(
                    name,
                    "__flurry_metadata"
                        | "__flurry_target_feature"
                        | "__flurry_pipeline_with_rules"
                        | "__flurry_pipeline_with_pass"
                        | "__flurry_pipeline_schedule"
                ) && let Some(previous) = first.insert(key, attr.span)
                {
                    return Err(ElabError::Failed(pt.fcu.diags.emit_with_notes(
                        pt.active_unit,
                        file.file_id,
                        attr.span,
                        fcu::Severity::Error,
                        Some(2001),
                        format!("duplicate official attribute `{name}`"),
                        vec![fcu::DiagNote {
                            file: file.file_id,
                            span: previous,
                            message: "first occurrence here".into(),
                        }],
                    )));
                }
            }
            entries.push((key, domain, value));
            spans.push(attr.span);
        }
    }
    if let Some(id) = anchor {
        pt.fcu.decls.set_builtin_anchor(decl, id);
    }
    Ok((entries, spans))
}

fn evaluate_expression(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &OwnedFileHir,
    decl: DeclId,
    attr: &OwnedAttr,
    scope: Option<&TypeEvalScope>,
) -> ElabResult<(TermId, TermId)> {
    let unit = pt.active_unit;
    let mut module = pt.fcu.decls.meta(decl).map_or(file.module, |m| m.module);
    if attr.config_key.is_none()
        && file
            .item_for_decl(decl)
            .is_some_and(|item| matches!(item.kind, OwnedItemKind::Mod { .. }))
    {
        module = pt.fcu.modules.parent(module).unwrap_or(module);
    }
    let inf_bump = semantic_pool::BumpArena::new();
    let mut elab = crate::unit_elab::UnitElab::new(
        pt,
        &inf_bump,
        unit,
        decl,
        file.pkg,
        file.file_id,
        module,
        body_ir::FunctionPhase::Comptime,
        body_ir::SafetyLevel::Safe,
        body_ir::ContractBoundary::Private,
        crate::unit_elab::UnitElab::to_range(attr.span),
    );
    if let Some(scope) = scope {
        for (name, def, value, domain, _) in &scope.params {
            let key = elab.intern_sym(name);
            elab.clause_scope.push((key, *def, *value, *domain));
        }
    }
    let (root, ty) = crate::exprs::elaborate_expr(exec, &mut elab, file, attr.value, None)?;
    // Validate the resulting value in evaluate_entries after the VM has
    // resolved any deferred computation and remapped synthesized terms.
    let _ = elab.drive_comptime_continuations(exec);
    if let Some(diag) = elab.had_body_error {
        return Err(ElabError::Failed(diag));
    }
    elab.validate_and_emit_freeze_boundary()?;
    elab.flush_warnings();
    let mut staged = std::mem::replace(
        &mut elab.staged_synth,
        comptime_vm::StagedSynthDefs::new(unit, file.pkg, file.file_id, file.module),
    );
    let body = std::sync::Arc::new(elab.body.finish(root));
    let mut host = comptime_vm::FcuComptimeHost::with_services(pt, exec, &exec.comptime_services);
    let mut diags = Vec::new();
    let result = comptime_vm::ComptimeVm::new(
        &mut host,
        unit,
        comptime_vm::VmBudget::default(),
        &mut staged,
        &mut diags,
    )
    .eval_body(&body, &[]);
    if let Some(diag) =
        crate::unit_elab::flush_vm_diagnostics(pt.fcu, unit, file.file_id, attr.span, diags)
    {
        return Err(ElabError::Failed(diag));
    }
    let value = result.map_err(|err| {
        let msg = crate::type_display::format_vm_error(pt.fcu, &err);
        sig_error(
            pt.fcu,
            unit,
            file.file_id,
            attr.span,
            format!("attribute evaluation failed: {msg}"),
        )
    })?;
    let commit = staged.commit_to_fcu(pt.fcu, pt.tid);
    let remap = |term| {
        if commit.staged_to_committed.is_empty() {
            term
        } else {
            crate::executor::remap_staged_decls_in_term(
                &pt.fcu.pool,
                pt.tid,
                term,
                &commit.staged_to_committed,
            )
        }
    };
    Ok((remap(ty.core), remap(value)))
}
