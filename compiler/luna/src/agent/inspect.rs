//! Deep FCU inspection, verification summaries, macro expansion, dump slicing,
//! isolated ad-hoc expression evaluation, and deterministic rename refactoring.
//!
//! Powers:
//! - `luna inspect item` / `flurry_inspect_item`
//! - `luna inspect verify` / `flurry_inspect_verify`
//! - `luna expand` / `flurry_expand`
//! - `luna dump --item ... --max-lines ...` / `flurry_dump`
//! - `luna eval` / `flurry_eval`
//! - `luna refactor rename` / `flurry_refactor_rename`

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anar::WorkspaceAnalyzer;
use anar::analysis::normalize_path;
use anar::json::JsonValue;
use anar::position::{LineIndex, LspRange, uri_to_path};
use diagnostic::DiagnosticContext;
use fcu::{
    DeclAttrBits, DeclFlags, DeclId, DeclKind, Fcu, FnVerificationSummary, PerThread, TermId,
    ThreadId, VerifyFlags,
};
use fcu_elab::type_display::{format_decl_name, format_term};
use fcu_tyres::{
    decode_clauses, decode_decl_slice, decode_impl_clauses, decode_param_decls, decode_phase_slice,
};
use fcu_verify::codec::{
    decode_callsite_behaviors, decode_cleanup_plan, decode_footprint, decode_param_contracts,
    decode_reachability, decode_text_regions,
};
use fcu_verify::provider::{extract_result_rows, inspect_fn_signature};
use parse::ast::{Ast, NodeIndex, NodeKind};
use parse::parser::Parser;
use rustc_span::source_map::{FilePathMapping, SourceMap};
use rustc_span::{BytePos, FileName, RealFileName, Span};
use semantic_pool::TermData;

use crate::agent::overlay::{FileOverlays, materialize_overlay_workspace};
use crate::agent::query::{
    cli_pos_to_lsp, decl_file_path, decl_kind_str, decl_phase_str, impl_phase_str,
    lsp_range_to_1based_json,
};
use crate::fcu_driver::{FcuBuildOptions, build_path_fcu, prepare_fcu_inspect_snapshot};

static EVAL_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

// ── 1. `inspect_item` ───────────────────────────────────────────────────────

/// Inspect full FCU-elaborated metadata for a declaration matching `qualified_path`.
pub fn inspect_item(
    input: &Path,
    qualified_path: &str,
    sysroot: &Path,
    cache_dir: &Path,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let mat = materialize_overlay_workspace(input, overlays)?;
    let snap = prepare_fcu_inspect_snapshot(&mat.effective_entry, sysroot, cache_dir, 4, false)?;
    let fcu = &snap.fcu;

    let decls = find_matching_decls(fcu, snap.primary_fcu_id, qualified_path);
    if decls.is_empty() {
        return Err(format!(
            "declaration `{qualified_path}` not found in package `{}` (or its loaded dependencies)",
            snap.primary_package
        ));
    }

    let primary = decls[0];
    let item_json = serialize_decl_full(fcu, primary, &mat);
    let alternatives: Vec<JsonValue> = decls
        .iter()
        .skip(1)
        .take(10)
        .map(|&d| JsonValue::from(format_decl_name(fcu, d)))
        .collect();

    let mut entries = match item_json {
        JsonValue::Object(v) => v,
        _ => Vec::new(),
    };
    entries.push(("query".to_owned(), JsonValue::from(qualified_path)));
    entries.push((
        "package".to_owned(),
        JsonValue::from(snap.primary_package.as_str()),
    ));
    entries.push((
        "compilation_errors".to_owned(),
        JsonValue::from(snap.error_count),
    ));
    if !alternatives.is_empty() {
        entries.push(("other_matches".to_owned(), JsonValue::Array(alternatives)));
    }
    Ok(JsonValue::Object(entries))
}

fn serialize_decl_full(
    fcu: &Fcu,
    decl: DeclId,
    mat: &crate::agent::overlay::MaterializedOverlay,
) -> JsonValue {
    let meta = fcu.decls.meta(decl).copied();
    let qname = format_decl_name(fcu, decl);
    let simple_name = meta
        .map(|m| fcu.pool.sym_str(m.name).to_owned())
        .unwrap_or_else(|| qname.clone());
    let kind_str = meta.map(|m| decl_kind_str(m.kind)).unwrap_or("unknown");
    let pkg_name = meta
        .and_then(|m| fcu.packages.package_name(m.pkg))
        .map(|s| fcu.pool.sym_str(s).to_owned())
        .unwrap_or_default();
    let flags_list = meta
        .map(|m| decl_flags_to_strings(m.flags))
        .unwrap_or_default();
    let phase = meta.map(|m| decl_phase_str(m.flags)).unwrap_or("runtime");

    let (file_str, line_num) = decl_location_mapped(fcu, decl, mat);

    let mut sig_str = String::new();
    let mut error_row: Option<String> = None;
    let mut effect_row: Option<String> = None;
    let mut safety_level: Option<String> = None;
    let mut attr_list: Vec<JsonValue> = Vec::new();
    let mut type_params: Vec<JsonValue> = Vec::new();
    let mut dep_decls: BTreeSet<DeclId> = BTreeSet::new();

    if let Some(sig_data) = fcu.decls.sigs.get(decl.0) {
        sig_str = format_term(fcu, sig_data.sig);
        safety_level = Some(sig_data.safety_level.sexpr_name().to_owned());
        attr_list = decl_attrs_to_strings(sig_data.attrs)
            .into_iter()
            .map(JsonValue::from)
            .collect();
        let (param_tys, err_r, eff_r, _, _) = inspect_fn_signature(fcu, sig_data.sig);
        if err_r != TermId::EMPTY_ROW {
            error_row = Some(format_term(fcu, err_r));
        }
        if eff_r != TermId::EMPTY_ROW {
            effect_row = Some(format_term(fcu, eff_r));
        }
        collect_term_decl_deps(fcu, sig_data.sig, &mut dep_decls);
        for pt in param_tys {
            collect_term_decl_deps(fcu, pt, &mut dep_decls);
        }
        for p in decode_param_decls(&fcu.pool, sig_data.type_params) {
            let pname = p.name.get().map(|s| fcu.pool.sym_str(s)).unwrap_or("_");
            type_params.push(JsonValue::object([
                ("name", JsonValue::from(pname)),
                ("type", JsonValue::from(format_term(fcu, p.domain))),
            ]));
            collect_term_decl_deps(fcu, p.domain, &mut dep_decls);
        }
    } else if let Some(cv) = fcu.decls.consts.get(decl.0) {
        sig_str = format!(
            "const {simple_name}: {} = {}",
            format_term(fcu, cv.ty),
            format_term(fcu, cv.val)
        );
        let (err_r, eff_r) = extract_result_rows(fcu, cv.ty);
        if err_r != TermId::EMPTY_ROW {
            error_row = Some(format_term(fcu, err_r));
        }
        if eff_r != TermId::EMPTY_ROW {
            effect_row = Some(format_term(fcu, eff_r));
        }
        collect_term_decl_deps(fcu, cv.ty, &mut dep_decls);
    } else if let Some(st) = fcu.decls.statics.get(decl.0) {
        sig_str = format!("static {simple_name}: {}", format_term(fcu, st.ty));
        collect_term_decl_deps(fcu, st.ty, &mut dep_decls);
    } else if let Some(al) = fcu.decls.aliases.get(decl.0) {
        sig_str = format!(
            "typealias {simple_name} = {}",
            format_term(fcu, al.target_ty)
        );
        collect_term_decl_deps(fcu, al.target_ty, &mut dep_decls);
    }

    // Nominal header + layout info.
    let layout_json = fcu.decls.layouts.get(decl.0).map(|lay| {
        let offsets: Vec<JsonValue> = fcu
            .pool
            .extra_slice(lay.field_offsets)
            .iter()
            .map(|&off| JsonValue::from(off))
            .collect();
        JsonValue::object([
            ("size_bytes", JsonValue::from(lay.size_bytes as i64)),
            ("align_bytes", JsonValue::from(lay.align_bytes as i64)),
            ("field_offsets", JsonValue::Array(offsets)),
            ("bit_packed_valid", JsonValue::from(lay.bit_packed_valid)),
            ("is_formed_nullary", JsonValue::from(lay.is_formed_nullary)),
        ])
    });

    let nominal_json = fcu.decls.nominals.get(decl.0).map(|nom| {
        JsonValue::object([
            ("is_sized", JsonValue::from(nom.is_sized)),
            ("is_comptime_only", JsonValue::from(nom.is_comptime_only)),
            ("packed_mode", JsonValue::from(nom.packed_mode as u32)),
            ("align_override", JsonValue::from(nom.align_override)),
        ])
    });

    // Trait header details.
    let trait_json = fcu.decls.traits.get(decl.0).map(|tr| {
        let members = decode_decl_slice(&fcu.pool, tr.members);
        let phases = decode_phase_slice(&fcu.pool, tr.member_phases);
        let member_list: Vec<JsonValue> = members
            .iter()
            .enumerate()
            .filter_map(|(i, &m)| {
                let mm = fcu.decls.meta(m)?;
                dep_decls.insert(m);
                let ph = phases
                    .get(i)
                    .copied()
                    .map(impl_phase_str)
                    .unwrap_or_else(|| decl_phase_str(mm.flags));
                Some(JsonValue::object([
                    ("name", JsonValue::from(fcu.pool.sym_str(mm.name))),
                    ("kind", JsonValue::from(decl_kind_str(mm.kind))),
                    ("phase", JsonValue::from(ph)),
                ]))
            })
            .collect();
        let supers: Vec<JsonValue> = decode_clauses(&fcu.pool, tr.super_capabilities)
            .iter()
            .map(|c| JsonValue::from(format!("{c:?}")))
            .collect();
        JsonValue::object([
            ("members", JsonValue::Array(member_list)),
            ("super_capabilities", JsonValue::Array(supers)),
        ])
    });

    // Impl header details.
    let impl_json = fcu.decls.impls.get(decl.0).map(|imp| {
        let methods = decode_decl_slice(&fcu.pool, imp.methods);
        for &m in &methods {
            dep_decls.insert(m);
        }
        if imp.trait_decl.0 != DeclId::NONE_RAW {
            dep_decls.insert(imp.trait_decl);
        }
        collect_term_decl_deps(fcu, imp.subject, &mut dep_decls);
        let decoded_clauses = decode_impl_clauses(&fcu.pool, imp.clauses);
        let method_names: Vec<JsonValue> = methods
            .iter()
            .filter_map(|&m| {
                fcu.decls
                    .meta(m)
                    .map(|mm| JsonValue::from(fcu.pool.sym_str(mm.name)))
            })
            .collect();
        JsonValue::object([
            (
                "trait",
                JsonValue::from(if imp.trait_decl.0 == DeclId::NONE_RAW {
                    String::new()
                } else {
                    format_decl_name(fcu, imp.trait_decl)
                }),
            ),
            ("subject", JsonValue::from(format_term(fcu, imp.subject))),
            ("phase", JsonValue::from(impl_phase_str(imp.phase))),
            ("methods", JsonValue::Array(method_names)),
            (
                "constraint_count",
                JsonValue::from(decoded_clauses.requirements.len()),
            ),
        ])
    });

    // Verification summary (if published for this decl).
    let verify_summary_json = fcu
        .decls
        .verify_summaries
        .get(decl.0)
        .and_then(|&sid| fcu.summaries.get(sid))
        .map(|s| serialize_verification_summary(fcu, s));

    // Scoped diagnostics.
    let diags = scoped_decl_diagnostics(fcu, decl, mat);

    // Dependencies (excluding self).
    dep_decls.remove(&decl);
    let dependencies: Vec<JsonValue> = dep_decls
        .into_iter()
        .map(|d| JsonValue::from(format_decl_name(fcu, d)))
        .collect();

    let mut fields = vec![
        ("qualified_name", JsonValue::from(qname)),
        ("name", JsonValue::from(simple_name)),
        ("decl_id", JsonValue::from(decl.0)),
        ("kind", JsonValue::from(kind_str)),
        ("package_name", JsonValue::from(pkg_name)),
        ("phase", JsonValue::from(phase)),
        ("file", JsonValue::from(file_str)),
        ("line", JsonValue::from(line_num)),
        ("signature", JsonValue::from(sig_str)),
        (
            "flags",
            JsonValue::Array(flags_list.into_iter().map(JsonValue::from).collect()),
        ),
        ("attributes", JsonValue::Array(attr_list)),
        ("type_params", JsonValue::Array(type_params)),
        ("dependencies", JsonValue::Array(dependencies)),
        ("diagnostics", JsonValue::Array(diags)),
    ];
    if let Some(er) = error_row {
        fields.push(("error_row", JsonValue::from(er)));
    }
    if let Some(ef) = effect_row {
        fields.push(("effect_row", JsonValue::from(ef)));
    }
    if let Some(sl) = safety_level {
        fields.push(("safety_level", JsonValue::from(sl)));
    }
    if let Some(lay) = layout_json {
        fields.push(("layout", lay));
    }
    if let Some(nom) = nominal_json {
        fields.push(("nominal", nom));
    }
    if let Some(tr) = trait_json {
        fields.push(("trait_info", tr));
    }
    if let Some(imp) = impl_json {
        fields.push(("impl_info", imp));
    }
    if let Some(vs) = verify_summary_json {
        fields.push(("verification_summary", vs));
    }
    JsonValue::object(fields)
}

// ── 2. `inspect_verify` ─────────────────────────────────────────────────────

/// Inspect `fcu::FnVerificationSummary` and `fcu_verify` results for target function(s).
///
/// Pass `qualified_path = ""` or `"*"` to summarize all verified functions in the primary package.
pub fn inspect_verify(
    input: &Path,
    qualified_path: &str,
    sysroot: &Path,
    cache_dir: &Path,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let mat = materialize_overlay_workspace(input, overlays)?;
    let snap = prepare_fcu_inspect_snapshot(&mat.effective_entry, sysroot, cache_dir, 4, false)?;
    let fcu = &snap.fcu;

    let targets: Vec<DeclId> = if qualified_path.trim().is_empty() || qualified_path.trim() == "*" {
        let mut all = Vec::new();
        for raw in 0..fcu.decls.decl_count() {
            let d = DeclId(raw);
            let Some(meta) = fcu.decls.meta(d) else {
                continue;
            };
            if meta.pkg != snap.primary_fcu_id {
                continue;
            }
            if matches!(
                meta.kind,
                DeclKind::Function | DeclKind::Method | DeclKind::OpenFn | DeclKind::Test
            ) {
                all.push(d);
            }
        }
        all
    } else {
        find_matching_decls(fcu, snap.primary_fcu_id, qualified_path)
    };

    if targets.is_empty() {
        return Err(format!(
            "no verifiable function matching `{qualified_path}` found in package `{}`",
            snap.primary_package
        ));
    }

    let mut verified_count = 0usize;
    let mut failed_count = 0usize;
    let mut no_summary_count = 0usize;
    let mut items_json = Vec::with_capacity(targets.len());

    for &decl in &targets {
        let qname = format_decl_name(fcu, decl);
        let (file_str, line_num) = decl_location_mapped(fcu, decl, &mat);
        let diags = scoped_decl_diagnostics(fcu, decl, &mat);
        let has_diag_errors = diags.iter().any(|d| d.get_str("severity") == Some("error"));

        let summary_opt = fcu
            .decls
            .verify_summaries
            .get(decl.0)
            .and_then(|&sid| fcu.summaries.get(sid));

        let status = if has_diag_errors {
            failed_count += 1;
            "failed"
        } else if summary_opt.is_some() {
            verified_count += 1;
            "verified"
        } else {
            no_summary_count += 1;
            "no_summary"
        };

        let mut entry_fields = vec![
            ("qualified_name", JsonValue::from(qname)),
            ("decl_id", JsonValue::from(decl.0)),
            ("file", JsonValue::from(file_str)),
            ("line", JsonValue::from(line_num)),
            ("status", JsonValue::from(status)),
            ("diagnostics", JsonValue::Array(diags)),
        ];
        if let Some(summary) = summary_opt {
            entry_fields.push(("summary", serialize_verification_summary(fcu, summary)));
        }
        items_json.push(JsonValue::object(entry_fields));
    }

    Ok(JsonValue::object([
        ("query", JsonValue::from(qualified_path)),
        ("package", JsonValue::from(snap.primary_package.as_str())),
        ("total", JsonValue::from(targets.len())),
        ("verified", JsonValue::from(verified_count)),
        ("failed", JsonValue::from(failed_count)),
        ("no_summary", JsonValue::from(no_summary_count)),
        ("compilation_errors", JsonValue::from(snap.error_count)),
        ("items", JsonValue::Array(items_json)),
    ]))
}

fn serialize_verification_summary(fcu: &Fcu, s: &FnVerificationSummary) -> JsonValue {
    let mut hash_hex = String::with_capacity(32);
    for b in s.summary_hash {
        use std::fmt::Write as _;
        let _ = write!(hash_hex, "{b:02x}");
    }

    let flag_names = verify_flags_to_strings(s.flags);
    let footprint: Vec<JsonValue> = decode_footprint(fcu.summaries.extra_slice(s.footprint))
        .into_iter()
        .map(|fp| {
            JsonValue::object([
                ("kind", JsonValue::from(fp.kind.sexpr_name())),
                ("root", JsonValue::from(fp.root_kind.sexpr_name())),
                ("slot", JsonValue::from(fp.slot)),
                (
                    "projection",
                    JsonValue::from(fp.field_or_target.to_string()),
                ),
            ])
        })
        .collect();

    let reachability: Vec<JsonValue> =
        decode_reachability(fcu.summaries.extra_slice(s.reachability))
            .into_iter()
            .map(|r| {
                JsonValue::object([
                    ("source", JsonValue::from(r.source_kind.sexpr_name())),
                    ("strength", JsonValue::from(r.strength.sexpr_name())),
                    ("param_slot", JsonValue::from(r.param_slot)),
                    ("projection", JsonValue::from(r.field_index.to_string())),
                ])
            })
            .collect();

    let param_contracts = decode_param_contracts(fcu.summaries.extra_slice(s.param_contracts));
    let params_json: Vec<JsonValue> = param_contracts
        .params
        .into_iter()
        .map(|p| {
            JsonValue::object([
                ("param_index", JsonValue::from(p.param_index as u32)),
                (
                    "disposition",
                    JsonValue::from(format!("{:?}", p.disposition)),
                ),
                ("ptr_attrs", JsonValue::from(format!("{:?}", p.ptr_attrs))),
            ])
        })
        .collect();
    let separated_json: Vec<JsonValue> = param_contracts
        .separated
        .into_iter()
        .map(|sp| {
            JsonValue::object([
                ("param_a", JsonValue::from(sp.param_a as u32)),
                ("param_b", JsonValue::from(sp.param_b as u32)),
            ])
        })
        .collect();

    let cleanup = decode_cleanup_plan(fcu.summaries.extra_slice(s.cleanup_sites));
    let cleanup_sites: Vec<JsonValue> = cleanup
        .sites
        .into_iter()
        .map(|c| {
            JsonValue::object([
                ("expr_id", JsonValue::from(c.expr_id)),
                ("action", JsonValue::from(c.action.sexpr_name())),
                ("local", JsonValue::from(c.local.0)),
                ("drop_type", JsonValue::from(format_term(fcu, c.drop_ty))),
            ])
        })
        .collect();
    let drop_glue_roots: Vec<JsonValue> = cleanup
        .drop_glue_roots
        .into_iter()
        .map(|t| JsonValue::from(format_term(fcu, t)))
        .collect();

    let text_regions: Vec<JsonValue> =
        decode_text_regions(fcu.summaries.extra_slice(s.text_regions))
            .into_iter()
            .map(|tr| {
                JsonValue::object([
                    ("kind", JsonValue::from(format!("{:?}", tr.kind))),
                    ("source_slot", JsonValue::from(tr.source_slot)),
                ])
            })
            .collect();

    let callsite_behaviors: Vec<JsonValue> =
        decode_callsite_behaviors(fcu.summaries.extra_slice(s.callsite_behaviors))
            .into_iter()
            .map(|cb| {
                JsonValue::object([
                    ("expr_id", JsonValue::from(cb.expr_id)),
                    ("flags", JsonValue::from(format!("{:?}", cb.flags))),
                    ("target_id", JsonValue::from(cb.target_id)),
                ])
            })
            .collect();

    let error_row = if s.error_row == TermId::EMPTY_ROW || s.error_row == TermId(0) {
        "[]".to_owned()
    } else {
        format_term(fcu, s.error_row)
    };
    let effect_row = if s.effect_row == TermId::EMPTY_ROW || s.effect_row == TermId(0) {
        "[]".to_owned()
    } else {
        format_term(fcu, s.effect_row)
    };

    JsonValue::object([
        ("summary_hash", JsonValue::from(hash_hex)),
        (
            "safety_level",
            JsonValue::from(s.safety_level_enum().sexpr_name()),
        ),
        (
            "purity_tier",
            JsonValue::from(s.purity_tier_enum().sexpr_name()),
        ),
        (
            "memory_effect",
            JsonValue::from(s.memory_effect_enum().sexpr_name()),
        ),
        ("boundary", JsonValue::from(s.boundary_enum().sexpr_name())),
        ("stack_bytes", JsonValue::from(s.stack_bytes)),
        (
            "stack_bound_kind",
            JsonValue::from(s.stack_bound_kind_enum().sexpr_name()),
        ),
        ("error_row", JsonValue::from(error_row)),
        ("effect_row", JsonValue::from(effect_row)),
        (
            "affine_once_verified",
            JsonValue::from(s.flags.contains(VerifyFlags::AFFINE_ONCE_VERIFIED)),
        ),
        (
            "needs_drop_glue",
            JsonValue::from(s.flags.contains(VerifyFlags::NEEDS_DROP_GLUE)),
        ),
        (
            "has_drop_across_unwind",
            JsonValue::from(s.flags.contains(VerifyFlags::HAS_DROP_ACROSS_UNWIND)),
        ),
        (
            "flags",
            JsonValue::Array(flag_names.into_iter().map(JsonValue::from).collect()),
        ),
        ("footprint", JsonValue::Array(footprint)),
        ("reachability", JsonValue::Array(reachability)),
        ("param_contracts", JsonValue::Array(params_json)),
        ("separated_params", JsonValue::Array(separated_json)),
        ("cleanup_sites", JsonValue::Array(cleanup_sites)),
        ("drop_glue_roots", JsonValue::Array(drop_glue_roots)),
        ("text_regions", JsonValue::Array(text_regions)),
        ("callsite_behaviors", JsonValue::Array(callsite_behaviors)),
    ])
}

// ── 3. `expand_source` ──────────────────────────────────────────────────────

/// Run macro expansion (`macro_expander::expand_source_file`) on `input`, optionally
/// filtering by item name (`item_filter`) or 1-based line number (`line_filter`),
/// and return structured JSON with expanded Flurry code, expanded items/attributes,
/// and provenance records.
pub fn expand_source(
    input: &Path,
    item_filter: Option<&str>,
    line_filter: Option<usize>,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let target_file = resolve_single_source_entry(input, overlays)?;
    let src = overlays.read_to_string(&target_file)?;
    let orig_lines = LineIndex::new(&src);

    let source_map = SourceMap::new(FilePathMapping::empty());
    let _ = source_map.new_source_file(FileName::Custom("dummy".into()), " ".into());
    let sf = source_map.new_source_file(
        FileName::Real(RealFileName::LocalPath(target_file.clone())),
        src.clone(),
    );

    let mut budget = macro_expander::MacroBudget::default();
    let (expanded, lex_errors) = macro_expander::expand_source_file(&source_map, &sf, &mut budget)
        .map_err(|err| {
            format!(
                "macro expansion failed for '{}': {}",
                target_file.display(),
                err.message
            )
        })?;

    let raw_expanded_text = expanded.source_text.clone().unwrap_or_else(|| src.clone());

    // Parse expanded token stream into AST so we can filter items cleanly & extract attributes.
    let diag = DiagnosticContext::new_silent(&source_map);
    let mut parser = Parser::new(
        &source_map,
        expanded.tokens.clone(),
        expanded.symbols.clone(),
        expanded.start_pos,
    );
    let parsed_ok = parser.parse(&diag);
    let ast = parser.finalize();

    let exp_lines = LineIndex::new(&raw_expanded_text);
    let mut provenance_json: Vec<JsonValue> = Vec::new();
    let mut matching_output_ranges: Vec<(usize, usize)> = Vec::new();

    for rec in expanded.provenance.records() {
        let call_line = span_to_1based_line(&orig_lines, &src, sf.start_pos, rec.call_site);
        if let Some(req_line) = line_filter {
            if call_line != Some(req_line) {
                continue;
            }
        }
        if let Some(range) = rec.output_range {
            matching_output_ranges.push(range);
        }
        let mut fields = vec![
            ("id", JsonValue::from(rec.id.0)),
            ("kind", JsonValue::from(rec.kind.as_str())),
            ("macro_name", JsonValue::from(rec.macro_name.as_str())),
        ];
        if let Some(cl) = call_line {
            fields.push(("call_line", JsonValue::from(cl)));
        }
        if let Some((start, end)) = rec.output_range {
            let r = exp_lines.span_to_range(&raw_expanded_text, start, end);
            fields.push(("output_range", lsp_range_to_1based_json(r)));
        }
        if let Some(parent) = rec.parent {
            fields.push(("parent_id", JsonValue::from(parent.0)));
        }
        provenance_json.push(JsonValue::object(fields));
    }

    // Extract top-level items from the expanded AST, preserving attributes and source snippets.
    let mut items_json: Vec<JsonValue> = Vec::new();
    let mut filtered_snippets: Vec<String> = Vec::new();

    if let Some((NodeKind::FileScope, _, children)) = ast.get_node(ast.root) {
        if let Some(&list_handle) = children.first() {
            if let Some(top_nodes) = ast.get_multi_child_slice(list_handle) {
                for &node in top_nodes {
                    let Some((name, kind, attrs, (lo, hi))) = extract_expanded_top_item(
                        &ast,
                        node,
                        &raw_expanded_text,
                        expanded.start_pos,
                    ) else {
                        continue;
                    };
                    let item_range = exp_lines.span_to_range(&raw_expanded_text, lo, hi);
                    let start_line = item_range.start.line as usize + 1;
                    let end_line = item_range.end.line as usize + 1;

                    let name_ok = item_filter.is_none_or(|flt| {
                        name == flt || name.ends_with(&format!(".{flt}")) || name.contains(flt)
                    });
                    let line_ok = line_filter.is_none_or(|req_line| {
                        (start_line..=end_line).contains(&req_line)
                            || matching_output_ranges
                                .iter()
                                .any(|&(r_lo, r_hi)| r_lo < hi && r_hi > lo)
                    });

                    if name_ok && line_ok {
                        let raw_snippet = raw_expanded_text
                            .get(lo..hi)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let pretty_snippet = try_format_flurry_snippet(&raw_snippet);
                        filtered_snippets.push(pretty_snippet.clone());
                        items_json.push(JsonValue::object([
                            ("name", JsonValue::from(name)),
                            ("kind", JsonValue::from(kind)),
                            ("range", lsp_range_to_1based_json(item_range)),
                            (
                                "attributes",
                                JsonValue::Array(attrs.into_iter().map(JsonValue::from).collect()),
                            ),
                            ("code", JsonValue::from(pretty_snippet)),
                        ]));
                    }
                }
            }
        }
    }

    let rendered_code = if item_filter.is_some() || line_filter.is_some() {
        if !filtered_snippets.is_empty() {
            filtered_snippets.join("\n\n") + "\n"
        } else if !matching_output_ranges.is_empty() {
            matching_output_ranges
                .iter()
                .filter_map(|&(lo, hi)| raw_expanded_text.get(lo..hi))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
                + "\n"
        } else {
            String::new()
        }
    } else {
        try_format_flurry_snippet(&raw_expanded_text)
    };

    Ok(JsonValue::object([
        (
            "file",
            JsonValue::from(target_file.to_string_lossy().into_owned()),
        ),
        ("expanded", JsonValue::from(expanded.expanded)),
        ("parsed_ok", JsonValue::from(parsed_ok)),
        ("lex_error_count", JsonValue::from(lex_errors.len())),
        (
            "expansion_count",
            JsonValue::from(expanded.provenance.len()),
        ),
        ("code", JsonValue::from(rendered_code)),
        ("items", JsonValue::Array(items_json)),
        ("provenance", JsonValue::Array(provenance_json)),
    ]))
}

/// Render an [`expand_source`] JSON payload as Flurry source with provenance header comments.
pub fn render_expand_flurry(json: &JsonValue) -> String {
    let mut out = String::new();
    let file = json.get_str("file").unwrap_or("");
    let exp_count = json.get_i64("expansion_count").unwrap_or(0);
    out.push_str(&format!(
        "-- expanded: {file} ({exp_count} macro expansion(s))\n"
    ));
    if let Some(prov) = json.get_array("provenance") {
        for rec in prov {
            let id = rec.get_i64("id").unwrap_or(0);
            let kind = rec.get_str("kind").unwrap_or("macro");
            let mname = rec.get_str("macro_name").unwrap_or("");
            if let Some(cl) = rec.get_i64("call_line") {
                out.push_str(&format!("--   #{id} [{kind}] {mname} (line {cl})\n"));
            } else {
                out.push_str(&format!("--   #{id} [{kind}] {mname}\n"));
            }
        }
    }
    let code = json.get_str("code").unwrap_or("");
    if !code.is_empty() {
        out.push('\n');
        out.push_str(code);
        if !code.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

// ── 4. `filter_dump_by_item` ────────────────────────────────────────────────

/// Smart slicer for AST, HIR, IIR, LLVM IR, and assembly dumps (`luna dump --item ... --max-lines ...`).
///
/// Returns `(filtered_output, was_truncated)`.
pub fn filter_dump_by_item(
    emit_kind: &str,
    full_dump: &str,
    item_filter: Option<&str>,
    max_lines: Option<usize>,
) -> (String, bool) {
    let sliced = match item_filter.map(str::trim).filter(|s| !s.is_empty()) {
        None => full_dump.to_owned(),
        Some(needle) => match emit_kind.to_ascii_lowercase().as_str() {
            "llvm" | "llvm-ir" | "ir" => slice_llvm_ir(full_dump, needle),
            "asm" | "assembly" | "s" => slice_assembly(full_dump, needle),
            "iir" => slice_iir_dump(full_dump, needle),
            "hir" | "ast" => slice_ast_or_hir_dump(full_dump, needle),
            _ => slice_generic_blocks(full_dump, needle),
        },
    };

    apply_max_lines_truncation(&sliced, max_lines)
}

fn symbol_matches_needle(line: &str, needle: &str) -> bool {
    if line.contains(needle) {
        return true;
    }
    // Support FL3 mangled symbols (e.g. `math.add` -> segments `4math` and `3add`, or `_FL3...`).
    let segments: Vec<&str> = needle.split(['.', ':']).filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return false;
    }
    // Check length-prefixed FL3 mangling (e.g. `4math` + `3add`)!
    let all_len_prefixed = segments
        .iter()
        .all(|seg| line.contains(&format!("{}{seg}", seg.len())));
    if all_len_prefixed && (line.contains("_FL") || line.contains("FL3") || line.contains("flurry"))
    {
        return true;
    }
    // Also match underscore-joined names (`math_add` / `math__add`).
    if segments.len() > 1 {
        let joined = segments.join("_");
        if line.contains(&joined) {
            return true;
        }
    }
    false
}

fn slice_llvm_ir(dump: &str, needle: &str) -> String {
    let mut out = String::new();
    let lines: Vec<&str> = dump.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if trimmed.starts_with("define ") && symbol_matches_needle(trimmed, needle) {
            out.push_str(line);
            out.push('\n');
            i += 1;
            while i < lines.len() {
                out.push_str(lines[i]);
                out.push('\n');
                if lines[i].trim() == "}" {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push('\n');
            continue;
        }
        if (trimmed.starts_with("declare ") || trimmed.starts_with('@'))
            && symbol_matches_needle(trimmed, needle)
        {
            out.push_str(line);
            out.push('\n');
        }
        i += 1;
    }
    if out.is_empty() {
        format!("; no LLVM IR item matching `{needle}` found\n")
    } else {
        out
    }
}

fn slice_assembly(dump: &str, needle: &str) -> String {
    let mut out = String::new();
    let lines: Vec<&str> = dump.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        // Top-level assembly function label (column 0, ends with `:`, not a local `.L...` label).
        let is_top_label = !line.starts_with(' ')
            && !line.starts_with('\t')
            && !line.starts_with('.')
            && line.trim_end().ends_with(':');
        if is_top_label && symbol_matches_needle(line, needle) {
            out.push_str(line);
            out.push('\n');
            i += 1;
            while i < lines.len() {
                let cur = lines[i];
                let next_top_label = !cur.starts_with(' ')
                    && !cur.starts_with('\t')
                    && !cur.starts_with('.')
                    && cur.trim_end().ends_with(':');
                if next_top_label {
                    break;
                }
                out.push_str(cur);
                out.push('\n');
                if cur.trim_start().starts_with(".size ") {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push('\n');
            continue;
        }
        i += 1;
    }
    if out.is_empty() {
        format!("# no assembly symbol matching `{needle}` found\n")
    } else {
        out
    }
}

fn slice_iir_dump(dump: &str, needle: &str) -> String {
    let mut out = String::new();
    let lines: Vec<&str> = dump.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let is_unit_header = line.starts_with("fn ")
            || line.starts_with("(iir-unit")
            || line.starts_with("unit ")
            || line.starts_with("pub fn ");
        if is_unit_header && symbol_matches_needle(line, needle) {
            out.push_str(line);
            out.push('\n');
            i += 1;
            while i < lines.len() {
                let cur = lines[i];
                let next_header = cur.starts_with("fn ")
                    || cur.starts_with("(iir-unit")
                    || cur.starts_with("unit ")
                    || cur.starts_with("pub fn ");
                if next_header {
                    break;
                }
                out.push_str(cur);
                out.push('\n');
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    if out.is_empty() {
        slice_generic_blocks(dump, needle)
    } else {
        out
    }
}

fn slice_ast_or_hir_dump(dump: &str, needle: &str) -> String {
    let mut out = String::new();
    let lines: Vec<&str> = dump.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if symbol_matches_needle(line, needle) {
            let base_indent = line.len() - line.trim_start().len();
            out.push_str(line);
            out.push('\n');
            i += 1;
            while i < lines.len() {
                let cur = lines[i];
                if cur.trim().is_empty() {
                    out.push('\n');
                    i += 1;
                    break;
                }
                let ind = cur.len() - cur.trim_start().len();
                if ind <= base_indent && !cur.trim_start().starts_with(['}', ']', ')']) {
                    break;
                }
                out.push_str(cur);
                out.push('\n');
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    if out.is_empty() {
        format!("-- no AST/HIR item matching `{needle}` found\n")
    } else {
        out
    }
}

fn slice_generic_blocks(dump: &str, needle: &str) -> String {
    let mut out = String::new();
    for block in dump.split("\n\n") {
        if symbol_matches_needle(block, needle) {
            out.push_str(block);
            out.push_str("\n\n");
        }
    }
    if out.is_empty() {
        format!("-- no dump block matching `{needle}` found\n")
    } else {
        out
    }
}

fn apply_max_lines_truncation(text: &str, max_lines: Option<usize>) -> (String, bool) {
    let Some(limit) = max_lines else {
        return (text.to_owned(), false);
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= limit {
        return (text.to_owned(), false);
    }
    let mut out = lines[..limit].join("\n");
    out.push_str(&format!(
        "\n... (truncated: showing {limit} of {} lines; pass --max-lines to adjust)\n",
        lines.len()
    ));
    (out, true)
}

// ── 5. `eval_expression` ────────────────────────────────────────────────────

/// Evaluate an ad-hoc Flurry expression in an isolated temporary overlay workspace
/// (never mutating any user file).
///
/// Modes:
/// - `layout == true`: evaluates `Type.size_of(expr)` and `Type.align_of(expr)` at comptime
///   (plus stride, ZST check, and nominal layout metadata when available).
/// - `comptime == true` (default when `!layout`): evaluates `const __luna_eval_entry = expr;`
///   on the pure-FCU `ComptimeVm`, returning both formatted value and elaborated type.
/// - `comptime == false && !layout` (`--runtime`): compiles a tiny native harness with
///   `build_path_fcu`, executes it, and returns stdout/stderr/exit_code.
pub fn eval_expression(
    expr: &str,
    pkg_path: Option<&Path>,
    comptime: bool,
    layout: bool,
    sysroot: &Path,
    cache_dir: &Path,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let started = Instant::now();
    let mode = if layout {
        "layout"
    } else if comptime {
        "comptime"
    } else {
        "runtime"
    };

    let snippet = if layout {
        format!(
            "\nconst __luna_eval_size: usize = Type.size_of({expr});\nconst __luna_eval_align: usize = Type.align_of({expr});\n"
        )
    } else if comptime {
        format!("\nconst __luna_eval_entry = {expr};\n")
    } else {
        // Runtime mode: evaluate `expr` inside a native entry function.
        // If `expr` appears to be a block or statement list, run it directly; otherwise
        // bind and discard (or print via `std.io.println` if available).
        let trimmed = expr.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            format!("\npub fn __luna_eval_main() -> i32 {{\n    {trimmed}\n    0i32\n}}\n")
        } else {
            format!(
                "\npub fn __luna_eval_main() -> i32 {{\n    let _luna_eval_res = {trimmed};\n    0i32\n}}\n"
            )
        }
    };

    let (temp_guard, entry_file) = build_eval_harness(pkg_path, overlays, &snippet)?;

    let out = if layout {
        eval_layout_harness(&entry_file, expr, sysroot, cache_dir, started)
    } else if comptime {
        eval_comptime_harness(&entry_file, expr, sysroot, cache_dir, started)
    } else {
        eval_runtime_harness(&entry_file, expr, sysroot, cache_dir, started)
    };

    drop(temp_guard);
    match out {
        Ok(val) => Ok(val),
        Err(err) => Ok(JsonValue::object([
            ("ok", JsonValue::from(false)),
            ("mode", JsonValue::from(mode)),
            ("expr", JsonValue::from(expr)),
            ("value", JsonValue::Null),
            ("diagnostics", JsonValue::Array(vec![JsonValue::from(err)])),
            (
                "duration_ms",
                JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
            ),
        ])),
    }
}

struct EvalTempDir(PathBuf);

impl Drop for EvalTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn build_eval_harness(
    pkg_path: Option<&Path>,
    overlays: &FileOverlays,
    appended_code: &str,
) -> Result<(EvalTempDir, PathBuf), String> {
    let seq = EVAL_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!("luna-eval-{}-{seq}", std::process::id()));
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("cannot create eval temp dir '{}': {e}", tmp_dir.display()))?;

    let guard = EvalTempDir(tmp_dir.clone());

    let Some(base_path) = pkg_path else {
        let entry = tmp_dir.join("eval.fl");
        fs::write(&entry, appended_code)
            .map_err(|e| format!("cannot write eval harness '{}': {e}", entry.display()))?;
        return Ok((guard, entry));
    };

    let norm = normalize_path(base_path);
    if norm.is_file() {
        let mut src = overlays.read_to_string(&norm)?;
        src.push_str(appended_code);
        let fname = norm
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("eval.fl"));
        let entry = tmp_dir.join(fname);
        fs::write(&entry, src)
            .map_err(|e| format!("cannot write eval harness '{}': {e}", entry.display()))?;
        return Ok((guard, entry));
    }

    // Package directory: copy/overlay into `tmp_dir` and append harness to its root entry file.
    let target_entry_rel = ["src/lib.fl", "src/main.fl", "lib.fl", "main.fl"]
        .iter()
        .map(Path::new)
        .find(|rel| {
            let full = norm.join(rel);
            full.is_file() || overlays.get(&full).is_some()
        })
        .unwrap_or_else(|| Path::new("lib.fl"));

    let target_orig = normalize_path(&norm.join(target_entry_rel));
    let mut augmented = overlays.clone();
    let mut base_src = overlays.read_to_string(&target_orig).unwrap_or_default();
    base_src.push_str(appended_code);
    augmented.insert(&target_orig, base_src);

    let mat = materialize_overlay_workspace(&norm, &augmented)?;
    // Move materialized files into `tmp_dir` so they live for the duration of `guard`.
    if let Some(mat_root) = mat.temp_root() {
        copy_dir_recursive(mat_root, &tmp_dir)?;
        let rel = mat
            .effective_entry
            .strip_prefix(mat_root)
            .unwrap_or(Path::new(""));
        let entry = if rel.as_os_str().is_empty() {
            tmp_dir.clone()
        } else {
            tmp_dir.join(rel)
        };
        return Ok((guard, entry));
    }

    let entry = tmp_dir.join(target_entry_rel);
    if let Some(p) = entry.parent() {
        fs::create_dir_all(p).map_err(|e| format!("cannot create eval subdir: {e}"))?;
    }
    fs::write(&entry, appended_code).map_err(|e| format!("cannot write eval harness: {e}"))?;
    Ok((guard, entry))
}

fn eval_comptime_harness(
    entry: &Path,
    expr: &str,
    sysroot: &Path,
    cache_dir: &Path,
    started: Instant,
) -> Result<JsonValue, String> {
    let snap = prepare_fcu_inspect_snapshot(entry, sysroot, cache_dir, 2, true)?;
    if snap.error_count > 0 {
        return Ok(JsonValue::object([
            ("ok", JsonValue::from(false)),
            ("mode", JsonValue::from("comptime")),
            ("expr", JsonValue::from(expr)),
            ("value", JsonValue::Null),
            (
                "diagnostics",
                JsonValue::Array(
                    snap.diagnostics
                        .iter()
                        .map(|s| JsonValue::from(s.as_str()))
                        .collect(),
                ),
            ),
            (
                "duration_ms",
                JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
            ),
        ]));
    }

    let target =
        find_primary_decl_by_exact_name(&snap.fcu, snap.primary_fcu_id, "__luna_eval_entry")
            .ok_or_else(|| "internal error: synthetic `__luna_eval_entry` not found".to_owned())?;

    let mut pt = PerThread::new(&snap.fcu, ThreadId(0));
    match pt.ensure_const_val(target, &snap.exec) {
        Ok(cv) => {
            let rendered_val = format_comptime_value(&snap.fcu, cv.val);
            let rendered_ty = format_term(&snap.fcu, cv.ty);
            Ok(JsonValue::object([
                ("ok", JsonValue::from(true)),
                ("mode", JsonValue::from("comptime")),
                ("expr", JsonValue::from(expr)),
                ("value", JsonValue::from(rendered_val)),
                ("type", JsonValue::from(rendered_ty)),
                ("diagnostics", JsonValue::Array(Vec::new())),
                (
                    "duration_ms",
                    JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
                ),
            ]))
        }
        Err(err) => {
            let mut diags: Vec<JsonValue> = snap
                .fcu
                .diags
                .sorted_diagnostics()
                .into_iter()
                .map(|d| JsonValue::from(d.message))
                .collect();
            if diags.is_empty() {
                diags.push(JsonValue::from(format!(
                    "comptime evaluation failed: {err:?}"
                )));
            }
            Ok(JsonValue::object([
                ("ok", JsonValue::from(false)),
                ("mode", JsonValue::from("comptime")),
                ("expr", JsonValue::from(expr)),
                ("value", JsonValue::Null),
                ("diagnostics", JsonValue::Array(diags)),
                (
                    "duration_ms",
                    JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
                ),
            ]))
        }
    }
}

fn eval_layout_harness(
    entry: &Path,
    expr: &str,
    sysroot: &Path,
    cache_dir: &Path,
    started: Instant,
) -> Result<JsonValue, String> {
    let snap = prepare_fcu_inspect_snapshot(entry, sysroot, cache_dir, 2, true)?;
    if snap.error_count > 0 {
        return Ok(JsonValue::object([
            ("ok", JsonValue::from(false)),
            ("mode", JsonValue::from("layout")),
            ("expr", JsonValue::from(expr)),
            ("value", JsonValue::Null),
            (
                "diagnostics",
                JsonValue::Array(
                    snap.diagnostics
                        .iter()
                        .map(|s| JsonValue::from(s.as_str()))
                        .collect(),
                ),
            ),
            (
                "duration_ms",
                JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
            ),
        ]));
    }

    let size_decl =
        find_primary_decl_by_exact_name(&snap.fcu, snap.primary_fcu_id, "__luna_eval_size")
            .ok_or_else(|| "internal error: synthetic `__luna_eval_size` not found".to_owned())?;
    let align_decl =
        find_primary_decl_by_exact_name(&snap.fcu, snap.primary_fcu_id, "__luna_eval_align")
            .ok_or_else(|| "internal error: synthetic `__luna_eval_align` not found".to_owned())?;

    let mut pt = PerThread::new(&snap.fcu, ThreadId(0));
    let size_cv = pt
        .ensure_const_val(size_decl, &snap.exec)
        .map_err(|e| format!("failed to evaluate size_of({expr}): {e:?}"))?;
    let align_cv = pt
        .ensure_const_val(align_decl, &snap.exec)
        .map_err(|e| format!("failed to evaluate align_of({expr}): {e:?}"))?;

    let size_bytes = extract_u64_value(&snap.fcu, size_cv.val).unwrap_or(0);
    let align_bytes = extract_u64_value(&snap.fcu, align_cv.val).unwrap_or(1);
    let stride_bytes = if size_bytes == 0 {
        0
    } else if align_bytes <= 1 {
        size_bytes
    } else {
        let mask = align_bytes - 1;
        (size_bytes + mask) & !mask
    };

    let layout_val = JsonValue::object([
        ("type", JsonValue::from(expr)),
        ("size_bytes", JsonValue::from(size_bytes as i64)),
        ("align_bytes", JsonValue::from(align_bytes as i64)),
        ("stride_bytes", JsonValue::from(stride_bytes as i64)),
        ("is_zst", JsonValue::from(size_bytes == 0)),
    ]);

    Ok(JsonValue::object([
        ("ok", JsonValue::from(true)),
        ("mode", JsonValue::from("layout")),
        ("expr", JsonValue::from(expr)),
        ("value", layout_val),
        ("diagnostics", JsonValue::Array(Vec::new())),
        (
            "duration_ms",
            JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
        ),
    ]))
}

fn eval_runtime_harness(
    entry: &Path,
    expr: &str,
    sysroot: &Path,
    cache_dir: &Path,
    started: Instant,
) -> Result<JsonValue, String> {
    let bin_path = entry
        .parent()
        .unwrap_or(Path::new("."))
        .join("__luna_eval_bin");
    let mut opts = FcuBuildOptions::default();
    opts.entry_fn = Some("__luna_eval_main".to_owned());
    opts.jobs = 2;

    if let Err(err) = build_path_fcu(entry, sysroot, cache_dir, &bin_path, opts) {
        return Ok(JsonValue::object([
            ("ok", JsonValue::from(false)),
            ("mode", JsonValue::from("runtime")),
            ("expr", JsonValue::from(expr)),
            ("value", JsonValue::Null),
            ("diagnostics", JsonValue::Array(vec![JsonValue::from(err)])),
            (
                "duration_ms",
                JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
            ),
        ]));
    }

    let output = Command::new(&bin_path).output().map_err(|e| {
        format!(
            "failed to execute eval binary '{}': {e}",
            bin_path.display()
        )
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let exit_code = output.status.code().unwrap_or(-1);
    let ok = output.status.success();
    let value_str = if !stdout.trim().is_empty() {
        stdout.trim().to_owned()
    } else {
        format!("exit({exit_code})")
    };

    Ok(JsonValue::object([
        ("ok", JsonValue::from(ok)),
        ("mode", JsonValue::from("runtime")),
        ("expr", JsonValue::from(expr)),
        ("value", JsonValue::from(value_str)),
        ("stdout", JsonValue::from(stdout)),
        ("stderr", JsonValue::from(stderr)),
        ("exit_code", JsonValue::from(exit_code)),
        ("diagnostics", JsonValue::Array(Vec::new())),
        (
            "duration_ms",
            JsonValue::Float(started.elapsed().as_secs_f64() * 1000.0),
        ),
    ]))
}

// ── 6. `refactor_rename` ────────────────────────────────────────────────────

/// Deterministically rename the symbol at 1-based `(line, col)` in `file` across
/// the workspace using [`WorkspaceAnalyzer::rename`].
///
/// When `dry_run == false`, atomically writes all modified files to disk and
/// invalidates their analyzer snapshots.
pub fn refactor_rename(
    analyzer: &mut WorkspaceAnalyzer,
    file: &Path,
    line: usize,
    col: usize,
    new_name: &str,
    dry_run: bool,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let guard = overlays.apply_to_analyzer(analyzer);
    let res = refactor_rename_inner(analyzer, file, line, col, new_name, dry_run);
    guard.restore(analyzer);
    if !dry_run && res.is_ok() {
        // Invalidate snapshots so warm MCP sessions re-read updated files from disk.
        analyzer.invalidate_snapshots_only();
    }
    res
}

fn refactor_rename_inner(
    analyzer: &mut WorkspaceAnalyzer,
    file: &Path,
    line: usize,
    col: usize,
    new_name: &str,
    dry_run: bool,
) -> Result<JsonValue, String> {
    let norm = normalize_path(file);
    let pos = cli_pos_to_lsp(line, col);

    let old_name = analyzer
        .prepare_rename(&norm, pos)
        .and_then(|v| v.get_str("placeholder").map(str::to_owned))
        .unwrap_or_default();

    let workspace_edit = analyzer.rename(&norm, pos, new_name)?;
    let changes_obj = workspace_edit
        .get("changes")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| "rename returned no changes object".to_owned())?;

    let mut per_file_edits: BTreeMap<PathBuf, Vec<(LspRange, usize, usize, String, String)>> =
        BTreeMap::new();
    let mut flat_edits: Vec<JsonValue> = Vec::new();

    for (uri, edits_val) in changes_obj {
        let fpath = uri_to_path(uri).unwrap_or_else(|| PathBuf::from(uri));
        let norm_fpath = normalize_path(&fpath);
        let Some((text, line_idx)) = analyzer.file_text(&norm_fpath) else {
            return Err(format!("cannot read '{}' for rename", norm_fpath.display()));
        };
        let Some(edits_arr) = edits_val.as_array() else {
            continue;
        };
        for edit in edits_arr {
            let Some(range) = edit.get("range").and_then(LspRange::from_json) else {
                continue;
            };
            let replacement = edit.get_str("newText").unwrap_or(new_name).to_owned();
            let start = line_idx.position_to_offset(&text, range.start);
            let end = line_idx.position_to_offset(&text, range.end).max(start);
            let old_text = text.get(start..end).unwrap_or("").to_owned();
            per_file_edits.entry(norm_fpath.clone()).or_default().push((
                range,
                start,
                end,
                old_text.clone(),
                replacement.clone(),
            ));
            flat_edits.push(JsonValue::object([
                (
                    "file",
                    JsonValue::from(norm_fpath.to_string_lossy().into_owned()),
                ),
                ("range", lsp_range_to_1based_json(range)),
                ("old_text", JsonValue::from(old_text)),
                ("new_text", JsonValue::from(replacement)),
            ]));
        }
    }

    let files_changed = per_file_edits.len();
    let total_edits = flat_edits.len();

    if !dry_run {
        // Compute all new file buffers first so any validation failure aborts before writing.
        let mut prepared_writes: Vec<(PathBuf, String)> = Vec::with_capacity(per_file_edits.len());
        for (fpath, mut edits) in per_file_edits {
            let Some((mut text, _)) = analyzer.file_text(&fpath) else {
                return Err(format!(
                    "cannot read '{}' for rename write",
                    fpath.display()
                ));
            };
            // Apply edits in descending byte-offset order so earlier offsets stay valid!
            edits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
            for (_, start, end, _, replacement) in edits {
                if start <= end && end <= text.len() {
                    text.replace_range(start..end, &replacement);
                }
            }
            prepared_writes.push((fpath, text));
        }

        for (fpath, new_content) in prepared_writes {
            atomic_write_file(&fpath, &new_content)?;
        }
    }

    Ok(JsonValue::object([
        ("old_name", JsonValue::from(old_name)),
        ("new_name", JsonValue::from(new_name)),
        ("dry_run", JsonValue::from(dry_run)),
        ("files_changed", JsonValue::from(files_changed)),
        ("total_edits", JsonValue::from(total_edits)),
        ("edits", JsonValue::Array(flat_edits)),
    ]))
}

fn atomic_write_file(path: &Path, content: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let tmp_path = parent.join(format!(".{fname}.luna-rename-{}.tmp", std::process::id()));
    if fs::write(&tmp_path, content).is_ok() {
        if fs::rename(&tmp_path, path).is_ok() {
            return Ok(());
        }
        let _ = fs::remove_file(&tmp_path);
    }
    fs::write(path, content).map_err(|e| format!("failed writing '{}': {e}", path.display()))
}

// ── 7. Human-Readable Text Renderer ─────────────────────────────────────────

/// Render human-readable text output for `"item"`, `"verify"`, `"eval"`, or `"rename"`.
pub fn render_inspect_text(kind: &str, json: &JsonValue) -> String {
    let mut out = String::new();
    match kind {
        "item" => {
            let qn = json.get_str("qualified_name").unwrap_or("");
            let k = json.get_str("kind").unwrap_or("");
            let ph = json.get_str("phase").unwrap_or("runtime");
            let file = json.get_str("file").unwrap_or("");
            let line = json.get_i64("line").unwrap_or(1);
            out.push_str(&format!("[{k}/{ph}] {qn}  ({file}:{line})\n"));
            if let Some(sig) = json.get_str("signature") {
                if !sig.is_empty() {
                    out.push_str(&format!("  signature: {sig}\n"));
                }
            }
            if let Some(er) = json.get_str("error_row") {
                out.push_str(&format!("  error_row: {er}\n"));
            }
            if let Some(ef) = json.get_str("effect_row") {
                out.push_str(&format!("  effect_row: {ef}\n"));
            }
            if let Some(sl) = json.get_str("safety_level") {
                out.push_str(&format!("  safety: {sl}\n"));
            }
            if let Some(flags) = json.get_array("flags") {
                let names: Vec<&str> = flags.iter().filter_map(JsonValue::as_str).collect();
                if !names.is_empty() {
                    out.push_str(&format!("  flags: {}\n", names.join(", ")));
                }
            }
            if let Some(attrs) = json.get_array("attributes") {
                let names: Vec<&str> = attrs.iter().filter_map(JsonValue::as_str).collect();
                if !names.is_empty() {
                    out.push_str(&format!("  attributes: {}\n", names.join(", ")));
                }
            }
            if let Some(lay) = json.get("layout") {
                let sz = lay.get_i64("size_bytes").unwrap_or(0);
                let al = lay.get_i64("align_bytes").unwrap_or(1);
                out.push_str(&format!("  layout: size={sz} bytes, align={al} bytes\n"));
            }
            if let Some(deps) = json.get_array("dependencies") {
                if !deps.is_empty() {
                    let names: Vec<&str> =
                        deps.iter().filter_map(JsonValue::as_str).take(16).collect();
                    out.push_str(&format!(
                        "  dependencies ({}): {}\n",
                        deps.len(),
                        names.join(", ")
                    ));
                }
            }
            if let Some(vs) = json.get("verification_summary") {
                let purity = vs.get_str("purity_tier").unwrap_or("p0");
                let mem = vs.get_str("memory_effect").unwrap_or("none");
                let once_ok = vs.get_bool("affine_once_verified").unwrap_or(false);
                let drop_glue = vs.get_bool("needs_drop_glue").unwrap_or(false);
                out.push_str(&format!(
                    "  verification: purity={purity}, memory_effect={mem}, affine_once_verified={once_ok}, needs_drop_glue={drop_glue}\n"
                ));
            }
        }
        "verify" => {
            let pkg = json.get_str("package").unwrap_or("");
            let total = json.get_i64("total").unwrap_or(0);
            let verified = json.get_i64("verified").unwrap_or(0);
            let failed = json.get_i64("failed").unwrap_or(0);
            out.push_str(&format!(
                "Verification summary for `{pkg}` ({verified}/{total} verified, {failed} failed):\n"
            ));
            for item in json.get_array("items").unwrap_or(&[]) {
                let qn = item.get_str("qualified_name").unwrap_or("");
                let status = item.get_str("status").unwrap_or("unknown");
                let file = item.get_str("file").unwrap_or("");
                let line = item.get_i64("line").unwrap_or(1);
                out.push_str(&format!("  [{status}] {qn} ({file}:{line})\n"));
                if let Some(s) = item.get("summary") {
                    let safety = s.get_str("safety_level").unwrap_or("safe");
                    let purity = s.get_str("purity_tier").unwrap_or("p0");
                    let mem = s.get_str("memory_effect").unwrap_or("none");
                    let once_ok = s.get_bool("affine_once_verified").unwrap_or(false);
                    let drop_glue = s.get_bool("needs_drop_glue").unwrap_or(false);
                    let stack = s.get_i64("stack_bytes").unwrap_or(0);
                    let sb_kind = s.get_str("stack_bound_kind").unwrap_or("unbounded");
                    let er = s.get_str("error_row").unwrap_or("[]");
                    let ef = s.get_str("effect_row").unwrap_or("[]");
                    out.push_str(&format!(
                        "    safety={safety}, purity={purity}, mem={mem}, once_ok={once_ok}, drop_glue={drop_glue}, stack={stack}B ({sb_kind})\n"
                    ));
                    out.push_str(&format!("    error_row={er}, effect_row={ef}\n"));
                    let cleanups = s.get_array("cleanup_sites").map(|a| a.len()).unwrap_or(0);
                    let reaches = s.get_array("reachability").map(|a| a.len()).unwrap_or(0);
                    if cleanups > 0 || reaches > 0 {
                        out.push_str(&format!(
                            "    cleanup_sites={cleanups}, reachability_edges={reaches}\n"
                        ));
                    }
                }
                for d in item.get_array("diagnostics").unwrap_or(&[]) {
                    let sev = d.get_str("severity").unwrap_or("error");
                    let msg = d.get_str("message").unwrap_or("");
                    out.push_str(&format!("    {sev}: {msg}\n"));
                }
            }
        }
        "eval" => {
            let ok = json.get_bool("ok").unwrap_or(false);
            let mode = json.get_str("mode").unwrap_or("comptime");
            if !ok {
                out.push_str(&format!("eval ({mode}) failed:\n"));
                for d in json.get_array("diagnostics").unwrap_or(&[]) {
                    if let Some(s) = d.as_str() {
                        out.push_str(&format!("  {s}\n"));
                    }
                }
                return out;
            }
            if mode == "layout" {
                if let Some(v) = json.get("value") {
                    let ty = v.get_str("type").unwrap_or("");
                    let sz = v.get_i64("size_bytes").unwrap_or(0);
                    let al = v.get_i64("align_bytes").unwrap_or(1);
                    let st = v.get_i64("stride_bytes").unwrap_or(0);
                    let zst = v.get_bool("is_zst").unwrap_or(false);
                    out.push_str(&format!(
                        "layout({ty}): size = {sz}, align = {al}, stride = {st}, zst = {zst}\n"
                    ));
                }
            } else if let Some(val) = json.get_str("value") {
                if let Some(ty) = json.get_str("type") {
                    out.push_str(&format!("{val} : {ty}\n"));
                } else {
                    out.push_str(&format!("{val}\n"));
                }
            }
        }
        "rename" => {
            let old = json.get_str("old_name").unwrap_or("");
            let new = json.get_str("new_name").unwrap_or("");
            let dry = json.get_bool("dry_run").unwrap_or(false);
            let files = json.get_i64("files_changed").unwrap_or(0);
            let edits = json.get_i64("total_edits").unwrap_or(0);
            let verb = if dry { "Would rename" } else { "Renamed" };
            out.push_str(&format!(
                "{verb} `{old}` -> `{new}` ({edits} edit(s) across {files} file(s)):\n"
            ));
            for e in json.get_array("edits").unwrap_or(&[]) {
                let f = e.get_str("file").unwrap_or("");
                let l = e.get("range").and_then(|r| r.get_i64("line")).unwrap_or(1);
                let c = e.get("range").and_then(|r| r.get_i64("col")).unwrap_or(1);
                let ot = e.get_str("old_text").unwrap_or("");
                let nt = e.get_str("new_text").unwrap_or("");
                out.push_str(&format!("  {f}:{l}:{c}: `{ot}` -> `{nt}`\n"));
            }
        }
        _ => {
            out.push_str(&json.to_json_string());
            out.push('\n');
        }
    }
    out
}

// ── Internal Helpers ────────────────────────────────────────────────────────

fn find_matching_decls(fcu: &Fcu, primary_pkg: fcu::PackageId, query: &str) -> Vec<DeclId> {
    let q = query.trim();
    let tail = q.rsplit('.').next().unwrap_or(q);
    let mut ranked: Vec<(u8, bool, DeclId)> = Vec::new();

    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        let dname = fcu.pool.sym_str(meta.name);
        let qpath = fcu.cold_meta.decl_path(d).unwrap_or_default();
        let score = if qpath == q {
            0
        } else if qpath.ends_with(&format!(".{q}")) {
            1
        } else if dname == q {
            2
        } else if dname == tail && q.contains('.') && qpath.contains(q) {
            3
        } else {
            continue;
        };
        let is_primary = meta.pkg == primary_pkg;
        ranked.push((score, !is_primary, d));
    }

    ranked.sort_by_key(|&(score, non_primary, d)| (score, non_primary, d.0));
    ranked.into_iter().map(|(_, _, d)| d).collect()
}

fn find_primary_decl_by_exact_name(
    fcu: &Fcu,
    primary_pkg: fcu::PackageId,
    name: &str,
) -> Option<DeclId> {
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.pkg == primary_pkg && fcu.pool.sym_str(meta.name) == name {
            return Some(d);
        }
    }
    None
}

fn decl_location_mapped(
    fcu: &Fcu,
    decl: DeclId,
    mat: &crate::agent::overlay::MaterializedOverlay,
) -> (String, usize) {
    if let Some((_, span)) = fcu.cold_meta.reflection_span(decl) {
        if let Some((path, line)) = fcu.cold_meta.lookup_file_and_line(span.start) {
            let mapped = mat.map_back_path(Path::new(&path));
            return (mapped.to_string_lossy().into_owned(), line as usize);
        }
    }
    if let Some(cd) = fcu.decls.cold_diag.get(decl.0) {
        if let Some((path, line)) = fcu.cold_meta.lookup_file_and_line(cd.span.start) {
            let mapped = mat.map_back_path(Path::new(&path));
            return (mapped.to_string_lossy().into_owned(), line as usize);
        }
    }
    let fallback = decl_file_path(fcu, decl)
        .map(|p| {
            mat.map_back_path(Path::new(&p))
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default();
    (fallback, 1)
}

fn scoped_decl_diagnostics(
    fcu: &Fcu,
    decl: DeclId,
    mat: &crate::agent::overlay::MaterializedOverlay,
) -> Vec<JsonValue> {
    let mut out = Vec::new();
    for d in fcu.diags.sorted_diagnostics() {
        if d.unit.id != decl.0 {
            continue;
        }
        let (file, line) = fcu
            .cold_meta
            .lookup_file_and_line(d.span.start)
            .map(|(p, l)| {
                (
                    mat.map_back_path(Path::new(&p))
                        .to_string_lossy()
                        .into_owned(),
                    l as usize,
                )
            })
            .unwrap_or_else(|| (String::new(), 1));
        let mut fields = vec![
            ("severity", JsonValue::from(d.severity.sexpr_name())),
            ("unit", JsonValue::from(d.unit.kind.sexpr_name())),
            ("file", JsonValue::from(file)),
            ("line", JsonValue::from(line)),
            ("message", JsonValue::from(d.message)),
        ];
        if let Some(code) = d.code {
            let prefix = if d.severity == fcu::Severity::Warning {
                "W"
            } else {
                "E"
            };
            fields.push(("code", JsonValue::from(format!("{prefix}{code:04}"))));
        }
        out.push(JsonValue::object(fields));
    }
    out
}

fn collect_term_decl_deps(fcu: &Fcu, term: TermId, out: &mut BTreeSet<DeclId>) {
    fn walk(fcu: &Fcu, term: TermId, depth: u32, out: &mut BTreeSet<DeclId>) {
        if depth > 12 {
            return;
        }
        match fcu.pool.view(term) {
            TermData::Nominal { decl, args } => {
                out.insert(decl);
                for &a in &args {
                    walk(fcu, a, depth + 1, out);
                }
            }
            TermData::NormalForm { head, args, .. } => {
                out.insert(head);
                for &a in &args {
                    walk(fcu, a, depth + 1, out);
                }
            }
            TermData::Optional(inner)
            | TermData::Pointer(inner)
            | TermData::Lift(inner)
            | TermData::PureFunction(inner)
            | TermData::UnsafeFunction(inner)
            | TermData::ComptimeFunction(inner)
            | TermData::NormalFormFunction { inner, .. }
            | TermData::AbiFunction { inner, .. } => walk(fcu, inner, depth + 1, out),
            TermData::Function { params, result } => {
                for p in &params {
                    walk(fcu, p.ty, depth + 1, out);
                }
                walk(fcu, result, depth + 1, out);
            }
            TermData::ErrorResult { errors, result } => {
                for &e in &errors {
                    walk(fcu, e, depth + 1, out);
                }
                walk(fcu, result, depth + 1, out);
            }
            TermData::Computation { effects, result } => {
                for eff in &effects {
                    out.insert(eff.decl);
                    for &a in &eff.args {
                        walk(fcu, a, depth + 1, out);
                    }
                }
                walk(fcu, result, depth + 1, out);
            }
            TermData::Tuple(elems) => {
                for &e in &elems {
                    walk(fcu, e, depth + 1, out);
                }
            }
            _ => {}
        }
    }
    walk(fcu, term, 0, out);
}

fn decl_flags_to_strings(flags: DeclFlags) -> Vec<&'static str> {
    const TABLE: &[(DeclFlags, &str)] = &[
        (DeclFlags::IS_PUBLIC, "public"),
        (DeclFlags::IS_COMPTIME, "comptime"),
        (DeclFlags::IS_PURE, "pure"),
        (DeclFlags::IS_UNSAFE, "unsafe"),
        (DeclFlags::IS_SPEC, "spec"),
        (DeclFlags::IS_INLINE, "inline"),
        (DeclFlags::IS_GENERIC, "generic"),
        (DeclFlags::IS_OPEN, "open"),
        (DeclFlags::IS_TRANSPARENT, "transparent"),
        (DeclFlags::VOLATILE, "volatile"),
        (DeclFlags::NAMED_IMPL, "named_impl"),
        (DeclFlags::C_ABI, "c_abi"),
        (DeclFlags::PACKED, "packed"),
        (DeclFlags::IS_SYNTHETIC, "synthetic"),
        (DeclFlags::IS_DIRECT_PASSING, "direct_passing"),
        (DeclFlags::IS_ASYNC_EFFECT, "async_effect"),
    ];
    TABLE
        .iter()
        .filter(|&&(bit, _)| flags.contains(bit))
        .map(|&(_, name)| name)
        .collect()
}

fn decl_attrs_to_strings(attrs: DeclAttrBits) -> Vec<&'static str> {
    const TABLE: &[(DeclAttrBits, &str)] = &[
        (DeclAttrBits::INLINE_ALWAYS, "inline_always"),
        (DeclAttrBits::INLINE_NEVER, "inline_never"),
        (DeclAttrBits::COLD, "cold"),
        (DeclAttrBits::NO_MANGLE, "no_mangle"),
        (DeclAttrBits::EXPORT_C, "export_c"),
        (DeclAttrBits::COMPTIME_PHASE, "comptime_phase"),
        (DeclAttrBits::PURE_COMPTIME, "pure_comptime"),
        (DeclAttrBits::VERIFIED, "verified"),
        (DeclAttrBits::TRACK_CALLER, "track_caller"),
        (DeclAttrBits::MUST_USE, "must_use"),
        (DeclAttrBits::DEPRECATED, "deprecated"),
        (DeclAttrBits::TEST, "test"),
        (DeclAttrBits::DERIVE_STRATEGY, "derive_strategy"),
        (DeclAttrBits::PIPELINE, "pipeline"),
    ];
    TABLE
        .iter()
        .filter(|&&(bit, _)| attrs.contains(bit))
        .map(|&(_, name)| name)
        .collect()
}

fn verify_flags_to_strings(flags: VerifyFlags) -> Vec<&'static str> {
    const TABLE: &[(u32, &str)] = &[
        (VerifyFlags::IS_PURE, "pure"),
        (VerifyFlags::IS_UNSAFE, "unsafe"),
        (VerifyFlags::IS_SPEC, "spec"),
        (VerifyFlags::HAS_TEXT_PROVENANCE, "text_provenance"),
        (VerifyFlags::TERMINATES, "terminates"),
        (VerifyFlags::NO_TRAP_OR_UNWIND, "no_trap_or_unwind"),
        (VerifyFlags::NO_FREE, "no_free"),
        (VerifyFlags::NO_SYNC, "no_sync"),
        (VerifyFlags::MAY_ABORT_OOM, "may_abort_oom"),
        (VerifyFlags::HAS_NON_DIRECT_EFFECT, "non_direct_effect"),
        (VerifyFlags::HAS_DYNAMIC_CALL, "dynamic_call"),
        (VerifyFlags::CONSERVATIVE_FALLBACK, "conservative_fallback"),
        (VerifyFlags::AFFINE_ONCE_VERIFIED, "affine_once_verified"),
        (VerifyFlags::NEEDS_DROP_GLUE, "needs_drop_glue"),
        (VerifyFlags::HAS_DROP_ACROSS_UNWIND, "drop_across_unwind"),
    ];
    TABLE
        .iter()
        .filter(|&&(bit, _)| flags.contains(bit))
        .map(|&(_, name)| name)
        .collect()
}

fn format_comptime_value(fcu: &Fcu, term: TermId) -> String {
    match fcu.pool.view(term) {
        TermData::ValInt(bi) => {
            let mut val: u128 = 0;
            for &limb in bi.limbs.iter().rev() {
                val = (val << 32) | (limb as u128);
            }
            if bi.negative && val != 0 {
                format!("-{val}")
            } else {
                format!("{val}")
            }
        }
        TermData::ValBool(b) => format!("{b}"),
        TermData::ValChar(c) => format!("{c:?}"),
        TermData::ValString(s) => format!("{:?}", fcu.pool.sym_str(s)),
        TermData::ValSymbol(s) => format!(".{}", fcu.pool.sym_str(s)),
        TermData::ValUnit => "()".to_owned(),
        TermData::ValFloat32(bits) => format!("{}", f32::from_bits(bits)),
        TermData::ValFloat64(bits) => format!("{}", f64::from_bits(bits)),
        _ => format_term(fcu, term),
    }
}

fn extract_u64_value(fcu: &Fcu, term: TermId) -> Option<u64> {
    if let TermData::ValInt(bi) = fcu.pool.view(term) {
        if bi.negative {
            return None;
        }
        let mut val: u128 = 0;
        for &limb in bi.limbs.iter().rev() {
            val = (val << 32) | (limb as u128);
        }
        return u64::try_from(val).ok();
    }
    None
}

fn resolve_single_source_entry(input: &Path, overlays: &FileOverlays) -> Result<PathBuf, String> {
    let norm = normalize_path(input);
    if norm.is_file() || overlays.get(&norm).is_some() || overlays.get(input).is_some() {
        return Ok(norm);
    }
    if norm.is_dir() {
        for cand in ["src/lib.fl", "src/main.fl", "lib.fl", "main.fl"] {
            let p = normalize_path(&norm.join(cand));
            if p.is_file() || overlays.get(&p).is_some() {
                return Ok(p);
            }
        }
    }
    Err(format!(
        "cannot locate Flurry source file for '{}'",
        input.display()
    ))
}

fn span_to_1based_line(
    line_idx: &LineIndex,
    src: &str,
    base: BytePos,
    span: Span,
) -> Option<usize> {
    if span == rustc_span::DUMMY_SP || span.lo().0 < base.0 {
        return None;
    }
    let off = (span.lo().0 - base.0) as usize;
    if off <= src.len() {
        Some(line_idx.offset_to_position(src, off).line as usize + 1)
    } else {
        None
    }
}

fn extract_expanded_top_item(
    ast: &Ast,
    node: NodeIndex,
    src: &str,
    base: BytePos,
) -> Option<(String, &'static str, Vec<String>, (usize, usize))> {
    let (_, outer_span, _) = ast.get_node(node)?;
    if outer_span == rustc_span::DUMMY_SP || outer_span.lo().0 < base.0 {
        return None;
    }
    let lo = (outer_span.lo().0 - base.0) as usize;
    let hi = (outer_span.hi().0 - base.0) as usize;
    if hi > src.len() || hi < lo {
        return None;
    }

    let mut attrs = Vec::new();
    let mut cur = node;
    loop {
        let (kind, _, children) = ast.get_node(cur)?;
        match kind {
            NodeKind::Pub | NodeKind::Private if children.len() == 1 => cur = children[0],
            NodeKind::Attribute if children.len() == 2 => {
                if let Some(sp) = ast.get_span(children[0]) {
                    if sp.lo().0 >= base.0 {
                        let alo = (sp.lo().0 - base.0) as usize;
                        let ahi = (sp.hi().0 - base.0) as usize;
                        if let Some(raw) = src.get(alo..ahi) {
                            let t = raw.trim();
                            attrs.push(if t.starts_with('^') {
                                t.to_owned()
                            } else {
                                format!("^{t}")
                            });
                        }
                    }
                }
                cur = children[1];
            }
            NodeKind::AttributeSetTrue if children.len() == 2 => cur = children[1],
            _ => break,
        }
    }

    let (kind, _, children) = ast.get_node(cur)?;
    let kind_str = match kind {
        NodeKind::Function | NodeKind::NormalFormHeadDef => "fn",
        NodeKind::StructDef => "struct",
        NodeKind::EnumDef => "enum",
        NodeKind::UnionDef => "union",
        NodeKind::TraitDef => "trait",
        NodeKind::ImplDef
        | NodeKind::NamedImplDef
        | NodeKind::ImplTraitDef
        | NodeKind::NegImplTraitDef
        | NodeKind::NamedImplTraitDef => "impl",
        NodeKind::TypealiasDef => "typealias",
        NodeKind::NewtypeDef => "newtype",
        NodeKind::ConstDef => "const",
        NodeKind::StaticDef => "static",
        NodeKind::StaticVarDef => "static var",
        NodeKind::ModuleDef | NodeKind::ModStatement => "module",
        NodeKind::AlgebraicEffect | NodeKind::EffectEnumDef => "effect",
        NodeKind::DeriveDef | NodeKind::NamedDeriveDef => "derive",
        NodeKind::TestDef => "test",
        _ => "item",
    };

    let name = children
        .first()
        .copied()
        .and_then(|c| ast.decode_id_symbol(c).map(|s| s.as_str().to_owned()))
        .unwrap_or_else(|| {
            src.get(lo..hi)
                .and_then(|s| s.lines().next())
                .unwrap_or("<item>")
                .trim()
                .to_owned()
        });

    Some((name, kind_str, attrs, (lo, hi)))
}

fn try_format_flurry_snippet(raw: &str) -> String {
    let config = fmt::FormatConfig::default();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fmt::format_source(raw, "<expanded>", &config, false)
    }));
    match res {
        Ok(Ok(r)) => r.formatted,
        _ => raw.to_owned(),
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("cannot create dir '{}': {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("cannot scan '{}': {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ft.is_file() {
            fs::copy(entry.path(), &target).map_err(|e| format!("cannot copy file: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::query::create_oneshot_analyzer;

    #[test]
    fn filters_llvm_ir_with_fl3_mangled_names_and_max_lines() {
        let ir = r#"
define i32 @_FL3N4math3addE(i32 %a, i32 %b) {
entry:
  %sum = add i32 %a, %b
  ret i32 %sum
}

define i32 @_FL3N4math3subE(i32 %a, i32 %b) {
entry:
  %diff = sub i32 %a, %b
  ret i32 %diff
}
"#;
        let (sliced, truncated) = filter_dump_by_item("llvm", ir, Some("math.add"), None);
        assert!(!truncated);
        assert!(sliced.contains("_FL3N4math3addE"));
        assert!(!sliced.contains("_FL3N4math3subE"));

        let (clipped, was_trunc) = filter_dump_by_item("llvm", ir, Some("math.add"), Some(2));
        assert!(was_trunc);
        assert!(clipped.contains("truncated: showing 2 of"));
    }

    #[test]
    fn expands_template_macro_source_and_reports_provenance() {
        let src = r#"
define const_val(name, val) {
    pub const $name: i32 = $val;
}

$const_val(ANSWER, 42)
"#;
        let fake_path = std::env::temp_dir().join("luna_expand_unit_test.fl");
        let mut overlays = FileOverlays::new();
        overlays.insert(&fake_path, src.to_owned());

        let expanded = expand_source(&fake_path, None, None, &overlays).expect("expand_source");
        assert_eq!(expanded.get_bool("expanded"), Some(true));
        assert!(expanded.get_i64("expansion_count").unwrap_or(0) >= 1);
        let rendered = render_expand_flurry(&expanded);
        assert!(rendered.contains("ANSWER"));
        assert!(rendered.contains("42"));
    }

    #[test]
    fn refactor_rename_supports_dry_run_and_atomic_write() {
        let dir = std::env::temp_dir().join(format!("luna-rename-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("main.fl");
        fs::write(
            &file,
            "pub fn old_fn() -> i32 { 1 }\npub fn caller() -> i32 { old_fn() }\n",
        )
        .unwrap();

        let mut analyzer = create_oneshot_analyzer(&file, None);
        let dry = refactor_rename(
            &mut analyzer,
            &file,
            1,
            9,
            "new_fn",
            true,
            &FileOverlays::new(),
        )
        .expect("dry_run rename");
        assert_eq!(dry.get_bool("dry_run"), Some(true));
        assert_eq!(dry.get_str("old_name"), Some("old_fn"));
        assert_eq!(dry.get_i64("total_edits"), Some(2));
        // Disk file untouched on dry_run!
        assert!(fs::read_to_string(&file).unwrap().contains("old_fn"));

        let applied = refactor_rename(
            &mut analyzer,
            &file,
            1,
            9,
            "new_fn",
            false,
            &FileOverlays::new(),
        )
        .expect("apply rename");
        assert_eq!(applied.get_bool("dry_run"), Some(false));
        let after = fs::read_to_string(&file).unwrap();
        assert!(!after.contains("old_fn"));
        assert!(after.contains("pub fn new_fn()"));
        assert!(after.contains("new_fn()"));

        let _ = fs::remove_dir_all(&dir);
    }
}
