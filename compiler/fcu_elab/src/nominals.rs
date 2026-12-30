//! Nominal header (`Struct` / `Enum` / `Newtype`) and target-aware physical layout elaboration
//! (`AnalUnitKind::NominalHeader` & `AnalUnitKind::NominalLayout`) directly over `Fcu` and
//! `semantic_pool::compute_layout` / `bit_packed_struct_layout` (zero `nir::Package`!).

use comptime_vm::{
    SynthFieldSpec, SynthVariantSpec, decode_nominal_fields, decode_nominal_variants,
    encode_synth_fields, encode_synth_variants,
};
use fcu::{
    AnalUnit, DeclFlags, DeclId, DeclKind, Dependee, ElabError, ElabResult, ExtraSlice,
    GlobalRuntimeOrigin, NominalHeaderData, NominalLayoutData, OptTermId, PerThread, Severity,
    TermId,
};
use fcu_tyres::encode_param_decls;
use semantic_pool::{
    FieldLookup, GlobalRuntimeDescriptor, LayoutError, LayoutWorld, NominalKind, NominalLayoutIds,
    NormalFormRole, PackedMode, Primitive, SemanticPool, Sort, SymId, TargetData, TermData,
    TermKey, VariantShape, bit_packed_struct_layout, compute_field_offset, compute_layout,
    subst_term,
};
use smallvec::SmallVec;

use crate::executor::FcuElabExecutor;
use crate::hir_repr::{OwnedItemKind, OwnedVariantKind};
use crate::sigs::{TypeEvalScope, elaborate_clauses, eval_type_expr};

/// Width of a segment that can be decoded from *every* input bit string
/// using the scalar bit conversion. Storage size alone is insufficient
/// for restricted encodings (such as Unicode scalars) or owned values.
pub(crate) fn bit_segment_width(fcu: &fcu::Fcu, ty: TermId) -> Option<u32> {
    let TermData::Primitive(p) = fcu.pool.view(ty) else {
        return None;
    };
    match p {
        Primitive::BitVec(w) => Some(w),
        Primitive::Bool => Some(1),
        Primitive::F16 | Primitive::Bf16 => Some(16),
        Primitive::F32 => Some(32),
        Primitive::F64 => Some(64),
        Primitive::Isize | Primitive::Usize => Some(fcu.target_pointer_bits as u32),
        _ => p.fixed_integer_layout().map(|(_, w)| w),
    }
}

/// Decode a closed computed segment, retaining its width including high zeros.
pub(crate) fn computed_bit_segment(
    pool: &SemanticPool,
    value: TermId,
) -> Option<pattern_automata::BitValue> {
    let TermData::ValBitVec(bits) = pool.view(value) else {
        return None;
    };
    let words = bits
        .words
        .chunks(2)
        .map(|pair| u64::from(pair[0]) | (u64::from(pair.get(1).copied().unwrap_or(0)) << 32))
        .collect();
    pattern_automata::BitValue::from_words(bits.width, words).ok()
}

/// Elaborate `AnalUnit::NominalHeader(decl)` and publish [`NominalHeaderData`] into `Fcu`.
pub fn elaborate_nominal_header(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.nominals.get(decl.0).is_some() {
        return Ok(decl.0);
    }

    let Some((file, item)) = exec.load_decl_hir(pt.fcu, decl) else {
        return Err(ElabError::MissingData(AnalUnit::nominal_header(decl)));
    };

    let item_idx = file.decl_to_item.get(&decl).copied().unwrap_or(0);
    let file_id = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);

    let self_term = pt
        .fcu
        .pool
        .intern_term(pt.tid, &TermKey::Nominal { decl, args: &[] });
    let mut scope = TypeEvalScope {
        params: Vec::new(),
        self_ty: Some(self_term),
        known_type_heads: SmallVec::new(),
        runtime_inputs: Vec::new(),
        runtime_input_tys: SmallVec::new(),
        defer_default_calls: false,
    };
    // If this nominal is nested inside a generic parent nominal or comptime function
    // (e.g. `struct Holder where T { newtype Wrapped = T; }` or
    // `pure comptime fn PairOf(T: Type) -> Type { struct Pair { first: T, second: T }; Pair }`),
    // inherit the parent's parameters into `scope.params` at indices `0..parent_params.len()`.
    if let Some(parent_decl) = pt.fcu.decls.meta(decl).and_then(|m| m.parent.get())
        && let Some((_, parent_item)) = exec.load_decl_hir(pt.fcu, parent_decl)
    {
        match &parent_item.kind {
            OwnedItemKind::Struct(ps) | OwnedItemKind::Union(ps) => {
                let (opens, fixeds) = crate::sigs::collect_effective_clauses_for_decl(
                    pt.fcu,
                    parent_decl,
                    &ps.clause_params,
                    &[],
                    0,
                );
                for oc in opens {
                    let b = pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: oc.open_index,
                            sort: oc.sort,
                        },
                    );
                    scope
                        .params
                        .push((oc.name, oc.def_id, b, oc.domain, oc.sort));
                }
                for fc in fixeds {
                    scope
                        .params
                        .push((fc.name, fc.def_id, fc.term, fc.domain, fc.sort));
                }
            }
            OwnedItemKind::Enum(pe) => {
                let (opens, fixeds) = crate::sigs::collect_effective_clauses_for_decl(
                    pt.fcu,
                    parent_decl,
                    &pe.clause_params,
                    &[],
                    0,
                );
                for oc in opens {
                    let b = pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: oc.open_index,
                            sort: oc.sort,
                        },
                    );
                    scope
                        .params
                        .push((oc.name, oc.def_id, b, oc.domain, oc.sort));
                }
                for fc in fixeds {
                    scope
                        .params
                        .push((fc.name, fc.def_id, fc.term, fc.domain, fc.sort));
                }
            }
            OwnedItemKind::Fn(pf, _) => {
                for (i, p) in pf.params.iter().enumerate() {
                    let b = pt.fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Bound {
                            depth: 0,
                            index: i as u32,
                            sort: Sort::Type,
                        },
                    );
                    scope
                        .params
                        .push((p.name.clone(), None, b, TermId::TYPE, Sort::Type));
                }
            }
            _ => {}
        }
    }

    // Evaluate definition-level Flurry attributes ONCE into a `meta.Object` (`ValRecord`)
    // before building `NominalHeaderData` so layout attributes (`__flurry_packed_mode`,
    // `__flurry_align`, `__flurry_enum_*`) and `__flurry_volatile` are driven strictly by
    // evaluated official attribute keys (zero raw source substring matching!).
    let mut evaluated_item_attr_obj: Option<TermId> = None;
    let mut packed_mode = PackedMode::None;
    let mut align_override = 0u32;
    let mut decl_is_volatile = pt
        .fcu
        .decls
        .meta(decl)
        .is_some_and(|m| m.flags.contains(DeclFlags::VOLATILE));
    if let Some(attrs) = file.item_attrs.get(&item_idx)
        && !attrs.is_empty()
    {
        crate::sigs::validate_item_attrs(exec, pt, &file, decl, item_idx, &item)?;
        let obj = eval_attr_list_to_object(exec, pt, &file, Some(decl), attrs, &scope)?;
        let (pm, ao, vol) = extract_layout_attrs_from_object(
            pt.fcu,
            AnalUnit::nominal_header(decl),
            file_id,
            item.span,
            &item.name,
            obj,
        )?;
        packed_mode = pm;
        align_override = ao;
        if vol {
            decl_is_volatile = true;
        }
        evaluated_item_attr_obj = Some(obj);
    }

    let header = match &item.kind {
        OwnedItemKind::Struct(s) => {
            let (tparams, _) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                &s.clause_params,
                &s.clause_constraints,
                &mut scope,
            )?;
            let mut fields = Vec::with_capacity(s.fields.len());
            let mut has_comptime_only_field = false;
            let file_id = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
            for (fi, f) in s.fields.iter().enumerate() {
                let name = pt.fcu.pool.intern_sym(pt.tid, &f.name);
                if fields.iter().any(|prev: &SynthFieldSpec| prev.name == name) {
                    let diag = pt.fcu.diags.emit(
                        AnalUnit::nominal_header(decl),
                        file_id,
                        f.span,
                        Severity::Error,
                        Some(2103),
                        format!("duplicate field `{}` in struct `{}`", f.name, item.name),
                    );
                    return Err(ElabError::Failed(diag));
                }
                let ty = eval_type_expr(exec, pt, &file, f.ty, &scope)?;
                crate::sigs::validate_is_type_term(
                    pt,
                    file.file_id,
                    file.expr(f.ty).span,
                    pt.active_unit,
                    ty,
                )?;
                let call_bits =
                    crate::sigs::extract_refined_call_contract_bits(exec, pt, &file, f.ty);
                if call_bits != 0 {
                    pt.fcu
                        .field_call_contracts
                        .write()
                        .insert((decl, fi as u32), call_bits);
                }
                if is_comptime_only_term(&pt.fcu.pool, ty) {
                    has_comptime_only_field = true;
                }
                fields.push(SynthFieldSpec { name, ty });
            }
            let fields_slice = encode_synth_fields(&pt.fcu.pool, pt.tid, &fields);
            let field_flags: Box<[u8]> = s
                .fields
                .iter()
                .map(|f| (f.visibility & 0x03) | if f.default.is_some() { 0x04 } else { 0 })
                .collect();
            pt.fcu
                .decls
                .nominal_field_flags
                .publish(decl.0, field_flags);

            // Register `DefaultAllocator` global runtime singleton identity if this is it!
            if pt.fcu.protocols.default_allocator_decl == Some(decl)
                || item.name == "DefaultAllocator"
            {
                let gid = pt
                    .fcu
                    .runtime_origins
                    .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
                let digest =
                    flurry_hash::Sha256::digest(b"flurry:std.mem.DefaultAllocator.default");
                let _ = pt
                    .fcu
                    .pool
                    .register_global_runtime(GlobalRuntimeDescriptor {
                        owner: decl,
                        field_path: vec![0],
                        digest,
                        label: "std.mem.DefaultAllocator.default".to_string(),
                    });
                let _ = gid;
            }

            NominalHeaderData {
                kind: DeclKind::Struct,
                packed_mode: packed_mode as u8,
                is_sized: true,
                is_comptime_only: has_comptime_only_field,
                align_override,
                type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
                fields: fields_slice,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: OptTermId::NONE,
            }
        }
        OwnedItemKind::Union(u) => {
            let (tparams, _) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                &u.clause_params,
                &u.clause_constraints,
                &mut scope,
            )?;
            let mut fields = Vec::with_capacity(u.fields.len());
            let mut has_comptime_only_field = false;
            let file_id = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);
            for f in &u.fields {
                let name = pt.fcu.pool.intern_sym(pt.tid, &f.name);
                if fields.iter().any(|prev: &SynthFieldSpec| prev.name == name) {
                    let diag = pt.fcu.diags.emit(
                        AnalUnit::nominal_header(decl),
                        file_id,
                        f.span,
                        Severity::Error,
                        Some(2103),
                        format!("duplicate field `{}` in union `{}`", f.name, item.name),
                    );
                    return Err(ElabError::Failed(diag));
                }
                let ty = eval_type_expr(exec, pt, &file, f.ty, &scope)?;
                crate::sigs::validate_is_type_term(
                    pt,
                    file.file_id,
                    file.expr(f.ty).span,
                    pt.active_unit,
                    ty,
                )?;
                if is_comptime_only_term(&pt.fcu.pool, ty) {
                    has_comptime_only_field = true;
                }
                fields.push(SynthFieldSpec { name, ty });
            }
            let fields_slice = encode_synth_fields(&pt.fcu.pool, pt.tid, &fields);
            let field_flags: Box<[u8]> = u
                .fields
                .iter()
                .map(|f| (f.visibility & 0x03) | if f.default.is_some() { 0x04 } else { 0 })
                .collect();
            pt.fcu
                .decls
                .nominal_field_flags
                .publish(decl.0, field_flags);

            NominalHeaderData {
                kind: DeclKind::Union,
                packed_mode: 0,
                is_sized: true,
                is_comptime_only: has_comptime_only_field,
                align_override,
                type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
                fields: fields_slice,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: OptTermId::NONE,
            }
        }
        OwnedItemKind::Enum(e) => {
            let (tparams, _) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                &e.clause_params,
                &e.clause_constraints,
                &mut scope,
            )?;
            let mut variants = Vec::with_capacity(e.variants.len());
            let file_id = pt.fcu.decls.meta(decl).map_or(fcu::FileId(0), |m| m.file);

            // Parse enum representation attributes (`__flurry_enum_base_type`,
            // `__flurry_enum_width`, `__flurry_enum_discrete_tag`, `__flurry_enum_dst`)
            // from the already-evaluated item attribute `Object` (`^attrs.layout.*`).
            let mut base_ty_opt: Option<TermId> = None;
            let mut explicit_width: Option<u32> = None;
            let mut has_discrete_tag = false;
            let mut has_dst = false;
            if let Some(obj) = evaluated_item_attr_obj
                && let TermData::ValRecord(entries) = pt.fcu.pool.view(obj)
            {
                let pairs: SmallVec<[(fcu::SymId, TermId); 8]> = entries.into_iter().collect();
                for (ksym, vterm) in pairs {
                    match pt.fcu.pool.sym_str(ksym) {
                        "__flurry_enum_base_type" => {
                            base_ty_opt = Some(vterm);
                        }
                        "__flurry_enum_width" => {
                            if let TermData::ValInt(big) = pt.fcu.pool.view(vterm)
                                && let Some(w) = big.to_i32()
                                && w > 0
                            {
                                explicit_width = Some(w as u32);
                            }
                        }
                        "__flurry_enum_discrete_tag" => {
                            if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                                has_discrete_tag = true;
                            }
                        }
                        "__flurry_enum_dst" => {
                            if matches!(pt.fcu.pool.view(vterm), TermData::ValBool(true)) {
                                has_dst = true;
                            }
                        }
                        _ => {}
                    }
                }
            }

            let base_is_symbol = base_ty_opt.is_some_and(|t| {
                matches!(pt.fcu.pool.view(t), TermData::Primitive(Primitive::Symbol))
            });
            if base_is_symbol && explicit_width.is_some() {
                let diag = pt.fcu.diags.emit(
                    AnalUnit::nominal_header(decl),
                    file_id,
                    item.span,
                    Severity::Error,
                    Some(2105),
                    format!(
                        "Symbol-backed enum `{}` cannot also specify `^attrs.layout.width(...)`",
                        item.name
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            let base_int_domain: Option<EnumIntDomain> = base_ty_opt
                .and_then(|t| enum_int_domain_of_term(&pt.fcu.pool, t, pt.fcu.target_pointer_bits))
                .or_else(|| {
                    (!base_is_symbol)
                        .then_some(explicit_width)
                        .flatten()
                        .filter(|&w| w > 0 && w <= 128)
                        .map(EnumIntDomain::unsigned)
                });
            let enum_bit_width: Option<u32> =
                explicit_width.or_else(|| base_int_domain.map(|d| d.bw));

            let mut seen_symbols: Vec<(String, String)> = Vec::new();
            let mut symbol_variant_codes: Vec<fcu::SymId> = Vec::new();
            let mut pattern_variant_meta: Vec<(String, fcu::SourceSpan)> = Vec::new();
            let mut pattern_variant_specs: Vec<fcu::PatternEnumVariantSpec> = Vec::new();
            let mut has_pattern_variants = false;

            for v in &e.variants {
                let vname = pt.fcu.pool.intern_sym(pt.tid, &v.name);
                if variants
                    .iter()
                    .any(|prev: &SynthVariantSpec| prev.name == vname)
                {
                    let diag = pt.fcu.diags.emit(
                        AnalUnit::nominal_header(decl),
                        file_id,
                        v.span,
                        Severity::Error,
                        Some(2104),
                        format!("duplicate variant `{}` in enum `{}`", v.name, item.name),
                    );
                    return Err(ElabError::Failed(diag));
                }
                let (shape, fields) = match &v.kind {
                    OwnedVariantKind::Unit => {
                        if base_is_symbol {
                            symbol_variant_codes.push(vname);
                        }
                        (VariantShape::Unit, Vec::new())
                    }
                    OwnedVariantKind::Const(cexpr) => {
                        let eff = match &file.expr(*cexpr).kind {
                            crate::hir_repr::OwnedExprKind::LiteralConversion {
                                literal, ..
                            } => *literal,
                            _ => *cexpr,
                        };
                        if base_is_symbol {
                            let sym_opt: Option<String> = match &file.expr(eff).kind {
                                crate::hir_repr::OwnedExprKind::Lit(
                                    crate::hir_repr::OwnedLit::Symbol(sym_str),
                                ) => Some(sym_str.clone()),
                                _ => eval_type_expr(exec, pt, &file, eff, &scope)
                                    .ok()
                                    .or_else(|| {
                                        (eff != *cexpr)
                                            .then(|| {
                                                eval_type_expr(exec, pt, &file, *cexpr, &scope).ok()
                                            })
                                            .flatten()
                                    })
                                    .and_then(|val_term| match pt.fcu.pool.view(val_term) {
                                        TermData::ValSymbol(sym) => {
                                            Some(pt.fcu.pool.sym_str(sym).to_string())
                                        }
                                        _ => None,
                                    }),
                            };
                            if let Some(sym_str) = sym_opt {
                                if let Some((_, prev_v)) =
                                    seen_symbols.iter().find(|(s, _)| s == &sym_str)
                                {
                                    let diag = pt.fcu.diags.emit(
                                        AnalUnit::nominal_header(decl),
                                        file_id,
                                        v.span,
                                        Severity::Error,
                                        Some(2105),
                                        format!(
                                            "duplicate Symbol encoding `.{sym_str}` on variant `{}` (already used by `{prev_v}`)",
                                            v.name
                                        ),
                                    );
                                    return Err(ElabError::Failed(diag));
                                }
                                let code_sym = pt.fcu.pool.intern_sym(pt.tid, &sym_str);
                                symbol_variant_codes.push(code_sym);
                                seen_symbols.push((sym_str, v.name.clone()));
                            } else {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "explicit Symbol encoding for variant `{}` must evaluate to a `Symbol` constant",
                                        v.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                        } else {
                            let Some(dom) = base_int_domain else {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "explicit discriminant on enum variant `{}` requires `^attrs.layout.base_type(...)` or `^attrs.layout.width(...)`",
                                        v.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            };
                            let bw = dom.bw;
                            let (parsed_val, explicit_bv_width) =
                                extract_const_enum_int129(exec, pt, &file, *cexpr, &scope);
                            let Some(val) = parsed_val else {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "explicit value for variant `{}` must evaluate to an integer or `BitVec` constant",
                                        v.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            };
                            if let Some(ebw) = explicit_bv_width
                                && ebw > bw
                            {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "explicit `BitVec` value for variant `{}` has width {ebw} bits, exceeding `.base_type` width {bw} bits",
                                        v.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            if val < dom.lo || val > dom.hi {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "explicit value `{val}` for variant `{}` is out of range for `.base_type` ({}..={})",
                                        v.name, dom.lo, dom.hi
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            let full_mask = dom.width_mask();
                            let masked = val.to_bits(bw);
                            pattern_variant_meta.push((v.name.clone(), v.span));
                            pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                bit_width: bw,
                                fixed_mask: full_mask,
                                fixed_value: masked,
                                ranges: Vec::new(),
                                fields: Vec::new(),
                            });
                        }
                        (VariantShape::Unit, Vec::new())
                    }
                    OwnedVariantKind::Pattern(pat_id) => {
                        has_pattern_variants = true;
                        let mut fs = Vec::new();
                        let mut pe_fields = Vec::new();
                        let mut fixed_mask: u128 = 0;
                        let mut fixed_value: u128 = 0;
                        if base_is_symbol
                            && let crate::hir_repr::OwnedPatternKind::Const(pexpr)
                            | crate::hir_repr::OwnedPatternKind::Comptime(pexpr) =
                                &file.pat(*pat_id).kind
                        {
                            let sym_opt: Option<String> = match &file.expr(*pexpr).kind {
                                crate::hir_repr::OwnedExprKind::Lit(
                                    crate::hir_repr::OwnedLit::Symbol(sym_str),
                                ) => Some(sym_str.clone()),
                                _ => eval_type_expr(exec, pt, &file, *pexpr, &scope)
                                    .ok()
                                    .and_then(|val_term| match pt.fcu.pool.view(val_term) {
                                        TermData::ValSymbol(sym) => {
                                            Some(pt.fcu.pool.sym_str(sym).to_string())
                                        }
                                        _ => None,
                                    }),
                            };
                            if let Some(sym_str) = sym_opt {
                                if let Some((_, prev_v)) =
                                    seen_symbols.iter().find(|(s, _)| s == &sym_str)
                                {
                                    let diag = pt.fcu.diags.emit(
                                        AnalUnit::nominal_header(decl),
                                        file_id,
                                        v.span,
                                        Severity::Error,
                                        Some(2105),
                                        format!(
                                            "duplicate Symbol encoding `.{sym_str}` on variant `{}` (already used by `{prev_v}`)",
                                            v.name
                                        ),
                                    );
                                    return Err(ElabError::Failed(diag));
                                }
                                let code_sym = pt.fcu.pool.intern_sym(pt.tid, &sym_str);
                                symbol_variant_codes.push(code_sym);
                                seen_symbols.push((sym_str, v.name.clone()));
                            } else {
                                symbol_variant_codes.push(vname);
                            }
                        } else if base_is_symbol {
                            symbol_variant_codes.push(vname);
                        }
                        let (outer_bitvec_bind, bitvec_pat_id) = match &file.pat(*pat_id).kind {
                            crate::hir_repr::OwnedPatternKind::Binding {
                                name,
                                sub: Some(inner),
                                ..
                            } if matches!(
                                file.pat(*inner).kind,
                                crate::hir_repr::OwnedPatternKind::BitVec { .. }
                            ) =>
                            {
                                (Some(name.clone()), *inner)
                            }
                            _ => (None, *pat_id),
                        };
                        if let crate::hir_repr::OwnedPatternKind::BitVec { radix, segments } =
                            &file.pat(bitvec_pat_id).kind
                        {
                            let bits_per_digit: u32 = match *radix {
                                2 => 1,
                                8 => 3,
                                16 => 4,
                                _ => 1,
                            };
                            // First pass: evaluate segment widths & field metadata.
                            enum SegInfo {
                                Lit(u32, u128, u128), // (width, mask, val)
                                Field(String, TermId, u32),
                            }
                            let mut seg_infos = Vec::with_capacity(segments.len());
                            let mut total_bits = 0u32;
                            let pattern_error = |span, message: String| {
                                ElabError::Failed(pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    span,
                                    Severity::Error,
                                    Some(2105),
                                    message,
                                ))
                            };
                            let overflow =
                                || pattern_error(v.span, "pattern enum width overflow".into());
                            for seg in segments {
                                match seg {
                                    crate::hir_repr::OwnedBitSegment::Literal {
                                        spelling, ..
                                    } => {
                                        // AST lowering has already removed the radix prefix.
                                        let stripped = spelling.as_str();
                                        let mut sw = 0u32;
                                        let mut sm = 0u128;
                                        let mut sv = 0u128;
                                        let dmask = (1u128 << bits_per_digit) - 1;
                                        for ch in stripped.chars() {
                                            if ch == '_' {
                                                continue;
                                            }
                                            if matches!(ch, 'x' | 'X' | '?') {
                                                sm <<= bits_per_digit;
                                                sv <<= bits_per_digit;
                                                sw = sw
                                                    .checked_add(bits_per_digit)
                                                    .ok_or_else(overflow)?;
                                            } else if let Some(d) = ch.to_digit(*radix) {
                                                sm = (sm << bits_per_digit) | dmask;
                                                sv = (sv << bits_per_digit) | (d as u128);
                                                sw = sw
                                                    .checked_add(bits_per_digit)
                                                    .ok_or_else(overflow)?;
                                            } else {
                                                return Err(pattern_error(
                                                    v.span,
                                                    format!(
                                                        "invalid base-{radix} bit pattern digit `{ch}`"
                                                    ),
                                                ));
                                            }
                                        }
                                        total_bits =
                                            total_bits.checked_add(sw).ok_or_else(overflow)?;
                                        seg_infos.push(SegInfo::Lit(sw, sm, sv));
                                    }
                                    crate::hir_repr::OwnedBitSegment::Typed {
                                        pat: sub_p,
                                        ty: ty_e,
                                    } => {
                                        let fty = eval_type_expr(exec, pt, &file, *ty_e, &scope)?;
                                        let Some(fw) = bit_segment_width(pt.fcu, fty) else {
                                            let name =
                                                crate::type_display::format_term(pt.fcu, fty);
                                            return Err(pattern_error(
                                                file.expr(*ty_e).span,
                                                format!(
                                                    "cannot decode a bit segment as `{name}`: expected a fixed-width type accepting every bit pattern"
                                                ),
                                            ));
                                        };
                                        total_bits =
                                            total_bits.checked_add(fw).ok_or_else(overflow)?;
                                        match &file.pat(*sub_p).kind {
                                            crate::hir_repr::OwnedPatternKind::Wild => {
                                                // Wildcard typed bit segment contributes unconstrained bits with no emitted binding.
                                                seg_infos.push(SegInfo::Lit(fw, 0, 0));
                                            }
                                            crate::hir_repr::OwnedPatternKind::Binding {
                                                name,
                                                ..
                                            } => {
                                                seg_infos.push(SegInfo::Field(
                                                    name.clone(),
                                                    fty,
                                                    fw,
                                                ));
                                            }
                                            _ => {
                                                let fname = format!("_{}", seg_infos.len());
                                                seg_infos.push(SegInfo::Field(fname, fty, fw));
                                            }
                                        }
                                    }
                                    crate::hir_repr::OwnedBitSegment::Computed(expr) => {
                                        let value = eval_type_expr(exec, pt, &file, *expr, &scope)?;
                                        let bits = computed_bit_segment(&pt.fcu.pool,value)
                                            .ok_or_else(|| pattern_error(file.expr(*expr).span,"computed bit segment requires a comptime BitVec value of known width".into()))?;
                                        let raw = bits.to_u128().ok_or_else(|| {
                                            pattern_error(
                                                file.expr(*expr).span,
                                                "computed enum segment exceeds the 128-bit mask"
                                                    .into(),
                                            )
                                        })?;
                                        let width = bits.width();
                                        let mask = if width == 128 {
                                            u128::MAX
                                        } else {
                                            (1u128 << width) - 1
                                        };
                                        total_bits =
                                            total_bits.checked_add(width).ok_or_else(overflow)?;
                                        seg_infos.push(SegInfo::Lit(width, mask, raw));
                                    }
                                }
                            }
                            if let Some(exp_w) = enum_bit_width {
                                if has_dst {
                                    if total_bits == 0 || exp_w == 0 || total_bits % exp_w != 0 {
                                        let diag = pt.fcu.diags.emit(
                                            AnalUnit::nominal_header(decl),
                                            file_id,
                                            v.span,
                                            Severity::Error,
                                            Some(2105),
                                            format!(
                                                "DST pattern enum variant `{}` has width {} bits, which must be a non-zero multiple of base width {} bits",
                                                v.name, total_bits, exp_w
                                            ),
                                        );
                                        return Err(ElabError::Failed(diag));
                                    }
                                } else if total_bits != exp_w {
                                    let diag = pt.fcu.diags.emit(
                                        AnalUnit::nominal_header(decl),
                                        file_id,
                                        v.span,
                                        Severity::Error,
                                        Some(2105),
                                        format!(
                                            "pattern enum variant `{}` has width {} bits, expected {} bits",
                                            v.name, total_bits, exp_w
                                        ),
                                    );
                                    return Err(ElabError::Failed(diag));
                                }
                            }
                            // Second pass: assign MSB-to-LSB bit offsets.
                            let mut cur_bit = total_bits;
                            for si in seg_infos {
                                match si {
                                    SegInfo::Lit(sw, sm, sv) => {
                                        cur_bit = cur_bit.saturating_sub(sw);
                                        if cur_bit < 128 {
                                            fixed_mask |= sm << cur_bit;
                                            fixed_value |= sv << cur_bit;
                                        }
                                    }
                                    SegInfo::Field(fname, fty, fw) => {
                                        cur_bit = cur_bit.saturating_sub(fw);
                                        let fsym = pt.fcu.pool.intern_sym(pt.tid, &fname);
                                        fs.push(SynthFieldSpec {
                                            name: fsym,
                                            ty: fty,
                                        });
                                        pe_fields.push(fcu::PatternEnumFieldSpec {
                                            name: fsym,
                                            bit_start: cur_bit,
                                            bit_width: fw,
                                            ty: fty,
                                        });
                                    }
                                }
                            }
                            let full_mask = if total_bits >= 128 {
                                u128::MAX
                            } else if total_bits == 0 {
                                0
                            } else {
                                (1u128 << total_bits) - 1
                            };
                            let is_singleton =
                                !has_dst && total_bits <= 128 && fixed_mask == full_mask;
                            let payload_ty = base_ty_opt.unwrap_or_else(|| {
                                pt.fcu.pool.intern_term(
                                    pt.tid,
                                    &TermKey::Primitive(Primitive::BitVec(total_bits)),
                                )
                            });
                            pattern_variant_meta.push((v.name.clone(), v.span));
                            if let Some(bname) = outer_bitvec_bind {
                                if has_dst {
                                    return Err(pattern_error(
                                        v.span,
                                        format!(
                                            "variable-width (`^attrs.layout.dst`) enum variant `{}` cannot bind the whole bitvec with `as`",
                                            v.name
                                        ),
                                    ));
                                }
                                if !fs.is_empty() {
                                    return Err(pattern_error(
                                        v.span,
                                        format!(
                                            "enum variant `{}` cannot combine an outer `as {bname}` binding with inner bit-segment bindings",
                                            v.name
                                        ),
                                    ));
                                }
                                let fsym = pt.fcu.pool.intern_sym(pt.tid, &bname);
                                fs.push(SynthFieldSpec {
                                    name: fsym,
                                    ty: payload_ty,
                                });
                                pe_fields.push(fcu::PatternEnumFieldSpec {
                                    name: fsym,
                                    bit_start: 0,
                                    bit_width: total_bits,
                                    ty: payload_ty,
                                });
                                pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                    bit_width: total_bits,
                                    fixed_mask,
                                    fixed_value,
                                    ranges: Vec::new(),
                                    fields: pe_fields,
                                });
                                (VariantShape::Struct, fs)
                            } else if !fs.is_empty() {
                                pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                    bit_width: total_bits,
                                    fixed_mask,
                                    fixed_value,
                                    ranges: Vec::new(),
                                    fields: pe_fields,
                                });
                                (VariantShape::Struct, fs)
                            } else if is_singleton || has_dst {
                                pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                    bit_width: total_bits,
                                    fixed_mask,
                                    fixed_value,
                                    ranges: Vec::new(),
                                    fields: Vec::new(),
                                });
                                (VariantShape::Unit, Vec::new())
                            } else {
                                // Multi-element bitvec pattern with no emitted bindings -> 1-element tuple of base_type.
                                let fsym = pt.fcu.pool.intern_sym(pt.tid, "0");
                                fs.push(SynthFieldSpec {
                                    name: fsym,
                                    ty: payload_ty,
                                });
                                pe_fields.push(fcu::PatternEnumFieldSpec {
                                    name: fsym,
                                    bit_start: 0,
                                    bit_width: total_bits,
                                    ty: payload_ty,
                                });
                                pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                    bit_width: total_bits,
                                    fixed_mask,
                                    fixed_value,
                                    ranges: Vec::new(),
                                    fields: pe_fields,
                                });
                                (VariantShape::Tuple, fs)
                            }
                        } else if !base_is_symbol {
                            let Some(dom) = base_int_domain else {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "pattern encoding on enum variant `{}` requires `^attrs.layout.base_type(...)` or `^attrs.layout.width(...)`",
                                        v.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            };
                            if has_dst {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "variable-width (`^attrs.layout.dst`) enum variant `{}` must use a bitvec pattern",
                                        v.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            let mut binding_name: Option<String> = None;
                            let ranges = eval_enum_int_pattern(
                                exec,
                                pt,
                                decl,
                                file_id,
                                &file,
                                *pat_id,
                                &scope,
                                dom,
                                &v.name,
                                v.span,
                                &mut binding_name,
                            )?;
                            if ranges.is_empty() {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    v.span,
                                    Severity::Error,
                                    Some(2105),
                                    format!(
                                        "pattern for enum variant `{}` matches no valid values in `.base_type` ({}..={})",
                                        v.name, dom.lo, dom.hi
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            let is_single_val = ranges.len() == 1 && ranges[0].0 == ranges[0].1;
                            let payload_ty = base_ty_opt.unwrap_or_else(|| {
                                pt.fcu.pool.intern_term(
                                    pt.tid,
                                    &TermKey::Primitive(Primitive::BitVec(dom.bw)),
                                )
                            });
                            pattern_variant_meta.push((v.name.clone(), v.span));
                            if let Some(bname) = binding_name {
                                let fsym = pt.fcu.pool.intern_sym(pt.tid, &bname);
                                fs.push(SynthFieldSpec {
                                    name: fsym,
                                    ty: payload_ty,
                                });
                                pe_fields.push(fcu::PatternEnumFieldSpec {
                                    name: fsym,
                                    bit_start: 0,
                                    bit_width: dom.bw,
                                    ty: payload_ty,
                                });
                                pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                    bit_width: dom.bw,
                                    fixed_mask: 0,
                                    fixed_value: 0,
                                    ranges,
                                    fields: pe_fields,
                                });
                                (VariantShape::Struct, fs)
                            } else if is_single_val {
                                pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                    bit_width: dom.bw,
                                    fixed_mask: dom.width_mask(),
                                    fixed_value: ranges[0].0,
                                    ranges: Vec::new(),
                                    fields: Vec::new(),
                                });
                                (VariantShape::Unit, Vec::new())
                            } else {
                                let fsym = pt.fcu.pool.intern_sym(pt.tid, "0");
                                fs.push(SynthFieldSpec {
                                    name: fsym,
                                    ty: payload_ty,
                                });
                                pe_fields.push(fcu::PatternEnumFieldSpec {
                                    name: fsym,
                                    bit_start: 0,
                                    bit_width: dom.bw,
                                    ty: payload_ty,
                                });
                                pattern_variant_specs.push(fcu::PatternEnumVariantSpec {
                                    bit_width: dom.bw,
                                    fixed_mask: 0,
                                    fixed_value: 0,
                                    ranges,
                                    fields: pe_fields,
                                });
                                (VariantShape::Tuple, fs)
                            }
                        } else {
                            (VariantShape::Unit, Vec::new())
                        }
                    }
                    OwnedVariantKind::Tuple(exprs) => {
                        let mut fs = Vec::with_capacity(exprs.len());
                        for (idx, &ex) in exprs.iter().enumerate() {
                            let fname = pt.fcu.pool.intern_sym(pt.tid, &idx.to_string());
                            let fty = eval_type_expr(exec, pt, &file, ex, &scope)?;
                            fs.push(SynthFieldSpec {
                                name: fname,
                                ty: fty,
                            });
                        }
                        (VariantShape::Tuple, fs)
                    }
                    OwnedVariantKind::Struct(sfields) => {
                        let mut fs = Vec::with_capacity(sfields.len());
                        for f in sfields {
                            let fname = pt.fcu.pool.intern_sym(pt.tid, &f.name);
                            if fs.iter().any(|prev: &SynthFieldSpec| prev.name == fname) {
                                let diag = pt.fcu.diags.emit(
                                    AnalUnit::nominal_header(decl),
                                    file_id,
                                    f.span,
                                    Severity::Error,
                                    Some(2103),
                                    format!(
                                        "duplicate field `{}` in variant `{}.{}`",
                                        f.name, item.name, v.name
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                            let fty = eval_type_expr(exec, pt, &file, f.ty, &scope)?;
                            fs.push(SynthFieldSpec {
                                name: fname,
                                ty: fty,
                            });
                        }
                        (VariantShape::Struct, fs)
                    }
                };
                variants.push(SynthVariantSpec {
                    name: vname,
                    shape,
                    fields: fields.into(),
                });
            }
            // Pairwise overlap check across explicit, bitvec, and integer-range pattern encodings.
            if let Some(bw) = enum_bit_width {
                for i in 0..pattern_variant_specs.len() {
                    for j in (i + 1)..pattern_variant_specs.len() {
                        if pattern_variant_specs[i].overlaps_with(
                            &pattern_variant_specs[j],
                            bw,
                            has_dst,
                        ) {
                            let (ref n1, _) = pattern_variant_meta[i];
                            let (ref n2, s2) = pattern_variant_meta[j];
                            let diag = pt.fcu.diags.emit(
                                AnalUnit::nominal_header(decl),
                                file_id,
                                s2,
                                Severity::Error,
                                Some(2105),
                                format!(
                                    "enum variant `{n2}` bit pattern overlaps with variant `{n1}`"
                                ),
                            );
                            return Err(ElabError::Failed(diag));
                        }
                    }
                }
            }
            if !pattern_variant_specs.is_empty() && pattern_variant_specs.len() != variants.len() {
                let diag = pt.fcu.diags.emit(
                    AnalUnit::nominal_header(decl),
                    file_id,
                    item.span,
                    Severity::Error,
                    Some(2105),
                    format!(
                        "enum `{}` mixes explicit/pattern encodings with unencoded variants; every variant must specify an encoding",
                        item.name
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            // Per `docs/comptime/official-attribute-keys.md:24` & Issue `#0246`:
            // `^attrs.layout.base_type(T)` applies to pattern / discrete-tag (or Symbol) enums
            // and cannot be silently ignored on ordinary tagged data-carrying enums.
            if base_ty_opt.is_some()
                && pattern_variant_specs.is_empty()
                && !base_is_symbol
                && variants.iter().any(|v| !v.fields.is_empty())
            {
                let diag = pt.fcu.diags.emit(
                    AnalUnit::nominal_header(decl),
                    file_id,
                    item.span,
                    Severity::Error,
                    Some(2105),
                    format!(
                        "`^attrs.layout.base_type(...)` on enum `{}` is only valid for pattern or discrete-tag enums, not ordinary tagged data-carrying enums",
                        item.name
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
            if base_is_symbol && symbol_variant_codes.len() == variants.len() {
                pt.fcu
                    .symbol_enums
                    .write()
                    .insert(decl, symbol_variant_codes);
            }
            if (has_pattern_variants || has_discrete_tag || !pattern_variant_specs.is_empty())
                && !pattern_variant_specs.is_empty()
                && pattern_variant_specs.len() == variants.len()
                && let Some(bw) = enum_bit_width
            {
                pt.fcu.pattern_enums.write().insert(
                    decl,
                    fcu::PatternEnumLayout {
                        bit_width: bw,
                        is_dst: has_dst,
                        variants: pattern_variant_specs,
                    },
                );
            }
            let variants_slice = encode_synth_variants(&pt.fcu.pool, pt.tid, &variants);
            NominalHeaderData {
                kind: DeclKind::Enum,
                packed_mode: packed_mode as u8,
                is_sized: !has_dst,
                is_comptime_only: e.is_intrinsic,
                align_override,
                type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
                fields: ExtraSlice::EMPTY,
                variants: variants_slice,
                nf_result_ty: OptTermId::NONE,
            }
        }
        OwnedItemKind::Newtype {
            repr,
            clause_params,
            clause_constraints,
        } => {
            let (tparams, _) = elaborate_clauses(
                exec,
                pt,
                &file,
                decl,
                clause_params,
                clause_constraints,
                &mut scope,
            )?;
            let inner_ty = eval_type_expr(exec, pt, &file, *repr, &scope)?;
            let inner_name = pt.fcu.pool.intern_sym(pt.tid, "0");
            let fields_slice = encode_synth_fields(
                &pt.fcu.pool,
                pt.tid,
                &[SynthFieldSpec {
                    name: inner_name,
                    ty: inner_ty,
                }],
            );
            NominalHeaderData {
                kind: DeclKind::Newtype,
                packed_mode: packed_mode as u8,
                is_sized: true,
                is_comptime_only: is_comptime_only_term(&pt.fcu.pool, inner_ty),
                align_override,
                type_params: encode_param_decls(&pt.fcu.pool, pt.tid, &tparams),
                fields: fields_slice,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: OptTermId::NONE,
            }
        }
        _ => {
            let kind = pt
                .fcu
                .decls
                .meta(decl)
                .map_or(DeclKind::NormalFormHead, |m| m.kind);
            NominalHeaderData {
                kind,
                packed_mode: 0,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields: ExtraSlice::EMPTY,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: OptTermId::NONE,
            }
        }
    };

    pt.fcu.decls.nominals.publish(decl.0, header);

    // Publish evaluated attribute `Object` snapshots and per-member source spans on
    // `ComptimeServices` so `T'attribute`, `struct_field_attributes(T)`, `struct_field_spans(T)`,
    // `enum_variant_attributes(T)`, `enum_variant_spans(T)`, `enum_variant_field_spans(T)`, and
    // backend volatile lowering all observe authoritative evaluated attribute values and real spans!
    let mut volatile_fields: Vec<u32> = Vec::new();
    let mut field_aligns: Vec<u32> = Vec::new();
    let is_builtin_pkg = pt
        .fcu
        .protocols
        .builtin_implementation_packages
        .contains(&file.pkg);

    if let Some(obj) = evaluated_item_attr_obj {
        exec.comptime_services.register_decl_attr_object(decl, obj);
    }
    match &item.kind {
        OwnedItemKind::Struct(s) | OwnedItemKind::Union(s) => {
            let mut objs = Vec::with_capacity(s.fields.len());
            let mut field_spans = Vec::with_capacity(s.fields.len());
            let mut field_defaults: Vec<Option<TermId>> = Vec::with_capacity(s.fields.len());
            let mut any_default = false;
            let raw_field_words: Vec<u32> = pt.fcu.pool.extra_slice(header.fields).to_vec();
            let mut any_nonempty = false;
            for (fi, f) in s.fields.iter().enumerate() {
                field_spans.push((file_id, f.span));
                let fty = raw_field_words
                    .get(fi * 2 + 1)
                    .copied()
                    .map(TermId)
                    .unwrap_or(TermId::ANY_TYPE);
                let def_val_opt = f.default.and_then(|def_expr| {
                    let eff_def = match &file.expr(def_expr).kind {
                        crate::hir_repr::OwnedExprKind::LiteralConversion { literal, .. } => {
                            *literal
                        }
                        _ => def_expr,
                    };
                    match &file.expr(eff_def).kind {
                        crate::hir_repr::OwnedExprKind::Null => {
                            let opt_ty = match pt.fcu.pool.view(fty) {
                                TermData::Optional(_) => fty,
                                _ => pt.fcu.pool.intern_term(pt.tid, &TermKey::Optional(fty)),
                            };
                            Some(pt.fcu.pool.intern_term(
                                pt.tid,
                                &TermKey::ValOptional {
                                    ty: opt_ty,
                                    value: None,
                                },
                            ))
                        }
                        crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Symbol(
                            sym_str,
                        )) => {
                            let target_ty = match pt.fcu.pool.view(fty) {
                                TermData::Optional(inner) => inner,
                                _ => fty,
                            };
                            let sym_val = {
                                let sym = pt.fcu.pool.intern_sym(pt.tid, sym_str);
                                if let TermData::Nominal { decl: edecl, .. } =
                                    pt.fcu.pool.view(target_ty)
                                    && let Ok(ehdr) = pt.ensure_nominal_header(edecl, exec).copied()
                                    && matches!(ehdr.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
                                {
                                    let evs = comptime_vm::decode_nominal_variants(
                                        &pt.fcu.pool,
                                        ehdr.variants,
                                    );
                                    if let Some((vi, _)) = evs
                                        .iter()
                                        .enumerate()
                                        .find(|(_, ev)| ev.name == sym && ev.fields.is_empty())
                                    {
                                        pt.fcu.pool.intern_term(
                                            pt.tid,
                                            &TermKey::ValNominal {
                                                ty: target_ty,
                                                variant: Some(vi as u32),
                                                fields: &[],
                                            },
                                        )
                                    } else {
                                        pt.fcu.pool.intern_term(pt.tid, &TermKey::ValSymbol(sym))
                                    }
                                } else {
                                    pt.fcu.pool.intern_term(pt.tid, &TermKey::ValSymbol(sym))
                                }
                            };
                            if matches!(pt.fcu.pool.view(fty), TermData::Optional(_)) {
                                Some(pt.fcu.pool.intern_term(
                                    pt.tid,
                                    &TermKey::ValOptional {
                                        ty: fty,
                                        value: Some(sym_val),
                                    },
                                ))
                            } else {
                                Some(sym_val)
                            }
                        }
                        _ => eval_type_expr(exec, pt, &file, eff_def, &scope)
                            .ok()
                            .filter(|&v| v != TermId::ANY_TYPE)
                            .map(|v| {
                                if matches!(pt.fcu.pool.view(fty), TermData::Optional(_))
                                    && !matches!(pt.fcu.pool.view(v), TermData::ValOptional { .. })
                                {
                                    pt.fcu.pool.intern_term(
                                        pt.tid,
                                        &TermKey::ValOptional {
                                            ty: fty,
                                            value: Some(v),
                                        },
                                    )
                                } else {
                                    v
                                }
                            }),
                    }
                });
                if def_val_opt.is_some() {
                    any_default = true;
                }
                field_defaults.push(def_val_opt);
                if let Some(attrs) = file.member_attrs.get(&(item.owner_raw, f.local_id)) {
                    if !attrs.is_empty() {
                        any_nonempty = true;
                        validate_member_volatile_attrs(
                            pt.fcu,
                            AnalUnit::nominal_header(decl),
                            file_id,
                            &file,
                            attrs,
                            is_builtin_pkg,
                        )?;
                        let fobj = eval_attr_list_to_object(exec, pt, &file, None, attrs, &scope)?;
                        if attr_object_has_true_bool(&pt.fcu.pool, fobj, "__flurry_volatile") {
                            volatile_fields.push(fi as u32);
                        }
                        if let Some(falign) = extract_field_align_override(
                            pt.fcu,
                            AnalUnit::nominal_header(decl),
                            file_id,
                            f.span,
                            &f.name,
                            fobj,
                        )? {
                            field_aligns.push(fi as u32);
                            field_aligns.push(falign);
                        }
                        objs.push(fobj);
                        continue;
                    }
                }
                objs.push(pt.fcu.pool.intern_term(pt.tid, &TermKey::ValRecord(&[])));
            }
            if !field_spans.is_empty() {
                exec.comptime_services
                    .register_member_spans(decl, field_spans);
            }
            if any_nonempty || !objs.is_empty() {
                exec.comptime_services
                    .register_member_attr_objects(decl, objs);
            }
            if any_default {
                pt.fcu
                    .member_default_values
                    .write()
                    .insert(decl, field_defaults.clone());
                exec.comptime_services
                    .register_member_default_values(decl, field_defaults);
            }
        }
        OwnedItemKind::Enum(e) => {
            let mut objs = Vec::with_capacity(e.variants.len());
            let mut variant_spans = Vec::with_capacity(e.variants.len());
            let mut variant_field_spans: Vec<Vec<(fcu::FileId, fcu::SourceSpan)>> =
                Vec::with_capacity(e.variants.len());
            let mut any_nonempty = false;
            for v in &e.variants {
                variant_spans.push((file_id, v.span));
                let vf_spans = match &v.kind {
                    OwnedVariantKind::Struct(fields) => {
                        fields.iter().map(|f| (file_id, f.span)).collect()
                    }
                    OwnedVariantKind::Tuple(exprs) => exprs
                        .iter()
                        .map(|&e_id| (file_id, file.expr(e_id).span))
                        .collect(),
                    OwnedVariantKind::Unit
                    | OwnedVariantKind::Const(_)
                    | OwnedVariantKind::Pattern(_) => Vec::new(),
                };
                variant_field_spans.push(vf_spans);
                if let Some(attrs) = file.member_attrs.get(&(item.owner_raw, v.local_id)) {
                    if !attrs.is_empty() {
                        any_nonempty = true;
                        objs.push(eval_attr_list_to_object(
                            exec, pt, &file, None, attrs, &scope,
                        )?);
                        continue;
                    }
                }
                objs.push(pt.fcu.pool.intern_term(pt.tid, &TermKey::ValRecord(&[])));
            }
            if !variant_spans.is_empty() {
                exec.comptime_services
                    .register_member_spans(decl, variant_spans);
            }
            if !variant_field_spans.is_empty() {
                exec.comptime_services
                    .register_enum_variant_field_spans(decl, variant_field_spans);
            }
            if any_nonempty || !objs.is_empty() {
                exec.comptime_services
                    .register_member_attr_objects(decl, objs);
            }
        }
        _ => {}
    }

    // Reject combining `^attrs.mem.volatile` (on struct/newtype or any field) with `^attrs.packed.*`
    // (`library/attrs/README.md` & `issues/0054`).
    if (decl_is_volatile || !volatile_fields.is_empty()) && packed_mode != PackedMode::None {
        let diag = pt.fcu.diags.emit(
            AnalUnit::nominal_header(decl),
            file_id,
            item.span,
            Severity::Error,
            Some(2107),
            format!(
                "cannot combine `attrs.mem.volatile` with `attrs.packed` on `{}`",
                item.name
            ),
        );
        return Err(ElabError::Failed(diag));
    }
    // Reject combining field-level `^attrs.layout.align(N)` with `^attrs.packed.*` (`#0198`).
    if !field_aligns.is_empty() && packed_mode != PackedMode::None {
        let diag = pt.fcu.diags.emit(
            AnalUnit::nominal_header(decl),
            file_id,
            item.span,
            Severity::Error,
            Some(2107),
            format!(
                "cannot combine field-level `attrs.layout.align(...)` with `attrs.packed` on `{}`",
                item.name
            ),
        );
        return Err(ElabError::Failed(diag));
    }
    if decl_is_volatile {
        pt.fcu.decls.nominal_volatile.publish(decl.0, true);
    }
    if !volatile_fields.is_empty() {
        let vf_slice = pt.fcu.pool.alloc_extra(pt.tid, &volatile_fields);
        pt.fcu
            .decls
            .nominal_volatile_fields
            .publish(decl.0, vf_slice);
    }
    if !field_aligns.is_empty() {
        let fa_slice = pt.fcu.pool.alloc_extra(pt.tid, &field_aligns);
        pt.fcu.decls.nominal_field_aligns.publish(decl.0, fa_slice);
    }

    // Record `NominalHeader` fingerprint in `DepGraph` for Early Cutoff.
    let fp = fingerprint_nominal_header(
        &pt.fcu.pool,
        &header,
        decl_is_volatile,
        &volatile_fields,
        &field_aligns,
    );
    pt.fcu
        .deps
        .set_fingerprint(Dependee::NominalHeader(decl), fp);

    Ok(decl.0)
}

/// Detect direct or mutual by-value recursive cycles on generic structs/enums/newtypes
/// (e.g. `struct W where T { inner: W<T>, v: T }`, `enum List where T { nil, cons(T, List<T>) }`)
/// which have infinite size regardless of type arguments.
fn check_nominal_value_cycle(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    root: DeclId,
) -> ElabResult<()> {
    fn term_reaches_decl_by_value(
        exec: &FcuElabExecutor,
        pt: &mut PerThread<'_>,
        term: TermId,
        target: DeclId,
        visiting: &mut SmallVec<[DeclId; 8]>,
        depth: u32,
    ) -> bool {
        if depth > 24 {
            return false;
        }
        match pt.fcu.pool.view(term) {
            TermData::Nominal { decl, .. } => {
                if decl == target {
                    return true;
                }
                if visiting.contains(&decl) {
                    return false;
                }
                visiting.push(decl);
                let found =
                    decl_reaches_target_by_value(exec, pt, decl, target, visiting, depth + 1);
                visiting.pop();
                found
            }
            TermData::Optional(inner) => {
                term_reaches_decl_by_value(exec, pt, inner, target, visiting, depth + 1)
            }
            TermData::Tuple(elems) => {
                let items: SmallVec<[TermId; 8]> = elems.into_iter().collect();
                items
                    .into_iter()
                    .any(|e| term_reaches_decl_by_value(exec, pt, e, target, visiting, depth + 1))
            }
            TermData::ErrorResult { errors, result } => {
                let errs: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                term_reaches_decl_by_value(exec, pt, result, target, visiting, depth + 1)
                    || errs.into_iter().any(|e| {
                        term_reaches_decl_by_value(exec, pt, e, target, visiting, depth + 1)
                    })
            }
            TermData::DeferredErrorResult { result, .. } => {
                term_reaches_decl_by_value(exec, pt, result, target, visiting, depth + 1)
            }
            TermData::NormalForm { head, args, .. } => {
                // `Array<T, N>` stores `T` by value; `Slice<T>`, pointers, functions do not.
                let is_array = pt.fcu.decls.meta(head).is_some_and(|m| {
                    let n = pt.fcu.pool.sym_str(m.name);
                    n == "Array" || n == "Tuple"
                });
                if is_array {
                    let arg_list: SmallVec<[TermId; 4]> = args.into_iter().collect();
                    arg_list.into_iter().any(|a| {
                        term_reaches_decl_by_value(exec, pt, a, target, visiting, depth + 1)
                    })
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn decl_reaches_target_by_value(
        exec: &FcuElabExecutor,
        pt: &mut PerThread<'_>,
        decl: DeclId,
        target: DeclId,
        visiting: &mut SmallVec<[DeclId; 8]>,
        depth: u32,
    ) -> bool {
        let Ok(hdr) = pt.ensure_nominal_header(decl, exec).copied() else {
            return false;
        };
        let fields = decode_nominal_fields(&pt.fcu.pool, hdr.fields);
        for f in fields {
            if term_reaches_decl_by_value(exec, pt, f.ty, target, visiting, depth + 1) {
                return true;
            }
        }
        let variants = decode_nominal_variants(&pt.fcu.pool, hdr.variants);
        for v in variants {
            for f in v.fields {
                if term_reaches_decl_by_value(exec, pt, f.ty, target, visiting, depth + 1) {
                    return true;
                }
            }
        }
        false
    }

    let mut visiting = SmallVec::<[DeclId; 8]>::new();
    visiting.push(root);
    if decl_reaches_target_by_value(exec, pt, root, root, &mut visiting, 0) {
        let meta = pt.fcu.decls.meta(root);
        let file = meta.map_or(fcu::FileId(0), |m| m.file);
        let name = meta
            .map(|m| pt.fcu.pool.sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("decl#{}", root.0));
        let diag = pt.fcu.diags.emit(
            AnalUnit::nominal_layout(root),
            file,
            fcu::SourceSpan::DUMMY,
            Severity::Error,
            Some(2102),
            format!("recursive type `{name}` has infinite size"),
        );
        return Err(ElabError::Failed(diag));
    }
    Ok(())
}

/// Elaborate `AnalUnit::NominalLayout(decl)` using [`semantic_pool::compute_layout`] and
/// [`semantic_pool::bit_packed_struct_layout`] via [`FcuLayoutWorld`].
pub fn elaborate_nominal_layout(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
) -> ElabResult<u32> {
    if pt.fcu.decls.layouts.get(decl.0).is_some() {
        return Ok(decl.0);
    }

    let hdr = *pt.ensure_nominal_header(decl, exec)?;
    let is_nullary = hdr.type_params.is_empty();

    // Generic / parameterized nominals compute concrete layout per instantiation site,
    // but must still reject direct or mutual by-value recursive cycles (infinite size).
    if !is_nullary {
        check_nominal_value_cycle(exec, pt, decl)?;
        let layout_data = NominalLayoutData {
            size_bytes: 0,
            align_bytes: 1,
            field_offsets: ExtraSlice::EMPTY,
            bit_packed_valid: true,
            is_formed_nullary: false,
        };
        pt.fcu.decls.layouts.publish(decl.0, layout_data);
        return Ok(decl.0);
    }

    let nom_ty = pt
        .fcu
        .pool
        .intern_term(pt.tid, &TermKey::Nominal { decl, args: &[] });
    let mut fuel = 10_000usize;
    let mut world = FcuLayoutWorld { pt, exec };

    let bit_packed_valid = true;
    let mut field_offset_words: SmallVec<[u32; 16]> = SmallVec::new();

    if hdr.packed_mode == PackedMode::Bit as u8 && hdr.kind == DeclKind::Struct {
        let fields = decode_nominal_fields(&world.pt.fcu.pool, hdr.fields);
        let field_tys: SmallVec<[TermId; 8]> = fields.iter().map(|f| f.ty).collect();
        // Issue 0040 Defect C (`docs/type/user-defined-types/structs.md#L70-L73`):
        // `^attrs.packed.bit` requires bit-POD fields and strictly forbids `Linear` or `Drop`
        // types (including `newtype` wrappers over primitive integers).
        fn ensure_linear_buckets_for_term(
            world: &mut FcuLayoutWorld<'_, '_, '_>,
            ty: TermId,
            depth: usize,
        ) {
            if depth > 12 {
                return;
            }
            if let TermData::Nominal { decl, args } = world.pt.fcu.pool.view(ty) {
                if let Some(lin_tr) = world.pt.fcu.protocols.linear_trait {
                    let _ = world.pt.ensure_impl_bucket(
                        lin_tr,
                        fcu::TypeHeadKey::nominal(decl),
                        world.exec,
                    );
                }
                if let Ok(nh) = world.pt.ensure_nominal_header(decl, world.exec).copied() {
                    let fields = decode_nominal_fields(&world.pt.fcu.pool, nh.fields);
                    let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                    for f in fields {
                        let fty = if arg_vec.is_empty() {
                            f.ty
                        } else {
                            subst_term(&world.pt.fcu.pool, world.pt.tid, f.ty, 0, &arg_vec)
                        };
                        ensure_linear_buckets_for_term(world, fty, depth + 1);
                    }
                }
            }
        }
        for &ft in &field_tys {
            ensure_linear_buckets_for_term(&mut world, ft, 0);
            let is_lin = world.pt.fcu.requires_exact_use(ft, &[]);
            let is_drop = matches!(
                semantic_pool::compute_needs_drop(&mut world, ft, &mut fuel),
                Ok(true)
            );
            if is_lin || is_drop {
                let file = world
                    .pt
                    .fcu
                    .decls
                    .meta(decl)
                    .map_or(fcu::FileId(0), |m| m.file);
                let kind_str = if is_lin { "`Linear`" } else { "`Drop`" };
                let diag = world.pt.fcu.diags.emit(
                    AnalUnit::nominal_layout(decl),
                    file,
                    fcu::SourceSpan::DUMMY,
                    Severity::Error,
                    Some(2101),
                    format!(
                        "invalid bit-packed struct layout: field carries {kind_str} resource obligation and is not bit-POD"
                    ),
                );
                return Err(ElabError::Failed(diag));
            }
        }
        match bit_packed_struct_layout(&mut world, &field_tys, &mut fuel) {
            Ok(bp) => {
                for f in &bp.fields {
                    field_offset_words.push(f.bit_offset as u32);
                }
            }
            Err(err) => {
                let file = world
                    .pt
                    .fcu
                    .decls
                    .meta(decl)
                    .map_or(fcu::FileId(0), |m| m.file);
                let diag = world.pt.fcu.diags.emit(
                    AnalUnit::nominal_layout(decl),
                    file,
                    fcu::SourceSpan::DUMMY,
                    Severity::Error,
                    Some(2101),
                    format!("invalid bit-packed struct layout: {err:?}"),
                );
                return Err(ElabError::Failed(diag));
            }
        }
    }

    let (size_bytes, align_bytes) = match compute_layout(&mut world, nom_ty, &mut fuel) {
        Ok(tl) => {
            if (hdr.kind == DeclKind::Struct && hdr.packed_mode != PackedMode::Bit as u8)
                || hdr.kind == DeclKind::Union
            {
                let fields = decode_nominal_fields(&world.pt.fcu.pool, hdr.fields);
                for f in &fields {
                    if let Ok(off) = compute_field_offset(&mut world, nom_ty, f.name, &mut fuel) {
                        field_offset_words.push(off as u32);
                    }
                }
            }
            (tl.size, tl.align.max(1))
        }
        Err(
            LayoutError::Unsupported(_) | LayoutError::ComptimeOnly(_) | LayoutError::Unresolved(_),
        ) => (0, 1),
        Err(err) => {
            let file = world
                .pt
                .fcu
                .decls
                .meta(decl)
                .map_or(fcu::FileId(0), |m| m.file);
            let diag = world.pt.fcu.diags.emit(
                AnalUnit::nominal_layout(decl),
                file,
                fcu::SourceSpan::DUMMY,
                Severity::Error,
                Some(2102),
                format!("layout computation failed: {err:?}"),
            );
            return Err(ElabError::Failed(diag));
        }
    };

    let offsets_slice = world
        .pt
        .fcu
        .pool
        .alloc_extra(world.pt.tid, &field_offset_words);

    let layout_data = NominalLayoutData {
        size_bytes,
        align_bytes,
        field_offsets: offsets_slice,
        bit_packed_valid,
        is_formed_nullary: true,
    };
    pt.fcu.decls.layouts.publish(decl.0, layout_data);

    let mut h = flurry_hash::Sha256::new();
    h.update(b"fcu-nominal-layout-v1:");
    h.update(&size_bytes.to_le_bytes());
    h.update(&align_bytes.to_le_bytes());
    h.update(&[bit_packed_valid as u8]);
    let d = h.finalize();
    let fp = u128::from_le_bytes([
        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9], d[10], d[11], d[12], d[13],
        d[14], d[15],
    ]);
    pt.fcu
        .deps
        .set_fingerprint(Dependee::NominalLayout(decl), fp);

    Ok(decl.0)
}

/// [`semantic_pool::LayoutWorld`] implementation directly over `Fcu` + `PerThread<'fcu>`
/// (zero `nir::Package`, automatic `DepGraph` edge tracking via `pt.ensure_nominal_header`).
pub struct FcuLayoutWorld<'a, 'fcu, 'e> {
    pub pt: &'a mut PerThread<'fcu>,
    pub exec: &'e FcuElabExecutor,
}

impl LayoutWorld for FcuLayoutWorld<'_, '_, '_> {
    fn pool(&self) -> &SemanticPool {
        &self.pt.fcu.pool
    }

    fn target(&self) -> Option<TargetData> {
        TargetData::new(self.pt.fcu.target_pointer_bits).ok()
    }

    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole> {
        self.exec.comptime_services.normal_form_role(head)
    }

    fn declaration_alignment(&mut self, decl: DeclId) -> Option<u64> {
        let hdr = self.pt.ensure_nominal_header(decl, self.exec).ok()?;
        (hdr.align_override > 0).then_some(hdr.align_override as u64)
    }

    fn field_alignment(&mut self, decl: DeclId, index: u32) -> Option<u64> {
        let _ = self.pt.ensure_nominal_header(decl, self.exec).ok()?;
        self.pt
            .fcu
            .decls
            .field_alignment(&self.pt.fcu.pool, decl, index)
    }

    fn is_c_abi_nominal(&mut self, decl: DeclId) -> bool {
        self.pt
            .fcu
            .decls
            .meta(decl)
            .is_some_and(|m| m.flags.contains(DeclFlags::C_ABI))
    }

    fn has_option_case_impl(&mut self, ty: TermId) -> bool {
        let mut stack: SmallVec<[(TermId, usize); 8]> = SmallVec::new();
        stack.push((ty, 0));
        while let Some((cur, depth)) = stack.pop() {
            if depth > 16 {
                continue;
            }
            if let TermData::Nominal { decl, args } = self.pt.fcu.pool.view(cur) {
                let args_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                if let Ok(hdr) = self.pt.ensure_nominal_header(decl, self.exec).copied()
                    && matches!(
                        hdr.kind,
                        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
                    )
                {
                    let fws: SmallVec<[TermId; 4]> = self
                        .pt
                        .fcu
                        .pool
                        .extra_slice(hdr.fields)
                        .chunks_exact(2)
                        .map(|w| TermId(w[1]))
                        .collect();
                    for raw_ft in fws {
                        let ft = if args_vec.is_empty() {
                            raw_ft
                        } else {
                            subst_term(&self.pt.fcu.pool, self.pt.tid, raw_ft, 0, &args_vec)
                        };
                        stack.push((ft, depth + 1));
                    }
                }
            }
        }
        if let Some(opt_tr) = self.pt.fcu.protocols.option_case_trait {
            self.pt
                .ensure_trait_impl_headers_for_term(opt_tr, ty, self.exec);
        }
        self.pt.fcu.has_option_case_impl(ty)
    }

    fn drop_trait(&mut self) -> Option<DeclId> {
        self.pt.fcu.protocols.drop_trait
    }

    fn nominal_implements_drop(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<bool>, LayoutError> {
        let Some(drop_tr) = self.pt.fcu.protocols.drop_trait else {
            return Ok(Some(false));
        };
        let TermData::Nominal { .. } = self.pt.fcu.pool.view(ty) else {
            return Ok(Some(false));
        };
        self.pt
            .ensure_trait_impl_headers_for_term(drop_tr, ty, self.exec);
        Ok(Some(self.pt.fcu.type_satisfies_trait_impl(drop_tr, ty)))
    }

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind> {
        let meta = self.pt.fcu.decls.meta(decl)?;
        match meta.kind {
            DeclKind::Struct | DeclKind::SyntheticStruct => Some(NominalKind::Struct),
            DeclKind::Enum | DeclKind::SyntheticEnum => Some(NominalKind::Enum),
            DeclKind::Union => Some(NominalKind::Union),
            DeclKind::Newtype => Some(NominalKind::Newtype),
            _ => None,
        }
    }

    fn nominal_layout(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<NominalLayoutIds>, LayoutError> {
        let (decl, args) = match self.pt.fcu.pool.view(ty) {
            TermData::Nominal { decl, args } => (decl, args),
            _ => return Ok(None),
        };
        let Ok(hdr) = self.pt.ensure_nominal_header(decl, self.exec).copied() else {
            return Ok(None);
        };
        if hdr.is_comptime_only {
            return Err(LayoutError::ComptimeOnly(ty));
        }
        let pool = &self.pt.fcu.pool;
        let tid = self.pt.tid;
        match hdr.kind {
            DeclKind::Struct | DeclKind::SyntheticStruct => {
                let raw_fields = decode_nominal_fields(pool, hdr.fields);
                let mut field_tys = SmallVec::<[TermId; 8]>::with_capacity(raw_fields.len());
                for f in raw_fields {
                    let fty = if args.is_empty() {
                        f.ty
                    } else {
                        let sub = subst_term(&self.pt.fcu.pool, tid, f.ty, 0, &args);
                        crate::sigs::normalize_deferred_error_result(self.exec, self.pt, sub)
                    };
                    field_tys.push(fty);
                }
                let ids = match hdr.packed_mode {
                    1 => NominalLayoutIds::PackedStruct(field_tys),
                    2 => NominalLayoutIds::BitPackedStruct(field_tys),
                    _ => NominalLayoutIds::Struct(field_tys),
                };
                Ok(Some(ids))
            }
            DeclKind::Union => {
                let raw_fields = decode_nominal_fields(pool, hdr.fields);
                let mut field_tys = SmallVec::<[TermId; 8]>::with_capacity(raw_fields.len());
                for f in raw_fields {
                    let fty = if args.is_empty() {
                        f.ty
                    } else {
                        subst_term(pool, tid, f.ty, 0, &args)
                    };
                    field_tys.push(fty);
                }
                Ok(Some(NominalLayoutIds::Union(field_tys)))
            }
            DeclKind::Newtype => {
                let raw_fields = decode_nominal_fields(pool, hdr.fields);
                let Some(first) = raw_fields.first() else {
                    return Ok(None);
                };
                let inner = if args.is_empty() {
                    first.ty
                } else {
                    subst_term(pool, tid, first.ty, 0, &args)
                };
                Ok(Some(NominalLayoutIds::Newtype(inner)))
            }
            DeclKind::Enum | DeclKind::SyntheticEnum => {
                if let Some(pe) = self.pt.fcu.pattern_enums.read().get(&decl) {
                    return Ok(Some(NominalLayoutIds::EnumFixedBits {
                        width: pe.bit_width,
                        exhaustive: pe.is_exhaustive(),
                        niche: pe.niche_range_u64(),
                    }));
                }
                let variants = decode_nominal_variants(pool, hdr.variants);
                let all_unit = variants.iter().all(|v| v.fields.is_empty());
                if all_unit {
                    return Ok(Some(NominalLayoutIds::EnumUnit(variants.len())));
                }
                let mut payloads = Vec::with_capacity(variants.len());
                for v in variants {
                    let mut p = SmallVec::<[TermId; 4]>::with_capacity(v.fields.len());
                    for f in v.fields {
                        let fty = if args.is_empty() {
                            f.ty
                        } else {
                            subst_term(pool, tid, f.ty, 0, &args)
                        };
                        p.push(fty);
                    }
                    payloads.push(p);
                }
                Ok(Some(NominalLayoutIds::EnumAggregate(payloads)))
            }
            _ => Ok(None),
        }
    }

    fn nominal_field_index(
        &mut self,
        ty: TermId,
        field: SymId,
        _fuel: &mut usize,
    ) -> Result<FieldLookup, LayoutError> {
        let decl = match self.pt.fcu.pool.view(ty) {
            TermData::Nominal { decl, .. } => decl,
            _ => return Ok(FieldLookup::Unavailable),
        };
        let Ok(hdr) = self.pt.ensure_nominal_header(decl, self.exec).copied() else {
            return Ok(FieldLookup::Unavailable);
        };
        let fields = decode_nominal_fields(&self.pt.fcu.pool, hdr.fields);
        for (i, f) in fields.iter().enumerate() {
            if f.name == field {
                return Ok(FieldLookup::Index(i));
            }
        }
        Ok(FieldLookup::NotFound)
    }
}

thread_local! {
    static ACTIVE_ATTR_EVAL: std::cell::RefCell<Vec<DeclId>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn is_attr_eval_active(decl: DeclId) -> bool {
    ACTIVE_ATTR_EVAL.with(|s| s.borrow().contains(&decl))
}

struct AttrEvalGuard(Option<DeclId>);

impl Drop for AttrEvalGuard {
    fn drop(&mut self) {
        if let Some(d) = self.0 {
            ACTIVE_ATTR_EVAL.with(|s| {
                let mut v = s.borrow_mut();
                if let Some(pos) = v.iter().rposition(|&x| x == d) {
                    v.remove(pos);
                }
            });
        }
    }
}

/// Compute the explicit bit width of a prefixed binary/octal/hex integer literal (e.g.
/// `0b1010_0101` -> `Some(8)`, `0xA5` -> `Some(8)`). Returns `None` for decimal literals.
pub(crate) fn bitvec_literal_bit_width(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let (digits, bits_per_digit) = if let Some(rest) = trimmed
        .strip_prefix("0b")
        .or_else(|| trimmed.strip_prefix("0B"))
    {
        (rest, 1u32)
    } else if let Some(rest) = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
    {
        (rest, 3u32)
    } else if let Some(rest) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        (rest, 4u32)
    } else {
        return None;
    };
    let count = digits.chars().filter(|&c| c != '_').count() as u32;
    (count > 0).then_some(count.saturating_mul(bits_per_digit))
}

/// Exact signed 129-bit integer covering both `i128::MIN..=-1` and `0..=u128::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnumInt129 {
    /// Strictly negative value (`i128::MIN..=-1`).
    Neg(i128),
    /// Non-negative value (`0..=u128::MAX`).
    NonNeg(u128),
}

impl EnumInt129 {
    fn from_i128(v: i128) -> Self {
        if v < 0 {
            Self::Neg(v)
        } else {
            Self::NonNeg(v as u128)
        }
    }

    fn checked_neg(self) -> Option<Self> {
        match self {
            Self::NonNeg(0) => Some(Self::NonNeg(0)),
            Self::NonNeg(v) => {
                if v == (i128::MIN as u128) {
                    Some(Self::Neg(i128::MIN))
                } else {
                    i128::try_from(v).ok().map(|n| Self::Neg(-n))
                }
            }
            Self::Neg(n) => Some(Self::NonNeg(n.unsigned_abs())),
        }
    }

    fn checked_sub_one(self) -> Option<Self> {
        match self {
            Self::NonNeg(0) => Some(Self::Neg(-1)),
            Self::NonNeg(v) => Some(Self::NonNeg(v - 1)),
            Self::Neg(n) => n.checked_sub(1).map(Self::Neg),
        }
    }

    fn to_bits(self, bw: u32) -> u128 {
        let mask = if bw == 0 {
            0
        } else if bw >= 128 {
            u128::MAX
        } else {
            (1u128 << bw) - 1
        };
        match self {
            Self::NonNeg(v) => v & mask,
            Self::Neg(n) => (n as u128) & mask,
        }
    }
}

impl Ord for EnumInt129 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (*self, *other) {
            (Self::Neg(a), Self::Neg(b)) => a.cmp(&b),
            (Self::NonNeg(a), Self::NonNeg(b)) => a.cmp(&b),
            (Self::Neg(_), Self::NonNeg(_)) => Ordering::Less,
            (Self::NonNeg(_), Self::Neg(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for EnumInt129 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for EnumInt129 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Neg(n) => write!(f, "{n}"),
            Self::NonNeg(v) => write!(f, "{v}"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct EnumIntDomain {
    bw: u32,
    lo: EnumInt129,
    hi: EnumInt129,
}

impl EnumIntDomain {
    fn unsigned(bw: u32) -> Self {
        let max = if bw >= 128 {
            u128::MAX
        } else {
            (1u128 << bw) - 1
        };
        Self {
            bw,
            lo: EnumInt129::NonNeg(0),
            hi: EnumInt129::NonNeg(max),
        }
    }

    fn signed(bw: u32) -> Self {
        let max = i128::MAX >> (128 - bw);
        Self {
            bw,
            lo: EnumInt129::from_i128(!max),
            hi: EnumInt129::from_i128(max),
        }
    }

    fn width_mask(self) -> u128 {
        if self.bw == 0 {
            0
        } else if self.bw >= 128 {
            u128::MAX
        } else {
            (1u128 << self.bw) - 1
        }
    }

    /// Convert an inclusive domain-checked interval `[lo..=hi]` into 1 or 2 unsigned
    /// `bw`-bit intervals inside `0..=width_mask()`.
    fn inclusive_range_to_bit_intervals(self, lo: EnumInt129, hi: EnumInt129) -> Vec<(u128, u128)> {
        let wmask = self.width_mask();
        match (lo, hi) {
            (EnumInt129::NonNeg(a), EnumInt129::NonNeg(b)) => vec![(a & wmask, b & wmask)],
            (EnumInt129::Neg(a), EnumInt129::Neg(b)) => {
                vec![((a as u128) & wmask, (b as u128) & wmask)]
            }
            (EnumInt129::Neg(a), EnumInt129::NonNeg(b)) => {
                fcu::normalize_bit_ranges(vec![(0, b & wmask), ((a as u128) & wmask, wmask)], wmask)
            }
            (EnumInt129::NonNeg(_), EnumInt129::Neg(_)) => Vec::new(),
        }
    }
}

fn enum_int_domain_of_term(
    pool: &semantic_pool::SemanticPool,
    t: TermId,
    target_pointer_bits: u32,
) -> Option<EnumIntDomain> {
    match pool.view(t) {
        TermData::Primitive(Primitive::Bool) => Some(EnumIntDomain::unsigned(1)),
        TermData::Primitive(Primitive::U8) => Some(EnumIntDomain::unsigned(8)),
        TermData::Primitive(Primitive::I8) => Some(EnumIntDomain::signed(8)),
        TermData::Primitive(Primitive::U16) => Some(EnumIntDomain::unsigned(16)),
        TermData::Primitive(Primitive::I16) => Some(EnumIntDomain::signed(16)),
        TermData::Primitive(Primitive::U32) => Some(EnumIntDomain::unsigned(32)),
        TermData::Primitive(Primitive::I32) => Some(EnumIntDomain::signed(32)),
        TermData::Primitive(Primitive::U64) => Some(EnumIntDomain::unsigned(64)),
        TermData::Primitive(Primitive::I64) => Some(EnumIntDomain::signed(64)),
        TermData::Primitive(Primitive::Usize) => Some(EnumIntDomain::unsigned(target_pointer_bits)),
        TermData::Primitive(Primitive::Isize) => Some(EnumIntDomain::signed(target_pointer_bits)),
        TermData::Primitive(Primitive::U128) => Some(EnumIntDomain::unsigned(128)),
        TermData::Primitive(Primitive::I128) => Some(EnumIntDomain::signed(128)),
        TermData::Primitive(Primitive::SizedInt { signed, width }) if width > 0 && width <= 128 => {
            if signed {
                Some(EnumIntDomain::signed(width.into()))
            } else {
                Some(EnumIntDomain::unsigned(width.into()))
            }
        }
        TermData::Primitive(Primitive::BitVec(w)) if w > 0 && w <= 128 => {
            Some(EnumIntDomain::unsigned(w))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_enum_int_pattern(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    decl: DeclId,
    file_id: fcu::FileId,
    file: &crate::hir_repr::OwnedFileHir,
    pat_id: crate::hir_repr::OwnedPatId,
    scope: &TypeEvalScope,
    dom: EnumIntDomain,
    variant_name: &str,
    variant_span: fcu::SourceSpan,
    binding_name: &mut Option<String>,
) -> ElabResult<Vec<(u128, u128)>> {
    use crate::hir_repr::OwnedPatternKind;
    let wmask = dom.width_mask();
    let emit_pat_err = |pt: &mut PerThread<'_>, msg: String| -> ElabError {
        ElabError::Failed(pt.fcu.diags.emit(
            AnalUnit::nominal_header(decl),
            file_id,
            variant_span,
            Severity::Error,
            Some(2105),
            msg,
        ))
    };
    let pat = &file.pat(pat_id).kind;
    match pat {
        OwnedPatternKind::Binding { name, sub, .. } => {
            if binding_name.is_some() {
                return Err(emit_pat_err(
                    pt,
                    format!(
                        "enum variant `{variant_name}` pattern may bind at most one payload name"
                    ),
                ));
            }
            *binding_name = Some(name.clone());
            if let Some(inner) = sub {
                eval_enum_int_pattern(
                    exec,
                    pt,
                    decl,
                    file_id,
                    file,
                    *inner,
                    scope,
                    dom,
                    variant_name,
                    variant_span,
                    binding_name,
                )
            } else {
                Ok(vec![(0, wmask)])
            }
        }
        OwnedPatternKind::Typed(inner, _ty_expr) => eval_enum_int_pattern(
            exec,
            pt,
            decl,
            file_id,
            file,
            *inner,
            scope,
            dom,
            variant_name,
            variant_span,
            binding_name,
        ),
        OwnedPatternKind::Wild => Ok(vec![(0, wmask)]),
        OwnedPatternKind::Const(cexpr) | OwnedPatternKind::Comptime(cexpr) => {
            let (parsed_val, explicit_bv_width) =
                extract_const_enum_int129(exec, pt, file, *cexpr, scope);
            let Some(val) = parsed_val else {
                return Err(emit_pat_err(
                    pt,
                    format!(
                        "pattern value for enum variant `{variant_name}` must evaluate to an integer or `BitVec` constant"
                    ),
                ));
            };
            if let Some(ebw) = explicit_bv_width
                && ebw > dom.bw
            {
                return Err(emit_pat_err(
                    pt,
                    format!(
                        "pattern `BitVec` value for variant `{variant_name}` has width {ebw} bits, exceeding `.base_type` width {} bits",
                        dom.bw
                    ),
                ));
            }
            if val < dom.lo || val > dom.hi {
                return Err(emit_pat_err(
                    pt,
                    format!(
                        "pattern value `{val}` for variant `{variant_name}` is out of range for `.base_type` ({}..={})",
                        dom.lo, dom.hi
                    ),
                ));
            }
            let bits = val.to_bits(dom.bw);
            Ok(vec![(bits, bits)])
        }
        OwnedPatternKind::Range {
            start,
            end,
            inclusive,
        } => {
            let lo_val = if let Some(sexpr) = start {
                let (parsed, _) = extract_const_enum_int129(exec, pt, file, *sexpr, scope);
                let Some(v) = parsed else {
                    return Err(emit_pat_err(
                        pt,
                        format!(
                            "range lower bound for enum variant `{variant_name}` must evaluate to a constant integer"
                        ),
                    ));
                };
                if v < dom.lo || v > dom.hi {
                    return Err(emit_pat_err(
                        pt,
                        format!(
                            "range lower bound `{v}` for variant `{variant_name}` is out of range for `.base_type` ({}..={})",
                            dom.lo, dom.hi
                        ),
                    ));
                }
                v
            } else {
                dom.lo
            };
            let hi_val = if let Some(eexpr) = end {
                let (parsed, _) = extract_const_enum_int129(exec, pt, file, *eexpr, scope);
                let Some(v) = parsed else {
                    return Err(emit_pat_err(
                        pt,
                        format!(
                            "range upper bound for enum variant `{variant_name}` must evaluate to a constant integer"
                        ),
                    ));
                };
                if v < dom.lo || v > dom.hi {
                    return Err(emit_pat_err(
                        pt,
                        format!(
                            "range upper bound `{v}` for variant `{variant_name}` is out of range for `.base_type` ({}..={})",
                            dom.lo, dom.hi
                        ),
                    ));
                }
                if *inclusive {
                    v
                } else {
                    let Some(adj) = v.checked_sub_one() else {
                        return Ok(Vec::new());
                    };
                    if adj < dom.lo {
                        return Ok(Vec::new());
                    }
                    adj
                }
            } else {
                dom.hi
            };
            if lo_val > hi_val {
                return Ok(Vec::new());
            }
            Ok(dom.inclusive_range_to_bit_intervals(lo_val, hi_val))
        }
        OwnedPatternKind::Or(alts) => {
            let mut acc = Vec::new();
            for &alt in alts {
                let mut alt_bind = None;
                let sub = eval_enum_int_pattern(
                    exec,
                    pt,
                    decl,
                    file_id,
                    file,
                    alt,
                    scope,
                    dom,
                    variant_name,
                    variant_span,
                    &mut alt_bind,
                )?;
                if alt_bind.is_some() {
                    return Err(emit_pat_err(
                        pt,
                        format!(
                            "bind `as` outside `or` in enum variant `{variant_name}` (e.g. `(a or b) as raw`)"
                        ),
                    ));
                }
                acc.extend(sub);
            }
            Ok(fcu::normalize_bit_ranges(acc, wmask))
        }
        OwnedPatternKind::Not(inner) => {
            let mut inner_bind = None;
            let sub = eval_enum_int_pattern(
                exec,
                pt,
                decl,
                file_id,
                file,
                *inner,
                scope,
                dom,
                variant_name,
                variant_span,
                &mut inner_bind,
            )?;
            if inner_bind.is_some() {
                return Err(emit_pat_err(
                    pt,
                    format!(
                        "bind `as` outside `not` in enum variant `{variant_name}` (e.g. `(not ...) as raw`)"
                    ),
                ));
            }
            Ok(fcu::complement_bit_ranges(&sub, wmask))
        }
        _ => Err(emit_pat_err(
            pt,
            format!(
                "unsupported pattern form on integer-backed enum variant `{variant_name}`; expected bitvec, integer constant, range (`..`/`..=`), `or`, `not`, or `as` binding"
            ),
        )),
    }
}

fn extract_const_enum_int129(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &crate::hir_repr::OwnedFileHir,
    cexpr: crate::hir_repr::OwnedExprId,
    scope: &TypeEvalScope,
) -> (Option<EnumInt129>, Option<u32>) {
    let eff = match &file.expr(cexpr).kind {
        crate::hir_repr::OwnedExprKind::LiteralConversion { literal, .. } => *literal,
        _ => cexpr,
    };
    if let crate::hir_repr::OwnedExprKind::TakeBitVec(inner) = &file.expr(eff).kind {
        let ie = match &file.expr(*inner).kind {
            crate::hir_repr::OwnedExprKind::LiteralConversion { literal, .. } => *literal,
            _ => *inner,
        };
        if let crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Integer(s)) =
            &file.expr(ie).kind
        {
            return (
                crate::patterns::parse_uint_pattern_literal(s).map(EnumInt129::NonNeg),
                bitvec_literal_bit_width(s),
            );
        }
        if let Ok(val_term) = eval_type_expr(exec, pt, file, ie, scope)
            .or_else(|_| eval_type_expr(exec, pt, file, *inner, scope))
        {
            let bv_w = match pt.fcu.pool.view(val_term) {
                TermData::ValBitVec(bv) => Some(bv.width),
                _ => None,
            };
            return (term_to_enum_encoding_int129(&pt.fcu.pool, val_term), bv_w);
        }
        return (None, None);
    }
    let direct: Option<EnumInt129> = match &file.expr(eff).kind {
        crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Integer(s)) => {
            crate::patterns::parse_uint_pattern_literal(s).map(EnumInt129::NonNeg)
        }
        crate::hir_repr::OwnedExprKind::Unary(crate::hir_repr::OwnedUnOp::Neg, inner_e) => {
            let ie = match &file.expr(*inner_e).kind {
                crate::hir_repr::OwnedExprKind::LiteralConversion { literal, .. } => *literal,
                _ => *inner_e,
            };
            if let crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Integer(s)) =
                &file.expr(ie).kind
            {
                crate::patterns::parse_uint_pattern_literal(s)
                    .and_then(|v| EnumInt129::NonNeg(v).checked_neg())
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(v) = direct {
        return (Some(v), None);
    }
    let val_term_opt = eval_type_expr(exec, pt, file, eff, scope).ok().or_else(|| {
        (eff != cexpr)
            .then(|| eval_type_expr(exec, pt, file, cexpr, scope).ok())
            .flatten()
    });
    if let Some(val_term) = val_term_opt {
        let bv_w = match pt.fcu.pool.view(val_term) {
            TermData::ValBitVec(bv) => Some(bv.width),
            _ => None,
        };
        return (term_to_enum_encoding_int129(&pt.fcu.pool, val_term), bv_w);
    }
    (None, None)
}

fn term_to_enum_encoding_int129(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
) -> Option<EnumInt129> {
    match pool.view(term) {
        TermData::ValBool(b) => Some(EnumInt129::NonNeg(u128::from(b))),
        TermData::ValInt(big) => {
            let mut end = big.limbs.len();
            while end > 0 && big.limbs[end - 1] == 0 {
                end -= 1;
            }
            if end == 0 {
                return Some(EnumInt129::NonNeg(0));
            }
            if end > 4 {
                return None;
            }
            let mut mag = 0u128;
            for (idx, &limb) in big.limbs[..end].iter().enumerate() {
                mag |= (limb as u128) << (idx * 32);
            }
            if !big.negative {
                Some(EnumInt129::NonNeg(mag))
            } else {
                EnumInt129::NonNeg(mag).checked_neg()
            }
        }
        TermData::ValBitVec(bv) => {
            if bv.width > 128 {
                return None;
            }
            let mut val = 0u128;
            for (idx, &w) in bv.words.iter().take(4).enumerate() {
                val |= (w as u128) << (idx * 32);
            }
            let mask = if bv.width >= 128 {
                u128::MAX
            } else {
                (1u128 << bv.width) - 1
            };
            Some(EnumInt129::NonNeg(val & mask))
        }
        _ => None,
    }
}

pub(crate) fn eval_attr_list_to_object(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &crate::hir_repr::OwnedFileHir,
    owner_decl: Option<DeclId>,
    attrs: &[crate::hir_repr::OwnedAttr],
    scope: &TypeEvalScope,
) -> ElabResult<TermId> {
    use crate::hir_repr::{OwnedArg, OwnedExprKind, OwnedObjectEntry};
    if let Some(d) = owner_decl {
        ACTIVE_ATTR_EVAL.with(|s| s.borrow_mut().push(d));
    }
    let _guard = AttrEvalGuard(owner_decl);
    let mut merged: Vec<(SymId, TermId)> = Vec::new();
    for attr in attrs {
        let val_term = match &file.expr(attr.value).kind {
            OwnedExprKind::Object(entries) => {
                let mut rec: Vec<(SymId, TermId)> = Vec::new();
                for ent in entries {
                    if let OwnedObjectEntry::Property(k, ve, _) = ent {
                        let ksym = pt.fcu.pool.intern_sym(pt.tid, k);
                        let v = eval_type_expr(exec, pt, file, *ve, scope)?;
                        rec.push((ksym, v));
                    }
                }
                Some(pt.fcu.pool.intern_term(pt.tid, &TermKey::ValRecord(&rec)))
            }
            OwnedExprKind::Application(callee, args)
            | OwnedExprKind::ExtendedApplication(callee, args) => {
                let all_pos = args.iter().all(|a| matches!(a, OwnedArg::Positional(_)));
                let callee_decl = crate::sigs::resolve_expr_to_decl(pt, file, *callee);
                let fast = if all_pos && let Some(fn_decl) = callee_decl {
                    let mut vm_args = Vec::with_capacity(args.len());
                    let mut args_ok = true;
                    for a in args {
                        let ae = match a {
                            OwnedArg::Positional(e)
                            | OwnedArg::Named(_, e)
                            | OwnedArg::Property(_, e)
                            | OwnedArg::Implicit(e)
                            | OwnedArg::Expand(e)
                            | OwnedArg::PostLambda(e) => *e,
                        };
                        let v = eval_type_expr(exec, pt, file, ae, scope)?;
                        if v == TermId::ANY_TYPE {
                            args_ok = false;
                            break;
                        }
                        vm_args.push(comptime_vm::VmVal::term(v));
                    }
                    if args_ok {
                        let active_unit = pt.active_unit;
                        let mut staged = comptime_vm::StagedSynthDefs::new(
                            active_unit,
                            file.pkg,
                            file.file_id,
                            file.module,
                        );
                        let mut diags = Vec::new();
                        let mut host = comptime_vm::FcuComptimeHost::with_services(
                            pt,
                            exec,
                            &exec.comptime_services,
                        );
                        let mut vm = comptime_vm::ComptimeVm::new(
                            &mut host,
                            active_unit,
                            comptime_vm::VmBudget::default(),
                            &mut staged,
                            &mut diags,
                        );
                        vm.call_decl(fn_decl, &vm_args).ok()
                    } else {
                        None
                    }
                } else {
                    None
                };
                fast.or_else(|| {
                    eval_attr_expr_via_vm(exec, pt, file, owner_decl, attr.value, attr.span)
                })
            }
            _ => crate::sigs::resolve_expr_to_decl(pt, file, attr.value)
                .and_then(|d| pt.ensure_const_val(d, exec).ok().map(|cv| cv.val))
                .or_else(|| {
                    eval_attr_expr_via_vm(exec, pt, file, owner_decl, attr.value, attr.span)
                }),
        };
        if let Some(vt) = val_term {
            let rec_term = match pt.fcu.pool.view(vt) {
                TermData::ValNominal { fields, .. } if fields.len() == 1 => fields[0],
                _ => vt,
            };
            match pt.fcu.pool.view(rec_term) {
                TermData::ValBuiltinAttr { id, .. } => {
                    if id.is_intrinsic_family() {
                        let is_enum = owner_decl
                            .and_then(|d| pt.fcu.decls.meta(d))
                            .is_some_and(|meta| meta.kind == DeclKind::Enum);
                        if !is_enum {
                            return Err(crate::sigs::sig_error(
                                pt.fcu,
                                pt.active_unit,
                                file.file_id,
                                attr.span,
                                "builtin intrinsic family anchor is only valid on enum declarations",
                            ));
                        }
                        if let Some(d) = owner_decl {
                            pt.fcu.decls.set_builtin_anchor(d, id);
                        }
                    } else if id.is_language_item() {
                        if let Some(d) = owner_decl {
                            pt.fcu.decls.set_builtin_anchor(d, id);
                        }
                    }
                }
                TermData::ValRecord(entries) => {
                    for (key, value) in entries {
                        if pt.fcu.pool.sym_str(key) == "__flurry_intrinsic_enum" {
                            let is_enum = owner_decl
                                .and_then(|d| pt.fcu.decls.meta(d))
                                .is_some_and(|meta| meta.kind == DeclKind::Enum);
                            let message = if !is_enum {
                                Some("intrinsic_enum is only valid on enum declarations")
                            } else if !matches!(pt.fcu.pool.view(value), TermData::ValBool(_)) {
                                Some("intrinsic_enum requires a bool value")
                            } else {
                                None
                            };
                            if let Some(message) = message {
                                return Err(crate::sigs::sig_error(
                                    pt.fcu,
                                    pt.active_unit,
                                    file.file_id,
                                    attr.span,
                                    message,
                                ));
                            }
                            if matches!(pt.fcu.pool.view(value), TermData::ValBool(true))
                                && let Some(d) = owner_decl
                            {
                                pt.fcu.decls.set_intrinsic_enum(d);
                            }
                        }
                        merged.push((key, value));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(pt
        .fcu
        .pool
        .intern_term(pt.tid, &TermKey::ValRecord(&merged)))
}

fn eval_attr_expr_via_vm(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: &crate::hir_repr::OwnedFileHir,
    owner_decl: Option<DeclId>,
    expr_id: crate::hir_repr::OwnedExprId,
    span: fcu::SourceSpan,
) -> Option<TermId> {
    let unit = pt.active_unit;
    let owner = owner_decl.unwrap_or(DeclId(0));
    let inf_bump = semantic_pool::BumpArena::new();
    let (ct_body, mut staged) = {
        let decl_module = pt.fcu.decls.meta(owner).map_or(file.module, |m| m.module);
        let mut elab = crate::unit_elab::UnitElab::new(
            pt,
            &inf_bump,
            unit,
            owner,
            file.pkg,
            file.file_id,
            decl_module,
            body_ir::FunctionPhase::Comptime,
            body_ir::SafetyLevel::Safe,
            body_ir::ContractBoundary::Private,
            crate::unit_elab::UnitElab::to_range(span),
        );
        let (root_e, _) = crate::exprs::elaborate_expr(
            exec,
            &mut elab,
            file,
            expr_id,
            Some(fcu::TypeRef::from_closed(TermId::OBJECT)),
        )
        .ok()?;
        let staged = std::mem::replace(
            &mut elab.staged_synth,
            comptime_vm::StagedSynthDefs::new(unit, file.pkg, file.file_id, file.module),
        );
        (std::sync::Arc::new(elab.body.finish(root_e)), staged)
    };
    let mut host = comptime_vm::FcuComptimeHost::with_services(pt, exec, &exec.comptime_services);
    let mut diags = Vec::new();
    let mut vm = comptime_vm::ComptimeVm::new(
        &mut host,
        unit,
        comptime_vm::VmBudget::default(),
        &mut staged,
        &mut diags,
    );
    vm.eval_body(&ct_body, &[]).ok()
}

/// Extract `(PackedMode, align_override, is_volatile)` strictly from evaluated official
/// `__flurry_*` keys in `obj` (`ValRecord`), validating `^attrs.layout.align(bytes)` rules
/// (`docs/comptime/official-attribute-keys.md`).
fn extract_layout_attrs_from_object(
    fcu: &fcu::Fcu,
    unit: AnalUnit,
    file_id: fcu::FileId,
    span: fcu::SourceSpan,
    item_name: &str,
    obj: TermId,
) -> ElabResult<(PackedMode, u32, bool)> {
    const MAX_ALIGN_BYTES: u64 = 1u64 << 29;
    let mut mode = PackedMode::None;
    let mut align_override = 0u32;
    let mut is_volatile = false;
    if let TermData::ValRecord(entries) = fcu.pool.view(obj) {
        for (ksym, vterm) in entries {
            match fcu.pool.sym_str(ksym) {
                "__flurry_packed_mode" => {
                    if let TermData::ValSymbol(sym) = fcu.pool.view(vterm) {
                        match fcu.pool.sym_str(sym) {
                            "bit" => mode = PackedMode::Bit,
                            "byte" => mode = PackedMode::Byte,
                            other => {
                                let diag = fcu.diags.emit(
                                    unit,
                                    file_id,
                                    span,
                                    Severity::Error,
                                    Some(2107),
                                    format!(
                                        "unsupported packed mode `.{other}` on `{item_name}` (expected `.byte` or `.bit`)"
                                    ),
                                );
                                return Err(ElabError::Failed(diag));
                            }
                        }
                    }
                }
                "__flurry_align" => {
                    let valid_align = match fcu.pool.view(vterm) {
                        TermData::ValInt(big) => big
                            .to_u64()
                            .filter(|&v| v > 0 && v.is_power_of_two() && v <= MAX_ALIGN_BYTES),
                        _ => None,
                    };
                    let Some(v) = valid_align else {
                        let diag = fcu.diags.emit(
                            unit,
                            file_id,
                            span,
                            Severity::Error,
                            Some(2107),
                            format!(
                                "invalid `attrs.layout.align(...)` on `{item_name}`: alignment must be a power of two in `1..=2^29`"
                            ),
                        );
                        return Err(ElabError::Failed(diag));
                    };
                    align_override = v as u32;
                }
                "__flurry_volatile" => {
                    if matches!(fcu.pool.view(vterm), TermData::ValBool(true)) {
                        is_volatile = true;
                    }
                }
                _ => {}
            }
        }
    }
    if align_override > 0 && mode != PackedMode::None {
        let diag = fcu.diags.emit(
            unit,
            file_id,
            span,
            Severity::Error,
            Some(2107),
            format!(
                "cannot combine `attrs.layout.align(...)` with `attrs.packed` on `{item_name}`"
            ),
        );
        return Err(ElabError::Failed(diag));
    }
    Ok((mode, align_override, is_volatile))
}

fn is_comptime_only_term(pool: &SemanticPool, ty: TermId) -> bool {
    match pool.view(ty) {
        TermData::Primitive(p) => p.is_comptime_only(),
        TermData::DomainMarker(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::CodeExpr { .. }
        | TermData::CodePattern { .. } => true,
        _ => false,
    }
}

pub(crate) fn attr_object_has_true_bool(pool: &SemanticPool, obj: TermId, key: &str) -> bool {
    if let TermData::ValRecord(entries) = pool.view(obj) {
        for (k, v) in entries {
            if pool.sym_str(k) == key && matches!(pool.view(v), TermData::ValBool(true)) {
                return true;
            }
        }
    }
    false
}

fn validate_member_volatile_attrs(
    fcu: &fcu::Fcu,
    unit: AnalUnit,
    file_id: fcu::FileId,
    file: &crate::hir_repr::OwnedFileHir,
    attrs: &[crate::hir_repr::OwnedAttr],
    is_builtin_pkg: bool,
) -> ElabResult<()> {
    use crate::hir_repr::{OwnedExprKind, OwnedObjectEntry};
    if is_builtin_pkg {
        return Ok(());
    }
    for attr in attrs {
        if let Some(ref k) = attr.config_key {
            if matches!(k.as_str(), "__flurry_volatile" | "volatile") {
                let diag = fcu.diags.emit(
                    unit,
                    file_id,
                    attr.span,
                    Severity::Error,
                    Some(2107),
                    "`__flurry_volatile` cannot be attached as a configuration key; use `^attrs.mem.volatile` or `^attrs.volatile`".to_string(),
                );
                return Err(ElabError::Failed(diag));
            }
            if matches!(k.as_str(), "__flurry_align" | "align") {
                let diag = fcu.diags.emit(
                    unit,
                    file_id,
                    attr.span,
                    Severity::Error,
                    Some(2107),
                    "`__flurry_align` cannot be attached as a configuration key; use `^attrs.layout.align(...)`".to_string(),
                );
                return Err(ElabError::Failed(diag));
            }
        }
        if let OwnedExprKind::Object(entries) = &file.expr(attr.value).kind {
            for ent in entries {
                if let OwnedObjectEntry::Property(k, _, _) = ent
                    && k == "__flurry_volatile"
                {
                    let diag = fcu.diags.emit(
                        unit,
                        file_id,
                        attr.span,
                        Severity::Error,
                        Some(2107),
                        "bare `__flurry_volatile` key is forbidden; use `^attrs.mem.volatile` or `^attrs.volatile`".to_string(),
                    );
                    return Err(ElabError::Failed(diag));
                }
                if let OwnedObjectEntry::Property(k, _, _) = ent
                    && k == "__flurry_align"
                {
                    let diag = fcu.diags.emit(
                        unit,
                        file_id,
                        attr.span,
                        Severity::Error,
                        Some(2107),
                        "bare `__flurry_align` key is forbidden; use `^attrs.layout.align(...)`"
                            .to_string(),
                    );
                    return Err(ElabError::Failed(diag));
                }
            }
        }
    }
    Ok(())
}

fn extract_field_align_override(
    fcu: &fcu::Fcu,
    unit: AnalUnit,
    file_id: fcu::FileId,
    span: fcu::SourceSpan,
    field_name: &str,
    obj: TermId,
) -> ElabResult<Option<u32>> {
    const MAX_ALIGN_BYTES: u64 = 1u64 << 29;
    let mut found: Option<u32> = None;
    if let TermData::ValRecord(entries) = fcu.pool.view(obj) {
        let pairs: SmallVec<[(fcu::SymId, TermId); 4]> = entries.into_iter().collect();
        for (ksym, vterm) in pairs {
            if fcu.pool.sym_str(ksym) == "__flurry_align" {
                let valid_align = match fcu.pool.view(vterm) {
                    TermData::ValInt(big) => big
                        .to_u64()
                        .filter(|&v| v > 0 && v.is_power_of_two() && v <= MAX_ALIGN_BYTES),
                    _ => None,
                };
                let Some(v) = valid_align else {
                    let diag = fcu.diags.emit(
                        unit,
                        file_id,
                        span,
                        Severity::Error,
                        Some(2107),
                        format!(
                            "invalid `attrs.layout.align(...)` on field `{field_name}`: alignment must be a power of two in `1..=2^29`"
                        ),
                    );
                    return Err(ElabError::Failed(diag));
                };
                found = Some(v as u32);
            }
        }
    }
    Ok(found)
}

fn fingerprint_nominal_header(
    pool: &SemanticPool,
    hdr: &NominalHeaderData,
    is_volatile: bool,
    volatile_fields: &[u32],
    field_aligns: &[u32],
) -> u128 {
    let mut h = flurry_hash::Sha256::new();
    h.update(b"fcu-nominal-hdr-v3:");
    h.update(&[
        hdr.kind as u8,
        hdr.packed_mode,
        hdr.is_sized as u8,
        hdr.is_comptime_only as u8,
        is_volatile as u8,
    ]);
    h.update(&hdr.align_override.to_le_bytes());
    for &fi in volatile_fields {
        h.update(&fi.to_le_bytes());
    }
    h.update(&(field_aligns.len() as u32).to_le_bytes());
    for &w in field_aligns {
        h.update(&w.to_le_bytes());
    }
    for &w in pool.extra_slice(hdr.fields) {
        h.update(&w.to_le_bytes());
    }
    for &w in pool.extra_slice(hdr.variants) {
        h.update(&w.to_le_bytes());
    }
    let d = h.finalize();
    u128::from_le_bytes([
        d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9], d[10], d[11], d[12], d[13],
        d[14], d[15],
    ])
}
