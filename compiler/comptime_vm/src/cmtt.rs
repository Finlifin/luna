//! CMTT (`quote` / `splice` / `CodeGenerator` / `PatternGenerator`) support operating
//! directly on [`BodyFragment`] / [`PatternFragment`] and [`ComptimeHost`] with ZERO
//! `nir::Package` construction and ZERO global hygiene cursors
//! (`03-body-ir-and-comptime.md` §三.6.3).

use std::sync::Arc;

use body_ir::{
    BodyFragment, BodyIrBuilder, ContractBoundary, ExprId, FragmentContextEntry, FragmentPortEntry,
    FunctionPhase, LocalFlags, LocalIdx, LocalMeta, PatId, PatView, PatternFragment, PortBinding,
    SafetyLevel, SourceRange,
};
use rustc_hash::FxHashSet;
use semantic_pool::{OptSymId, SemanticPool, SymId, TermData, TermId, TypeRef};

use crate::error::{VmError, VmResult};
use crate::synth::{StagedSynthDefs, is_staged_decl};
use crate::value::CodeHandleId;
use crate::world::ComptimeHost;

/// Unit-local CMTT code witness stored behind a [`CodeHandleId`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeWitness {
    Expr(Arc<BodyFragment>),
    Pattern(Arc<PatternFragment>),
}

/// Unit-local store for CMTT [`BodyFragment`] and [`PatternFragment`] handles.
///
/// Strictly confined to a single `UnitElab` / `ComptimeVm` execution: handles never escape
/// into `SemanticPool` and never touch global counters.
#[derive(Clone, Debug, Default)]
pub struct CodeStore {
    entries: Vec<CodeWitness>,
}

impl CodeStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn insert_expr(&mut self, fragment: Arc<BodyFragment>) -> CodeHandleId {
        let id = CodeHandleId(self.entries.len() as u32);
        self.entries.push(CodeWitness::Expr(fragment));
        id
    }

    pub fn insert_pattern(&mut self, fragment: Arc<PatternFragment>) -> CodeHandleId {
        let id = CodeHandleId(self.entries.len() as u32);
        self.entries.push(CodeWitness::Pattern(fragment));
        id
    }

    pub fn get(&self, id: CodeHandleId) -> VmResult<&CodeWitness> {
        self.entries
            .get(id.index())
            .ok_or_else(|| VmError::CmttError(format!("invalid code handle {}", id.0)))
    }

    pub fn get_expr(&self, id: CodeHandleId) -> VmResult<&Arc<BodyFragment>> {
        match self.get(id)? {
            CodeWitness::Expr(f) => Ok(f),
            CodeWitness::Pattern(_) => Err(VmError::CmttError(
                "expected expression code fragment, found pattern code fragment".into(),
            )),
        }
    }

    pub fn get_pattern(&self, id: CodeHandleId) -> VmResult<&Arc<PatternFragment>> {
        match self.get(id)? {
            CodeWitness::Pattern(f) => Ok(f),
            CodeWitness::Expr(_) => Err(VmError::CmttError(
                "expected pattern code fragment, found expression code fragment".into(),
            )),
        }
    }
}

/// Validate that a [`BodyFragment`]'s runtime interface (`result_ty`, `context` bindings,
/// and `ports`) contains NO comptime-only storage types.
///
/// Directly queries `host.ensure_nominal_header` and `staged_synth` — completely eliminating
/// legacy `cmtt.rs:42` `code_storage_metadata()` fake `nir::Package` synthesis!
pub fn validate_runtime_interface<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    fragment: &BodyFragment,
) -> VmResult<()> {
    let mut visited = FxHashSet::default();
    validate_runtime_storage_type(
        host,
        staged,
        fragment.result_ty.core,
        &mut visited,
        "result",
    )?;
    for ctx in fragment.context.iter() {
        validate_runtime_storage_type(host, staged, ctx.ty.core, &mut visited, "context")?;
    }
    for port in fragment.ports.iter() {
        let local_idx = port.fragment_local.index();
        if let Some(meta) = fragment.ir.locals.get(local_idx) {
            validate_runtime_storage_type(host, staged, meta.ty.core, &mut visited, "port")?;
        }
    }
    Ok(())
}

/// Validate that a [`PatternFragment`]'s runtime interface (`subject_ty` and `outputs`)
/// contains NO comptime-only storage types.
pub fn validate_pattern_runtime_interface<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    fragment: &PatternFragment,
) -> VmResult<()> {
    let mut visited = FxHashSet::default();
    validate_runtime_storage_type(
        host,
        staged,
        fragment.subject_ty.core,
        &mut visited,
        "subject",
    )?;
    for out in fragment.outputs.iter() {
        validate_runtime_storage_type(host, staged, out.ty.core, &mut visited, "output")?;
    }
    Ok(())
}

fn validate_runtime_storage_type<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    ty: TermId,
    visited: &mut FxHashSet<TermId>,
    role: &'static str,
) -> VmResult<()> {
    if !visited.insert(ty) {
        return Ok(());
    }
    let view = host.pool().view(ty);
    match view {
        TermData::Primitive(p) => {
            if p.is_comptime_only() {
                return Err(VmError::CmttError(format!(
                    "CMTT {role} type uses comptime-only primitive `{}`",
                    p.sexpr_name()
                )));
            }
            Ok(())
        }
        TermData::DomainMarker(semantic_pool::DomainMarker::Any) => Ok(()),
        TermData::DomainMarker(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::CodeExpr { .. }
        | TermData::CodePattern { .. } => Err(VmError::CmttError(format!(
            "CMTT {role} type is comptime-only ({view:?})"
        ))),
        TermData::Optional(inner) | TermData::Lift(inner) => {
            validate_runtime_storage_type(host, staged, inner, visited, role)
        }
        TermData::Pointer(_) => Ok(()),
        TermData::Tuple(items) => {
            for item in items {
                validate_runtime_storage_type(host, staged, item, visited, role)?;
            }
            Ok(())
        }
        TermData::Record(fields) => {
            for (_, fty) in fields {
                validate_runtime_storage_type(host, staged, fty, visited, role)?;
            }
            Ok(())
        }
        TermData::ErrorResult { errors, result } => {
            for e in errors {
                validate_runtime_storage_type(host, staged, e, visited, role)?;
            }
            validate_runtime_storage_type(host, staged, result, visited, role)
        }
        TermData::Nominal { decl, args } => {
            let is_comptime_only = if is_staged_decl(decl) {
                staged
                    .lookup_nominal(decl)
                    .map(|n| n.is_comptime_only)
                    .unwrap_or(false)
            } else {
                host.ensure_nominal_header(decl)?.is_comptime_only
            };
            if is_comptime_only {
                return Err(VmError::CmttError(format!(
                    "CMTT {role} type references comptime-only nominal decl {}",
                    decl.0
                )));
            }
            for arg in args {
                let sort = host.pool().sort(arg);
                if sort == semantic_pool::Sort::Type {
                    validate_runtime_storage_type(host, staged, arg, visited, role)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Hygienically splice a [`BodyFragment`] into `target` using pure-local `LocalIdx` rebasing
/// and unit-local expansion relocation (zero global `quote_identity_cursor`!).
pub fn splice_body_fragment(
    target: &mut BodyIrBuilder,
    fragment: &BodyFragment,
    port_bindings: &[PortBinding],
    splice_site: SourceRange,
) -> VmResult<ExprId> {
    // Verify every port required without a default is supplied by `port_bindings`.
    for port in fragment.ports.iter() {
        let supplied = port_bindings.iter().any(|b| b.port == port.name);
        if !supplied && port.default_caller_local.is_none() {
            return Err(VmError::CmttError(format!(
                "missing required CMTT splice port binding for sym {}",
                port.name.0
            )));
        }
    }
    let pairs: Vec<(SymId, LocalIdx)> = port_bindings.iter().map(|b| (b.port, b.local)).collect();
    Ok(target.splice_fragment(fragment, &pairs, splice_site))
}

/// Hygienically splice a [`PatternFragment`] into `target`, rebasing pattern-bound `LocalIdx`s
/// and relocating any guard expressions if present.
pub fn splice_pattern_fragment(
    target: &mut BodyIrBuilder,
    fragment: &PatternFragment,
    splice_site: SourceRange,
) -> VmResult<(PatId, Vec<(LocalIdx, LocalIdx)>)> {
    let mut local_map: Vec<(LocalIdx, LocalIdx)> = Vec::with_capacity(fragment.outputs.len());
    let mut guard_ports: Vec<body_ir::FragmentPortEntry> =
        Vec::with_capacity(fragment.outputs.len());
    let mut guard_pairs: Vec<(SymId, LocalIdx)> = Vec::with_capacity(fragment.outputs.len());
    for out in fragment.outputs.iter() {
        let new_local = target.push_local(body_ir::LocalMeta::new(
            out.ty,
            out.name.some(),
            body_ir::LocalFlags::empty(),
            0,
        ));
        local_map.push((out.local, new_local));
        guard_ports.push(body_ir::FragmentPortEntry {
            name: out.name,
            fragment_local: out.local,
            default_caller_local: LocalIdx::NONE,
        });
        guard_pairs.push((out.name, new_local));
    }

    // Also allocate and map any internal pattern-bound locals not exported as output ports
    // (for example bindings inside negated pattern guards like `not .some(value if cond)`).
    let pat_count_scan = fragment.patterns.len();
    for i in 0..pat_count_scan {
        let pid = PatId(i as u32);
        let bound_opt = match fragment.patterns.view(pid) {
            PatView::Binding { local, .. } | PatView::Observe { local, .. } => Some(local),
            _ => None,
        };
        if let Some(old_loc) = bound_opt
            && !local_map.iter().any(|&(from, _)| from == old_loc)
        {
            let (ty, name) = fragment
                .guard_ir
                .as_ref()
                .and_then(|gir| gir.locals.get(old_loc.index()))
                .map(|m| (m.ty, m.name))
                .unwrap_or((
                    semantic_pool::TypeRef::from_closed(TermId::ANY_TYPE),
                    semantic_pool::OptSymId::NONE,
                ));
            let new_local = target.push_local(body_ir::LocalMeta::new(
                ty,
                name,
                body_ir::LocalFlags::empty(),
                0,
            ));
            local_map.push((old_loc, new_local));
            let port_sym = name.get().unwrap_or(SymId(0xF000_0000 | old_loc.0));
            guard_ports.push(body_ir::FragmentPortEntry {
                name: port_sym,
                fragment_local: old_loc,
                default_caller_local: LocalIdx::NONE,
            });
            guard_pairs.push((port_sym, new_local));
        }
    }

    let map_local = |old: LocalIdx| -> LocalIdx {
        local_map
            .iter()
            .find(|&&(from, _)| from == old)
            .map(|&(_, to)| to)
            .unwrap_or(old)
    };

    // If the pattern fragment carries guard expressions, splice its guard_ir nodes first,
    // mapping every pattern-bound local onto its rebased `new_local` in `target`!
    let guard_expr_base = if let Some(guard_ir) = &fragment.guard_ir {
        let base = target.expr_count() as u32;
        let guard_frag = BodyFragment {
            ir: guard_ir.clone(),
            context: Box::new([]),
            ports: guard_ports.into_boxed_slice(),
            result_ty: fragment.subject_ty,
        };
        let _ = target.splice_fragment(&guard_frag, &guard_pairs, splice_site);
        Some(base)
    } else {
        None
    };

    let map_expr = |old: ExprId| -> ExprId {
        if old.is_none() {
            ExprId::NONE
        } else if let Some(base) = guard_expr_base {
            ExprId(old.0 + base)
        } else {
            old
        }
    };

    let pat_count = fragment.patterns.len();
    let pat_base = target.checkpoint().pat_ops_len as u32;
    let map_pat = |old: PatId| -> PatId {
        if old.is_none() {
            PatId::NONE
        } else {
            PatId(old.0 + pat_base)
        }
    };

    for i in 0..pat_count {
        let pid = PatId(i as u32);
        let span = splice_site;
        match fragment.patterns.view(pid) {
            PatView::Wild => {
                target.pat_wild(span);
            }
            PatView::Unit => {
                target.pat_unit(span);
            }
            PatView::OptionalAbsent => {
                target.pat_optional_absent(span);
            }
            PatView::OptionalPresent(inner) => {
                target.pat_optional_present(map_pat(inner), span);
            }
            PatView::Binding { local, inner } => {
                target.pat_binding(map_local(local), map_pat(inner), span);
            }
            PatView::Observe { local, inner } => {
                target.pat_observe(map_local(local), map_pat(inner), span);
            }
            PatView::ErrorResult { label, inner } => {
                target.pat_error_result(label, map_pat(inner), span);
            }
            PatView::LitInline(lit) => {
                target.pat_lit_inline(lit, span);
            }
            PatView::LitTerm(t) => {
                target.pat_lit_term(t, span);
            }
            PatView::LitPending {
                is_float,
                negative,
                spelling,
            } => {
                target.pat_lit_pending(is_float, negative, spelling, span);
            }
            PatView::VariantUnit { declaration, index } => {
                target.pat_variant(declaration, index, &[], span);
            }
            PatView::Variant {
                declaration,
                index,
                fields,
            } => {
                let fs: Vec<PatId> = fields.iter().map(map_pat).collect();
                target.pat_variant(declaration, index, &fs, span);
            }
            PatView::Record {
                declaration,
                fields,
            } => {
                let fs: Vec<PatId> = fields.iter().map(map_pat).collect();
                target.pat_record(declaration, &fs, span);
            }
            PatView::AnonRecord(fields) => {
                let fs: Vec<(semantic_pool::SymId, PatId)> =
                    fields.iter().map(|(s, p)| (s, map_pat(p))).collect();
                target.pat_anon_record(&fs, span);
            }
            PatView::Tuple(fields) => {
                let fs: Vec<PatId> = fields.iter().map(map_pat).collect();
                target.pat_tuple(&fs, span);
            }
            PatView::TypeTuple(fields) => {
                let fs: Vec<PatId> = fields.iter().map(map_pat).collect();
                target.pat_type_tuple(&fs, span);
            }
            PatView::NominalType {
                declaration,
                fields,
            } => {
                let fs: Vec<PatId> = fields.iter().map(map_pat).collect();
                target.pat_nominal_type(declaration, &fs, span);
            }
            PatView::NormalForm { head, arguments } => {
                let args: Vec<PatId> = arguments.iter().map(map_pat).collect();
                target.pat_normal_form(head, &args, span);
            }
            PatView::Or(pats) => {
                let ps: Vec<PatId> = pats.iter().map(map_pat).collect();
                target.pat_or(&ps, span);
            }
            PatView::Guard { pattern, condition } => {
                target.pat_guard(map_pat(pattern), map_expr(condition), span);
            }
            PatView::Then { first, value, next } => {
                target.pat_then(map_pat(first), map_expr(value), map_pat(next), span);
            }
            PatView::Remap { pattern, bindings } => {
                let bs: Vec<(LocalIdx, LocalIdx)> = bindings
                    .iter()
                    .map(|(a, b)| (map_local(a), map_local(b)))
                    .collect();
                target.pat_remap(map_pat(pattern), &bs, span);
            }
            PatView::CodeEvidence(outputs) => {
                let outs: Vec<(LocalIdx, semantic_pool::TypeRef)> =
                    outputs.iter().map(|(l, ty)| (map_local(l), ty)).collect();
                target.pat_code_evidence(&outs, span);
            }
            PatView::Unknown(..) => {
                target.pat_wild(span);
            }
        }
    }

    Ok((map_pat(fragment.root), local_map))
}

struct UnifiedFragmentEnv {
    builder: BodyIrBuilder,
    context: Vec<FragmentContextEntry>,
    ports: Vec<FragmentPortEntry>,
    port_args: Vec<(SymId, LocalIdx)>,
    span: SourceRange,
}

fn unify_fragment_envs(fragments: &[&BodyFragment]) -> VmResult<UnifiedFragmentEnv> {
    let first = fragments
        .first()
        .ok_or_else(|| VmError::CmttError("cannot compose empty fragment list".into()))?;
    let hdr = &first.ir.header;
    let span = hdr.body_span;
    let mut builder = BodyIrBuilder::new(
        hdr.owner,
        hdr.decl,
        FunctionPhase::Runtime,
        hdr.safety().unwrap_or(SafetyLevel::Safe),
        hdr.boundary().unwrap_or(ContractBoundary::Private),
        span,
    );
    let mut context: Vec<FragmentContextEntry> = Vec::new();
    let mut ports: Vec<FragmentPortEntry> = Vec::new();
    let mut port_tys: Vec<TypeRef> = Vec::new();

    // Helper: lookup or add a port/context binding by symbol name, enforcing type agreement.
    let mut register_port = |sym: SymId,
                             ty: TypeRef,
                             default_caller: LocalIdx,
                             is_ctx: bool|
     -> VmResult<LocalIdx> {
        if let Some(pos) = ports.iter().position(|p| p.name == sym) {
            let existing_ty = port_tys[pos];
            if existing_ty.core != ty.core
                && existing_ty.core != TermId::ANY_TYPE
                && ty.core != TermId::ANY_TYPE
            {
                return Err(VmError::CmttError(format!(
                    "CMTT code composition context type mismatch for port sym {}",
                    sym.0
                )));
            }
            if existing_ty.core == TermId::ANY_TYPE && ty.core != TermId::ANY_TYPE {
                port_tys[pos] = ty;
            }
            if default_caller.is_some() {
                if ports[pos].default_caller_local.is_none() {
                    ports[pos].default_caller_local = default_caller;
                } else if ports[pos].default_caller_local != default_caller {
                    return Err(VmError::CmttError(format!(
                        "CMTT code composition conflicting default caller binding for port sym {}",
                        sym.0
                    )));
                }
            }
            let loc = ports[pos].fragment_local;
            if is_ctx && !context.iter().any(|c| c.local == loc) {
                context.push(FragmentContextEntry {
                    local: loc,
                    ty: port_tys[pos],
                });
            }
            return Ok(loc);
        }
        let loc = if is_ctx {
            builder.push_param(ty, OptSymId::some(sym), false)
        } else {
            builder.push_local(LocalMeta::new(
                ty,
                OptSymId::some(sym),
                LocalFlags::empty(),
                0,
            ))
        };
        ports.push(FragmentPortEntry {
            name: sym,
            fragment_local: loc,
            default_caller_local: default_caller,
        });
        port_tys.push(ty);
        if is_ctx {
            context.push(FragmentContextEntry { local: loc, ty });
        }
        Ok(loc)
    };

    for frag in fragments {
        for c in frag.context.iter() {
            let port_match = frag.ports.iter().find(|p| p.fragment_local == c.local);
            let sym = port_match
                .map(|p| p.name)
                .or_else(|| {
                    frag.ir
                        .locals
                        .get(c.local.index())
                        .and_then(|m| m.name.get())
                })
                .unwrap_or(SymId(0));
            let default_caller = port_match
                .map(|p| p.default_caller_local)
                .unwrap_or(LocalIdx::NONE);
            register_port(sym, c.ty, default_caller, true)?;
        }
        for p in frag.ports.iter() {
            let ty = frag
                .ir
                .locals
                .get(p.fragment_local.index())
                .map(|m| m.ty)
                .unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
            register_port(p.name, ty, p.default_caller_local, false)?;
        }
    }

    let port_args: Vec<(SymId, LocalIdx)> =
        ports.iter().map(|p| (p.name, p.fragment_local)).collect();
    Ok(UnifiedFragmentEnv {
        builder,
        context,
        ports,
        port_args,
        span,
    })
}

/// Checked CMTT sequential composition: `compose_seq(first: <Γ |- void>, second: <Γ |- T>) -> <Γ |- T>`.
///
/// Validates context/port type compatibility and verifies `first` yields `void` (or `NoReturn`),
/// splicing both fragments hygienically into a fresh [`BodyFragment`].
pub fn compose_seq_fragments(
    first: &BodyFragment,
    second: &BodyFragment,
) -> VmResult<BodyFragment> {
    if first.result_ty.core != TermId::VOID
        && first.result_ty.core != TermId::NEVER
        && first.result_ty.core != TermId::ANY_TYPE
    {
        return Err(VmError::CmttError(
            "CMTT `compose_seq` requires first fragment to have `void` result type".into(),
        ));
    }
    let mut env = unify_fragment_envs(&[first, second])?;
    let e1 = env.builder.splice_fragment(first, &env.port_args, env.span);
    let e2 = env
        .builder
        .splice_fragment(second, &env.port_args, env.span);
    let root = env
        .builder
        .emit_block(&[e1], e2, second.result_ty, env.span);
    Ok(BodyFragment {
        result_ty: second.result_ty,
        context: env.context.into_boxed_slice(),
        ports: env.ports.into_boxed_slice(),
        ir: env.builder.finish(root),
    })
}

/// Checked CMTT conditional composition:
/// `compose_branch(cond: <Γ |- bool>, then_b: <Γ |- T>, else_b: <Γ |- T>) -> <Γ |- T>`.
///
/// Validates `cond` produces `bool`, unifies contexts/ports across all three fragments, and
/// reconciles `then_b` / `else_b` result types (including `NoReturn` and `T` -> `?T` optional lift).
pub fn compose_branch_fragments(
    cond: &BodyFragment,
    then_b: &BodyFragment,
    else_b: &BodyFragment,
    pool: &SemanticPool,
) -> VmResult<BodyFragment> {
    if cond.result_ty.core != TermId::BOOL && cond.result_ty.core != TermId::ANY_TYPE {
        return Err(VmError::CmttError(
            "CMTT `compose_branch` condition fragment must have `bool` result type".into(),
        ));
    }
    let mut lift_then_some = false;
    let mut lift_else_some = false;
    let join_ty = if then_b.result_ty.core == else_b.result_ty.core {
        then_b.result_ty
    } else if then_b.result_ty.core == TermId::NEVER {
        else_b.result_ty
    } else if else_b.result_ty.core == TermId::NEVER {
        then_b.result_ty
    } else if let TermData::Optional(inner) = pool.view(then_b.result_ty.core)
        && inner == else_b.result_ty.core
    {
        lift_else_some = true;
        then_b.result_ty
    } else if let TermData::Optional(inner) = pool.view(else_b.result_ty.core)
        && inner == then_b.result_ty.core
    {
        lift_then_some = true;
        else_b.result_ty
    } else if let (TermData::Optional(ti), TermData::Optional(ei)) = (
        pool.view(then_b.result_ty.core),
        pool.view(else_b.result_ty.core),
    ) && (ti == TermId::ANY_TYPE || ei == TermId::ANY_TYPE)
    {
        if ti == TermId::ANY_TYPE {
            else_b.result_ty
        } else {
            then_b.result_ty
        }
    } else if then_b.result_ty.core == TermId::ANY_TYPE {
        else_b.result_ty
    } else if else_b.result_ty.core == TermId::ANY_TYPE {
        then_b.result_ty
    } else {
        return Err(VmError::CmttError(
            "CMTT `compose_branch` branches have incompatible result types".into(),
        ));
    };

    let mut env = unify_fragment_envs(&[cond, then_b, else_b])?;
    let c_e = env.builder.splice_fragment(cond, &env.port_args, env.span);
    let mut t_e = env
        .builder
        .splice_fragment(then_b, &env.port_args, env.span);
    let mut f_e = env
        .builder
        .splice_fragment(else_b, &env.port_args, env.span);
    if lift_then_some {
        t_e = env.builder.emit_optional_present(t_e, join_ty, env.span);
    }
    if lift_else_some {
        f_e = env.builder.emit_optional_present(f_e, join_ty, env.span);
    }
    let root = env.builder.emit_if(c_e, t_e, f_e, join_ty, env.span);
    Ok(BodyFragment {
        result_ty: join_ty,
        context: env.context.into_boxed_slice(),
        ports: env.ports.into_boxed_slice(),
        ir: env.builder.finish(root),
    })
}
