//! Deterministic Lisp-style S-expression formatters for `IirUnit`, `MonoKey`,
//! `PhysicalCodegenKey`, and `CguPlan` (`AGENTS.md` §5 & `04-downstream-no-package.md` §1.2).
//!
//! Never prints thread IDs, lane numbers, or memory addresses — guaranteeing byte-identical
//! output across `threads = 1` and `threads = N`.

use std::fmt;

use body_ir::{
    CompactDagNodeView, CompactMatchPlanRef, CompactPlaceStep, CompactSwitchView,
    CompactVariantTag, LowerPoint, PatId, PatInlineLit, PatView, UpperPoint, decode_bindings,
};
use fcu::{Fcu, write_escaped_sexpr_str};
use flurry_hash::hex_encode;
use semantic_pool::{SemanticPool, TermDisplay, TypeRefDisplay};

use crate::cgu::{CguKind, CguPlan};
use crate::mono::{EnvAbiKind, MonoKey, PhysicalCodegenKey, resolve_runtime_env_shape};
use crate::unit::{EnvDeliverySource, IirBitSelection, IirId, IirInstView, IirUnit};

/// Deterministic S-expression formatter for a [`MonoKey`].
pub struct MonoKeyDisplay<'a>(pub &'a Fcu, pub MonoKey);

impl fmt::Display for MonoKeyDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fcu = self.0;
        let key = self.1;
        write!(f, "(mono-key (decl {}) (args", key.decl.0)?;
        for arg in fcu.pool.term_slice(key.type_args) {
            write!(f, " {}", TermDisplay(&fcu.pool, arg))?;
        }
        let shape = resolve_runtime_env_shape(key.env_shape);
        write!(
            f,
            ") (env-shape (elim-alloc-err {}) (slots",
            shape.eliminates_alloc_err
        )?;
        for s in &shape.slots {
            write!(f, " (slot {} {})", s.hole_id, s.kind.sexpr_name())?;
        }
        f.write_str(")))")
    }
}

/// Deterministic S-expression formatter for a [`PhysicalCodegenKey`].
pub struct PhysicalCodegenKeyDisplay<'a>(pub &'a Fcu, pub PhysicalCodegenKey);

impl fmt::Display for PhysicalCodegenKeyDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fcu = self.0;
        let pkey = self.1;
        write!(f, "(physical-key (decl {}) (abi-args", pkey.decl.0)?;
        for arg in fcu.pool.term_slice(pkey.erased_abi_args) {
            write!(f, " {}", TermDisplay(&fcu.pool, arg))?;
        }
        f.write_str(") (env-abi ")?;
        match pkey.env_abi_kind {
            EnvAbiKind::Empty => f.write_str("empty")?,
            EnvAbiKind::DefaultAllocatorZeroAllocErr => {
                f.write_str("default-allocator-zero-alloc-err")?
            }
            EnvAbiKind::UniformEnvPointer {
                count,
                has_alloc_err,
            } => write!(f, "(uniform-env-ptr {count} (alloc-err {has_alloc_err}))")?,
            EnvAbiKind::Custom { shape_hash } => write!(f, "(custom 0x{shape_hash:016x})")?,
        }
        write!(
            f,
            ") (error-abi 0x{:016x}) (dispatch 0x{:016x}))",
            pkey.error_abi_hash, pkey.drop_and_dispatch_hash
        )
    }
}

/// Deterministic S-expression formatter for a single self-contained [`IirUnit`].
pub struct IirUnitDisplay<'a>(pub &'a Fcu, pub &'a IirUnit);

impl fmt::Display for IirUnitDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fcu = self.0;
        let u = self.1;
        let pool = &fcu.pool;

        f.write_str("(iir-unit (symbol ")?;
        write_escaped_sexpr_str(f, &u.symbol)?;
        write!(
            f,
            ") (owner (pkg {}) (mod {}) (test {})) (hash \"{}\") (abi-hash \"",
            u.owner_pkg.0,
            u.owner_module.0,
            u.link_attrs.is_test,
            hex_encode(&u.content_hash),
        )?;
        for b in u.abi_signature_hash {
            write!(f, "{b:02x}")?;
        }
        write!(
            f,
            "\") {} {} ",
            MonoKeyDisplay(fcu, u.key),
            PhysicalCodegenKeyDisplay(fcu, u.physical_key)
        )?;

        // Behavior & link attributes
        write!(
            f,
            "(behavior (safety {}) (purity {}) (memory {}) (boundary {}) (terminates {}) (nounwind {}) (nofree {}) (nosync {}) (stack {} {})) ",
            u.behavior.safety_level.sexpr_name(),
            u.behavior.purity_tier.sexpr_name(),
            u.behavior.memory_effect.sexpr_name(),
            u.behavior.boundary.sexpr_name(),
            u.behavior.terminates(),
            u.behavior.no_trap_or_unwind(),
            u.behavior.no_free(),
            u.behavior.no_sync(),
            u.behavior.stack_bytes,
            u.behavior.stack_bound_kind.sexpr_name(),
        )?;
        write!(
            f,
            "(link (abi {}) (inline {}) (cold {}) (no-mangle {}) (export-c {}) (variadic {}) (weak {})) ",
            u.link_attrs.abi.sexpr_name(),
            u.link_attrs.inline_hint.sexpr_name(),
            u.link_attrs.cold,
            u.link_attrs.no_mangle,
            u.link_attrs.export_c,
            u.link_attrs.is_variadic,
            u.link_attrs.is_weak,
        )?;

        // Params
        f.write_str("(params")?;
        for p in &u.params {
            write!(
                f,
                " (param %{} {} (disp {}) (ptr-attrs 0x{:x}))",
                p.local.0,
                TypeRefDisplay(pool, p.ty),
                p.disposition.sexpr_name(),
                p.ptr_attrs.bits()
            )?;
        }
        f.write_str(") ")?;

        // Separated pairs
        f.write_str("(separated")?;
        for &(a, b) in &u.separated_params {
            write!(f, " ({a} {b})")?;
        }
        f.write_str(") ")?;

        // Env params & delivery plan
        f.write_str("(env-params")?;
        for ep in &u.env_params {
            write!(
                f,
                " (env-param (hole {}) %{} {} {})",
                ep.hole_id,
                ep.local.0,
                ep.delivery_kind.sexpr_name(),
                TypeRefDisplay(pool, ep.ty),
            )?;
        }
        write!(
            f,
            ") (delivery-plan (elim-alloc-err {})",
            u.env_delivery_plan.eliminates_alloc_err
        )?;
        for entry in &u.env_delivery_plan.entries {
            write!(f, " (deliver (hole {}) ", entry.hole_id)?;
            match entry.source {
                EnvDeliverySource::EnvParam(i) => write!(f, "(env-param {i})")?,
                EnvDeliverySource::LocalBinding(l) => write!(f, "(local %{})", l.0)?,
                EnvDeliverySource::GlobalSingleton(g) => write!(f, "(global {})", g.0)?,
                EnvDeliverySource::DefaultAllocatorZeroSize => {
                    f.write_str("default-allocator-zero-size")?
                }
                EnvDeliverySource::FieldOf {
                    base_entry,
                    field_index,
                } => write!(f, "(field-of {base_entry} {field_index})")?,
            }
            f.write_str(")")?;
        }
        f.write_str(") ")?;

        // Return, error row, effect row (strictly separate!)
        write!(
            f,
            "(return {}) (error-row {}) (effect-row {}) ",
            TypeRefDisplay(pool, u.return_ty),
            TermDisplay(pool, u.error_row),
            TermDisplay(pool, u.effect_row),
        )?;

        // Locals
        f.write_str("(locals")?;
        for (idx, loc) in u.locals.iter().enumerate() {
            write!(f, " (local %{idx} ")?;
            match loc.name.get() {
                Some(sym) => write_escaped_sexpr_str(f, pool.sym_str(sym))?,
                None => f.write_str("_")?,
            }
            write!(
                f,
                " (flags 0x{:x}) (scope {}) {})",
                loc.flags.bits(),
                loc.scope_depth,
                TypeRefDisplay(pool, loc.ty),
            )?;
        }
        f.write_str(") ")?;

        // Callsite behaviors
        f.write_str("(callsite-behaviors")?;
        for cs in &u.callsite_behaviors {
            write!(
                f,
                " (callsite (expr {}) (flags 0x{:x}) (memory {}))",
                cs.body_expr_id,
                cs.flags.0,
                cs.memory_effect.sexpr_name(),
            )?;
        }
        f.write_str(") ")?;

        // Cleanup sites & drop glues
        f.write_str("(cleanups")?;
        for c in &u.cleanup_sites {
            write!(
                f,
                " (cleanup (scope i{}) (drop i{}) {} %{}",
                c.scope_inst.0,
                c.drop_inst.0,
                c.action.sexpr_name(),
                c.local.0
            )?;
            if let Some(ty) = c.drop_ty.get() {
                write!(f, " {}", TermDisplay(pool, ty))?;
            }
            f.write_str(")")?;
        }
        f.write_str(") (drop-glues")?;
        for dg in &u.drop_glues {
            write!(f, " {}", TermDisplay(pool, dg.ty))?;
        }
        f.write_str(") (callees")?;
        for callee in &u.callees {
            write!(f, " {}", MonoKeyDisplay(fcu, *callee))?;
        }
        f.write_str(") (callee-effect-rows")?;
        for &eff_row in &u.callee_effect_rows {
            write!(f, " {}", TermDisplay(pool, eff_row))?;
        }
        f.write_str(") (callee-takes-exec-ctx")?;
        for &takes in &u.callee_takes_exec_ctx {
            write!(f, " {takes}")?;
        }
        f.write_str(") (vtables")?;
        for vt in &u.vtables {
            write!(f, " (vtable (interface {}) (args", vt.interface.0)?;
            for arg in pool.term_slice(vt.interface_args) {
                write!(f, " {}", TermDisplay(pool, arg))?;
            }
            let shape = resolve_runtime_env_shape(vt.env_shape);
            write!(
                f,
                ") (subject {}) (env-shape (elim-alloc-err {}) (slots",
                TermDisplay(pool, vt.subject_ty),
                shape.eliminates_alloc_err,
            )?;
            for s in &shape.slots {
                write!(f, " (slot {} {})", s.hole_id, s.kind.sexpr_name())?;
            }
            write!(f, ")) (owns-payload {}))", vt.owns_payload)?;
        }
        f.write_str(") (nominals")?;
        for &nom in &u.nominals {
            write!(f, " {}", TermDisplay(pool, nom))?;
        }
        f.write_str(") (statics")?;
        for &decl in &u.statics {
            write!(f, " (static (decl {})", decl.0)?;
            if let Some(meta) = fcu.decls.meta(decl) {
                f.write_str(" (name ")?;
                write_escaped_sexpr_str(f, pool.sym_str(meta.name))?;
                f.write_str(")")?;
            }
            if let Some(st) = fcu.decls.statics.get(decl.0) {
                write!(
                    f,
                    " (ty {}) (mut {}) (volatile {})",
                    TermDisplay(pool, st.ty),
                    st.is_mut,
                    st.volatile,
                )?;
            }
            f.write_str(")")?;
        }
        f.write_str(") (patterns")?;
        for p_idx in 0..u.patterns.ops.len() {
            let pid = PatId(p_idx as u32);
            write!(f, " (pat p{p_idx} ")?;
            fmt_pat_entry(f, pool, &u.patterns, pid)?;
            f.write_str(")")?;
        }
        f.write_str(")")?;
        if !u.pat_exprs.is_empty() {
            f.write_str(" (pat-exprs")?;
            for &(pid, iid) in &u.pat_exprs {
                write!(f, " (p{} i{})", pid.0, iid.0)?;
            }
            f.write_str(")")?;
        }
        f.write_str(" (match-plans")?;
        for (i, plan) in u.match_plans.iter().enumerate() {
            write!(f, " (plan #{i} ")?;
            fmt_match_plan_sexpr(f, pool, plan.as_ref())?;
            f.write_str(")")?;
        }
        f.write_str(") (root ")?;
        if u.root.is_some() {
            fmt_inst(f, fcu, u, u.root)?;
        } else {
            f.write_str("none")?;
        }
        f.write_str("))")
    }
}

fn fmt_inst(f: &mut fmt::Formatter<'_>, fcu: &Fcu, u: &IirUnit, id: IirId) -> fmt::Result {
    let pool = &fcu.pool;
    let Some(view) = u.inst_view(id) else {
        return write!(f, "(invalid-inst i{})", id.0);
    };
    match view {
        IirInstView::Unit => f.write_str("(unit)"),
        IirInstView::LitBool(b) => write!(f, "(lit-bool {b})"),
        IirInstView::LitChar(c) => write!(f, "(lit-char {})", c as u32),
        IirInstView::LitF16(bits) => write!(f, "(lit-f16 0x{bits:04x})"),
        IirInstView::LitBf16(bits) => write!(f, "(lit-bf16 0x{bits:04x})"),
        IirInstView::LitF32(bits) => write!(f, "(lit-f32 0x{bits:08x})"),
        IirInstView::LitF64(bits) => write!(f, "(lit-f64 0x{bits:016x})"),
        IirInstView::LitI64(v) => write!(f, "(lit-i64 {v})"),
        IirInstView::LitU64(v) => write!(f, "(lit-u64 {v})"),
        IirInstView::LitStr(s) => {
            f.write_str("(lit-str ")?;
            write_escaped_sexpr_str(f, pool.sym_str(s))?;
            f.write_str(")")
        }
        IirInstView::LitSym(s) => {
            f.write_str("(lit-sym ")?;
            write_escaped_sexpr_str(f, pool.sym_str(s))?;
            f.write_str(")")
        }
        IirInstView::LitConstTerm(t) => write!(f, "(lit-const {})", TermDisplay(pool, t)),
        IirInstView::Local(l) => write!(f, "%{}", l.0),
        IirInstView::FnRef { callee_idx } => write!(f, "(fn-ref {callee_idx})"),
        IirInstView::StaticAddr(d) => write!(f, "(static-addr {})", d.0),
        IirInstView::ConstAddr { decl, value } => {
            write!(f, "(const-addr {} ", decl.0)?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::Block { stmts, result } => {
            f.write_str("(block")?;
            for s in stmts {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, s)?;
            }
            if result.is_some() {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, result)?;
            }
            f.write_str(")")
        }
        IirInstView::Let { binding, value } => {
            write!(f, "(let %{} ", binding.0)?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::LetPattern {
            pattern,
            value,
            guard,
            otherwise,
            ..
        } => {
            write!(f, "(let-pattern p{} ", pattern.0)?;
            fmt_inst(f, fcu, u, value)?;
            if guard.is_some() {
                f.write_str(" (guard ")?;
                fmt_inst(f, fcu, u, guard)?;
                f.write_str(")")?;
            }
            if otherwise.is_some() {
                f.write_str(" (otherwise ")?;
                fmt_inst(f, fcu, u, otherwise)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        IirInstView::AssignLocal { root, value } => {
            write!(f, "(assign %{} ", root.0)?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::AssignPlace {
            root,
            fields,
            value,
        } => {
            write!(f, "(assign-place (%{}", root.0)?;
            for fld in fields {
                write!(f, " .{}", fld.index)?;
            }
            f.write_str(") ")?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::If {
            cond,
            then_br,
            else_br,
        } => {
            f.write_str("(if ")?;
            fmt_inst(f, fcu, u, cond)?;
            f.write_str(" ")?;
            fmt_inst(f, fcu, u, then_br)?;
            if else_br.is_some() {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, else_br)?;
            }
            f.write_str(")")
        }
        IirInstView::Match {
            value,
            match_plan,
            arms,
        } => {
            f.write_str("(match ")?;
            fmt_inst(f, fcu, u, value)?;
            if match_plan.is_some() {
                write!(f, " (plan {})", match_plan.0)?;
            }
            for arm in arms {
                write!(f, " (arm p{} ", arm.pattern.0)?;
                fmt_inst(f, fcu, u, arm.body)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        IirInstView::ErrorElim {
            value,
            match_plan,
            arms,
        } => {
            f.write_str("(error-elim ")?;
            fmt_inst(f, fcu, u, value)?;
            if match_plan.is_some() {
                write!(f, " (plan {})", match_plan.0)?;
            }
            for arm in arms {
                write!(f, " (arm p{} ", arm.pattern.0)?;
                fmt_inst(f, fcu, u, arm.body)?;
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        IirInstView::Loop { label, body } => {
            write!(f, "(loop %{} ", label.0)?;
            fmt_inst(f, fcu, u, body)?;
            f.write_str(")")
        }
        IirInstView::Break(l) => write!(f, "(break %{})", l.0),
        IirInstView::Continue(l) => write!(f, "(continue %{})", l.0),
        IirInstView::Return(v) => {
            f.write_str("(return")?;
            if v.is_some() {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, v)?;
            }
            f.write_str(")")
        }
        IirInstView::Discard(e) => {
            f.write_str("(discard ")?;
            fmt_inst(f, fcu, u, e)?;
            f.write_str(")")
        }
        IirInstView::UnsafeScope(e) => {
            f.write_str("(unsafe ")?;
            fmt_inst(f, fcu, u, e)?;
            f.write_str(")")
        }
        IirInstView::CallDirect {
            callee_idx,
            args,
            env_args,
            ..
        } => {
            write!(f, "(call-direct #{callee_idx}")?;
            for a in args {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, a)?;
            }
            if !env_args.is_empty() {
                f.write_str(" (env")?;
                for e in env_args {
                    f.write_str(" ")?;
                    fmt_inst(f, fcu, u, e)?;
                }
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        IirInstView::CallIndirect {
            callee,
            args,
            env_args,
            ..
        } => {
            f.write_str("(call-indirect ")?;
            fmt_inst(f, fcu, u, callee)?;
            for a in args {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, a)?;
            }
            if !env_args.is_empty() {
                f.write_str(" (env")?;
                for e in env_args {
                    f.write_str(" ")?;
                    fmt_inst(f, fcu, u, e)?;
                }
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        IirInstView::Intrinsic {
            family,
            variant,
            inputs,
            ..
        } => {
            write!(f, "(intrinsic {} {}", family.0, variant)?;
            for inp in inputs {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, inp)?;
            }
            f.write_str(")")
        }
        IirInstView::DynCast {
            value, vtable_idx, ..
        } => {
            write!(f, "(dyn-cast vtable#{vtable_idx} ")?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::DynCall {
            receiver,
            interface,
            member,
            args,
            ..
        } => {
            write!(f, "(dyn-call {}:{} ", interface.0, member.0)?;
            fmt_inst(f, fcu, u, receiver)?;
            for a in args {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, a)?;
            }
            f.write_str(")")
        }
        IirInstView::Tuple(items) => fmt_seq(f, fcu, u, "tuple", &items),
        IirInstView::Array(items) => fmt_seq(f, fcu, u, "array", &items),
        IirInstView::AnonRecord(items) => fmt_seq(f, fcu, u, "anon-record", &items),
        IirInstView::Record { decl, fields } => {
            write!(f, "(record {}", decl.0)?;
            for fld in fields {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, fld)?;
            }
            f.write_str(")")
        }
        IirInstView::VariantUnit { decl, index } => {
            write!(f, "(variant-unit {} {index})", decl.0)
        }
        IirInstView::Variant {
            decl,
            index,
            fields,
        } => {
            write!(f, "(variant {} {index}", decl.0)?;
            for fld in fields {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, fld)?;
            }
            f.write_str(")")
        }
        IirInstView::UnionInit {
            decl,
            field_index,
            value,
        } => {
            write!(f, "(union-init {} :field {field_index} ", decl.0)?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::Field { value, index, .. } => {
            f.write_str("(field ")?;
            fmt_inst(f, fcu, u, value)?;
            write!(f, " {index})")
        }
        IirInstView::AnonField { value, index } => {
            f.write_str("(anon-field ")?;
            fmt_inst(f, fcu, u, value)?;
            write!(f, " {index})")
        }
        IirInstView::Closure {
            body,
            params,
            captures,
            is_oneshot,
        } => {
            if is_oneshot {
                f.write_str("(closure-oneshot (params")?;
            } else {
                f.write_str("(closure (params")?;
            }
            for p in params {
                write!(f, " %{}", p.0)?;
            }
            f.write_str(") (captures")?;
            for c in captures {
                write!(f, " (%{} {})", c.binding.0, TypeRefDisplay(pool, c.ty))?;
            }
            f.write_str(") ")?;
            fmt_inst(f, fcu, u, body)?;
            f.write_str(")")
        }
        IirInstView::IntNeg(e) => fmt_unary(f, fcu, u, "int-neg", e),
        IirInstView::FloatNeg(e) => fmt_unary(f, fcu, u, "float-neg", e),
        IirInstView::Not(e) => fmt_unary(f, fcu, u, "not", e),
        IirInstView::IntBinary { op, left, right } => {
            write!(f, "(int-{} ", op.as_str())?;
            fmt_inst(f, fcu, u, left)?;
            f.write_str(" ")?;
            fmt_inst(f, fcu, u, right)?;
            f.write_str(")")
        }
        IirInstView::FloatBinary { op, left, right } => {
            write!(f, "(float-{} ", op.as_str())?;
            fmt_inst(f, fcu, u, left)?;
            f.write_str(" ")?;
            fmt_inst(f, fcu, u, right)?;
            f.write_str(")")
        }
        IirInstView::ScalarCmp { op, left, right } => {
            write!(f, "(cmp-{} ", op.sexpr_name())?;
            fmt_inst(f, fcu, u, left)?;
            f.write_str(" ")?;
            fmt_inst(f, fcu, u, right)?;
            f.write_str(")")
        }
        IirInstView::BitEq(l, r) => fmt_bin(f, fcu, u, "bit-eq", l, r),
        IirInstView::And(l, r) => fmt_bin(f, fcu, u, "and", l, r),
        IirInstView::Or(l, r) => fmt_bin(f, fcu, u, "or", l, r),
        IirInstView::UnaryConv { op, operand } => {
            write!(f, "({} ", op.as_str())?;
            fmt_inst(f, fcu, u, operand)?;
            f.write_str(")")
        }
        IirInstView::BitIndex(l, r) => fmt_bin(f, fcu, u, "bit-index", l, r),
        IirInstView::BitConcat(l, r) => fmt_bin(f, fcu, u, "bit-concat", l, r),
        IirInstView::BitSlice { value, start, end } => {
            f.write_str("(bit-slice ")?;
            fmt_inst(f, fcu, u, value)?;
            write!(f, " {start} {end})")
        }
        IirInstView::BitWindow { value, start, end } => {
            f.write_str("(bit-window ")?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(" ")?;
            fmt_inst(f, fcu, u, start)?;
            f.write_str(" ")?;
            fmt_inst(f, fcu, u, end)?;
            f.write_str(")")
        }
        IirInstView::BitAssign {
            root,
            start,
            end,
            value,
            ..
        } => {
            write!(f, "(bit-assign %{} {start} {end} ", root.0)?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::BitUpdate {
            root,
            selections,
            value,
            ..
        } => {
            write!(f, "(bit-update %{} (sels", root.0)?;
            fmt_bit_sels(f, fcu, u, &selections)?;
            f.write_str(") ")?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::BitWritePtr {
            pointer,
            selections,
            value,
        } => {
            f.write_str("(bit-write-ptr ")?;
            fmt_inst(f, fcu, u, pointer)?;
            f.write_str(" (sels")?;
            fmt_bit_sels(f, fcu, u, &selections)?;
            f.write_str(") ")?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::AddressOf(e) => fmt_unary(f, fcu, u, "address-of", e),
        IirInstView::ReadPtr(e) => fmt_unary(f, fcu, u, "read-ptr", e),
        IirInstView::WritePtr { pointer, value } => fmt_bin(f, fcu, u, "write-ptr", pointer, value),
        IirInstView::PtrField { pointer, index, .. } => {
            f.write_str("(ptr-field ")?;
            fmt_inst(f, fcu, u, pointer)?;
            write!(f, " {index})")
        }
        IirInstView::PtrAnonField { pointer, index } => {
            f.write_str("(ptr-anon-field ")?;
            fmt_inst(f, fcu, u, pointer)?;
            write!(f, " {index})")
        }
        IirInstView::OptionalPresent(e) => fmt_unary(f, fcu, u, "optional-present", e),
        IirInstView::OptionalAbsent => f.write_str("(optional-absent)"),
        IirInstView::ErrorWrap { conversion, value } => {
            write!(f, "(error-wrap {} ", conversion.as_str())?;
            fmt_inst(f, fcu, u, value)?;
            f.write_str(")")
        }
        IirInstView::EffectComputation { body, effects } => {
            f.write_str("(effect-computation (effects")?;
            for (d, _) in effects {
                write!(f, " {}", d.0)?;
            }
            f.write_str(") ")?;
            fmt_inst(f, fcu, u, body)?;
            f.write_str(")")
        }
        IirInstView::EffectRun { computation, slots } => {
            f.write_str("(effect-run ")?;
            fmt_inst(f, fcu, u, computation)?;
            for s in slots {
                write!(f, " {s}")?;
            }
            f.write_str(")")
        }
        IirInstView::EffectRequest {
            op_decl, abi, args, ..
        } => {
            write!(f, "(effect-request {} {}", op_decl.0, abi.as_str())?;
            for a in args {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, a)?;
            }
            f.write_str(")")
        }
        IirInstView::EffectHandle {
            computation,
            handlers,
            ..
        } => {
            f.write_str("(effect-handle ")?;
            fmt_inst(f, fcu, u, computation)?;
            for hd in handlers {
                let inl = if hd.is_inline { " :inline" } else { "" };
                write!(f, " (handler {} {}{}", hd.op_decl.0, hd.abi.as_str(), inl)?;
                for arm in hd.arms {
                    write!(f, " (arm p{} ", arm.pattern.0)?;
                    fmt_inst(f, fcu, u, arm.body)?;
                    f.write_str(")")?;
                }
                f.write_str(")")?;
            }
            f.write_str(")")
        }
        IirInstView::EffectResume(e) => fmt_unary(f, fcu, u, "effect-resume", e),
        IirInstView::CleanupScope { body, drops, .. } => {
            f.write_str("(cleanup-scope ")?;
            fmt_inst(f, fcu, u, body)?;
            f.write_str(" (drops")?;
            for d in drops {
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, d)?;
            }
            f.write_str("))")
        }
        IirInstView::DropCall {
            local,
            action,
            drop_ty,
            drop_glue_idx,
        } => write!(
            f,
            "(drop-call {} %{} {} (glue #{drop_glue_idx}))",
            action.sexpr_name(),
            local.0,
            TermDisplay(pool, drop_ty)
        ),
        IirInstView::DropCallPtr {
            ptr,
            action,
            drop_ty,
            drop_glue_idx,
        } => {
            write!(f, "(drop-call-ptr {} ", action.sexpr_name())?;
            fmt_inst(f, fcu, u, ptr)?;
            write!(
                f,
                " {} (glue #{drop_glue_idx}))",
                TermDisplay(pool, drop_ty)
            )
        }
        IirInstView::PtrElem { pointer, index } => {
            f.write_str("(ptr-elem ")?;
            fmt_inst(f, fcu, u, pointer)?;
            f.write_str(" ")?;
            fmt_inst(f, fcu, u, index)?;
            f.write_str(")")
        }
        IirInstView::EnumVariantIndex { pointer } => {
            fmt_unary(f, fcu, u, "enum-variant-index", pointer)
        }
        IirInstView::DropTraitObject { local, interface } => {
            write!(f, "(drop-trait-object %{} {})", local.0, interface.0)
        }
        IirInstView::RuntimeCheck { condition } => fmt_unary(f, fcu, u, "runtime-check", condition),
        IirInstView::AbortOom => f.write_str("(abort-oom)"),
    }
}

fn fmt_unary(
    f: &mut fmt::Formatter<'_>,
    fcu: &Fcu,
    u: &IirUnit,
    name: &str,
    operand: IirId,
) -> fmt::Result {
    write!(f, "({name} ")?;
    fmt_inst(f, fcu, u, operand)?;
    f.write_str(")")
}

fn fmt_bin(
    f: &mut fmt::Formatter<'_>,
    fcu: &Fcu,
    u: &IirUnit,
    name: &str,
    l: IirId,
    r: IirId,
) -> fmt::Result {
    write!(f, "({name} ")?;
    fmt_inst(f, fcu, u, l)?;
    f.write_str(" ")?;
    fmt_inst(f, fcu, u, r)?;
    f.write_str(")")
}

fn fmt_seq(
    f: &mut fmt::Formatter<'_>,
    fcu: &Fcu,
    u: &IirUnit,
    name: &str,
    items: &[IirId],
) -> fmt::Result {
    write!(f, "({name}")?;
    for &it in items {
        f.write_str(" ")?;
        fmt_inst(f, fcu, u, it)?;
    }
    f.write_str(")")
}

fn fmt_bit_sels(
    f: &mut fmt::Formatter<'_>,
    fcu: &Fcu,
    u: &IirUnit,
    sels: &[IirBitSelection],
) -> fmt::Result {
    for sel in sels {
        match *sel {
            IirBitSelection::Static { start, end } => write!(f, " (static {start} {end})")?,
            IirBitSelection::Index(idx) => {
                f.write_str(" (index ")?;
                fmt_inst(f, fcu, u, idx)?;
                f.write_str(")")?;
            }
            IirBitSelection::Window { start, end, width } => {
                f.write_str(" (window ")?;
                fmt_inst(f, fcu, u, start)?;
                f.write_str(" ")?;
                fmt_inst(f, fcu, u, end)?;
                write!(f, " {width})")?;
            }
        }
    }
    Ok(())
}

fn fmt_pat_entry(
    f: &mut fmt::Formatter<'_>,
    pool: &SemanticPool,
    patterns: &body_ir::PatternStore,
    id: PatId,
) -> fmt::Result {
    match patterns.view(id) {
        PatView::Wild => f.write_str("(wild)"),
        PatView::Unit => f.write_str("(unit-pat)"),
        PatView::OptionalAbsent => f.write_str("(opt-absent-pat)"),
        PatView::OptionalPresent(inner) => write!(f, "(opt-present-pat p{})", inner.0),
        PatView::Binding { local, inner } => write!(f, "(binding-pat %{} p{})", local.0, inner.0),
        PatView::Observe { local, inner } => write!(f, "(observe-pat %{} p{})", local.0, inner.0),
        PatView::ErrorResult { label, inner } => {
            f.write_str("(error-result-pat ")?;
            match label.get() {
                Some(t) => write!(f, "(err {}) ", TermDisplay(pool, t))?,
                None => f.write_str("ok ")?,
            }
            write!(f, "p{})", inner.0)
        }
        PatView::LitInline(lit) => match lit {
            PatInlineLit::Bool(v) => write!(f, "(lit-pat {v})"),
            PatInlineLit::Char(c) => write!(f, "(lit-pat (char {}))", c as u32),
            PatInlineLit::Float16(bits) => write!(f, "(lit-pat (f16 0x{bits:04x}))"),
            PatInlineLit::BFloat16(bits) => write!(f, "(lit-pat (bf16 0x{bits:04x}))"),
            PatInlineLit::Float32(bits) => write!(f, "(lit-pat (f32 0x{bits:08x}))"),
            PatInlineLit::I32(v) => write!(f, "(lit-pat {v}i32)"),
            PatInlineLit::U32(v) => write!(f, "(lit-pat {v}u32)"),
        },
        PatView::LitTerm(t) => write!(f, "(lit-term-pat {})", TermDisplay(pool, t)),
        PatView::LitPending {
            is_float,
            negative,
            spelling,
        } => {
            write!(f, "(lit-pending-pat (float {is_float}) (neg {negative}) ")?;
            write_escaped_sexpr_str(f, pool.sym_str(spelling))?;
            f.write_str(")")
        }
        PatView::VariantUnit { declaration, index } => {
            write!(f, "(variant-pat {} {index})", declaration.0)
        }
        PatView::Variant {
            declaration,
            index,
            fields,
        } => {
            write!(f, "(variant-pat {} {index}", declaration.0)?;
            for p in fields.iter() {
                write!(f, " p{}", p.0)?;
            }
            f.write_str(")")
        }
        PatView::Record {
            declaration,
            fields,
        } => {
            write!(f, "(record-pat {}", declaration.0)?;
            for p in fields.iter() {
                write!(f, " p{}", p.0)?;
            }
            f.write_str(")")
        }
        PatView::AnonRecord(fields) => {
            f.write_str("(anon-record-pat")?;
            for (sym, p) in fields.iter() {
                f.write_str(" (")?;
                write_escaped_sexpr_str(f, pool.sym_str(sym))?;
                write!(f, " p{})", p.0)?;
            }
            f.write_str(")")
        }
        PatView::Tuple(fields) => {
            f.write_str("(tuple-pat")?;
            for p in fields.iter() {
                write!(f, " p{}", p.0)?;
            }
            f.write_str(")")
        }
        PatView::TypeTuple(fields) => {
            f.write_str("(type-tuple-pat")?;
            for p in fields.iter() {
                write!(f, " p{}", p.0)?;
            }
            f.write_str(")")
        }
        PatView::NominalType {
            declaration,
            fields,
        } => {
            write!(f, "(nominal-type-pat {}", declaration.0)?;
            for p in fields.iter() {
                write!(f, " p{}", p.0)?;
            }
            f.write_str(")")
        }
        PatView::NormalForm { head, arguments } => {
            write!(f, "(normal-form-pat {}", head.0)?;
            for p in arguments.iter() {
                write!(f, " p{}", p.0)?;
            }
            f.write_str(")")
        }
        PatView::Or(alts) => {
            f.write_str("(or-pat")?;
            for p in alts.iter() {
                write!(f, " p{}", p.0)?;
            }
            f.write_str(")")
        }
        PatView::Guard { pattern, condition } => {
            write!(f, "(guard-pat p{} e{})", pattern.0, condition.0)
        }
        PatView::Then { first, value, next } => {
            write!(f, "(then-pat p{} e{} p{})", first.0, value.0, next.0)
        }
        PatView::Remap { pattern, bindings } => {
            write!(f, "(remap-pat p{}", pattern.0)?;
            for (dst, src) in bindings.iter() {
                write!(f, " (%{} %{})", dst.0, src.0)?;
            }
            f.write_str(")")
        }
        PatView::CodeEvidence(outs) => {
            f.write_str("(code-evidence-pat")?;
            for (loc, ty) in outs.iter() {
                write!(f, " (%{} {})", loc.0, TypeRefDisplay(pool, ty))?;
            }
            f.write_str(")")
        }
        PatView::Unknown(raw_op, data) => {
            write!(f, "(unknown-pat 0x{:02x} 0x{data:x})", raw_op.0)
        }
    }
}

fn fmt_match_plan_sexpr(
    f: &mut fmt::Formatter<'_>,
    pool: &SemanticPool,
    plan: CompactMatchPlanRef<'_>,
) -> fmt::Result {
    write!(
        f,
        "(match-plan (scrutinee {}) (root @{}) (flags 0x{:x})",
        TypeRefDisplay(pool, plan.scrutinee_ty),
        plan.dag_root,
        plan.flags.bits(),
    )?;
    if !plan.unreachable_arms.is_empty() {
        f.write_str(" (unreachable")?;
        for &arm in plan.unreachable_arms {
            write!(f, " {arm}")?;
        }
        f.write_str(")")?;
    }
    if !plan.view_calls.is_empty() {
        f.write_str(" (view-calls")?;
        for vc in plan.view_calls {
            write!(
                f,
                " (view-call %{} i{} (kind {}))",
                vc.observe_local.0, vc.call_expr_raw, vc.kind
            )?;
        }
        f.write_str(")")?;
    }
    f.write_str(" (nodes")?;
    for i in 0..plan.dag_nodes.len() {
        write!(f, " (@{i} ")?;
        match plan.node_view(i as u32) {
            CompactDagNodeView::Fail => f.write_str("(fail)")?,
            CompactDagNodeView::Leaf {
                arm_index,
                bindings_raw,
            } => {
                write!(f, "(leaf (arm {arm_index})")?;
                fmt_dag_bindings(f, pool, plan, bindings_raw)?;
                f.write_str(")")?;
            }
            CompactDagNodeView::Bind {
                arm_index,
                next,
                bindings_raw,
            } => {
                write!(f, "(bind (arm {arm_index}) (next @{next})")?;
                fmt_dag_bindings(f, pool, plan, bindings_raw)?;
                f.write_str(")")?;
            }
            CompactDagNodeView::GuardCheck {
                guard_id,
                on_pass,
                on_fail,
                bindings_raw,
            } => {
                write!(
                    f,
                    "(guard-check (guard {guard_id}) (pass @{on_pass}) (fail @{on_fail})"
                )?;
                fmt_dag_bindings(f, pool, plan, bindings_raw)?;
                f.write_str(")")?;
            }
            CompactDagNodeView::Switch { place_extra, kind } => {
                f.write_str("(switch ")?;
                fmt_dag_place(f, pool, plan, place_extra)?;
                f.write_str(" ")?;
                match kind {
                    CompactSwitchView::Bool { on_false, on_true } => {
                        write!(f, "(bool (false @{on_false}) (true @{on_true}))")?;
                    }
                    CompactSwitchView::Optional {
                        on_null,
                        on_present,
                    } => {
                        write!(f, "(optional (null @{on_null}) (present @{on_present}))")?;
                    }
                    CompactSwitchView::Error {
                        on_ok, default_err, ..
                    } => {
                        write!(f, "(error (ok @{on_ok})")?;
                        if let Some(cases) = kind.error_cases() {
                            for (sym, target) in cases {
                                f.write_str(" (")?;
                                write_escaped_sexpr_str(f, pool.sym_str(sym))?;
                                write!(f, " @{target})")?;
                            }
                        }
                        if let Some(d) = default_err {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Enum { default, .. } => {
                        f.write_str("(enum")?;
                        if let Some(cases) = kind.enum_cases() {
                            for (tag, target) in cases {
                                f.write_str(" (")?;
                                match tag {
                                    CompactVariantTag::Named(s) => {
                                        write_escaped_sexpr_str(f, pool.sym_str(s))?;
                                    }
                                    CompactVariantTag::Discrete(c) => write!(f, "{c}")?,
                                }
                                write!(f, " @{target})")?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Int { default, .. } => {
                        f.write_str("(int")?;
                        if let Some(cases) = kind.int_cases() {
                            for c in cases {
                                f.write_str(" (range ")?;
                                match c.lo {
                                    LowerPoint::NegInf => f.write_str("-inf")?,
                                    LowerPoint::Finite(v) => write!(f, "{v}")?,
                                }
                                f.write_str(" ")?;
                                match c.hi {
                                    UpperPoint::PosInf => f.write_str("+inf")?,
                                    UpperPoint::Finite(v) => write!(f, "{v}")?,
                                }
                                write!(f, " @{})", c.target)?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Char { default, .. } => {
                        f.write_str("(char")?;
                        if let Some(cases) = kind.char_cases() {
                            for c in cases {
                                write!(
                                    f,
                                    " (range {} {} @{})",
                                    c.lo as u32, c.hi as u32, c.target
                                )?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::ListLen { default, .. } => {
                        f.write_str("(list-len")?;
                        if let Some(cases) = kind.list_len_cases() {
                            for c in cases {
                                match c.max_inclusive {
                                    Some(max) => {
                                        write!(f, " (range {} {} @{})", c.min, max, c.target)?
                                    }
                                    None => write!(f, " (range {} +inf @{})", c.min, c.target)?,
                                }
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::BitSlice {
                        lo, hi, default, ..
                    } => {
                        write!(f, "(bit-slice {lo} {hi}")?;
                        if let Some(cases) = kind.bit_slice_cases() {
                            for c in cases {
                                write!(f, " (target @{})", c.target)?;
                            }
                        }
                        if let Some(d) = default {
                            write!(f, " (default @{d})")?;
                        }
                        f.write_str(")")?;
                    }
                    CompactSwitchView::Case {
                        id,
                        is_predicate,
                        on_miss,
                        on_hit,
                    } => {
                        write!(
                            f,
                            "(case {id} (pred {is_predicate}) (miss @{on_miss}) (hit @{on_hit}))"
                        )?;
                    }
                    CompactSwitchView::Unknown(t) => write!(f, "(unknown-switch {t})")?,
                }
                f.write_str(")")?;
            }
            CompactDagNodeView::Unknown(t) => write!(f, "(unknown-node {t})")?,
        }
        f.write_str(")")?;
    }
    f.write_str("))")
}

fn fmt_dag_place(
    f: &mut fmt::Formatter<'_>,
    pool: &SemanticPool,
    plan: CompactMatchPlanRef<'_>,
    place_extra: body_ir::ExtraIdx,
) -> fmt::Result {
    f.write_str("(place root")?;
    for step in plan.place_steps(place_extra) {
        f.write_str(" ")?;
        match step {
            CompactPlaceStep::TupleField(i) => write!(f, "(tuple-field {i})")?,
            CompactPlaceStep::RecordField(s) => {
                f.write_str("(record-field ")?;
                write_escaped_sexpr_str(f, pool.sym_str(s))?;
                f.write_str(")")?;
            }
            CompactPlaceStep::OptionalInner => f.write_str("(opt-inner)")?,
            CompactPlaceStep::ErrorOkInner => f.write_str("(ok-inner)")?,
            CompactPlaceStep::ErrorErrInner => f.write_str("(err-inner)")?,
            CompactPlaceStep::VariantTupleField { tag, index } => {
                f.write_str("(variant-field ")?;
                match tag {
                    CompactVariantTag::Named(s) => write_escaped_sexpr_str(f, pool.sym_str(s))?,
                    CompactVariantTag::Discrete(c) => write!(f, "{c}")?,
                }
                write!(f, " {index})")?;
            }
            CompactPlaceStep::VariantRecordField { tag, field } => {
                f.write_str("(variant-record-field ")?;
                match tag {
                    CompactVariantTag::Named(s) => write_escaped_sexpr_str(f, pool.sym_str(s))?,
                    CompactVariantTag::Discrete(c) => write!(f, "{c}")?,
                }
                f.write_str(" ")?;
                write_escaped_sexpr_str(f, pool.sym_str(field))?;
                f.write_str(")")?;
            }
            CompactPlaceStep::ListElem(i) => write!(f, "(list-elem {i})")?,
            CompactPlaceStep::ListRest(from) => write!(f, "(list-rest {from})")?,
            CompactPlaceStep::BitSlice { lo, hi } => write!(f, "(bit-slice {lo} {hi})")?,
            CompactPlaceStep::CasePayload(id) => write!(f, "(case-payload {id})")?,
        }
    }
    f.write_str(")")
}

fn fmt_dag_bindings(
    f: &mut fmt::Formatter<'_>,
    pool: &SemanticPool,
    plan: CompactMatchPlanRef<'_>,
    bindings_raw: &[u32],
) -> fmt::Result {
    if bindings_raw.is_empty() {
        return Ok(());
    }
    f.write_str(" (bindings")?;
    for b in decode_bindings(bindings_raw) {
        f.write_str(" (")?;
        write_escaped_sexpr_str(f, pool.sym_str(b.name))?;
        f.write_str(" ")?;
        fmt_dag_place(f, pool, plan, b.place_extra)?;
        f.write_str(")")?;
    }
    f.write_str(")")
}

/// Deterministic S-expression formatter for a [`CguPlan`].
pub struct CguPlanDisplay<'a>(pub &'a CguPlan);

impl fmt::Display for CguPlanDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p = self.0;
        write!(f, "(cgu-plan (hash \"{}\")", hex_encode(&p.plan_hash))?;
        for cgu in &p.cgus {
            write!(f, " (cgu {} ", cgu.id.0)?;
            write_escaped_sexpr_str(f, &cgu.name)?;
            match cgu.kind {
                CguKind::LibraryModule { pkg, module, shard } => {
                    write!(
                        f,
                        " (lib-mod (pkg {}) (mod {}) (shard {shard}))",
                        pkg.0, module.0
                    )?;
                }
                CguKind::TestShard { pkg, shard } => {
                    write!(f, " (test-shard (pkg {}) (shard {shard}))", pkg.0)?;
                }
            }
            write!(
                f,
                " (artifact {}) (cache-key \"{}\") (units {}) (externals {}))",
                cgu.artifact_kind.extension(),
                cgu.cache_key.hex(),
                cgu.defined_symbols.len(),
                cgu.external_decls.len(),
            )?;
        }
        f.write_str(")")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lower::lower_mono_unit;
    use crate::mono::{DynVtableKey, RuntimeEnvShapeId};
    use crate::unit::{CallsiteBehaviorEntry, IirLocalMeta};
    use body_ir::{
        AnalUnitId, BodyIrBuilder, CompactDagNode, CompactMatchPlan, CompactViewCall,
        ContractBoundary as BodyBoundary, ExtraIdx, FunctionPhase, LocalFlags, LocalIdx,
        MatchPlanFlags, SafetyLevel as BodySafety, SourceRange,
    };
    use fcu::{
        ContractBoundary, DeclFlags, DeclKind, DeclMeta, ExtraSlice, FileId, MemoryEffect,
        ModuleId, OptDeclId, OptSymId, PackageId, PurityTier, SafetyLevel, StableDefHash128,
        StaticData, SummaryInput, TermId, ThreadId, TypeRef, VerifyFlags,
    };

    fn assert_balanced_sexpr(s: &str) {
        let mut depth = 0i32;
        let mut in_str = false;
        let mut escaped = false;
        for ch in s.chars() {
            if in_str {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => in_str = true,
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    assert!(depth >= 0, "unmatched ')' in S-expression:\n{s}");
                }
                _ => {}
            }
        }
        assert!(!in_str, "unterminated string literal in S-expression:\n{s}");
        assert_eq!(depth, 0, "unbalanced parentheses in S-expression:\n{s}");
    }

    #[test]
    fn iir_unit_display_renders_all_sections_with_escaping_and_determinism() {
        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;

        let fn_decl = fcu.decls.alloc_static_decl(DeclMeta {
            name: fcu.pool.intern_sym(tid, "display_demo"),
            kind: DeclKind::Function,
            pkg: PackageId(0),
            module: ModuleId(0),
            file: FileId(0),
            boundary: ContractBoundary::Public,
            hir_item: 0,
            flags: DeclFlags::IS_PUBLIC,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::from_u128(0xD150_0001),
        });
        let st_decl = fcu.decls.alloc_static_decl(DeclMeta {
            name: fcu.pool.intern_sym(tid, "my\"static\\(x)"),
            kind: DeclKind::Static,
            pkg: PackageId(0),
            module: ModuleId(0),
            file: FileId(0),
            boundary: ContractBoundary::Public,
            hir_item: 0,
            flags: DeclFlags::IS_PUBLIC,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::from_u128(0xD150_0002),
        });
        fcu.decls.statics.publish(
            st_decl.0,
            StaticData {
                ty: TermId::I64,
                init: TermId::VAL_UNIT,
                is_mut: true,
                volatile: true,
            },
        );
        let tr_decl = fcu.decls.alloc_static_decl(DeclMeta {
            name: fcu.pool.intern_sym(tid, "Show"),
            kind: DeclKind::Trait,
            pkg: PackageId(0),
            module: ModuleId(0),
            file: FileId(0),
            boundary: ContractBoundary::Public,
            hir_item: 0,
            flags: DeclFlags::IS_PUBLIC,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::from_u128(0xD150_0003),
        });

        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            fn_decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            SourceRange::new(0, 20),
        );
        let p_wild = b.pat_wild(SourceRange::new(1, 2));
        let lit = b.emit_lit_u64(
            42,
            TypeRef::from_closed(TermId::U64),
            SourceRange::new(3, 5),
        );
        let body = b.finish(lit);

        let sum_id = fcu.summaries.publish(&SummaryInput {
            flags: VerifyFlags(VerifyFlags::AFFINE_ONCE_VERIFIED),
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P3,
            memory_effect: MemoryEffect::None,
            boundary: ContractBoundary::Public,
            ..SummaryInput::default()
        });
        let summary = *fcu.summaries.get(sum_id).unwrap();
        let mut pt = fcu.per_thread(tid);
        let mut unit = lower_mono_unit(
            &mut pt,
            MonoKey::monomorphic(fn_decl),
            body.as_ref(),
            &summary,
        )
        .expect("lower unit");

        let weird_local_sym = fcu.pool.intern_sym(tid, "loc\"1\\(\n)");
        unit.locals.push(IirLocalMeta {
            ty: TypeRef::from_closed(TermId::I32),
            name: OptSymId::some(weird_local_sym),
            flags: LocalFlags::MUTABLE,
            scope_depth: 1,
        });
        unit.statics.push(st_decl);
        unit.vtables.push(DynVtableKey {
            interface: tr_decl,
            interface_args: ExtraSlice::EMPTY,
            subject_ty: TermId::I32,
            env_shape: RuntimeEnvShapeId::EMPTY,
            owns_payload: false,
        });
        unit.nominals.push(TermId::U64);
        unit.callsite_behaviors.push(CallsiteBehaviorEntry {
            body_expr_id: 0,
            flags: VerifyFlags(0x5),
            memory_effect: MemoryEffect::ReadOnly,
        });
        unit.callee_effect_rows.push(TermId::EMPTY_ROW);
        unit.callee_takes_exec_ctx.push(false);
        unit.match_plans.push(CompactMatchPlan {
            scrutinee_ty: TypeRef::from_closed(TermId::I32),
            flags: MatchPlanFlags::EXHAUSTIVE,
            dag_root: 0,
            dag_nodes: vec![CompactDagNode::fail()],
            dag_extra: Vec::new(),
            list_views: Vec::new(),
            case_views: Vec::new(),
            view_calls: vec![CompactViewCall {
                place_extra: ExtraIdx(0),
                kind: 0,
                flags: 0,
                _pad: 0,
                key: 0,
                observe_local: LocalIdx(0),
                call_expr_raw: 0,
            }],
            unreachable_arms: vec![1],
        });
        let _ = p_wild;

        let dump1 = IirUnitDisplay(&fcu, &unit).to_string();
        let dump2 = IirUnitDisplay(&fcu, &unit).to_string();
        assert_eq!(dump1, dump2, "IirUnitDisplay must be 100% deterministic");
        assert_balanced_sexpr(&dump1);

        assert!(dump1.contains("(locals "), "missing (locals): {dump1}");
        assert!(
            dump1.contains(r#""loc\"1\\(\n)""#),
            "local name must be escaped: {dump1}"
        );
        assert!(
            dump1.contains("(callsite-behaviors (callsite (expr 0)"),
            "missing (callsite-behaviors): {dump1}"
        );
        assert!(
            dump1.contains("(callee-effect-rows "),
            "missing (callee-effect-rows): {dump1}"
        );
        assert!(
            dump1.contains("(callee-takes-exec-ctx false)"),
            "missing (callee-takes-exec-ctx): {dump1}"
        );
        assert!(
            dump1.contains(&format!("(vtables (vtable (interface {})", tr_decl.0)),
            "missing (vtables): {dump1}"
        );
        assert!(dump1.contains("(nominals "), "missing (nominals): {dump1}");
        assert!(
            dump1.contains(&format!(
                r#"(statics (static (decl {}) (name "my\"static\\(x)")"#,
                st_decl.0
            )),
            "missing escaped (statics): {dump1}"
        );
        assert!(
            dump1.contains("(mut true) (volatile true)"),
            "missing static mut/volatile metadata: {dump1}"
        );
        assert!(
            dump1.contains("(patterns (pat p0 (wild)))"),
            "missing (patterns): {dump1}"
        );
        assert!(
            dump1.contains("(match-plans (plan #0 (match-plan "),
            "missing (match-plans): {dump1}"
        );
        assert!(
            dump1.contains("(view-calls (view-call %0 i0 (kind 0)))"),
            "missing view-calls in match-plan: {dump1}"
        );
        assert!(
            dump1.contains("(unreachable 1)"),
            "missing unreachable arms in match-plan: {dump1}"
        );
    }
}
