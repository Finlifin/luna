//! Deterministic Lisp-style S-expression formatters for `IirUnit`, `MonoKey`,
//! `PhysicalCodegenKey`, and `CguPlan` (`AGENTS.md` §5 & `04-downstream-no-package.md` §1.2).
//!
//! Never prints thread IDs, lane numbers, or memory addresses — guaranteeing byte-identical
//! output across `threads = 1` and `threads = N`.

use std::fmt;

use fcu::{Fcu, write_escaped_sexpr_str};
use flurry_hash::hex_encode;
use semantic_pool::{TermDisplay, TypeRefDisplay};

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
            "(link (abi {}) (inline {}) (cold {}) (no-mangle {}) (export-c {})) ",
            u.link_attrs.abi.sexpr_name(),
            u.link_attrs.inline_hint.sexpr_name(),
            u.link_attrs.cold,
            u.link_attrs.no_mangle,
            u.link_attrs.export_c,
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
        IirInstView::CleanupScope { body, drops } => {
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
