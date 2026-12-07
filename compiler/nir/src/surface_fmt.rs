//! Flurry surface-syntax pretty-printer for NIR terms, declarations,
//! type predicates, and patterns.
//!
//! This module is strictly for human-facing diagnostics. Structural IR dumps
//! continue to use the Lisp S-expression `fmt::Display` implementations on
//! NIR types.

use crate::program::{DescriptionLiteral, Literal, Pattern, TypePredicate};
use crate::{
    DeclarationId, IntegerTerm, MatchPattern, Parameter, Primitive, SlotSelector, Term, Universe,
};
use std::fmt::Write as _;

/// Resolves semantic declaration identities and signature metadata for
/// surface-syntax formatting without hardcoding specific library definitions.
pub trait SurfaceNames {
    /// Return the human-readable name for a declaration, if known.
    fn declaration_name(&self, id: DeclarationId) -> Option<String>;

    /// Return whether parameter `arg_index` of `head` is a variadic (`...`)
    /// parameter according to its declaration signature.
    fn is_variadic_param(&self, _head: DeclarationId, _arg_index: usize) -> bool {
        false
    }

    /// Return the human-readable name for variant `index` of enum `decl`, if known.
    fn variant_name(&self, _decl: DeclarationId, _index: u32) -> Option<String> {
        None
    }
}

/// Default [`SurfaceNames`] implementation with no name table.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoSurfaceNames;

impl SurfaceNames for NoSurfaceNames {
    fn declaration_name(&self, _id: DeclarationId) -> Option<String> {
        None
    }
}

/// Format a declaration identity using `names`, falling back to `decl#<local>`.
pub fn fmt_decl(id: DeclarationId, names: &dyn SurfaceNames) -> String {
    names
        .declaration_name(id)
        .unwrap_or_else(|| format!("decl#{}", id.local))
}

/// Format a NIR [`Term`] in Flurry surface syntax.
pub fn fmt_term(term: &Term, names: &dyn SurfaceNames) -> String {
    let mut out = String::new();
    write_term(&mut out, term, names);
    out
}

/// Format a NIR [`TypePredicate`] in Flurry surface syntax.
pub fn fmt_predicate(pred: &TypePredicate, names: &dyn SurfaceNames) -> String {
    let mut out = String::new();
    write_predicate(&mut out, pred, names);
    out
}

/// Format a NIR [`Pattern`] in Flurry surface syntax.
pub fn fmt_pattern(pat: &Pattern, names: &dyn SurfaceNames) -> String {
    let mut out = String::new();
    write_pattern(&mut out, pat, names);
    out
}

fn write_primitive(out: &mut String, prim: Primitive) {
    match prim {
        Primitive::BitVec(width) => {
            let _ = write!(out, "BitVec<{width}>");
        }
        Primitive::Type => out.push_str("Type"),
        Primitive::Object => out.push_str("Object"),
        Primitive::Bool => out.push_str("bool"),
        Primitive::Char => out.push_str("char"),
        Primitive::Str => out.push_str("str"),
        Primitive::Symbol => out.push_str("Symbol"),
        Primitive::Integer => out.push_str("Integer"),
        Primitive::Float => out.push_str("Float"),
        Primitive::Unit => out.push_str("()"),
        Primitive::Void => out.push_str("void"),
        Primitive::Never => out.push_str("never"),
        Primitive::Continuation => out.push_str("Continuation"),
        Primitive::MemoryView => out.push_str("MemoryView"),
        Primitive::MemoryEffect => out.push_str("MemoryEffect"),
        Primitive::I8 => out.push_str("i8"),
        Primitive::I16 => out.push_str("i16"),
        Primitive::I32 => out.push_str("i32"),
        Primitive::I64 => out.push_str("i64"),
        Primitive::I128 => out.push_str("i128"),
        Primitive::U8 => out.push_str("u8"),
        Primitive::U16 => out.push_str("u16"),
        Primitive::U32 => out.push_str("u32"),
        Primitive::U64 => out.push_str("u64"),
        Primitive::U128 => out.push_str("u128"),
        Primitive::Isize => out.push_str("isize"),
        Primitive::Usize => out.push_str("usize"),
        Primitive::F16 => out.push_str("f16"),
        Primitive::Bf16 => out.push_str("bf16"),
        Primitive::F32 => out.push_str("f32"),
        Primitive::F64 => out.push_str("f64"),
    }
}

fn write_applied(
    out: &mut String,
    head: DeclarationId,
    arguments: &[Term],
    names: &dyn SurfaceNames,
) {
    out.push_str(&fmt_decl(head, names));
    if arguments.is_empty() {
        return;
    }
    out.push('<');
    let mut first = true;
    for (idx, arg) in arguments.iter().enumerate() {
        if names.is_variadic_param(head, idx) {
            if let Term::NominalValue {
                variant: None,
                fields,
                ..
            } = arg
            {
                for field in fields {
                    if !first {
                        out.push_str(", ");
                    }
                    first = false;
                    write_term(out, field, names);
                }
                continue;
            }
            if !first {
                out.push_str(", ");
            }
            first = false;
            out.push_str("...");
            write_term(out, arg, names);
        } else {
            if !first {
                out.push_str(", ");
            }
            first = false;
            write_term(out, arg, names);
        }
    }
    out.push('>');
}

fn write_function_sig(
    out: &mut String,
    parameters: &[Parameter],
    result: &Term,
    variadic_index: Option<usize>,
    names: &dyn SurfaceNames,
) {
    out.push_str("fn(");
    for (idx, param) in parameters.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        if variadic_index == Some(idx) {
            out.push_str("...");
        }
        write_term(out, &param.ty, names);
    }
    out.push_str(") -> ");
    write_term(out, result, names);
}

fn write_term_list(out: &mut String, terms: &[Term], sep: &str, names: &dyn SurfaceNames) {
    for (idx, term) in terms.iter().enumerate() {
        if idx > 0 {
            out.push_str(sep);
        }
        write_term(out, term, names);
    }
}

fn write_tuple_items(out: &mut String, items: &[Term], names: &dyn SurfaceNames) {
    out.push('(');
    write_term_list(out, items, ", ", names);
    if items.len() == 1 {
        out.push(',');
    }
    out.push(')');
}

fn write_record_fields(out: &mut String, fields: &[(String, Term)], names: &dyn SurfaceNames) {
    if fields.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push_str("{ ");
    for (idx, (label, value)) in fields.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(label);
        out.push_str(": ");
        write_term(out, value, names);
    }
    out.push_str(" }");
}

fn write_term(out: &mut String, term: &Term, names: &dyn SurfaceNames) {
    match term {
        Term::Primitive(prim) => write_primitive(out, *prim),
        Term::ErrorResult { errors, result } => {
            write_term(out, result, names);
            if errors.is_empty() {
                return;
            }
            out.push_str(" ! ");
            if errors.len() == 1 {
                write_term(out, &errors[0], names);
            } else {
                out.push('[');
                write_term_list(out, errors, ", ", names);
                out.push(']');
            }
        }
        Term::DeferredErrorResult { errors, result } => {
            write_term(out, result, names);
            out.push_str(" ! ");
            write_term(out, errors, names);
        }
        Term::FieldType { subject, field } => {
            out.push_str("FieldType<");
            write_term(out, subject, names);
            out.push_str(", ");
            write_term(out, field, names);
            out.push('>');
        }
        Term::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            out.push_str("VariantFieldType<");
            write_term(out, subject, names);
            out.push_str(", ");
            write_term(out, variant, names);
            out.push_str(", ");
            write_term(out, field, names);
            out.push('>');
        }
        Term::TupleAppend { tuple, element } => {
            out.push_str("TupleAppend<");
            write_term(out, tuple, names);
            out.push_str(", ");
            write_term(out, element, names);
            out.push('>');
        }
        Term::Computation { effects, result } => {
            write_term(out, result, names);
            if effects.is_empty() {
                return;
            }
            out.push_str(" / ");
            if effects.len() == 1 {
                write_applied(out, effects[0].declaration, &effects[0].arguments, names);
            } else {
                out.push('[');
                for (idx, op) in effects.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    write_applied(out, op.declaration, &op.arguments, names);
                }
                out.push(']');
            }
        }
        Term::AssociatedType {
            origin,
            arguments,
            subject,
        } => {
            write_term(out, subject, names);
            out.push_str(".as(");
            write_applied(out, origin.interface, arguments, names);
            out.push_str(").");
            out.push_str(&fmt_decl(origin.member, names));
        }
        Term::AssociatedValue(proj) => {
            write_term(out, &proj.subject, names);
            out.push_str(".as(");
            write_applied(out, proj.origin.interface, &proj.arguments, names);
            out.push_str(").");
            out.push_str(&fmt_decl(proj.origin.member, names));
        }
        Term::CodeExpr(code) => {
            out.push_str("< ");
            for (idx, (name, ty)) in code.context.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(name);
                out.push_str(": ");
                write_term(out, ty, names);
            }
            if !code.context.is_empty() {
                out.push(' ');
            }
            out.push_str("|- ");
            write_term(out, &code.result, names);
            out.push_str(" >");
        }
        Term::CodePattern(code) => {
            out.push_str("< ");
            write_term(out, &code.subject, names);
            out.push_str(" |-");
            for (idx, (name, ty)) in code.context.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push(' ');
                out.push_str(name);
                out.push_str(": ");
                write_term(out, ty, names);
            }
            out.push_str(" >");
        }
        Term::AssociatedTypeCall(call) => {
            write_term(out, &call.subject, names);
            out.push_str(".as(");
            write_applied(out, call.origin.interface, &call.arguments, names);
            out.push_str(").");
            out.push_str(&fmt_decl(call.origin.member, names));
            out.push('(');
            write_term_list(out, &call.call_arguments, ", ", names);
            out.push(')');
        }
        Term::ComptimeCall(call) => {
            write_applied(out, call.declaration, &call.type_arguments, names);
            out.push('(');
            write_term_list(out, &call.arguments, ", ", names);
            out.push(')');
        }
        Term::Nominal {
            declaration,
            arguments,
        } => write_applied(out, *declaration, arguments, names),
        Term::TraitObject {
            interface,
            arguments,
        } => {
            out.push_str("dyn ");
            write_applied(out, *interface, arguments, names);
        }
        Term::NormalForm {
            head,
            sort: _,
            arguments,
        } => write_applied(out, *head, arguments, names),
        Term::ClosureContextType => out.push_str("ClosureContext"),
        Term::EffectRowType => out.push_str("Type.vars.EffectRow"),
        Term::ErrorRowType => out.push_str("Type.vars.ErrorRow"),
        Term::ReachabilityType => out.push_str("Type.vars.Reachability"),
        Term::AnyType => out.push_str("Type.vars.Any"),
        Term::ClosureContextValue(types) => {
            out.push_str("context[");
            write_term_list(out, types, ", ", names);
            out.push(']');
        }
        Term::ContextualClosure { context, signature } => {
            out.push('[');
            write_term(out, context, names);
            out.push_str("] ");
            write_term(out, signature, names);
        }
        Term::Closure {
            environment,
            signature,
        } => {
            if !environment.is_empty() {
                out.push('[');
                write_term_list(out, environment, ", ", names);
                out.push_str("] ");
            }
            write_term(out, signature, names);
        }
        Term::Tuple(items) | Term::TupleValue(items) => write_tuple_items(out, items, names),
        Term::Record(fields) | Term::RecordValue(fields) => {
            write_record_fields(out, fields, names);
        }
        Term::ListConcat { ty: _, parts } => {
            write_term_list(out, parts, " ++ ", names);
        }
        Term::NominalValue {
            ty,
            variant,
            fields,
        } => match variant {
            Some(index) => {
                let decl = match ty.as_ref() {
                    Term::Nominal { declaration, .. } => Some(*declaration),
                    Term::NormalForm { head, .. } => Some(*head),
                    _ => None,
                };
                if let Some(vname) = decl.and_then(|d| names.variant_name(d, *index)) {
                    out.push_str(&vname);
                } else {
                    write_term(out, ty, names);
                    let _ = write!(out, ".variant#{index}");
                }
                if !fields.is_empty() {
                    out.push('(');
                    write_term_list(out, fields, ", ", names);
                    out.push(')');
                }
            }
            None => {
                if matches!(ty.as_ref(), Term::NormalForm { .. }) {
                    out.push('[');
                    write_term_list(out, fields, ", ", names);
                    out.push(']');
                } else {
                    write_term(out, ty, names);
                    out.push('(');
                    write_term_list(out, fields, ", ", names);
                    out.push(')');
                }
            }
        },
        Term::OptionalValue { ty: _, value } => match value {
            Some(inner) => {
                out.push('?');
                write_term(out, inner, names);
            }
            None => out.push_str("null"),
        },
        Term::ErrorValue {
            ty: _,
            label,
            value,
        } => match label {
            None => {
                write_term(out, value, names);
                out.push('!');
            }
            Some(err_ty) => {
                out.push_str("err<");
                write_term(out, err_ty, names);
                out.push_str(">(");
                write_term(out, value, names);
                out.push(')');
            }
        },
        Term::Optional(inner) => {
            out.push('?');
            write_term(out, inner, names);
        }
        Term::Pointer(inner) => {
            out.push('*');
            write_term(out, inner, names);
        }
        Term::Lift(inner) => {
            out.push_str("lift ");
            write_term(out, inner, names);
        }
        Term::ComptimeFunction(inner) => {
            out.push_str("comptime ");
            write_term(out, inner, names);
        }
        Term::NormalFormFunction(inner, variadic_idx) => {
            out.push_str("comptime ");
            match inner.as_ref() {
                Term::Function { parameters, result } => {
                    write_function_sig(out, parameters, result, *variadic_idx, names);
                }
                other => write_term(out, other, names),
            }
        }
        Term::UnsafeFunction(inner) => {
            out.push_str("unsafe ");
            write_term(out, inner, names);
        }
        Term::PureFunction(inner) => {
            out.push_str("pure ");
            write_term(out, inner, names);
        }
        Term::Function { parameters, result } => {
            write_function_sig(out, parameters, result, None, names);
        }
        Term::Hole { index, sort: _ } => {
            let _ = write!(out, "_{index}");
        }
        Term::Bound {
            depth,
            index,
            sort: _,
        } => {
            if *depth == 0 {
                let _ = write!(out, "${index}");
            } else {
                let _ = write!(out, "${depth}.{index}");
            }
        }
        Term::Rigid {
            declaration,
            sort: _,
        } => {
            if let Some(name) = names.declaration_name(*declaration) {
                out.push_str(&name);
            } else {
                let _ = write!(out, "T#{}", declaration.local);
            }
        }
        Term::Runtime(id) => {
            if id.instance == 0 {
                let _ = write!(out, "rt#{}", id.local);
            } else {
                let _ = write!(out, "rt#{}.{}", id.instance, id.local);
            }
        }
        Term::RuntimeField { base, index } => {
            write_term(out, base, names);
            let _ = write!(out, ".{index}");
        }
        Term::Unit => out.push_str("()"),
        Term::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Term::Char(ch) => {
            let _ = write!(out, "{ch:?}");
        }
        Term::BitVec(bv) => {
            let _ = write!(out, "{bv}");
        }
        Term::Float16(bits) => {
            let _ = write!(out, "f16(0x{bits:04x})");
        }
        Term::BFloat16(bits) => {
            let _ = write!(out, "bf16(0x{bits:04x})");
        }
        Term::Float32(bits) => {
            let _ = write!(out, "{}", f32::from_bits(*bits));
        }
        Term::Float64(bits) => {
            let _ = write!(out, "{}", f64::from_bits(*bits));
        }
        Term::String(s) => {
            let _ = write!(out, "{s:?}");
        }
        Term::Symbol(s) => {
            out.push('\'');
            out.push_str(s);
        }
        Term::MethodValue(method) => {
            write_term(out, &method.subject, names);
            out.push_str(".as(");
            write_applied(
                out,
                method.interface.declaration,
                &method.interface.arguments,
                names,
            );
            out.push_str(").");
            write_applied(out, method.member, &method.method_arguments, names);
        }
        Term::FunctionValue {
            declaration,
            arguments,
        } => write_applied(out, *declaration, arguments, names),
        Term::ClosureSnapshot { factory, arguments } => {
            write_applied(out, *factory, arguments, names);
        }
        Term::ClosureValue { ty, .. } => {
            out.push_str("<closure: ");
            write_term(out, ty, names);
            out.push('>');
        }
        Term::Integer(value) => {
            let _ = write!(out, "{value}");
        }
        Term::Float(value) => {
            let _ = write!(out, "{value}");
        }
        Term::Value { store, index } => {
            let _ = write!(out, "val#{store}.{index}");
        }
    }
}

fn write_int_term(out: &mut String, term: &IntegerTerm, names: &dyn SurfaceNames) {
    match term.variable {
        None => {
            let _ = write!(out, "{}", term.offset);
        }
        Some(id) => {
            let name = names
                .declaration_name(id)
                .unwrap_or_else(|| format!("T#{}", id.local));
            out.push_str(&name);
            if term.offset > 0 {
                let _ = write!(out, " + {}", term.offset);
            } else if term.offset < 0 {
                let _ = write!(out, " - {}", term.offset.unsigned_abs());
            }
        }
    }
}

fn write_predicate(out: &mut String, pred: &TypePredicate, names: &dyn SurfaceNames) {
    match pred {
        TypePredicate::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        TypePredicate::Trait(req) => {
            write_term(out, &req.subject, names);
            out.push_str(": ");
            write_applied(out, req.interface, &req.interface_arguments, names);
        }
        TypePredicate::Equal(left, right) => {
            write_term(out, left, names);
            out.push_str(" == ");
            write_term(out, right, names);
        }
        TypePredicate::IntLe(left, right) => {
            write_int_term(out, left, names);
            out.push_str(" <= ");
            write_int_term(out, right, names);
        }
        TypePredicate::Kind(ty, kind) => {
            write_term(out, ty, names);
            let _ = write!(out, " is {kind}");
        }
        TypePredicate::NotSized(ty) => {
            out.push_str("!Sized<");
            write_term(out, ty, names);
            out.push('>');
        }
        TypePredicate::HasField { subject, field } => {
            out.push_str("HasField<");
            write_term(out, subject, names);
            out.push_str(", ");
            write_term(out, field, names);
            out.push('>');
        }
        TypePredicate::InUniverse(ty, universe) => {
            write_term(out, ty, names);
            out.push_str(" in ");
            out.push_str(match universe {
                Universe::Comptime => "comptime",
                Universe::Runtime => "runtime",
                Universe::TypeLevel => "Type",
            });
        }
        TypePredicate::Qualified(ty, qualifier) => {
            write_term(out, ty, names);
            let _ = write!(out, " is {qualifier}");
        }
        TypePredicate::HasSlot { subject, slot } => {
            out.push_str("HasSlot<");
            write_term(out, subject, names);
            out.push_str(", ");
            match slot {
                SlotSelector::Field(name) => {
                    out.push_str("field ");
                    out.push_str(name);
                }
                SlotSelector::Index(index) => {
                    let _ = write!(out, "index {index}");
                }
                SlotSelector::Variant(name) => {
                    out.push_str("variant ");
                    out.push_str(name);
                }
            }
            out.push('>');
        }
        TypePredicate::Matches {
            domain: _,
            subject,
            pattern,
        } => {
            write_term(out, subject, names);
            out.push_str(" matches ");
            write_match_pattern(out, pattern, names);
        }
        TypePredicate::Compatible {
            domain: _,
            left,
            right,
        } => {
            out.push_str("Compatible<");
            write_term(out, left, names);
            out.push_str(", ");
            write_term(out, right, names);
            out.push('>');
        }
        TypePredicate::Subtype { sub, sup } => {
            write_term(out, sub, names);
            out.push_str(" <: ");
            write_term(out, sup, names);
        }
        TypePredicate::BvUnsignedLe { left, right, width } => {
            let _ = write!(out, "bv_ule<{width}>(");
            write_term(out, left, names);
            out.push_str(", ");
            write_term(out, right, names);
            out.push(')');
        }
        TypePredicate::BvSignedLe { left, right, width } => {
            let _ = write!(out, "bv_sle<{width}>(");
            write_term(out, left, names);
            out.push_str(", ");
            write_term(out, right, names);
            out.push(')');
        }
        TypePredicate::HasHeadShape { subject, head } => {
            out.push_str("has_head(");
            write_term(out, subject, names);
            out.push_str(", ");
            out.push_str(&fmt_decl(*head, names));
            out.push(')');
        }
        TypePredicate::IntCongruent {
            term,
            remainder,
            modulus,
        } => {
            let _ = write!(out, "({term} % {modulus} == {remainder})");
        }
        TypePredicate::RowContains { kind, row, label } => {
            let _ = write!(out, "row_contains<{kind}>(");
            write_term(out, row, names);
            out.push_str(", ");
            match label {
                crate::RowLabel::Error(ty) => write_term(out, ty, names),
                crate::RowLabel::Effect(op) => {
                    out.push_str(&fmt_decl(op.declaration, names));
                    if !op.arguments.is_empty() {
                        out.push('<');
                        for (i, arg) in op.arguments.iter().enumerate() {
                            if i > 0 {
                                out.push_str(", ");
                            }
                            write_term(out, arg, names);
                        }
                        out.push('>');
                    }
                }
            }
            out.push(')');
        }
        TypePredicate::RowSubset { kind, left, right } => {
            let _ = write!(out, "row_subset<{kind}>(");
            write_term(out, left, names);
            out.push_str(", ");
            write_term(out, right, names);
            out.push(')');
        }
        TypePredicate::RowDisjoint { kind, left, right } => {
            let _ = write!(out, "row_disjoint<{kind}>(");
            write_term(out, left, names);
            out.push_str(", ");
            write_term(out, right, names);
            out.push(')');
        }
        TypePredicate::PredicateCall {
            definition,
            arguments,
        } => {
            out.push_str(&fmt_decl(*definition, names));
            out.push('(');
            for (idx, arg) in arguments.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_term(out, arg, names);
            }
            out.push(')');
        }
        TypePredicate::Not(inner) => {
            let needs_parens = matches!(
                inner.as_ref(),
                TypePredicate::And(_)
                    | TypePredicate::Or(_)
                    | TypePredicate::Equal(..)
                    | TypePredicate::IntLe(..)
                    | TypePredicate::InUniverse(..)
                    | TypePredicate::Qualified(..)
                    | TypePredicate::Kind(..)
                    | TypePredicate::Matches { .. }
                    | TypePredicate::Subtype { .. }
            );
            out.push('!');
            if needs_parens {
                out.push('(');
                write_predicate(out, inner, names);
                out.push(')');
            } else {
                write_predicate(out, inner, names);
            }
        }
        TypePredicate::And(parts) => {
            if parts.is_empty() {
                out.push_str("true");
                return;
            }
            for (idx, part) in parts.iter().enumerate() {
                if idx > 0 {
                    out.push_str(" && ");
                }
                let parens = matches!(part, TypePredicate::Or(_));
                if parens {
                    out.push('(');
                }
                write_predicate(out, part, names);
                if parens {
                    out.push(')');
                }
            }
        }
        TypePredicate::Or(parts) => {
            if parts.is_empty() {
                out.push_str("false");
                return;
            }
            for (idx, part) in parts.iter().enumerate() {
                if idx > 0 {
                    out.push_str(" || ");
                }
                let parens = matches!(part, TypePredicate::And(_));
                if parens {
                    out.push('(');
                }
                write_predicate(out, part, names);
                if parens {
                    out.push(')');
                }
            }
        }
    }
}

fn write_match_pattern(out: &mut String, pattern: &MatchPattern, names: &dyn SurfaceNames) {
    match pattern {
        MatchPattern::Wild => out.push('_'),
        MatchPattern::Exact(term) => write_term(out, term, names),
        MatchPattern::Head(decl) => out.push_str(&fmt_decl(*decl, names)),
        MatchPattern::Tuple(elements) => {
            out.push('(');
            for (idx, elem) in elements.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_match_pattern(out, elem, names);
            }
            if elements.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        MatchPattern::Or(alternatives) => {
            if alternatives.is_empty() {
                out.push_str("()");
                return;
            }
            for (idx, alt) in alternatives.iter().enumerate() {
                if idx > 0 {
                    out.push_str(" | ");
                }
                write_match_pattern(out, alt, names);
            }
        }
    }
}

fn write_literal(out: &mut String, lit: &Literal) {
    match lit {
        Literal::Description(DescriptionLiteral::Any) => out.push_str("Any"),
        Literal::Description(other) => {
            let _ = write!(out, "{other}");
        }
        Literal::PendingInteger { spelling, negative }
        | Literal::PendingFloat { spelling, negative } => {
            if *negative {
                out.push('-');
            }
            out.push_str(spelling);
        }
        Literal::BitVec { width, words } => {
            let _ = write!(out, "BitVec<{width}>({words:?})");
        }
        Literal::Float16(bits) => {
            let _ = write!(out, "f16(0x{bits:04x})");
        }
        Literal::BFloat16(bits) => {
            let _ = write!(out, "bf16(0x{bits:04x})");
        }
        Literal::Float32(bits) => {
            let _ = write!(out, "{}", f32::from_bits(*bits));
        }
        Literal::Float64(bits) => {
            let _ = write!(out, "{}", f64::from_bits(*bits));
        }
        Literal::SignedInteger(v) => {
            let _ = write!(out, "{v}");
        }
        Literal::UnsignedInteger(v) => {
            let _ = write!(out, "{v}");
        }
        Literal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Literal::Char(ch) => {
            let _ = write!(out, "{ch:?}");
        }
        Literal::String(s) => {
            let _ = write!(out, "{s:?}");
        }
        Literal::Symbol(s) => {
            out.push('\'');
            out.push_str(s);
        }
        Literal::Integer(s) | Literal::Float(s) => out.push_str(s),
    }
}

fn write_pattern_list(out: &mut String, pats: &[Pattern], sep: &str, names: &dyn SurfaceNames) {
    for (idx, pat) in pats.iter().enumerate() {
        if idx > 0 {
            out.push_str(sep);
        }
        write_pattern(out, pat, names);
    }
}

fn write_pattern(out: &mut String, pat: &Pattern, names: &dyn SurfaceNames) {
    match pat {
        Pattern::OptionalPresent(inner) => {
            write_pattern(out, inner, names);
            out.push('?');
        }
        Pattern::OptionalAbsent => out.push_str("null"),
        Pattern::ErrorResult { label, inner } => match label {
            None => {
                write_pattern(out, inner, names);
                out.push('!');
            }
            Some(err_ty) => {
                write_term(out, err_ty, names);
                out.push('(');
                write_pattern(out, inner, names);
                out.push(')');
            }
        },
        Pattern::CodeEvidence { outputs } => {
            out.push_str("code(");
            for (idx, (local, ty)) in outputs.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "_{}: ", local.index);
                write_term(out, ty, names);
            }
            out.push(')');
        }
        Pattern::NominalType {
            declaration,
            fields,
        }
        | Pattern::NormalForm {
            head: declaration,
            arguments: fields,
        } => {
            out.push_str(&fmt_decl(*declaration, names));
            if !fields.is_empty() {
                out.push('<');
                write_pattern_list(out, fields, ", ", names);
                out.push('>');
            }
        }
        Pattern::Observe { binding, inner } => {
            let _ = write!(out, "_{} @ ", binding.index);
            write_pattern(out, inner, names);
        }
        Pattern::Then { first, next, .. } => {
            write_pattern(out, first, names);
            out.push_str(" and ");
            write_pattern(out, next, names);
        }
        Pattern::Guard { pattern, .. } => {
            write_pattern(out, pattern, names);
            out.push_str(" if ...");
        }
        Pattern::Remap { pattern, .. } => write_pattern(out, pattern, names),
        Pattern::AnonymousRecord {
            names: field_names,
            fields,
        } => {
            if field_names.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{ ");
            for (idx, (label, field_pat)) in field_names.iter().zip(fields.iter()).enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                out.push_str(label);
                out.push_str(": ");
                write_pattern(out, field_pat, names);
            }
            out.push_str(" }");
        }
        Pattern::Record {
            declaration,
            fields,
        } => {
            out.push_str(&fmt_decl(*declaration, names));
            out.push('(');
            write_pattern_list(out, fields, ", ", names);
            out.push(')');
        }
        Pattern::Tuple(pats) | Pattern::TypeTuple(pats) => {
            out.push('(');
            write_pattern_list(out, pats, ", ", names);
            if pats.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        Pattern::Wild => out.push('_'),
        Pattern::Unit => out.push_str("()"),
        Pattern::Variant {
            declaration,
            index,
            fields,
        } => {
            if let Some(vname) = names.variant_name(*declaration, *index as u32) {
                out.push_str(&vname);
            } else {
                out.push_str(&fmt_decl(*declaration, names));
                let _ = write!(out, ".variant#{index}");
            }
            if !fields.is_empty() {
                out.push('(');
                write_pattern_list(out, fields, ", ", names);
                out.push(')');
            }
        }
        Pattern::Literal(lit) => write_literal(out, lit),
        Pattern::Binding { binding, inner } => {
            if matches!(inner.as_ref(), Pattern::Wild) {
                let _ = write!(out, "_{}", binding.index);
            } else {
                let _ = write!(out, "_{} @ ", binding.index);
                write_pattern(out, inner, names);
            }
        }
        Pattern::Or(pats) => write_pattern_list(out, pats, " | ", names),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::{LocalId, TraitRequirement};
    use crate::{Sort, TypeKind};
    use std::collections::{HashMap, HashSet};

    struct TestNames {
        decls: HashMap<DeclarationId, String>,
        variadics: HashSet<(DeclarationId, usize)>,
        variants: HashMap<(DeclarationId, u32), String>,
    }

    impl TestNames {
        fn new() -> Self {
            Self {
                decls: HashMap::new(),
                variadics: HashSet::new(),
                variants: HashMap::new(),
            }
        }

        fn with_decl(mut self, id: DeclarationId, name: &str) -> Self {
            self.decls.insert(id, name.to_string());
            self
        }

        fn with_variadic(mut self, head: DeclarationId, idx: usize) -> Self {
            self.variadics.insert((head, idx));
            self
        }

        fn with_variant(mut self, decl: DeclarationId, idx: u32, name: &str) -> Self {
            self.variants.insert((decl, idx), name.to_string());
            self
        }
    }

    impl SurfaceNames for TestNames {
        fn declaration_name(&self, id: DeclarationId) -> Option<String> {
            self.decls.get(&id).cloned()
        }

        fn is_variadic_param(&self, head: DeclarationId, arg_index: usize) -> bool {
            self.variadics.contains(&(head, arg_index))
        }

        fn variant_name(&self, decl: DeclarationId, index: u32) -> Option<String> {
            self.variants.get(&(decl, index)).cloned()
        }
    }

    fn decl(local: u32) -> DeclarationId {
        DeclarationId { package: 1, local }
    }

    #[test]
    fn primitives_and_compound_types() {
        let names = NoSurfaceNames;
        assert_eq!(fmt_term(&Term::Primitive(Primitive::U32), &names), "u32");
        assert_eq!(
            fmt_term(&Term::Primitive(Primitive::Usize), &names),
            "usize"
        );
        assert_eq!(fmt_term(&Term::Primitive(Primitive::Bool), &names), "bool");
        assert_eq!(fmt_term(&Term::Primitive(Primitive::Type), &names), "Type");
        assert_eq!(
            fmt_term(&Term::Primitive(Primitive::BitVec(8)), &names),
            "BitVec<8>"
        );
        assert_eq!(
            fmt_term(
                &Term::Optional(Box::new(Term::Primitive(Primitive::U32))),
                &names
            ),
            "?u32"
        );
        assert_eq!(
            fmt_term(
                &Term::Pointer(Box::new(Term::Primitive(Primitive::U8))),
                &names
            ),
            "*u8"
        );
        assert_eq!(
            fmt_term(
                &Term::ErrorResult {
                    errors: vec![Term::Nominal {
                        declaration: decl(10),
                        arguments: vec![],
                    }],
                    result: Box::new(Term::Primitive(Primitive::U32)),
                },
                &TestNames::new().with_decl(decl(10), "IoErr")
            ),
            "u32 ! IoErr"
        );
        assert_eq!(
            fmt_term(
                &Term::ErrorResult {
                    errors: vec![
                        Term::Nominal {
                            declaration: decl(10),
                            arguments: vec![],
                        },
                        Term::Nominal {
                            declaration: decl(11),
                            arguments: vec![],
                        },
                    ],
                    result: Box::new(Term::Primitive(Primitive::Str)),
                },
                &TestNames::new()
                    .with_decl(decl(10), "IoErr")
                    .with_decl(decl(11), "Utf8Err")
            ),
            "str ! [IoErr, Utf8Err]"
        );
    }

    #[test]
    fn rigid_and_declaration_names_and_fallbacks() {
        let t_id = decl(7);
        let rigid = Term::Rigid {
            declaration: t_id,
            sort: Sort::Type,
        };
        assert_eq!(fmt_term(&rigid, &NoSurfaceNames), "T#7");
        assert_eq!(fmt_decl(t_id, &NoSurfaceNames), "decl#7");

        let names = TestNames::new().with_decl(t_id, "T");
        assert_eq!(fmt_term(&rigid, &names), "T");
        assert_eq!(fmt_decl(t_id, &names), "T");
    }

    #[test]
    fn generic_variadic_splicing_works_for_any_normal_form() {
        let tuple_head = decl(1);
        let user_variadic = decl(2);
        let list_head = decl(3);
        let es_param = decl(4);

        let names = TestNames::new()
            .with_decl(tuple_head, "Tuple")
            .with_decl(user_variadic, "MyVariadic")
            .with_decl(list_head, "List")
            .with_decl(es_param, "Es")
            .with_variadic(tuple_head, 0)
            .with_variadic(user_variadic, 1);

        let list_ty = Term::NormalForm {
            head: list_head,
            sort: Sort::Type,
            arguments: vec![Term::Primitive(Primitive::Type)],
        };

        // Closed variadic list splices its fields directly into `<...>`.
        let tuple_term = Term::NormalForm {
            head: tuple_head,
            sort: Sort::Type,
            arguments: vec![Term::NominalValue {
                ty: Box::new(list_ty.clone()),
                variant: None,
                fields: vec![
                    Term::Primitive(Primitive::U32),
                    Term::Primitive(Primitive::Bool),
                ],
            }],
        };
        assert_eq!(fmt_term(&tuple_term, &names), "Tuple<u32, bool>");

        // User-defined variadic normal form with a leading non-variadic param + spliced tail.
        let user_term = Term::NormalForm {
            head: user_variadic,
            sort: Sort::Type,
            arguments: vec![
                Term::Primitive(Primitive::Str),
                Term::NominalValue {
                    ty: Box::new(list_ty),
                    variant: None,
                    fields: vec![
                        Term::Primitive(Primitive::I32),
                        Term::Primitive(Primitive::F64),
                    ],
                },
            ],
        };
        assert_eq!(fmt_term(&user_term, &names), "MyVariadic<str, i32, f64>");

        // Symbolic variadic argument renders with `...` spread syntax.
        let open_tuple = Term::NormalForm {
            head: tuple_head,
            sort: Sort::Type,
            arguments: vec![Term::Rigid {
                declaration: es_param,
                sort: Sort::ComptimeValue,
            }],
        };
        assert_eq!(fmt_term(&open_tuple, &names), "Tuple<...Es>");

        // Without variadic metadata, the same list argument renders as a list literal `[...]`.
        assert_eq!(
            fmt_term(
                &tuple_term,
                &TestNames::new().with_decl(tuple_head, "Tuple")
            ),
            "Tuple<[u32, bool]>"
        );
    }

    #[test]
    fn nominal_values_and_functions_and_literals() {
        let color_id = decl(20);
        let point_id = decl(21);
        let names = TestNames::new()
            .with_decl(color_id, "Color")
            .with_decl(point_id, "Point")
            .with_variant(color_id, 1, "Rgb");

        let variant_val = Term::NominalValue {
            ty: Box::new(Term::Nominal {
                declaration: color_id,
                arguments: vec![],
            }),
            variant: Some(1),
            fields: vec![Term::Bool(true), Term::Char('x')],
        };
        assert_eq!(fmt_term(&variant_val, &names), "Rgb(true, 'x')");
        assert_eq!(
            fmt_term(&variant_val, &NoSurfaceNames),
            "decl#20.variant#1(true, 'x')"
        );

        let struct_val = Term::NominalValue {
            ty: Box::new(Term::Nominal {
                declaration: point_id,
                arguments: vec![],
            }),
            variant: None,
            fields: vec![Term::String("a".into()), Term::Symbol("tag".into())],
        };
        assert_eq!(fmt_term(&struct_val, &names), "Point(\"a\", 'tag)");

        let fn_ty = Term::PureFunction(Box::new(Term::Function {
            parameters: vec![
                Parameter {
                    sort: Sort::Runtime,
                    ty: Term::Primitive(Primitive::U32),
                },
                Parameter {
                    sort: Sort::Runtime,
                    ty: Term::Primitive(Primitive::Bool),
                },
            ],
            result: Box::new(Term::Primitive(Primitive::Str)),
        }));
        assert_eq!(fmt_term(&fn_ty, &names), "pure fn(u32, bool) -> str");

        assert_eq!(
            fmt_term(
                &Term::Hole {
                    index: 0,
                    sort: Sort::Type
                },
                &names
            ),
            "_0"
        );
    }

    #[test]
    fn predicates_and_patterns_format_cleanly() {
        let eq_id = decl(30);
        let t_id = decl(31);
        let n_id = decl(32);
        let res_id = decl(33);
        let names = TestNames::new()
            .with_decl(eq_id, "Eq")
            .with_decl(t_id, "T")
            .with_decl(n_id, "N")
            .with_decl(res_id, "Color")
            .with_variant(res_id, 0, "Red");

        let pred = TypePredicate::And(vec![
            TypePredicate::Trait(TraitRequirement {
                interface: eq_id,
                interface_arguments: vec![],
                subject: Term::Rigid {
                    declaration: t_id,
                    sort: Sort::Type,
                },
            }),
            TypePredicate::IntLe(IntegerTerm::constant(1), IntegerTerm::variable(n_id, -1)),
            TypePredicate::Kind(
                Term::Rigid {
                    declaration: t_id,
                    sort: Sort::Type,
                },
                TypeKind::UnsignedInteger,
            ),
        ]);
        assert_eq!(
            fmt_predicate(&pred, &names),
            "T: Eq && 1 <= N - 1 && T is unsigned-integer"
        );

        let pat = Pattern::Or(vec![
            Pattern::OptionalPresent(Box::new(Pattern::Binding {
                binding: LocalId { owner: 0, index: 0 },
                inner: Box::new(Pattern::Wild),
            })),
            Pattern::OptionalAbsent,
            Pattern::Variant {
                declaration: res_id,
                index: 0,
                fields: vec![Pattern::Literal(Literal::UnsignedInteger(42))],
            },
        ]);
        assert_eq!(fmt_pattern(&pat, &names), "_0? | null | Red(42)");
    }

    #[test]
    fn extended_ptc_predicates_format_cleanly() {
        use crate::{CompatibilityDomain, MatchDomain, TypeQualifier};

        let t_id = decl(40);
        let u_id = decl(41);
        let box_id = decl(42);
        let valid_slot_id = decl(43);
        let names = TestNames::new()
            .with_decl(t_id, "T")
            .with_decl(u_id, "U")
            .with_decl(box_id, "Box")
            .with_decl(valid_slot_id, "valid_slot");

        let t = Term::Rigid {
            declaration: t_id,
            sort: Sort::Type,
        };
        let u = Term::Rigid {
            declaration: u_id,
            sort: Sort::Type,
        };

        assert_eq!(
            fmt_predicate(
                &TypePredicate::InUniverse(t.clone(), Universe::Comptime),
                &names
            ),
            "T in comptime"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::InUniverse(t.clone(), Universe::TypeLevel),
                &names
            ),
            "T in Type"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::Qualified(t.clone(), TypeQualifier::Optional),
                &names
            ),
            "T is optional"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::HasSlot {
                    subject: t.clone(),
                    slot: SlotSelector::Field("x".into()),
                },
                &names
            ),
            "HasSlot<T, field x>"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::HasSlot {
                    subject: t.clone(),
                    slot: SlotSelector::Index(0),
                },
                &names
            ),
            "HasSlot<T, index 0>"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::HasSlot {
                    subject: t.clone(),
                    slot: SlotSelector::Variant("Ok".into()),
                },
                &names
            ),
            "HasSlot<T, variant Ok>"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::Matches {
                    domain: MatchDomain::Type,
                    subject: t.clone(),
                    pattern: MatchPattern::Or(vec![
                        MatchPattern::Head(box_id),
                        MatchPattern::Tuple(vec![MatchPattern::Exact(Term::Primitive(
                            Primitive::U32
                        ))]),
                        MatchPattern::Wild,
                    ]),
                },
                &names
            ),
            "T matches Box | (u32,) | _"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::Compatible {
                    domain: CompatibilityDomain::Type,
                    left: t.clone(),
                    right: u.clone(),
                },
                &names
            ),
            "Compatible<T, U>"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::Subtype {
                    sub: t.clone(),
                    sup: u.clone(),
                },
                &names
            ),
            "T <: U"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::BvUnsignedLe {
                    left: t.clone(),
                    right: u.clone(),
                    width: 8,
                },
                &names
            ),
            "bv_ule<8>(T, U)"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::BvSignedLe {
                    left: t.clone(),
                    right: u.clone(),
                    width: 16,
                },
                &names
            ),
            "bv_sle<16>(T, U)"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::PredicateCall {
                    definition: valid_slot_id,
                    arguments: vec![t.clone(), u.clone()],
                },
                &names
            ),
            "valid_slot(T, U)"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::Not(Box::new(TypePredicate::Subtype {
                    sub: t.clone(),
                    sup: u,
                })),
                &names
            ),
            "!(T <: U)"
        );
        assert_eq!(
            fmt_predicate(
                &TypePredicate::Not(Box::new(TypePredicate::PredicateCall {
                    definition: valid_slot_id,
                    arguments: vec![t],
                })),
                &names
            ),
            "!valid_slot(T)"
        );
    }
}
