//! Post-verification `RuntimeId` monomorphization erasure.
//!
//! Dependent runtime identities (e.g. distinct local allocator values `a1`, `a2`
//! of the same allocator type `A`) must remain distinct throughout type checking
//! and `program_verification` so moves, memory, drop, and flow checks enforce
//! per-identity safety. Once verification and cleanup planning succeed, runtime
//! function instances that differ only by alpha-renaming non-global `RuntimeId`
//! parameters with identical domain types, aliasing structure, and `env_parameters`
//! ABI layout compile to identical machine code and can be deduplicated to a
//! single canonical instance before behavior certification and LLVM codegen.

use crate::cleanup::{ContextKey, Schedule, Step};
use crate::{InstanceKey, Package};
use nir::{
    DeclarationId, RuntimeId, Term,
    program::{Expr, ExprKind as K, FunctionPhase},
};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Summary of `RuntimeId` monomorphization erasure applied to an IIR package.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ErasureStats {
    pub functions_before: usize,
    pub functions_after: usize,
    pub erased_instances: usize,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CanonicalKey {
    declaration: DeclarationId,
    arguments: Vec<Term>,
    domains: Vec<Term>,
    env_params: Vec<(Option<RuntimeId>, Term)>,
    signature: Term,
    separated_params: Vec<(usize, usize)>,
    is_unsafe: bool,
    pure: bool,
    inline: bool,
}

fn collect_non_global_runtime_ids_in_order(
    term: &Term,
    globals: &BTreeMap<RuntimeId, Expr>,
    order: &mut Vec<RuntimeId>,
    seen: &mut HashSet<RuntimeId>,
) {
    for sub in term.structural_terms() {
        if let Term::Runtime(id) = sub
            && !globals.contains_key(id)
            && seen.insert(*id)
        {
            order.push(*id);
        }
    }
}

fn term_has_non_global_runtime_id(term: &Term, globals: &BTreeMap<RuntimeId, Expr>) -> bool {
    term.structural_terms()
        .any(|sub| matches!(sub, Term::Runtime(id) if !globals.contains_key(id)))
}

fn alpha_rename_term(term: &Term, map: &HashMap<RuntimeId, RuntimeId>) -> Term {
    if map.is_empty() {
        return term.clone();
    }
    let mut out = term.clone();
    let mut stack: Vec<&mut Term> = vec![&mut out];
    while let Some(node) = stack.pop() {
        match node {
            Term::Runtime(id) => {
                if let Some(&canonical) = map.get(id) {
                    *id = canonical;
                }
            }
            Term::Optional(inner)
            | Term::Pointer(inner)
            | Term::Lift(inner)
            | Term::ComptimeFunction(inner)
            | Term::UnsafeFunction(inner)
            | Term::PureFunction(inner)
            | Term::NormalFormFunction(inner, _)
            | Term::RuntimeField { base: inner, .. } => stack.push(inner),
            Term::ErrorResult { errors, result } => {
                stack.push(result);
                for err in errors {
                    stack.push(err);
                }
            }
            Term::DeferredErrorResult { errors, result } => {
                stack.push(errors);
                stack.push(result);
            }
            Term::FieldType { subject, field } => {
                stack.push(subject);
                stack.push(field);
            }
            Term::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                stack.push(subject);
                stack.push(variant);
                stack.push(field);
            }
            Term::TupleAppend { tuple, element } => {
                stack.push(tuple);
                stack.push(element);
            }
            Term::Tuple(items)
            | Term::TupleValue(items)
            | Term::ClosureContextValue(items) => {
                for item in items {
                    stack.push(item);
                }
            }
            Term::ListConcat { ty, parts } => {
                stack.push(ty);
                for part in parts {
                    stack.push(part);
                }
            }
            Term::Record(fields) | Term::RecordValue(fields) => {
                for (_, ty) in fields {
                    stack.push(ty);
                }
            }
            Term::NominalValue { ty, fields, .. } => {
                stack.push(ty);
                for field in fields {
                    stack.push(field);
                }
            }
            Term::OptionalValue { ty, value } => {
                stack.push(ty);
                if let Some(value) = value {
                    stack.push(value);
                }
            }
            Term::ErrorValue { ty, label, value } => {
                stack.push(ty);
                if let Some(label) = label {
                    stack.push(label);
                }
                stack.push(value);
            }
            Term::Nominal { arguments, .. }
            | Term::NormalForm { arguments, .. }
            | Term::FunctionValue { arguments, .. }
            | Term::TraitObject { arguments, .. }
            | Term::ClosureSnapshot { arguments, .. } => {
                for arg in arguments {
                    stack.push(arg);
                }
            }
            Term::Function { parameters, result } => {
                stack.push(result);
                for param in parameters {
                    stack.push(&mut param.ty);
                }
            }
            Term::Closure {
                environment,
                signature,
            } => {
                stack.push(signature);
                for env in environment {
                    stack.push(env);
                }
            }
            Term::ContextualClosure { context, signature } => {
                stack.push(context);
                stack.push(signature);
            }
            Term::ClosureValue { ty, captures, .. } => {
                stack.push(ty);
                for cap in captures {
                    stack.push(cap);
                }
            }
            Term::Computation { effects, result } => {
                stack.push(result);
                for op in effects {
                    for arg in &mut op.arguments {
                        stack.push(arg);
                    }
                }
            }
            Term::AssociatedType {
                subject, arguments, ..
            } => {
                stack.push(subject);
                for arg in arguments {
                    stack.push(arg);
                }
            }
            Term::AssociatedValue(proj) => {
                stack.push(&mut proj.subject);
                for arg in &mut proj.arguments {
                    stack.push(arg);
                }
            }
            Term::AssociatedTypeCall(call) => {
                stack.push(&mut call.subject);
                for arg in &mut call.arguments {
                    stack.push(arg);
                }
                for arg in &mut call.call_arguments {
                    stack.push(arg);
                }
            }
            Term::ComptimeCall(call) => {
                for arg in &mut call.type_arguments {
                    stack.push(arg);
                }
                for arg in &mut call.arguments {
                    stack.push(arg);
                }
                stack.push(&mut call.ty);
            }
            Term::MethodValue(method) => {
                stack.push(&mut method.subject);
                for arg in &mut method.interface.arguments {
                    stack.push(arg);
                }
                for arg in &mut method.method_arguments {
                    stack.push(arg);
                }
            }
            Term::CodeExpr(code) => {
                for (_, ty) in &mut code.context {
                    stack.push(ty);
                }
                stack.push(&mut code.result);
            }
            Term::CodePattern(code) => {
                stack.push(&mut code.subject);
                for (_, ty) in &mut code.context {
                    stack.push(ty);
                }
            }
            Term::Primitive(_)
            | Term::Rigid { .. }
            | Term::Hole { .. }
            | Term::Bound { .. }
            | Term::ClosureContextType
            | Term::EffectRowType
            | Term::ErrorRowType
            | Term::ReachabilityType
            | Term::AnyType
            | Term::Unit
            | Term::Bool(_)
            | Term::Char(_)
            | Term::BitVec(_)
            | Term::Float16(_)
            | Term::BFloat16(_)
            | Term::Float32(_)
            | Term::Float64(_)
            | Term::String(_)
            | Term::Symbol(_)
            | Term::Integer(_)
            | Term::Float(_)
            | Term::Value { .. } => {}
        }
    }
    out
}

fn collect_invoke_methods(steps: &[Step], pinned: &mut HashSet<InstanceKey>) {
    for step in steps {
        match step {
            Step::Invoke { method, .. } => {
                pinned.insert(method.clone());
            }
            Step::IfConstructed { steps, .. } => collect_invoke_methods(steps, pinned),
            Step::Switch { branches, .. } => {
                for branch in branches {
                    collect_invoke_methods(branch, pinned);
                }
            }
            Step::Select { cases } => {
                for case in cases {
                    collect_invoke_methods(&case.steps, pinned);
                }
            }
            Step::Release { .. } | Step::DropTraitObject { .. } => {}
        }
    }
}

fn rewrite_function_instance_refs(
    expr: &mut Expr,
    remap: &HashMap<InstanceKey, InstanceKey>,
    fuel: &mut usize,
) -> Result<(), String> {
    crate::visit::expression_mut(expr, fuel, |node, _| {
        if let K::FunctionInstance {
            declaration,
            arguments,
        } = &mut node.kind
        {
            let probe = InstanceKey {
                declaration: *declaration,
                arguments: arguments.clone().into(),
            };
            if let Some(canonical) = remap.get(&probe) {
                *declaration = canonical.declaration;
                *arguments = canonical.arguments.to_vec();
            }
        }
        Ok(())
    })
}

/// Deduplicate alpha-equivalent runtime function instances that differ only in
/// non-global `RuntimeId` identities while preserving exact ABI, aliasing,
/// global allocator specialization, Drop destructors, and dyn vtable targets.
pub fn erase_runtime_id_monomorphizations(
    graph: &mut Package,
    schedule: Option<&mut Schedule>,
    entry: Option<&InstanceKey>,
    extra_pinned: &[InstanceKey],
    fuel: &mut usize,
) -> Result<ErasureStats, String> {
    let functions_before = graph.functions.len();
    if functions_before <= 1 {
        return Ok(ErasureStats {
            functions_before,
            functions_after: functions_before,
            erased_instances: 0,
        });
    }

    // Collect every instance key that downstream LLVM lowering inspects by
    // exact logical type, runtime_id, or specialized context identity.
    let mut pinned: HashSet<InstanceKey> = HashSet::new();
    if let Some(entry_key) = entry {
        pinned.insert(entry_key.clone());
    }
    for key in extra_pinned {
        pinned.insert(key.clone());
    }
    for vtable in &graph.dyn_vtables {
        for method in &vtable.methods {
            pinned.insert(InstanceKey {
                declaration: method.body,
                arguments: method.arguments.clone().into(),
            });
        }
    }
    for table in &graph.templates {
        for target in table.targets() {
            pinned.insert(target.clone());
        }
    }
    for identity in &graph.callable_identities {
        pinned.insert(identity.key.clone());
    }
    if let Some(sched) = schedule.as_deref() {
        for key in &sched.borrowed_callable_functions {
            pinned.insert(key.clone());
        }
        for alias in &sched.aliases {
            pinned.insert(alias.instance.clone());
            for ctx in alias.context.iter().chain(&alias.target) {
                if let ContextKey::Function { callee, .. } = ctx {
                    pinned.insert(callee.clone());
                }
            }
        }
        for func in &sched.functions {
            for ctx in &func.context {
                if let ContextKey::Function { callee, .. } = ctx {
                    pinned.insert(callee.clone());
                }
            }
            for site in &func.sites {
                for action in &site.actions {
                    collect_invoke_methods(&action.program.steps, &mut pinned);
                }
            }
            for discard in &func.discards {
                collect_invoke_methods(&discard.program.steps, &mut pinned);
            }
        }
    }

    // Group eligible Runtime functions by their alpha-canonical signature.
    let mut canonical_owner: HashMap<CanonicalKey, InstanceKey> = HashMap::new();
    let mut remap: HashMap<InstanceKey, InstanceKey> = HashMap::new();

    // First pass: register pinned functions as canonical owners of their classes
    // so non-pinned duplicates can still fold into a pinned canonical copy (e.g.
    // if one copy is `entry` or a Drop destructor and another is called directly).
    let build_canonical = |instance: &crate::FunctionInstance| -> Option<CanonicalKey> {
        let f = &instance.function;
        if f.phase != FunctionPhase::Runtime
            || instance.key.arguments.is_empty()
            || !f.runtime_deliveries.is_empty()
        {
            return None;
        }
        // Env parameter types must not themselves carry non-global RuntimeIds,
        // because `iir::Package::validate` checks `env_arg.ty == env_param.ty`.
        if f.env_parameters
            .iter()
            .any(|env| term_has_non_global_runtime_id(&env.ty, &graph.global_runtime_deliveries))
        {
            return None;
        }
        let mut order: Vec<RuntimeId> = Vec::new();
        let mut seen: HashSet<RuntimeId> = HashSet::new();
        for arg in instance.key.arguments.iter() {
            collect_non_global_runtime_ids_in_order(
                arg,
                &graph.global_runtime_deliveries,
                &mut order,
                &mut seen,
            );
        }
        if order.is_empty() {
            return None;
        }
        // Every non-global RuntimeId appearing in `signature` must come from
        // `key.arguments` so the alpha-renaming is closed.
        for sub in f.signature.structural_terms() {
            if let Term::Runtime(id) = sub
                && !graph.global_runtime_deliveries.contains_key(id)
                && !seen.contains(id)
            {
                return None;
            }
        }
        let mut alpha_map: HashMap<RuntimeId, RuntimeId> = HashMap::with_capacity(order.len());
        for (slot, &id) in order.iter().enumerate() {
            alpha_map.insert(
                id,
                RuntimeId {
                    instance: u64::MAX,
                    local: slot as u32,
                },
            );
        }
        let mut domains = Vec::with_capacity(order.len());
        for &id in &order {
            let domain = graph.runtime_domains.get(&id)?;
            domains.push(alpha_rename_term(domain, &alpha_map));
        }
        let arguments = instance
            .key
            .arguments
            .iter()
            .map(|arg| alpha_rename_term(arg, &alpha_map))
            .collect();
        let env_params = f
            .env_parameters
            .iter()
            .map(|env| {
                let mapped_id = env
                    .runtime_id
                    .map(|rid| alpha_map.get(&rid).copied().unwrap_or(rid));
                (mapped_id, env.ty.clone())
            })
            .collect();
        let signature = alpha_rename_term(&f.signature, &alpha_map);
        Some(CanonicalKey {
            declaration: instance.key.declaration,
            arguments,
            domains,
            env_params,
            signature,
            separated_params: instance.separated_params.clone(),
            is_unsafe: f.is_unsafe,
            pure: f.pure,
            inline: f.inline,
        })
    };

    for instance in &graph.functions {
        if pinned.contains(&instance.key)
            && let Some(ckey) = build_canonical(instance)
        {
            canonical_owner
                .entry(ckey)
                .or_insert_with(|| instance.key.clone());
        }
    }

    for instance in &graph.functions {
        if pinned.contains(&instance.key) {
            continue;
        }
        let Some(ckey) = build_canonical(instance) else {
            continue;
        };
        if let Some(canonical) = canonical_owner.get(&ckey) {
            if canonical != &instance.key {
                remap.insert(instance.key.clone(), canonical.clone());
            }
        } else {
            canonical_owner.insert(ckey, instance.key.clone());
        }
    }

    if remap.is_empty() {
        return Ok(ErasureStats {
            functions_before,
            functions_after: functions_before,
            erased_instances: 0,
        });
    }

    let erased_instances = remap.len();

    // Retain only canonical function instances.
    graph.functions.retain(|inst| !remap.contains_key(&inst.key));

    // Rewrite all `K::FunctionInstance` references inside surviving functions,
    // statics, and global runtime deliveries.
    for instance in &mut graph.functions {
        rewrite_function_instance_refs(&mut instance.function.body, &remap, fuel)?;
        for pre in &mut instance.function.interface.preconditions {
            rewrite_function_instance_refs(pre, &remap, fuel)?;
        }
        for post in &mut instance.function.interface.postconditions {
            rewrite_function_instance_refs(post, &remap, fuel)?;
        }
        for (_, def) in &mut instance.function.interface.defaults {
            rewrite_function_instance_refs(def, &remap, fuel)?;
        }
        for expr in instance.function.runtime_deliveries.values_mut() {
            rewrite_function_instance_refs(expr, &remap, fuel)?;
        }
    }
    for static_def in &mut graph.statics {
        if let Some(init) = &mut static_def.initializer {
            rewrite_function_instance_refs(init, &remap, fuel)?;
        }
    }
    for expr in graph.global_runtime_deliveries.values_mut() {
        rewrite_function_instance_refs(expr, &remap, fuel)?;
    }

    // Rewrite `graph.dispatch` method targets.
    for dispatch in &mut graph.dispatch {
        for method in &mut dispatch.methods {
            let probe = InstanceKey {
                declaration: method.body,
                arguments: method.arguments.clone().into(),
            };
            if let Some(canonical) = remap.get(&probe) {
                method.body = canonical.declaration;
                method.arguments = canonical.arguments.to_vec();
            }
        }
    }

    // Rewrite and deduplicate `graph.roots`.
    let mut seen_roots: HashSet<InstanceKey> = HashSet::new();
    let mut new_roots = Vec::with_capacity(graph.roots.len());
    for root in std::mem::take(&mut graph.roots) {
        let mapped = remap.get(&root).cloned().unwrap_or(root);
        if seen_roots.insert(mapped.clone()) {
            new_roots.push(mapped);
        }
    }
    graph.roots = new_roots;

    // Remove schedules and closure definitions belonging to erased instances.
    if let Some(sched) = schedule {
        sched
            .functions
            .retain(|item| !remap.contains_key(&item.instance));
        sched
            .closure_definitions
            .retain(|item| !remap.contains_key(&item.instance));
    }

    Ok(ErasureStats {
        functions_before,
        functions_after: graph.functions.len(),
        erased_instances,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FunctionInstance;
    use nir::program::{
        Function, FunctionDeclaration, LocalId, RuntimeEnvParameter, SourceRange,
    };

    fn make_alloc_fn(
        decl: DeclarationId,
        rids: &[RuntimeId],
        env_rids: &[RuntimeId],
        allocator_ty: Term,
    ) -> FunctionInstance {
        let vec_decl = DeclarationId {
            package: 2,
            local: 1,
        };
        let args: Vec<Term> = rids.iter().map(|&rid| Term::Runtime(rid)).collect();
        let params: Vec<nir::Parameter> = rids
            .iter()
            .map(|&rid| nir::Parameter {
                sort: nir::Sort::Runtime,
                ty: Term::Pointer(Box::new(Term::Nominal {
                    declaration: vec_decl,
                    arguments: vec![allocator_ty.clone(), Term::Runtime(rid)],
                })),
            })
            .collect();
        let env_parameters: Vec<RuntimeEnvParameter> = env_rids
            .iter()
            .map(|&rid| RuntimeEnvParameter {
                declaration: DeclarationId {
                    package: nir::program::IMPLICIT_RUNTIME_ENV_PACKAGE,
                    local: rid.local,
                },
                runtime_id: Some(rid),
                binding: LocalId {
                    owner: nir::program::IMPLICIT_RUNTIME_ENV_OWNER,
                    index: rid.local,
                },
                ty: Term::Pointer(Box::new(allocator_ty.clone())),
            })
            .collect();
        let key = InstanceKey {
            declaration: decl,
            arguments: args.into(),
        };
        FunctionInstance::new(
            key,
            Function {
                interface: FunctionDeclaration {
                    source: SourceRange::generated(1),
                    phase: FunctionPhase::Runtime,
                    inline: false,
                    pure: false,
                    is_unsafe: false,
                    preconditions: vec![],
                    postconditions: vec![],
                    outcomes: None,
                    result_reachability: vec![],
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: vec![],
                    entry_snapshots: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    declaration: decl,
                    name: "push".into(),
                    signature: Term::Function {
                        parameters: params,
                        result: Box::new(Term::Primitive(nir::Primitive::Void)),
                    },
                    parameters: vec![],
                    env_parameters,
                    defaults: vec![],
                },
                body: Expr {
                    kind: K::Unit,
                    ty: Term::Primitive(nir::Primitive::Void),
                    source: SourceRange::generated(1),
                },
                runtime_deliveries: BTreeMap::new(),
            },
        )
    }

    #[test]
    fn erases_alpha_equivalent_local_allocators_while_preserving_global_and_aliasing() {
        let push_decl = DeclarationId {
            package: 1,
            local: 10,
        };
        let arena_ty = Term::Nominal {
            declaration: DeclarationId {
                package: 1,
                local: 1,
            },
            arguments: vec![],
        };
        let sys_ty = Term::Nominal {
            declaration: DeclarationId {
                package: 1,
                local: 2,
            },
            arguments: vec![],
        };
        let r_global = RuntimeId {
            instance: 0,
            local: 1,
        };
        let r1 = RuntimeId {
            instance: 0,
            local: 10,
        };
        let r2 = RuntimeId {
            instance: 0,
            local: 20,
        };
        let r3 = RuntimeId {
            instance: 0,
            local: 30,
        };

        let mut graph = Package::default();
        graph.runtime_domains.insert(
            r_global,
            Term::Lift(Box::new(Term::Pointer(Box::new(sys_ty.clone())))),
        );
        graph.global_runtime_deliveries.insert(
            r_global,
            Expr {
                kind: K::Unit,
                ty: Term::Pointer(Box::new(sys_ty.clone())),
                source: SourceRange::generated(0),
            },
        );
        for rid in [r1, r2, r3] {
            graph.runtime_domains.insert(
                rid,
                Term::Lift(Box::new(Term::Pointer(Box::new(arena_ty.clone())))),
            );
        }

        // 3 single-allocator local instances (r1, r2, r3) -> should collapse to 1 (r1)!
        graph
            .functions
            .push(make_alloc_fn(push_decl, &[r1], &[r1], arena_ty.clone()));
        graph
            .functions
            .push(make_alloc_fn(push_decl, &[r2], &[r2], arena_ty.clone()));
        graph
            .functions
            .push(make_alloc_fn(push_decl, &[r3], &[r3], arena_ty.clone()));
        // 1 global allocator instance -> MUST NOT merge with local instances!
        graph
            .functions
            .push(make_alloc_fn(push_decl, &[r_global], &[], sys_ty.clone()));

        // Aliasing vs distinctness: (r1, r1) vs (r1, r2) vs (r2, r3)
        let pair_decl = DeclarationId {
            package: 1,
            local: 11,
        };
        graph.functions.push(make_alloc_fn(
            pair_decl,
            &[r1, r1],
            &[r1],
            arena_ty.clone(),
        ));
        graph.functions.push(make_alloc_fn(
            pair_decl,
            &[r1, r2],
            &[r1, r2],
            arena_ty.clone(),
        ));
        graph.functions.push(make_alloc_fn(
            pair_decl,
            &[r2, r3],
            &[r2, r3],
            arena_ty.clone(),
        ));

        let stats = erase_runtime_id_monomorphizations(&mut graph, None, None, &[], &mut 100_000)
            .unwrap();
        assert_eq!(stats.functions_before, 7);
        // Expected survivors: push(r1), push(r_global), pair(r1,r1), pair(r1,r2) = 4!
        assert_eq!(stats.functions_after, 4);
        assert_eq!(stats.erased_instances, 3);
    }
}
