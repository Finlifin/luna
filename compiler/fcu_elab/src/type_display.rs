//! Human-readable Flurry type and comptime-value formatter for user-facing diagnostics.
//!
//! Translates `semantic_pool::TermId` / `TypeRef` into idiomatic Flurry surface syntax
//! (e.g., `u32`, `T`, `*Vec<u8>`, `!IoErr str`, `#AsyncCore u64`) instead of internal
//! Rust `Debug` dumps (`Primitive(U32)`, `Rigid { decl: DeclId(...), sort: Type }`).

use fcu::{DeclId, Fcu, SymId, TermId, TypeRef};
use semantic_pool::{DomainMarker, Primitive, Sort, TermData};

const MAX_DISPLAY_DEPTH: u32 = 16;

/// Format a Flurry `Primitive` using its exact source surface name.
pub fn format_primitive(p: Primitive) -> String {
    match p {
        Primitive::Type => "Type".into(),
        Primitive::Object => "meta.Object".into(),
        Primitive::Bool => "bool".into(),
        Primitive::Char => "char".into(),
        Primitive::Str => "str".into(),
        Primitive::Symbol => "Symbol".into(),
        Primitive::Integer => "Integer".into(),
        Primitive::Float => "Float".into(),
        Primitive::Unit => "()".into(),
        Primitive::Void => "void".into(),
        Primitive::Never => "never".into(),
        Primitive::Continuation => "Continuation".into(),
        Primitive::MemoryView => "MemoryView".into(),
        Primitive::MemoryEffect => "MemoryEffect".into(),
        Primitive::I8 => "i8".into(),
        Primitive::I16 => "i16".into(),
        Primitive::I32 => "i32".into(),
        Primitive::I64 => "i64".into(),
        Primitive::I128 => "i128".into(),
        Primitive::U8 => "u8".into(),
        Primitive::U16 => "u16".into(),
        Primitive::U32 => "u32".into(),
        Primitive::U64 => "u64".into(),
        Primitive::U128 => "u128".into(),
        Primitive::SizedInt { .. } => p.sexpr_name().into_owned(),
        Primitive::Isize => "isize".into(),
        Primitive::Usize => "usize".into(),
        Primitive::F16 => "f16".into(),
        Primitive::Bf16 => "bf16".into(),
        Primitive::F32 => "f32".into(),
        Primitive::F64 => "f64".into(),
        Primitive::BitVec(w) => format!("BitVec<{w}>"),
    }
}

/// Format a `TypeRef` into idiomatic Flurry surface syntax using the current unit's
/// `clause_scope` (to recover rigid parameter names such as `T`, `Self`, `A`).
pub fn format_type_ref(
    fcu: &Fcu,
    clause_scope: &[(SymId, Option<(u32, u32)>, TermId, TermId)],
    tr: TypeRef,
) -> String {
    format_term_with_scope(fcu, clause_scope, tr.core)
}

/// Format a `TermId` using only `Fcu` metadata (for contexts outside `UnitElab`).
pub fn format_term(fcu: &Fcu, term: TermId) -> String {
    format_term_with_scope(fcu, &[], term)
}

/// Format a `TermId` into idiomatic Flurry surface syntax using `clause_scope` to resolve
/// rigid parameters back to their source names.
pub fn format_term_with_scope(
    fcu: &Fcu,
    clause_scope: &[(SymId, Option<(u32, u32)>, TermId, TermId)],
    term: TermId,
) -> String {
    let mut out = String::new();
    write_term(fcu, clause_scope, term, 0, &mut out);
    out
}

/// Resolve the source-level name of a rigid type/value parameter if available.
pub fn rigid_param_name(
    fcu: &Fcu,
    clause_scope: &[(SymId, Option<(u32, u32)>, TermId, TermId)],
    term: TermId,
) -> Option<String> {
    for &(sym, _, bound_term, _) in clause_scope.iter().rev() {
        if bound_term == term {
            return Some(fcu.pool.sym_str(sym).to_string());
        }
    }
    if let TermData::Rigid { decl, .. } = fcu.pool.view(term) {
        if let Some(meta) = fcu.decls.meta(decl) {
            let name = fcu.pool.sym_str(meta.name);
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

pub fn format_decl_name(fcu: &Fcu, decl: DeclId) -> String {
    if let Some(path) = fcu.cold_meta.decl_path(decl) {
        if !path.is_empty() {
            return path;
        }
    }
    if let Some(meta) = fcu.decls.meta(decl) {
        let name = fcu.pool.sym_str(meta.name);
        if !name.is_empty() {
            return name.to_string();
        }
    }
    "<unknown>".to_string()
}

/// Format a `comptime_vm::VmError` into a human-readable message using `Fcu` metadata
/// (never leaking raw `DeclId` numbers or internal `(vm-error ...)` S-expressions).
pub fn format_vm_error(fcu: &Fcu, err: &comptime_vm::VmError) -> String {
    use comptime_vm::VmError;
    match err {
        VmError::PhaseMismatch { op, detail } => format!("phase mismatch in `{op}`: {detail}"),
        VmError::EscapedValueReference => {
            "comptime value reference cannot escape into an immutable value".to_string()
        }
        VmError::EscapedCodeHandle => {
            "quoted code value cannot escape into an ordinary value".to_string()
        }
        VmError::AbstractParameterNotClosed(decl) => {
            format!(
                "abstract parameter `{}` is not concretely bound at comptime",
                format_decl_name(fcu, *decl)
            )
        }
        VmError::UninitLocal(_) => "read of uninitialized comptime local".to_string(),
        VmError::NoRebindAllowed(_) => {
            "cannot rebind immutable comptime receiver reference as a whole".to_string()
        }
        VmError::ImmutableSlotWrite(_) => {
            "cannot mutate immutable comptime binding through `self` value-reference".to_string()
        }
        VmError::AliasedMutableBorrow => "aliased mutable access to comptime value".to_string(),
        VmError::ReferenceDepthExceeded => {
            "comptime value-reference nesting depth exceeded".to_string()
        }
        VmError::BudgetExhausted => "comptime evaluation step budget exhausted".to_string(),
        VmError::ArenaBudgetExhausted {
            requested,
            live,
            limit,
        } => format!(
            "comptime memory budget exhausted (requested {requested} bytes, live {live}, limit {limit})"
        ),
        VmError::CallDepthExceeded { limit } => {
            format!("comptime call recursion depth exceeded (limit {limit})")
        }
        VmError::SlotLimitExceeded { limit } => {
            format!("comptime slot limit exceeded (limit {limit})")
        }
        VmError::SynthLimitExceeded { limit } => {
            format!("synthesized comptime definition limit exceeded (limit {limit})")
        }
        VmError::DivisionByZero => "division by zero during comptime evaluation".to_string(),
        VmError::IntegerOverflow => "integer overflow during comptime evaluation".to_string(),
        VmError::SizeLimitExceeded => "comptime numeric size limit exceeded".to_string(),
        VmError::InvalidLiteral(msg) => format!("invalid literal: {msg}"),
        VmError::BitVecError(msg) => format!("bitvec error: {msg}"),
        VmError::TypeMismatch { expected, detail } => {
            let clean = sanitize_vm_detail(fcu, detail);
            format!("type mismatch (expected {expected}): {clean}")
        }
        VmError::FieldOutOfBounds { index, len } => {
            format!("field index {index} out of bounds for length {len}")
        }
        VmError::FieldOwnerMismatch { expected, found } => {
            let exp = expected
                .map(|d| format_decl_name(fcu, d))
                .unwrap_or_else(|| "<anonymous>".to_string());
            let fnd = found
                .map(|d| format_decl_name(fcu, d))
                .unwrap_or_else(|| "<anonymous>".to_string());
            format!("field owner mismatch: expected `{exp}`, found `{fnd}`")
        }
        VmError::UnknownField(sym) => format!("unknown field `{}`", fcu.pool.sym_str(*sym)),
        VmError::IndexOutOfBounds { index, len } => {
            format!("index {index} out of bounds for length {len}")
        }
        VmError::NonExhaustiveMatch => "non-exhaustive pattern match".to_string(),
        VmError::CompileError(msg) => msg.clone(),
        VmError::UnresolvedDecl(decl) => {
            format!(
                "missing comptime body for `{}`",
                format_decl_name(fcu, *decl)
            )
        }
        VmError::HostError(msg) => msg.clone(),
        VmError::LayoutError(msg) => format!("layout error: {msg}"),
        VmError::TypeIdError(msg) => format!("type identity error: {msg}"),
        VmError::SynthError(msg) => format!("type synthesis error: {msg}"),
        VmError::CmttError(msg) => format!("code quotation/splicing error: {msg}"),
        VmError::UnhandledEffect(decl) => {
            format!(
                "unhandled effect `{}` in comptime context",
                format_decl_name(fcu, *decl)
            )
        }
        VmError::InvalidControlFlow(msg) => format!("invalid control flow: {msg}"),
        VmError::UnsupportedOp(op) => format!("unsupported comptime operation `{op:?}`"),
        VmError::Suspended(_) => {
            "comptime evaluation suspended awaiting unresolved dependency".to_string()
        }
        VmError::InvalidOperation(msg) => msg.clone(),
    }
}

fn sanitize_vm_detail(fcu: &Fcu, detail: &str) -> String {
    let mut out = String::with_capacity(detail.len());
    let bytes = detail.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if detail[i..].starts_with("DeclId(") {
            let start = i + "DeclId(".len();
            if let Some(rel_end) = detail[start..].find(')') {
                if let Ok(raw_id) = detail[start..start + rel_end].parse::<u32>() {
                    out.push('`');
                    out.push_str(&format_decl_name(fcu, DeclId(raw_id)));
                    out.push('`');
                    i = start + rel_end + 1;
                    continue;
                }
            }
        }
        if detail[i..].starts_with("TermId(") {
            let start = i + "TermId(".len();
            if let Some(rel_end) = detail[start..].find(')') {
                out.push_str("<term>");
                i = start + rel_end + 1;
                continue;
            }
        }
        let ch = detail[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn short_decl_name(fcu: &Fcu, decl: DeclId) -> String {
    if let Some(meta) = fcu.decls.meta(decl) {
        let name = fcu.pool.sym_str(meta.name);
        if !name.is_empty() {
            return name.to_string();
        }
    }
    if let Some(path) = fcu.cold_meta.decl_path(decl) {
        return path
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&path)
            .to_string();
    }
    "<unknown>".to_string()
}

fn write_term(
    fcu: &Fcu,
    clause_scope: &[(SymId, Option<(u32, u32)>, TermId, TermId)],
    term: TermId,
    depth: u32,
    out: &mut String,
) {
    if depth >= MAX_DISPLAY_DEPTH {
        out.push_str("...");
        return;
    }
    if term == TermId::ANY_TYPE {
        out.push('_');
        return;
    }
    let pool = &fcu.pool;
    match pool.view(term) {
        TermData::Primitive(p) => out.push_str(&format_primitive(p)),
        TermData::DomainMarker(dm) => match dm {
            DomainMarker::ClosureContext => out.push_str("ClosureContext"),
            DomainMarker::EffectRow => out.push_str("EffectRow"),
            DomainMarker::ErrorRow => out.push_str("ErrorRow"),
            DomainMarker::Reachability => out.push_str("Reachability"),
            DomainMarker::Any => out.push_str("Any"),
        },
        TermData::Optional(inner) => {
            out.push('?');
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::Pointer(inner) => {
            out.push('*');
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::Lift(inner) => {
            out.push_str("lift ");
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::PureFunction(inner) => {
            out.push_str("pure ");
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::UnsafeFunction(inner) => {
            out.push_str("unsafe ");
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => {
            out.push_str("^attrs.abi(.");
            out.push_str(abi.sym_str());
            out.push_str(") ");
            if variadic {
                out.push_str("variadic ");
            }
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::ComptimeFunction(inner) => {
            out.push_str("comptime ");
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::NormalFormFunction { inner, .. } => {
            write_term(fcu, clause_scope, inner, depth + 1, out);
        }
        TermData::Function { params, result } => {
            out.push_str("fn(");
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if p.sort == Sort::ComptimeValue {
                    out.push_str("comptime ");
                }
                write_term(fcu, clause_scope, p.ty, depth + 1, out);
            }
            out.push_str(") -> ");
            write_term(fcu, clause_scope, result, depth + 1, out);
        }
        TermData::Nominal { decl, args } => {
            out.push_str(&short_decl_name(fcu, decl));
            let visible_args: Vec<TermId> = args
                .into_iter()
                .filter(|&a| !is_hidden_default_alloc_arg(fcu, a))
                .collect();
            if !visible_args.is_empty() {
                out.push('<');
                for (i, a) in visible_args.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_term(fcu, clause_scope, a, depth + 1, out);
                }
                out.push('>');
            }
        }
        TermData::TraitObject { interface, args } => {
            out.push_str("dyn ");
            out.push_str(&short_decl_name(fcu, interface));
            if !args.is_empty() {
                out.push('<');
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_term(fcu, clause_scope, a, depth + 1, out);
                }
                out.push('>');
            }
        }
        TermData::RefinedTrait {
            base,
            interface,
            args,
        } => {
            out.push_str("refines { Itself :- ");
            out.push_str(&short_decl_name(fcu, interface));
            if !args.is_empty() {
                out.push('<');
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_term(fcu, clause_scope, a, depth + 1, out);
                }
                out.push('>');
            }
            out.push_str(" } ");
            write_term(fcu, clause_scope, base, depth + 1, out);
        }
        TermData::RefinedCallback { base, guarantees } => {
            out.push_str("refines { ");
            let mut first = true;
            if (guarantees & semantic_pool::callback_guarantee::REPEATABLE) != 0 {
                out.push_str("repeatable(itself)");
                first = false;
            }
            if (guarantees & semantic_pool::callback_guarantee::NONESCAPING_ARGS) != 0 {
                if !first {
                    out.push_str(" and ");
                }
                out.push_str("nonescaping_args(itself)");
                first = false;
            }
            if (guarantees & semantic_pool::callback_guarantee::RETURNS_ONLY) != 0 {
                if !first {
                    out.push_str(" and ");
                }
                out.push_str("returns_only(itself)");
            }
            out.push_str(" } (");
            write_term(fcu, clause_scope, base, depth + 1, out);
            out.push(')');
        }
        TermData::NormalForm { head, args, .. } => {
            let head_name = short_decl_name(fcu, head);
            if head_name == "Tuple" && args.len() == 1 {
                let unpacked: Option<smallvec::SmallVec<[TermId; 8]>> = match pool.view(args[0]) {
                    TermData::ValTuple(elems) | TermData::Tuple(elems) => {
                        Some(elems.into_iter().collect())
                    }
                    TermData::ValListConcat { parts, .. } => Some(parts.into_iter().collect()),
                    TermData::ValNominal {
                        variant: None,
                        fields,
                        ..
                    } => Some(fields.into_iter().collect()),
                    _ => None,
                };
                if let Some(elems) = unpacked {
                    out.push('(');
                    for (i, e) in elems.into_iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        write_term(fcu, clause_scope, e, depth + 1, out);
                    }
                    out.push(')');
                    return;
                }
            }
            out.push_str(&head_name);
            if !args.is_empty() {
                out.push('<');
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_term(fcu, clause_scope, a, depth + 1, out);
                }
                out.push('>');
            }
        }
        TermData::ErrorResult { errors, result } => {
            if !errors.is_empty() {
                out.push('!');
                if errors.len() == 1 {
                    write_term(fcu, clause_scope, errors[0], depth + 1, out);
                } else {
                    out.push('[');
                    for (i, e) in errors.into_iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        write_term(fcu, clause_scope, e, depth + 1, out);
                    }
                    out.push(']');
                }
                out.push(' ');
            }
            write_term(fcu, clause_scope, result, depth + 1, out);
        }
        TermData::DeferredErrorResult { errors, result } => {
            out.push('!');
            write_term(fcu, clause_scope, errors, depth + 1, out);
            out.push(' ');
            write_term(fcu, clause_scope, result, depth + 1, out);
        }
        TermData::Computation { effects, result } => {
            if !effects.is_empty() {
                out.push('#');
                if effects.len() == 1 {
                    out.push_str(&short_decl_name(fcu, effects[0].decl));
                } else {
                    out.push('[');
                    for (i, eff) in effects.into_iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(&short_decl_name(fcu, eff.decl));
                    }
                    out.push(']');
                }
                out.push(' ');
            }
            write_term(fcu, clause_scope, result, depth + 1, out);
        }
        TermData::ContextualClosure { signature, .. } | TermData::Closure { signature, .. } => {
            write_term(fcu, clause_scope, signature, depth + 1, out);
        }
        TermData::ClosureContextValue(items) | TermData::Tuple(items) => {
            out.push('(');
            for (i, item) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_term(fcu, clause_scope, item, depth + 1, out);
            }
            out.push(')');
        }
        TermData::Record(fields) => {
            out.push_str("{ ");
            for (i, (sym, fty)) in fields.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(pool.sym_str(sym));
                out.push_str(": ");
                write_term(fcu, clause_scope, fty, depth + 1, out);
            }
            out.push_str(" }");
        }
        TermData::FieldType { subject, field } => {
            write_term(fcu, clause_scope, subject, depth + 1, out);
            out.push('.');
            write_term(fcu, clause_scope, field, depth + 1, out);
        }
        TermData::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            write_term(fcu, clause_scope, subject, depth + 1, out);
            out.push('.');
            write_term(fcu, clause_scope, variant, depth + 1, out);
            out.push('.');
            write_term(fcu, clause_scope, field, depth + 1, out);
        }
        TermData::TupleAppend { tuple, element } => {
            out.push_str("TupleAppend<");
            write_term(fcu, clause_scope, tuple, depth + 1, out);
            out.push_str(", ");
            write_term(fcu, clause_scope, element, depth + 1, out);
            out.push('>');
        }
        TermData::AssociatedType {
            interface,
            member,
            subject,
            args,
        }
        | TermData::AssociatedValue {
            interface,
            member,
            subject,
            args,
        } => {
            write_term(fcu, clause_scope, subject, depth + 1, out);
            out.push_str(".as(");
            out.push_str(&short_decl_name(fcu, interface));
            if !args.is_empty() {
                out.push('<');
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_term(fcu, clause_scope, a, depth + 1, out);
                }
                out.push('>');
            }
            out.push_str(").");
            out.push_str(&short_decl_name(fcu, member));
        }
        TermData::AssociatedTypeCall {
            interface,
            member,
            subject,
            args,
            call_args,
        } => {
            write_term(fcu, clause_scope, subject, depth + 1, out);
            out.push_str(".as(");
            out.push_str(&short_decl_name(fcu, interface));
            if !args.is_empty() {
                out.push('<');
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_term(fcu, clause_scope, a, depth + 1, out);
                }
                out.push('>');
            }
            out.push_str(").");
            out.push_str(&short_decl_name(fcu, member));
            if !call_args.is_empty() {
                out.push('(');
                for (i, a) in call_args.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_term(fcu, clause_scope, a, depth + 1, out);
                }
                out.push(')');
            }
        }
        TermData::ComptimeCall { decl, args, .. } => {
            out.push_str(&short_decl_name(fcu, decl));
            out.push('(');
            for (i, a) in args.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_term(fcu, clause_scope, a, depth + 1, out);
            }
            out.push(')');
        }
        TermData::CodeExpr { context, result } => {
            if pool.is_code_expr_unsafe(term) {
                out.push_str("unsafe ");
            }
            out.push('<');
            for (i, (sym, cty)) in context.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(pool.sym_str(sym));
                out.push_str(": ");
                write_term(fcu, clause_scope, cty, depth + 1, out);
            }
            out.push_str(" |- ");
            write_term(fcu, clause_scope, result, depth + 1, out);
            out.push('>');
        }
        TermData::CodePattern { subject, context } => {
            out.push_str("pattern<");
            write_term(fcu, clause_scope, subject, depth + 1, out);
            if !context.is_empty() {
                out.push_str(" |- ");
                for (i, (sym, cty)) in context.into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(pool.sym_str(sym));
                    out.push_str(": ");
                    write_term(fcu, clause_scope, cty, depth + 1, out);
                }
            }
            out.push('>');
        }
        TermData::Rigid { .. } => {
            if let Some(name) = rigid_param_name(fcu, clause_scope, term) {
                out.push_str(&name);
            } else {
                out.push_str("<type parameter>");
            }
        }
        TermData::Bound { index, .. } => {
            if let Some(&(sym, _, _, _)) = clause_scope.get(index as usize) {
                out.push_str(pool.sym_str(sym));
            } else {
                out.push('_');
            }
        }
        TermData::Hole { .. } => out.push('_'),
        TermData::RuntimeGlobal(gid) => {
            if let Some(info) = pool.global_runtime_info(gid) {
                out.push_str(&info.label);
            } else {
                out.push_str("<runtime global>");
            }
        }
        TermData::RuntimeField { base, field_index } => {
            write_term(fcu, clause_scope, base, depth + 1, out);
            out.push('.');
            out.push_str(&field_index.to_string());
        }
        TermData::TypeCore { body, .. } => write_term(fcu, clause_scope, body, depth + 1, out),
        TermData::ValUnit => out.push_str("()"),
        TermData::ValBool(b) => out.push_str(if b { "true" } else { "false" }),
        TermData::ValChar(c) => out.push_str(&format!("{c:?}")),
        TermData::ValFloat16(bits) => out.push_str(&format!("f16({bits:#06x})")),
        TermData::ValBFloat16(bits) => out.push_str(&format!("bf16({bits:#06x})")),
        TermData::ValFloat32(bits) => out.push_str(&format!("{}", f32::from_bits(bits))),
        TermData::ValFloat64(bits) => out.push_str(&format!("{}", f64::from_bits(bits))),
        TermData::ValInt(bi) => {
            if let Some(i) = bi.to_i32() {
                out.push_str(&i.to_string());
            } else if let Some(u) = bi.to_u64() {
                if bi.negative {
                    out.push('-');
                }
                out.push_str(&u.to_string());
            } else if bi.negative {
                out.push_str("-<bigint>");
            } else {
                out.push_str("<bigint>");
            }
        }
        TermData::ValDecimal(dec) => {
            if dec.negative {
                out.push('-');
            }
            out.push_str(pool.sym_str(dec.digits));
        }
        TermData::ValBitVec(bv) => out.push_str(&format!("bitvec<{}>", bv.width)),
        TermData::ValString(s) => out.push_str(&format!("{:?}", pool.sym_str(s))),
        TermData::ValSymbol(s) => {
            out.push('\'');
            out.push_str(pool.sym_str(s));
        }
        TermData::ValTuple(items) => {
            out.push('(');
            for (i, item) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_term(fcu, clause_scope, item, depth + 1, out);
            }
            out.push(')');
        }
        TermData::ValRecord(fields) => {
            out.push_str("{ ");
            for (i, (sym, v)) in fields.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(pool.sym_str(sym));
                out.push_str(": ");
                write_term(fcu, clause_scope, v, depth + 1, out);
            }
            out.push_str(" }");
        }
        TermData::ValNominal { ty, .. } | TermData::ValListConcat { ty, .. } => {
            write_term(fcu, clause_scope, ty, depth + 1, out);
        }
        TermData::ValOptional { value, .. } => match value {
            Some(v) => write_term(fcu, clause_scope, v, depth + 1, out),
            None => out.push_str("null"),
        },
        TermData::ValError { value, .. } => {
            out.push_str("error ");
            write_term(fcu, clause_scope, value, depth + 1, out);
        }
        TermData::ValFunction { decl, .. } => out.push_str(&short_decl_name(fcu, decl)),
        TermData::ValMethod { member, .. } => out.push_str(&short_decl_name(fcu, member)),
        TermData::ValClosureSnapshot { factory, .. } => {
            out.push_str(&short_decl_name(fcu, factory));
        }
        TermData::ValClosure { ty, .. } => {
            write_term(fcu, clause_scope, ty, depth + 1, out);
        }
        TermData::ValStoreHandle { .. } => out.push_str("<store handle>"),
    }
}

fn is_hidden_default_alloc_arg(fcu: &Fcu, term: TermId) -> bool {
    match fcu.pool.view(term) {
        TermData::RuntimeGlobal(gid) => {
            fcu.runtime_origins.origin(gid) == Some(fcu::GlobalRuntimeOrigin::DefaultAllocator)
                || fcu
                    .pool
                    .global_runtime_info(gid)
                    .is_some_and(|info| info.label == "std.mem.DefaultAllocator.default")
        }
        TermData::Nominal { decl, args } if args.is_empty() => fcu
            .cold_meta
            .decl_path(decl)
            .is_some_and(|p| p == "std.mem.SystemAllocator" || p == "std.SystemAllocator"),
        _ => false,
    }
}
