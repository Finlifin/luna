//! Checked comptime effects. Walk the executable edges of the elaborated
//! body, including call preparation. A closure body is latent until called.
//! A fixed helper is checked per receiver origin and substitution. A worklist
//! computes reachability of outward effects even in recursive call groups.

use crate::executor::FcuElabExecutor;
use crate::exprs::{BUILTIN_OP_FAMILY_ID, push_pattern_exprs_for_effects};
use crate::hir_repr::{OwnedFnSig, OwnedTyParamKind};
use body_ir::{
    ArgumentPassing, BodyFlags, BodyIr, ExprId, ExprView, FunctionPhase, LocalIdx, NfArgView,
    NfArgsSlice,
};
use fcu::{DeclFlags, DeclId, DeclKind, ElabResult, FileId, PerThread, SourceSpan, TermId};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{SemanticPool, SymId, TermData};
use smallvec::{SmallVec, smallvec};

type Stack = SmallVec<[ExprId; 32]>;

/// Only compiler operations reached through a resolved builtin binding
/// enter this classification. Source-level library names are immaterial.
fn outward_builtin(operation: &str) -> Option<&'static str> {
    match operation {
        "emit_diagnostic" => Some("publishes a diagnostic"),
        "meta_runtime_invoke_command"
        | "meta_runtime_invoke_fn"
        | "meta_runtime_invoke_pipeline"
        | "meta_runtime_invoke_pipeline_tool" => Some("invokes a host task"),
        "iir_emit_artifact" | "link_library" => Some("publishes an artifact or link requirement"),
        "build_function" | "build_impl" | "build_trait_impl" | "build_trait" | "build_module"
        | "build_type_alias" => Some("publishes a declaration"),
        _ => None,
    }
}

fn promised(pool: &SemanticPool, mut ty: TermId) -> bool {
    loop {
        match pool.view(ty) {
            TermData::PureFunction(_) => return true,
            TermData::Closure { signature, .. } | TermData::ContextualClosure { signature, .. } => {
                ty = signature
            }
            TermData::RefinedCallback { base, .. }
            | TermData::ComptimeFunction(base)
            | TermData::AbiFunction { inner: base, .. }
            | TermData::UnsafeFunction(base) => ty = base,
            _ => return false,
        }
    }
}

fn input_exprs(body: &BodyIr, inputs: NfArgsSlice<'_>, stack: &mut Stack) {
    let mut work: SmallVec<[_; 4]> = inputs.iter().collect();
    while let Some(arg) = work.pop() {
        match &arg {
            NfArgView::Value(e) | NfArgView::ListSpread(e) => stack.push(*e),
            NfArgView::Tuple { items, .. } | NfArgView::List { items, .. } => {
                work.extend(items.iter())
            }
            NfArgView::If { condition, .. } => {
                stack.push(*condition);
                if let Some((yes, no)) = arg.if_branches() {
                    work.extend([yes, no]);
                }
            }
            NfArgView::Block { statements, .. } => {
                stack.extend(statements.iter());
                work.extend(arg.block_result());
            }
            NfArgView::Match { value, .. } => {
                stack.push(*value);
                for arm in arg.match_arms().into_iter().flatten() {
                    push_pattern_exprs_for_effects(|p| body.pat_view(p), arm.pattern, stack);
                    stack.push(arm.guard);
                    work.push(arm.body);
                }
            }
            NfArgView::Literal { .. } | NfArgView::Invalid => {}
        }
    }
}

fn reaches_receiver(body: &BodyIr, mut e: ExprId, receiver: Option<LocalIdx>) -> bool {
    while e.is_some() {
        match body.expr_view(e) {
            ExprView::Local(local) => return Some(local) == receiver,
            ExprView::Field { value, .. }
            | ExprView::AnonField { value, .. }
            | ExprView::NamedField { value, .. }
            | ExprView::Block { result: value, .. }
            | ExprView::CallPrep { result: value, .. } => e = value,
            _ => break,
        }
    }
    false
}

type Terms = SmallVec<[TermId; 4]>;

/// A helper's clause rigids have definition-local identities. Never reuse
/// the result of checking one instance for a different witness.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct Substitution {
    clauses: Terms,
    positions: SmallVec<[(u32, TermId); 2]>,
    // Local indices bound to closure sites in this check, never VM handles.
    closures: SmallVec<[(u32, usize); 2]>,
    trait_self: Option<(DeclId, TermId)>,
}

impl Substitution {
    fn apply(&self, pt: &PerThread<'_>, owner: DeclId, term: TermId) -> TermId {
        if term.is_preinterned() {
            return term;
        }
        let pool = &pt.fcu.pool;
        let term = if self.clauses.is_empty() {
            term
        } else {
            semantic_pool::subst_term(pool, pt.tid, term, 0, &self.clauses)
        };
        semantic_pool::subst_rigids(pool, pt.tid, term, &mut |decl, _| {
            if let Some((interface, ty)) = self.trait_self
                && decl == interface
            {
                return Some(ty);
            }
            self.clauses
                .iter()
                .enumerate()
                .find_map(|(i, &t)| (decl == fcu::runtime_env::clause_rigid(owner, i)).then_some(t))
                .or_else(|| {
                    self.positions.iter().find_map(|&(i, t)| {
                        // Same positional rigid encoding as elaborate_fn_body.
                        (decl.0 == owner.0.wrapping_mul(1024).wrapping_add(512 + i)).then_some(t)
                    })
                })
        })
    }

    fn value(&self, pt: &PerThread<'_>, body: &BodyIr, arg: ExprId) -> Option<TermId> {
        match body.expr_view(arg) {
            ExprView::LitTerm(t) => Some(t),
            ExprView::Function(decl) => Some(pt.fcu.pool.intern_term(
                pt.tid,
                &semantic_pool::TermKey::ValFunction { decl, args: &[] },
            )),
            ExprView::FunctionInstance {
                declaration,
                arguments,
            } => {
                let args: Terms = pt
                    .fcu
                    .pool
                    .term_slice(arguments)
                    .into_iter()
                    .map(|t| self.apply(pt, body.header.decl, t))
                    .collect();
                Some(pt.fcu.pool.intern_term(
                    pt.tid,
                    &semantic_pool::TermKey::ValFunction {
                        decl: declaration,
                        args: &args,
                    },
                ))
            }
            ExprView::TypeValue(tr) | ExprView::ComptimeValue(tr) | ExprView::StagedValue(tr)
                if tr.is_closed() =>
            {
                Some(self.apply(pt, body.header.decl, tr.core))
            }
            ExprView::Local(local)
                if !body
                    .local_meta(local)
                    .flags
                    .contains(body_ir::LocalFlags::MUTABLE) =>
            {
                self.positions
                    .iter()
                    .find_map(|&(i, t)| (i == local.0).then_some(t))
            }
            _ => None,
        }
    }
}

/// A lexical closure is meaningful only in the BodyIr and substitution
/// that created it. Check its capture initializers immediately, but demand
/// this entry only when a call actually reaches the closure.
#[derive(Clone)]
struct ClosureSite {
    owner: DeclId,
    entry: ExprId,
    parameters: SmallVec<[LocalIdx; 4]>,
    subst: Substitution,
    caller_receiver: bool,
}

type Bindings = FxHashMap<LocalIdx, ExprId>;

fn collect_pattern_bindings(
    body: &BodyIr,
    pat: body_ir::PatId,
    value: ExprId,
    bindings: &mut Bindings,
) {
    if pat.is_none() || value.is_none() {
        return;
    }
    let unwrapped = source_expr(body, value, bindings);
    match body.pat_view(pat) {
        body_ir::PatView::Binding { local, inner } | body_ir::PatView::Observe { local, inner } => {
            if !body
                .local_meta(local)
                .flags
                .contains(body_ir::LocalFlags::MUTABLE)
            {
                bindings.insert(local, unwrapped);
            }
            if inner.is_some() {
                collect_pattern_bindings(body, inner, unwrapped, bindings);
            }
        }
        body_ir::PatView::Tuple(pats) => {
            if let ExprView::Tuple(vals) = body.expr_view(unwrapped) {
                for (p, v) in pats.iter().zip(vals.iter()) {
                    collect_pattern_bindings(body, p, v, bindings);
                }
            }
        }
        body_ir::PatView::Record { fields: pats, .. } => {
            if let ExprView::Record { fields: vals, .. } = body.expr_view(unwrapped) {
                for (p, v) in pats.iter().zip(vals.iter()) {
                    collect_pattern_bindings(body, p, v, bindings);
                }
            }
        }
        body_ir::PatView::Variant { fields: pats, .. } => {
            if let ExprView::Variant { fields: vals, .. } = body.expr_view(unwrapped) {
                for (p, v) in pats.iter().zip(vals.iter()) {
                    collect_pattern_bindings(body, p, v, bindings);
                }
            }
        }
        body_ir::PatView::OptionalPresent(inner) => {
            if let ExprView::OptionalPresent(v) = body.expr_view(unwrapped) {
                collect_pattern_bindings(body, inner, v, bindings);
            }
        }
        body_ir::PatView::ErrorResult { inner, .. } => {
            if let ExprView::ErrorConvert { value: v, .. } = body.expr_view(unwrapped) {
                collect_pattern_bindings(body, inner, v, bindings);
            }
        }
        _ => {}
    }
}

fn source_expr(body: &BodyIr, mut expr: ExprId, bindings: &Bindings) -> ExprId {
    // A capture initializer can follow its use in the arena. Bound the walk
    // by the number of nodes instead of assuming source-order expression ids.
    for _ in 0..body.node_count() {
        match body.expr_view(expr) {
            ExprView::Local(local) => match bindings.get(&local) {
                Some(&source) if source.is_some() && source != expr => expr = source,
                _ => break,
            },
            ExprView::Block { result, .. } | ExprView::CallPrep { result, .. }
                if result.is_some() =>
            {
                expr = result
            }
            _ => break,
        }
    }
    expr
}

struct Demand {
    entry: Option<ExprId>,
    depth: usize,
    subst: Substitution,
    callee: DeclId,
    caller_receiver: bool,
    origin: ExprId,
}

struct Check<'a, 'fcu> {
    exec: &'a FcuElabExecutor,
    pt: &'a mut PerThread<'fcu>,
    root: &'a BodyIr,
    file: FileId,
    demands: Vec<Demand>,
    closures: Vec<ClosureSite>,
    depth: usize,
}

impl Check<'_, '_> {
    fn reject(&self, origin: ExprId, reason: &str) -> fcu::ElabError {
        let fcu = self.pt.fcu;
        let span = self.root.span(origin);
        let name = fcu
            .decls
            .meta(self.root.header.decl)
            .map_or("<generated>", |m| fcu.pool.sym_str(m.name));
        crate::sigs::sig_error(
            fcu,
            self.pt.active_unit,
            self.file,
            SourceSpan::new(span.start, span.end),
            format!(
                "pure comptime function `{name}` {reason} (pure declaration at byte {})",
                self.root.header.body_span.start
            ),
        )
    }

    /// Resolve only a closed trait application, using the selected interface
    /// and full argument list. In particular a lexical assumption on an open
    /// type is not evidence about a particular implementation's effects.
    fn witness(
        &mut self,
        interface: DeclId,
        member: DeclId,
        subject: TermId,
        mut trait_args: Terms,
        subst: &mut Substitution,
        origin: ExprId,
    ) -> ElabResult<DeclId> {
        let fcu = self.pt.fcu;
        let pool = &fcu.pool;
        let closed = |t| crate::exprs::is_closed_concrete_term_rec(pool, t, 0, false);
        let open = "calls a trait member without a pure contract";
        if !closed(subject) {
            return Err(self.reject(origin, open));
        }
        let hdr = self.pt.ensure_trait_header(interface, self.exec)?;
        let params = fcu_tyres::decode_param_decls(pool, hdr.type_params);
        // A FunctionInstance stores enclosing clauses before method clauses.
        // Older BodyIR producers keep that prefix on TraitMethod as well.
        if trait_args.is_empty() && !params.is_empty() {
            let n = params.len().min(subst.clauses.len());
            trait_args.extend(subst.clauses.drain(..n));
        }
        if trait_args.len() != params.len() || !trait_args.iter().copied().all(closed) {
            return Err(self.reject(origin, open));
        }
        let bump = semantic_pool::BumpArena::new();
        let mut inf = semantic_pool::InferenceArena::new(&bump);
        let target = inf.frozen(fcu::TypeRef::from_closed(subject));
        let args: SmallVec<[_; 4]> = trait_args
            .iter()
            .map(|&arg| inf.frozen(fcu::TypeRef::from_closed(arg)))
            .collect();
        let local = fcu_tyres::LocalImplOverlay::new();
        let named = fcu_tyres::MountedNamedImpls::new();
        let qctx = fcu_tyres::ImplQueryContext::new(&local, &named);
        let stack = fcu_ptc::LocalPtcStack::new();
        let mut world = fcu_ptc::FcuPtcWorld::new(fcu);
        let mut oracle = fcu_tyres::FcuPtcAdapter::new(&stack, &mut world, self.pt.tid);
        let selected = fcu_tyres::select_impl_driving(
            self.pt,
            self.exec,
            &mut inf,
            &qctx,
            &fcu_tyres::CapabilityEnv::new(),
            interface,
            target,
            &args,
            fcu_tyres::QueryPhase::Comptime,
            &mut oracle,
            &mut fcu_tyres::Budget::default(),
        );
        let fcu_tyres::ImplSelection::Selected(selected) = selected else {
            return Err(self.reject(origin, open));
        };
        let imp = self.pt.ensure_impl_header(selected.impl_decl, self.exec)?;
        let name = fcu
            .decls
            .meta(member)
            .ok_or_else(|| self.reject(origin, open))?
            .name;
        let implementation = pool
            .extra_slice(imp.methods)
            .iter()
            .copied()
            .map(DeclId)
            .find(|&d| fcu.decls.meta(d).is_some_and(|m| m.name == name));
        if let Some(method) = implementation {
            let mut args: Terms = selected.subst_args.iter().map(|arg| arg.core).collect();
            args.extend(subst.clauses.drain(..));
            subst.clauses = args;
            Ok(method)
        } else {
            // The unique witness inherits this member's default.
            subst.trait_self = Some((interface, subject));
            trait_args.extend(subst.clauses.drain(..));
            subst.clauses = trait_args;
            Ok(member)
        }
    }

    fn closure_site(
        &mut self,
        body: &BodyIr,
        expr: ExprId,
        caller: &Substitution,
        receiver: Option<LocalIdx>,
    ) -> Option<usize> {
        match body.expr_view(expr) {
            ExprView::Closure {
                body: entry,
                parameters,
                ..
            } => {
                let id = self.closures.len();
                self.closures.push(ClosureSite {
                    owner: body.header.decl,
                    entry,
                    parameters: parameters.iter().collect(),
                    subst: caller.clone(),
                    caller_receiver: receiver.is_some(),
                });
                Some(id)
            }
            ExprView::Local(local)
                if !body
                    .local_meta(local)
                    .flags
                    .contains(body_ir::LocalFlags::MUTABLE) =>
            {
                caller
                    .closures
                    .iter()
                    .find_map(|&(i, id)| (i == local.0).then_some(id))
            }
            _ => None,
        }
    }

    fn bind_operand(
        &mut self,
        body: &BodyIr,
        caller: &Substitution,
        receiver: Option<LocalIdx>,
        target: &mut Substitution,
        index: u32,
        expr: ExprId,
    ) {
        if let Some(id) = self.closure_site(body, expr, caller, receiver) {
            target.closures.push((index, id));
        } else if let Some(t) = caller.value(self.pt, body, expr) {
            target.positions.push((index, t));
        }
    }

    fn call(
        &mut self,
        body: &BodyIr,
        callee: ExprId,
        caller: &Substitution,
        arguments: impl Iterator<Item = (u32, ExprId)>,
        caller_receiver: bool,
        origin: ExprId,
        bindings: &Bindings,
        receiver: Option<LocalIdx>,
    ) -> ElabResult<()> {
        let fcu = self.pt.fcu;
        let pool = &fcu.pool;
        let callee = source_expr(body, callee, bindings);
        if let Some(id) = self.closure_site(body, callee, caller, receiver) {
            let mut site = self.closures[id].clone();
            for (i, expr) in arguments {
                let Some(&local) = site.parameters.get(i as usize) else {
                    return Err(self.reject(origin, "has an unresolved closure argument"));
                };
                self.bind_operand(
                    body,
                    caller,
                    receiver,
                    &mut site.subst,
                    local.0,
                    source_expr(body, expr, bindings),
                );
            }
            self.demands.push(Demand {
                entry: Some(site.entry),
                depth: self.depth + 1,
                subst: site.subst,
                callee: site.owner,
                caller_receiver: site.caller_receiver,
                origin,
            });
            return Ok(());
        }
        let mut subst = Substitution::default();
        let terms = |slice| -> Terms {
            pool.term_slice(slice)
                .into_iter()
                .map(|t| caller.apply(self.pt, body.header.decl, t))
                .collect()
        };
        let decl = match body.expr_view(callee) {
            ExprView::Function(declaration) => declaration,
            ExprView::FunctionInstance {
                declaration,
                arguments,
            } => {
                subst.clauses = terms(arguments);
                declaration
            }
            ExprView::ComptimeFnInstance {
                declaration,
                inputs,
            } => {
                subst.clauses = inputs
                    .arguments
                    .iter()
                    .map(|e| caller.value(self.pt, body, e).unwrap_or(TermId::ANY_TYPE))
                    .collect();
                declaration
            }
            ExprView::PlannedFnInstance {
                declaration,
                arguments,
                ..
            } => {
                subst.clauses = arguments
                    .iter()
                    .map(|arg| match arg {
                        NfArgView::Value(e) => {
                            caller.value(self.pt, body, e).unwrap_or(TermId::ANY_TYPE)
                        }
                        _ => TermId::ANY_TYPE,
                    })
                    .collect();
                declaration
            }
            ExprView::TraitMethod {
                interface,
                member,
                interface_arguments,
                method_arguments,
                subject,
            } => {
                if fcu
                    .decls
                    .meta(member)
                    .is_some_and(|m| m.flags.contains(DeclFlags::IS_PURE))
                    || promised(pool, body.ty(callee).core)
                {
                    return Ok(());
                }
                if !subject.is_closed() {
                    return Err(self.reject(origin, "calls a trait member without a pure contract"));
                }
                let subject = caller.apply(self.pt, body.header.decl, subject.core);
                subst.clauses = terms(method_arguments);
                let trait_args = terms(interface_arguments);
                self.witness(interface, member, subject, trait_args, &mut subst, origin)?
            }
            _ if promised(pool, body.ty(callee).core) => return Ok(()),
            _ => {
                // A plain callback parameter may have a fixed target for this
                // invocation. Storing the parameter never executes that target.
                let Some(TermData::ValFunction { decl, args }) =
                    caller.value(self.pt, body, callee).map(|t| pool.view(t))
                else {
                    return Err(
                        self.reject(origin, "invokes a callback without a checked pure contract")
                    );
                };
                subst.clauses = args;
                decl
            }
        };
        let Some(meta) = fcu.decls.meta(decl).copied() else {
            return Err(self.reject(origin, "has an unresolved call"));
        };
        if meta.kind != DeclKind::Const && meta.flags.contains(DeclFlags::IS_PURE) {
            return Ok(());
        }
        for (index, e) in arguments {
            self.bind_operand(
                body,
                caller,
                receiver,
                &mut subst,
                index,
                source_expr(body, e, bindings),
            );
        }
        if meta.kind == DeclKind::Const {
            let cv = self.pt.ensure_const_val(decl, self.exec)?;
            if let TermData::ValFunction { decl: target, args } = pool.view(cv.val) {
                if let Some(&term) = args.first()
                    && let TermData::ValSymbol(sym) = pool.view(term)
                {
                    if let Some(reason) = outward_builtin(pool.sym_str(sym)) {
                        return Err(self.reject(origin, reason));
                    }
                    return Ok(());
                }
                subst.clauses = args;
                self.demands.push(Demand {
                    entry: None,
                    depth: self.depth + 1,
                    subst,
                    callee: target,
                    caller_receiver,
                    origin,
                });
                return Ok(());
            }
        }
        // A public promise is checked at its definition. Do not demand
        // recursive pure bodies while forming a mutually dependent group.
        if !meta.flags.contains(DeclFlags::IS_PURE) {
            self.demands.push(Demand {
                entry: None,
                depth: self.depth + 1,
                subst,
                callee: decl,
                caller_receiver,
                origin,
            });
        }
        Ok(())
    }

    fn scan(
        &mut self,
        body: &BodyIr,
        receiver: Option<LocalIdx>,
        via: Option<ExprId>,
        entry: Option<ExprId>,
        subst: &Substitution,
    ) -> ElabResult<()> {
        use ExprView::*;
        let mut visited = vec![false; body.node_count()];
        let mut stack: Stack = smallvec![entry.unwrap_or(body.root)];
        let mut bindings = FxHashMap::default();
        for i in 0..body.node_count() {
            let node = body.expr_view(ExprId(i as u32));
            if let Let { binding, value } = node
                && !body
                    .local_meta(binding)
                    .flags
                    .contains(body_ir::LocalFlags::MUTABLE)
            {
                bindings.insert(binding, value);
            }
            if let LetPattern { pattern, value, .. } = node {
                collect_pattern_bindings(body, pattern, value, &mut bindings);
            }
            if let Closure { captures, .. } = node {
                for capture in captures.iter() {
                    if capture.initializer.is_some()
                        && !body
                            .local_meta(capture.binding)
                            .flags
                            .contains(body_ir::LocalFlags::MUTABLE)
                        && !matches!(body.expr_view(capture.initializer), Local(l) if l == capture.binding)
                    {
                        bindings.insert(capture.binding, capture.initializer);
                    }
                }
            }
        }
        while let Some(e) = stack.pop() {
            if e.is_none() || std::mem::replace(&mut visited[e.index()], true) {
                continue;
            }
            let origin = via.unwrap_or(e);
            let node = body.expr_view(e);
            match node {
                AssignLocal { root, value }
                | AssignPlace {
                    place: body_ir::PlaceView { root, .. },
                    value,
                }
                | BitAssign {
                    place: body_ir::PlaceView { root, .. },
                    value,
                    ..
                }
                | BitUpdate {
                    place: body_ir::PlaceView { root, .. },
                    value,
                    ..
                } => {
                    if Some(root) == receiver {
                        return Err(
                            self.reject(origin, "writes through `self` into caller-owned storage")
                        );
                    }
                    stack.push(value);
                    if let BitUpdate { selections, .. } = node {
                        for sel in selections {
                            match sel {
                                body_ir::BitSelection::Static { .. } => {}
                                body_ir::BitSelection::Index(idx) => stack.push(idx),
                                body_ir::BitSelection::Window { start, end, .. } => {
                                    stack.extend([start, end])
                                }
                            }
                        }
                    }
                }
                EmitDiagnostic(_) => return Err(self.reject(origin, "publishes a diagnostic")),
                Intrinsic {
                    family,
                    variant,
                    inputs,
                    ..
                } => {
                    if family.0 == BUILTIN_OP_FAMILY_ID
                        && let Some(reason) = self
                            .pt
                            .fcu
                            .pool
                            .try_sym_str(SymId(variant))
                            .and_then(outward_builtin)
                    {
                        return Err(self.reject(origin, reason));
                    }
                    stack.extend(inputs.iter());
                }
                Call {
                    callee,
                    arguments,
                    env_arguments,
                    ..
                } => {
                    let external = arguments.iter().any(|a| {
                        a.passing != ArgumentPassing::Value
                            && reaches_receiver(body, a.value, receiver)
                    });
                    self.call(
                        body,
                        callee,
                        subst,
                        arguments.iter().map(|a| (a.parameter, a.value)),
                        external,
                        origin,
                        &bindings,
                        receiver,
                    )?;
                    stack.push(callee);
                    stack.extend(arguments.iter().map(|a| a.value));
                    stack.extend(env_arguments.iter());
                }
                CallSimple { callee, arguments } => {
                    if body.op(e) != body_ir::RawOp::PENDING_MEMBER_CALL {
                        self.call(
                            body,
                            callee,
                            subst,
                            arguments.iter().enumerate().map(|(i, e)| (i as u32, e)),
                            false,
                            origin,
                            &bindings,
                            receiver,
                        )?;
                    }
                    stack.push(callee);
                    stack.extend(arguments.iter());
                }
                Closure {
                    captures,
                    body: closure_body,
                    ..
                } => {
                    for capture in captures.iter() {
                        let source = if capture.initializer.is_none() {
                            Some(capture.binding)
                        } else if let Local(local) = body.expr_view(capture.initializer) {
                            Some(local)
                        } else {
                            None
                        };
                        if receiver.is_some() && source == receiver {
                            return Err(
                                self.reject(origin, "captures a caller-owned value reference")
                            );
                        }
                        stack.push(capture.initializer);
                    }
                    // A closure literal whose type promises purity (`PureFunction`) must have its
                    // own body checked rather than being trusted by `promised(pool, ty)` at call
                    // sites (even if stored in tuples/containers or returned without direct call).
                    if closure_body.is_some() && promised(&self.pt.fcu.pool, body.ty(e).core) {
                        self.demands.push(Demand {
                            entry: Some(closure_body),
                            depth: self.depth + 1,
                            subst: subst.clone(),
                            callee: body.header.decl,
                            caller_receiver: receiver.is_some(),
                            origin,
                        });
                    }
                }
                Block { statements, result } | CallPrep { statements, result } => {
                    stack.push(result);
                    stack.extend(statements.iter());
                }
                If {
                    condition,
                    then_branch,
                    else_branch,
                } => stack.extend([condition, then_branch, else_branch]),
                Match {
                    value, arms_raw, ..
                } => {
                    stack.push(value);
                    for arm in ExprView::match_arms(arms_raw) {
                        push_pattern_exprs_for_effects(
                            |p| body.pat_view(p),
                            arm.pattern,
                            &mut stack,
                        );
                        stack.extend([arm.guard, arm.body]);
                    }
                }
                LetPattern {
                    pattern,
                    value,
                    guard,
                    otherwise,
                } => {
                    push_pattern_exprs_for_effects(|p| body.pat_view(p), pattern, &mut stack);
                    stack.extend([value, guard, otherwise]);
                }
                Tuple(xs)
                | Array(xs)
                | TypeList(xs)
                | AnonRecord(xs)
                | Record { fields: xs, .. }
                | Variant { fields: xs, .. }
                | TraitObjectType { arguments: xs, .. }
                | FunctionType { parameters: xs, .. }
                | MemViewUnion(xs) => stack.extend(xs.iter()),
                Object(entries) => stack.extend(entries.iter().map(|entry| entry.value)),
                ClosureType {
                    environment,
                    signature,
                } => {
                    stack.extend(environment.iter());
                    stack.push(signature);
                }
                ComptimeFnInstance { inputs, .. } => {
                    stack.extend(inputs.statements.iter());
                    stack.extend(inputs.arguments.iter());
                }
                NominalType {
                    preparations,
                    arguments,
                    ..
                }
                | WithTypeInputs {
                    preparations,
                    arguments,
                    ..
                }
                | CheckTypeAlias {
                    preparations,
                    arguments,
                    ..
                } => {
                    if let WithTypeInputs { body, .. } | CheckTypeAlias { body, .. } = node {
                        stack.push(body);
                    }
                    stack.extend(preparations.iter().map(|p| p.expression));
                    input_exprs(body, arguments, &mut stack);
                }
                NormalFormType {
                    arguments, plan, ..
                }
                | ApplyNormalForm {
                    arguments, plan, ..
                }
                | PlannedFnInstance {
                    arguments, plan, ..
                } => {
                    if let ApplyNormalForm { callee, .. } = node {
                        stack.push(callee);
                    }
                    if let Some(plan) = plan {
                        stack.extend(plan.preparations.iter().map(|p| p.expression));
                    }
                    input_exprs(body, arguments, &mut stack);
                }
                Discard(v)
                | Return(v)
                | Let { value: v, .. }
                | UnsafeScope(v)
                | Loop { body: v, .. }
                | OptionalPresent(v)
                | ErrorConvert { value: v, .. }
                | Field { value: v, .. }
                | AnonField { value: v, .. }
                | NamedField { value: v, .. }
                | BuildMetadata { selector: v, .. }
                | IntNeg(v)
                | FloatNeg(v)
                | Not(v)
                | UnaryConv { operand: v, .. }
                | BitSlice { value: v, .. }
                | TypeUnary { operand: v, .. }
                | ReflectUnary { operand: v, .. }
                | ImplicitQuery { operand: v, .. }
                | EnumStructure { subject: v, .. }
                | TypeKind { operand: v, .. }
                | TypeQualified { operand: v, .. }
                | TypeLayout { operand: v, .. }
                | ObjectEdit { subject: v, .. }
                | ObjectQuery { subject: v, .. }
                | TextQuery { subject: v, .. }
                | ConstructStruct { fields: v }
                | CompileError(v)
                | BuildNominal { packet: v, .. }
                | Predicate { condition: v, .. }
                | SpliceExpr { code: v, .. }
                | AssertReachability { value: v, .. } => stack.push(v),
                IntBinary {
                    left: a, right: b, ..
                }
                | FloatBinary {
                    left: a, right: b, ..
                }
                | ScalarEq(a, b)
                | TemplateEq(a, b)
                | ScalarLe(a, b)
                | ScalarLt(a, b)
                | ScalarGt(a, b)
                | ScalarGe(a, b)
                | BitEq(a, b)
                | And(a, b)
                | Or(a, b)
                | BitIndex(a, b)
                | BitConcat(a, b)
                | TypeEqual(a, b)
                | TypeListIndex(a, b)
                | ListConcat(a, b)
                | FunctionResultType {
                    signature: a,
                    result: b,
                }
                | TypeHasField {
                    subject: a,
                    field: b,
                }
                | TypeFieldType {
                    subject: a,
                    field: b,
                }
                | StructFieldType {
                    subject: a,
                    field: b,
                }
                | FieldValue { value: a, field: b }
                | ConstructEnum {
                    variant: a,
                    fields: b,
                } => stack.extend([a, b]),
                VariantFieldType {
                    subject: a,
                    variant: b,
                    field: c,
                }
                | ComptimeFieldEntry {
                    value: a,
                    field: b,
                    ty: c,
                }
                | BitWindow {
                    value: a,
                    start: b,
                    end: c,
                } => stack.extend([a, b, c]),
                DynCall { .. } | EffectRequest { .. } | EffectRun { .. } | Unknown(..) => {
                    return Err(self.reject(origin, "has an unresolved outward effect"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

pub(crate) fn check(
    exec: &FcuElabExecutor,
    pt: &mut PerThread<'_>,
    file: FileId,
    root: &BodyIr,
    sig: &OwnedFnSig,
) -> ElabResult<()> {
    if !root.header.flags.contains(BodyFlags::PURE)
        || root.root.is_none()
        || !matches!(
            root.header.phase(),
            Some(FunctionPhase::Comptime | FunctionPhase::NormalForm)
        )
    {
        return Ok(());
    }
    let receiver = sig
        .params
        .first()
        .filter(|p| matches!(p.ty.kind, OwnedTyParamKind::Itself { .. }))
        .map(|_| LocalIdx(0));
    let mut check = Check {
        exec,
        pt,
        file,
        root,
        demands: Vec::new(),
        closures: Vec::new(),
        depth: 0,
    };
    check.scan(root, receiver, None, None, &Substitution::default())?;
    let mut seen = FxHashSet::default();
    let mut budget = fcu_tyres::Budget::default();
    while let Some(Demand {
        entry,
        depth,
        subst,
        callee,
        caller_receiver,
        origin,
    }) = check.demands.pop()
    {
        if !seen.insert((callee, entry, caller_receiver, subst.clone()))
            || (entry.is_none() && callee == root.header.decl)
        {
            continue;
        }
        if budget.tick(depth).is_err() {
            return Err(check.reject(
                origin,
                "exhausts the budget for checking helper specializations",
            ));
        }
        check.depth = depth;
        let receiver = caller_receiver.then_some(LocalIdx(0));
        // The root is still being elaborated and is not in the body store.
        if callee == root.header.decl {
            check.scan(root, receiver, Some(origin), entry, &subst)?;
            continue;
        }
        let handle = check.pt.ensure_comptime_body(callee, exec)?;
        let Some(callee_body) = check.pt.fcu.body_store.get(handle) else {
            return Err(check.reject(origin, "requires a checked summary for an opaque helper"));
        };
        check.scan(&callee_body, receiver, Some(origin), entry, &subst)?;
    }
    Ok(())
}
