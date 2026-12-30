//! Deterministic Lisp-style S-expression formatters for `TermId`, `TypeRef`,
//! `RuntimeEnvId`, and `OpenInstanceKey`.
//!
//! Never prints thread IDs, lane numbers, hash values, or memory addresses,
//! guaranteeing byte-identical output between single-threaded and multi-threaded runs.

use crate::handles::{RuntimeEnvId, SymId, TermId, TypeRef};
use crate::open_key::OpenInstanceKey;
use crate::pool::SemanticPool;
use crate::runtime_env::RuntimeAtomKind;
use crate::term::{BigIntData, Primitive, TermData};
use std::fmt;

/// Format an interned [`TermId`] as a deterministic Lisp S-expression.
pub struct TermDisplay<'a>(pub &'a SemanticPool, pub TermId);

/// Format a [`TypeRef`] (`core` + `env`) as a deterministic Lisp S-expression.
pub struct TypeRefDisplay<'a>(pub &'a SemanticPool, pub TypeRef);

/// Format a [`RuntimeEnvId`] as a deterministic Lisp S-expression.
pub struct RuntimeEnvDisplay<'a>(pub &'a SemanticPool, pub RuntimeEnvId);

/// Format an [`OpenInstanceKey`] as a deterministic Lisp S-expression.
pub struct OpenInstanceKeyDisplay<'a>(pub &'a SemanticPool, pub OpenInstanceKey);

/// Write a quoted S-expression string literal with deterministic escaping.
pub fn write_quoted_str(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_str("\"")?;
    for ch in text.chars() {
        match ch {
            '\\' => f.write_str("\\\\")?,
            '"' => f.write_str("\\\"")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            c if c.is_control() => write!(f, "\\u{{{:x}}}", c as u32)?,
            c => write!(f, "{c}")?,
        }
    }
    f.write_str("\"")
}

fn write_sym(f: &mut fmt::Formatter<'_>, pool: &SemanticPool, sym: SymId) -> fmt::Result {
    write_quoted_str(f, pool.sym_str(sym))
}

fn write_bigint(f: &mut fmt::Formatter<'_>, int: &BigIntData) -> fmt::Result {
    if int.limbs.is_empty() {
        return f.write_str("0");
    }
    if int.negative {
        f.write_str("-")?;
    }
    // Convert little-endian base-2^32 limbs to base-10 string deterministically.
    let mut rem = int.limbs.clone();
    let mut digits = Vec::new();
    while !rem.is_empty() {
        let mut carry = 0u64;
        for limb in rem.iter_mut().rev() {
            let cur = (carry << 32) | (*limb as u64);
            *limb = (cur / 10) as u32;
            carry = cur % 10;
        }
        digits.push((b'0' + carry as u8) as char);
        while rem.last() == Some(&0) {
            rem.pop();
        }
    }
    for ch in digits.into_iter().rev() {
        write!(f, "{ch}")?;
    }
    Ok(())
}

fn write_term_list(
    f: &mut fmt::Formatter<'_>,
    pool: &SemanticPool,
    items: &[TermId],
) -> fmt::Result {
    f.write_str("(")?;
    for (i, &item) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(" ")?;
        }
        write!(f, "{}", TermDisplay(pool, item))?;
    }
    f.write_str(")")
}

impl fmt::Display for TermDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pool = self.0;
        match pool.view(self.1) {
            TermData::Primitive(Primitive::BitVec(w)) => {
                write!(f, "(primitive (bitvec {w}))")
            }
            TermData::Primitive(p) => write!(f, "(primitive {})", p.sexpr_name()),
            TermData::DomainMarker(m) => write!(f, "({})", m.sexpr_name()),
            TermData::Optional(inner) => write!(f, "(optional {})", TermDisplay(pool, inner)),
            TermData::Pointer(inner) => write!(f, "(pointer {})", TermDisplay(pool, inner)),
            TermData::Lift(inner) => write!(f, "(lift {})", TermDisplay(pool, inner)),
            TermData::ComptimeFunction(inner) => {
                write!(f, "(comptime-function {})", TermDisplay(pool, inner))
            }
            TermData::UnsafeFunction(inner) => {
                write!(f, "(unsafe-function {})", TermDisplay(pool, inner))
            }
            TermData::PureFunction(inner) => {
                write!(f, "(pure-function {})", TermDisplay(pool, inner))
            }
            TermData::AbiFunction {
                abi,
                variadic,
                inner,
            } => {
                if variadic {
                    write!(
                        f,
                        "(abi-function {} variadic {})",
                        abi.sym_str(),
                        TermDisplay(pool, inner)
                    )
                } else {
                    write!(
                        f,
                        "(abi-function {} {})",
                        abi.sym_str(),
                        TermDisplay(pool, inner)
                    )
                }
            }
            TermData::NormalFormFunction {
                inner,
                collector_index: None,
            } => write!(f, "(normal-form-function {})", TermDisplay(pool, inner)),
            TermData::NormalFormFunction {
                inner,
                collector_index: Some(idx),
            } => write!(
                f,
                "(normal-form-function {} (collector {idx}))",
                TermDisplay(pool, inner)
            ),
            TermData::Nominal { decl, args } => {
                write!(f, "(nominal (head (decl {})) (arguments ", decl.0)?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::TraitObject { interface, args } => {
                write!(
                    f,
                    "(trait-object (interface (decl {})) (arguments ",
                    interface.0
                )?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::RefinedTrait {
                base,
                interface,
                args,
            } => {
                write!(
                    f,
                    "(refined-trait (base {}) (interface (decl {})) (arguments ",
                    TermDisplay(pool, base),
                    interface.0
                )?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::RefinedCallback { base, guarantees } => {
                write!(
                    f,
                    "(refined-callback (guarantees {guarantees}) (base {}))",
                    TermDisplay(pool, base)
                )
            }
            TermData::NormalForm { head, sort, args } => {
                write!(
                    f,
                    "(normal-form (head (decl {})) (sort {}) (arguments ",
                    head.0,
                    sort.sexpr_name()
                )?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::Function { params, result } => {
                f.write_str("(function (parameters (")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(
                        f,
                        "(param (sort {}) (type {}))",
                        p.sort.sexpr_name(),
                        TermDisplay(pool, p.ty)
                    )?;
                }
                write!(f, ")) (result {}))", TermDisplay(pool, result))
            }
            TermData::ErrorResult { errors, result } => {
                f.write_str("(error-result (errors ")?;
                write_term_list(f, pool, &errors)?;
                write!(f, ") (result {}))", TermDisplay(pool, result))
            }
            TermData::DeferredErrorResult { errors, result } => write!(
                f,
                "(deferred-error-result (errors {}) (result {}))",
                TermDisplay(pool, errors),
                TermDisplay(pool, result)
            ),
            TermData::Computation { effects, result } => {
                f.write_str("(computation (effects (")?;
                for (i, op) in effects.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "(op (decl {}) (arguments ", op.decl.0)?;
                    write_term_list(f, pool, &op.args)?;
                    f.write_str("))")?;
                }
                write!(f, ")) (result {}))", TermDisplay(pool, result))
            }
            TermData::ContextualClosure { context, signature } => write!(
                f,
                "(contextual-closure (context {}) (signature {}))",
                TermDisplay(pool, context),
                TermDisplay(pool, signature)
            ),
            TermData::Closure {
                environment,
                signature,
            } => {
                f.write_str("(closure (environment ")?;
                write_term_list(f, pool, &environment)?;
                write!(f, ") (signature {}))", TermDisplay(pool, signature))
            }
            TermData::ClosureContextValue(tys) => {
                f.write_str("(closure-context-value ")?;
                write_term_list(f, pool, &tys)?;
                f.write_str(")")
            }
            TermData::Tuple(items) => {
                f.write_str("(tuple ")?;
                write_term_list(f, pool, &items)?;
                f.write_str(")")
            }
            TermData::Record(fields) => {
                f.write_str("(record (")?;
                for (i, &(name, ty)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    f.write_str("(")?;
                    write_sym(f, pool, name)?;
                    write!(f, " {})", TermDisplay(pool, ty))?;
                }
                f.write_str("))")
            }
            TermData::FieldType { subject, field } => write!(
                f,
                "(field-type (subject {}) (field {}))",
                TermDisplay(pool, subject),
                TermDisplay(pool, field)
            ),
            TermData::VariantFieldType {
                subject,
                variant,
                field,
            } => write!(
                f,
                "(variant-field-type (subject {}) (variant {}) (field {}))",
                TermDisplay(pool, subject),
                TermDisplay(pool, variant),
                TermDisplay(pool, field)
            ),
            TermData::AssociatedType {
                interface,
                member,
                subject,
                args,
            } => {
                write!(
                    f,
                    "(associated-type (interface (decl {})) (member (decl {})) (subject {}) (arguments ",
                    interface.0,
                    member.0,
                    TermDisplay(pool, subject)
                )?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::AssociatedValue {
                interface,
                member,
                subject,
                args,
            } => {
                write!(
                    f,
                    "(associated-value (interface (decl {})) (member (decl {})) (subject {}) (arguments ",
                    interface.0,
                    member.0,
                    TermDisplay(pool, subject)
                )?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::AssociatedTypeCall {
                interface,
                member,
                subject,
                args,
                call_args,
            } => {
                write!(
                    f,
                    "(associated-type-call (interface (decl {})) (member (decl {})) (subject {}) (arguments ",
                    interface.0,
                    member.0,
                    TermDisplay(pool, subject)
                )?;
                write_term_list(f, pool, &args)?;
                f.write_str(") (call-arguments ")?;
                write_term_list(f, pool, &call_args)?;
                f.write_str("))")
            }
            TermData::ComptimeCall {
                decl,
                ty,
                type_args,
                args,
            } => {
                write!(
                    f,
                    "(comptime-call (decl {}) (type {}) (type-arguments ",
                    decl.0,
                    TermDisplay(pool, ty)
                )?;
                write_term_list(f, pool, &type_args)?;
                f.write_str(") (arguments ")?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::CodeExpr { context, result } => {
                if pool.is_code_expr_unsafe(self.1) {
                    f.write_str("(unsafe-code-expr (context (")?;
                } else {
                    f.write_str("(code-expr (context (")?;
                }
                for (i, &(name, ty)) in context.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    f.write_str("(")?;
                    write_sym(f, pool, name)?;
                    write!(f, " {})", TermDisplay(pool, ty))?;
                }
                write!(f, ")) (result {}))", TermDisplay(pool, result))
            }
            TermData::CodePattern { subject, context } => {
                write!(
                    f,
                    "(code-pattern (subject {}) (context (",
                    TermDisplay(pool, subject)
                )?;
                for (i, &(name, ty)) in context.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    f.write_str("(")?;
                    write_sym(f, pool, name)?;
                    write!(f, " {})", TermDisplay(pool, ty))?;
                }
                f.write_str(")))")
            }
            TermData::Hole { index, sort } => {
                write!(f, "(hole (index {index}) (sort {}))", sort.sexpr_name())
            }
            TermData::Bound { depth, index, sort } => write!(
                f,
                "(bound (depth {depth}) (index {index}) (sort {}))",
                sort.sexpr_name()
            ),
            TermData::Rigid { decl, sort } => {
                write!(f, "(rigid (decl {}) (sort {}))", decl.0, sort.sexpr_name())
            }
            TermData::RuntimeGlobal(origin) => {
                write!(f, "(runtime-global {})", origin.0)
            }
            TermData::RuntimeField { base, field_index } => write!(
                f,
                "(runtime-field (base {}) (field {field_index}))",
                TermDisplay(pool, base)
            ),
            TermData::TypeCore { holes, body } => {
                f.write_str("(type-core (holes (")?;
                for (i, p) in holes.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(
                        f,
                        "(hole-param (sort {}) (type {}))",
                        p.sort.sexpr_name(),
                        TermDisplay(pool, p.ty)
                    )?;
                }
                write!(f, ")) (body {}))", TermDisplay(pool, body))
            }
            TermData::ValUnit => f.write_str("(unit)"),
            TermData::ValBool(b) => write!(f, "(bool {b})"),
            TermData::ValChar(c) => write!(f, "(char 0x{:x})", c as u32),
            TermData::ValFloat16(bits) => write!(f, "(f16 0x{bits:04x})"),
            TermData::ValBFloat16(bits) => write!(f, "(bf16 0x{bits:04x})"),
            TermData::ValFloat32(bits) => write!(f, "(f32 0x{bits:08x})"),
            TermData::ValFloat64(bits) => write!(f, "(f64 0x{bits:016x})"),
            TermData::ValInt(big) => {
                f.write_str("(int ")?;
                write_bigint(f, &big)?;
                f.write_str(")")
            }
            TermData::ValDecimal(dec) => {
                f.write_str("(decimal ")?;
                if dec.negative {
                    f.write_str("-")?;
                }
                write_sym(f, pool, dec.digits)?;
                f.write_str(" (exp ")?;
                let exp_int = BigIntData {
                    negative: dec.exp_negative,
                    limbs: dec.exp_limbs.clone().into_iter().collect(),
                };
                write_bigint(f, &exp_int)?;
                f.write_str("))")
            }
            TermData::ValBitVec(bv) => {
                write!(f, "(bitvec (width {}) (words (", bv.width)?;
                for (i, &w) in bv.words.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "0x{w:08x}")?;
                }
                f.write_str(")))")
            }
            TermData::ValString(s) => {
                f.write_str("(string ")?;
                write_sym(f, pool, s)?;
                f.write_str(")")
            }
            TermData::ValSymbol(s) => {
                f.write_str("(symbol ")?;
                write_sym(f, pool, s)?;
                f.write_str(")")
            }
            TermData::ValTuple(items) => {
                f.write_str("(tuple-value ")?;
                write_term_list(f, pool, &items)?;
                f.write_str(")")
            }
            TermData::ValRecord(fields) => {
                if let Some(typed) = pool.view_typed_record(self.1) {
                    f.write_str("(typed-record-value (")?;
                    for (i, &(name, ty, val)) in typed.iter().enumerate() {
                        if i > 0 {
                            f.write_str(" ")?;
                        }
                        f.write_str("(")?;
                        write_sym(f, pool, name)?;
                        write!(f, " {} {})", TermDisplay(pool, ty), TermDisplay(pool, val))?;
                    }
                    f.write_str("))")
                } else {
                    f.write_str("(record-value (")?;
                    for (i, &(name, val)) in fields.iter().enumerate() {
                        if i > 0 {
                            f.write_str(" ")?;
                        }
                        f.write_str("(")?;
                        write_sym(f, pool, name)?;
                        write!(f, " {})", TermDisplay(pool, val))?;
                    }
                    f.write_str("))")
                }
            }
            TermData::ValBuiltinAttr { id, payload } => {
                write!(
                    f,
                    "(builtin-attr {} {})",
                    id.sym_name(),
                    TermDisplay(pool, payload)
                )
            }
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => {
                write!(f, "(nominal-value (type {})", TermDisplay(pool, ty))?;
                if let Some(v) = variant {
                    write!(f, " (variant {v})")?;
                }
                f.write_str(" (fields ")?;
                write_term_list(f, pool, &fields)?;
                f.write_str("))")
            }
            TermData::ValListConcat { ty, parts } => {
                write!(f, "(list-concat (type {}) (parts ", TermDisplay(pool, ty))?;
                write_term_list(f, pool, &parts)?;
                f.write_str("))")
            }
            TermData::ValOptional { ty, value: None } => {
                write!(f, "(optional-value (type {}) none)", TermDisplay(pool, ty))
            }
            TermData::ValOptional { ty, value: Some(v) } => write!(
                f,
                "(optional-value (type {}) (some {}))",
                TermDisplay(pool, ty),
                TermDisplay(pool, v)
            ),
            TermData::ValError {
                ty,
                label: None,
                value,
            } => write!(
                f,
                "(error-value (type {}) (value {}))",
                TermDisplay(pool, ty),
                TermDisplay(pool, value)
            ),
            TermData::ValError {
                ty,
                label: Some(l),
                value,
            } => write!(
                f,
                "(error-value (type {}) (label {}) (value {}))",
                TermDisplay(pool, ty),
                TermDisplay(pool, l),
                TermDisplay(pool, value)
            ),
            TermData::ValFunction { decl, args } => {
                write!(f, "(function-value (decl {}) (arguments ", decl.0)?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::ValMethod {
                interface,
                member,
                subject,
                interface_args,
                method_args,
            } => {
                write!(
                    f,
                    "(method-value (interface (decl {})) (member (decl {})) (subject {}) (interface-arguments ",
                    interface.0,
                    member.0,
                    TermDisplay(pool, subject)
                )?;
                write_term_list(f, pool, &interface_args)?;
                f.write_str(") (method-arguments ")?;
                write_term_list(f, pool, &method_args)?;
                f.write_str("))")
            }
            TermData::ValClosureSnapshot { factory, args } => {
                write!(
                    f,
                    "(closure-snapshot (factory (decl {})) (arguments ",
                    factory.0
                )?;
                write_term_list(f, pool, &args)?;
                f.write_str("))")
            }
            TermData::ValClosure {
                ty,
                body_sexpr,
                captures,
            } => {
                write!(f, "(closure-value (type {}) (body ", TermDisplay(pool, ty))?;
                write_sym(f, pool, body_sexpr)?;
                f.write_str(") (captures ")?;
                write_term_list(f, pool, &captures)?;
                f.write_str("))")
            }
            TermData::ValStoreHandle { store, index } => {
                write!(f, "(value-handle (store {store}) (index {index}))")
            }
        }
    }
}

impl fmt::Display for RuntimeEnvDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let atoms = self.0.env_atoms(self.1);
        f.write_str("(env")?;
        for (i, atom) in atoms.iter().enumerate() {
            write!(f, " (slot {i} ")?;
            match atom.as_entry() {
                RuntimeAtomKind::Global(g) => write!(f, "(global {})", g.0)?,
                RuntimeAtomKind::Rigid(d) => write!(f, "(rigid (decl {}))", d.0)?,
                RuntimeAtomKind::Bound { depth, param_index } => {
                    write!(f, "(bound (depth {depth}) (param {param_index}))")?
                }
                RuntimeAtomKind::Local { owner, slot } => {
                    write!(f, "(local (owner {owner}) (binding {slot}))")?
                }
                RuntimeAtomKind::Field {
                    base_index,
                    field_index,
                } => write!(f, "(field (base {base_index}) (index {field_index}))")?,
            }
            f.write_str(")")?;
        }
        f.write_str(")")
    }
}

impl fmt::Display for TypeRefDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(type-ref (core {}) {})",
            TermDisplay(self.0, self.1.core),
            RuntimeEnvDisplay(self.0, self.1.env)
        )
    }
}

impl fmt::Display for OpenInstanceKeyDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pool = self.0;
        let k = self.1;
        let decl_inputs = pool.term_slice(k.decl_inputs);
        let ord_words = pool.extra_slice(k.ordinary_inputs);
        let hole_domains = pool.term_slice(k.hole_domains);
        write!(
            f,
            "(open-instance-key (owner (decl {})) (decl-inputs ",
            k.owner.0
        )?;
        write_term_list(f, pool, &decl_inputs)?;
        f.write_str(") (ordinary-inputs (")?;
        for (i, &w) in ord_words.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            if let Some(tid) = crate::handles::OptTermId(w).get() {
                write!(f, "{}", TermDisplay(pool, tid))?;
            } else {
                f.write_str("_")?;
            }
        }
        write!(
            f,
            ")) (signature {}) (hole-domains ",
            TermDisplay(pool, k.signature)
        )?;
        write_term_list(f, pool, &hole_domains)?;
        f.write_str("))")
    }
}
