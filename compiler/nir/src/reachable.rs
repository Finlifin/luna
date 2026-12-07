//! Reachable declaration closure and pruning for scoped retention and phase checking.
use crate::{
    DeclarationId, RuntimeId, Term,
    code_interfaces::{CodeInput, MethodSignature},
    normal_forms::Role,
    program::{
        Expr, ExprKind as K, FieldOwner, Function, LayoutAlignments, MemberAttributes,
        NormalFormPreparation, Package, Pattern as P, ReflectionSpans, SafetyContracts,
        TraitRequirement, TypePredicate, VolatileStorage,
    },
    visit,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Default)]
pub struct Seeds<'a> {
    pub declarations: &'a [DeclarationId],
    pub runtime_ids: &'a [RuntimeId],
    pub terms: &'a [&'a Term],
    pub expressions: &'a [&'a Expr],
    pub include_package_zero: bool,
    pub programs: Option<&'a crate::associated_initializers::MemberPrograms>,
}

#[derive(Default)]
pub struct Closure {
    pub declarations: BTreeSet<DeclarationId>,
    pub runtime_ids: BTreeSet<RuntimeId>,
    pub implementations: BTreeSet<DeclarationId>,
}

impl Closure {
    pub fn collect(package: &Package, seeds: &Seeds<'_>) -> Self {
        let mut collector = Collector::new(package, seeds.programs);
        for &id in seeds.declarations {
            collector.push_declaration(id);
        }
        for &rt in seeds.runtime_ids {
            collector.push_runtime(rt);
        }
        for &term in seeds.terms {
            collector.scan_term(term);
        }
        for &expr in seeds.expressions {
            collector.scan_expr(expr);
        }
        for head in &package.normal_forms {
            if head.role != Role::Opaque {
                collector.push_declaration(head.declaration);
            }
        }
        if seeds.include_package_zero {
            for f in package.functions.iter().chain(&package.quote_templates) {
                if f.declaration.package == 0 {
                    collector.push_declaration(f.declaration);
                }
            }
            for t in &package.traits {
                if t.declaration.package == 0 {
                    collector.push_declaration(t.declaration);
                }
            }
            for imp in &package.implementations {
                if imp.declaration.package == 0 {
                    collector.push_impl(imp.declaration);
                }
            }
            for s in &package.structs {
                if s.declaration.package == 0 {
                    collector.push_declaration(s.declaration);
                }
            }
            for e in &package.enums {
                if e.declaration.package == 0 {
                    collector.push_declaration(e.declaration);
                }
            }
            for n in &package.newtypes {
                if n.declaration.package == 0 {
                    collector.push_declaration(n.declaration);
                }
            }
            for n in &package.normal_forms {
                if n.declaration.package == 0 {
                    collector.push_declaration(n.declaration);
                }
            }
            for s in &package.statics {
                if s.declaration.package == 0 {
                    collector.push_declaration(s.declaration);
                }
            }
        }
        collector.run();
        Closure {
            declarations: collector.declarations,
            runtime_ids: collector.runtime_ids,
            implementations: collector.implementations,
        }
    }
}

pub fn seed_ids_from_expr(
    expr: &Expr,
    declarations: &mut BTreeSet<DeclarationId>,
    runtime_ids: &mut BTreeSet<RuntimeId>,
) {
    let mut collected = Collected::default();
    collect_expr_ids(expr, &mut collected);
    declarations.extend(collected.decls);
    runtime_ids.extend(collected.rt);
}

pub fn seed_shapes_from_expr(
    expr: &Expr,
    declarations: &mut BTreeSet<DeclarationId>,
    runtime_ids: &mut BTreeSet<RuntimeId>,
    primitives: &mut BTreeSet<crate::Primitive>,
    structural: &mut StructuralKinds,
) {
    let mut collected = Collected::default();
    collect_expr_ids(expr, &mut collected);
    declarations.extend(collected.decls);
    runtime_ids.extend(collected.rt);
    primitives.extend(collected.prims);
    structural.merge(collected.structural);
}

pub fn prune_package(package: &Package, closure: &Closure) -> Package {
    let keep = &closure.declarations;
    let keep_rt = &closure.runtime_ids;
    let keep_impls = &closure.implementations;
    Package {
        refinements: package.refinements.clone(),
        builtin_implementation_packages: package.builtin_implementation_packages.clone(),
        package_metadata: package.package_metadata.clone(),
        declaration_paths: std::sync::Arc::new(
            package
                .declaration_paths
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, path)| (*id, path.clone()))
                .collect(),
        ),
        target: package.target,
        tests: package
            .tests
            .iter()
            .copied()
            .filter(|id| keep.contains(id))
            .collect(),
        function_parameters: package
            .function_parameters
            .iter()
            .filter(|decl| keep.contains(&decl.declaration))
            .cloned()
            .collect(),
        runtime_instances: package
            .runtime_instances
            .iter()
            .filter(|inst| keep.contains(&inst.declaration))
            .cloned()
            .collect(),
        quote_templates: package
            .quote_templates
            .iter()
            .filter(|f| keep.contains(&f.declaration))
            .cloned()
            .collect(),
        quote_identity_cursor: package.quote_identity_cursor,
        definition_identity_cursor: package.definition_identity_cursor,
        internal_return_packets: package
            .internal_return_packets
            .iter()
            .copied()
            .filter(|id| keep.contains(id))
            .collect(),
        internal_return_empty_replacements: package.internal_return_empty_replacements.clone(),
        expansion_sources: package.expansion_sources.clone(),
        effects: package
            .effects
            .iter()
            .filter(|e| keep.contains(&e.declaration))
            .cloned()
            .collect(),
        method_links: package
            .method_links
            .iter()
            .filter(|m| keep.contains(&m.declaration))
            .cloned()
            .collect(),
        runtime_function_identities: package
            .runtime_function_identities
            .iter()
            .filter(|f| keep.contains(&f.declaration))
            .cloned()
            .collect(),
        open_function_identities: package
            .open_function_identities
            .iter()
            .filter(|f| keep.contains(&f.declaration))
            .cloned()
            .collect(),
        normal_forms: package
            .normal_forms
            .iter()
            .filter(|n| keep.contains(&n.declaration))
            .cloned()
            .collect(),
        normal_form_results: package
            .normal_form_results
            .iter()
            .filter(|(id, _)| keep.contains(id))
            .map(|(id, term)| (*id, term.clone()))
            .collect(),
        dispatch_instances: Default::default(),
        observed_associated_types: package.observed_associated_types.clone(),
        traits: package
            .traits
            .iter()
            .filter(|t| keep.contains(&t.declaration))
            .cloned()
            .collect(),
        implementations: package
            .implementations
            .iter()
            .filter(|i| keep_impls.contains(&i.declaration))
            .cloned()
            .collect(),
        functions: package
            .functions
            .iter()
            .filter(|f| keep.contains(&f.declaration))
            .cloned()
            .collect(),
        formed_nullary_nominals: package.formed_nullary_nominals.retain_declarations(keep),
        structs: package
            .structs
            .iter()
            .filter(|s| keep.contains(&s.declaration))
            .cloned()
            .collect(),
        newtypes: package
            .newtypes
            .iter()
            .filter(|n| keep.contains(&n.declaration))
            .cloned()
            .collect(),
        alias_contracts: package
            .alias_contracts
            .iter()
            .filter(|a| keep.contains(&a.declaration))
            .cloned()
            .collect(),
        enums: package
            .enums
            .iter()
            .filter(|e| keep.contains(&e.declaration))
            .cloned()
            .collect(),
        statics: package
            .statics
            .iter()
            .filter(|s| keep.contains(&s.declaration))
            .cloned()
            .collect(),
        definition_attributes: package.definition_attributes.clone(),
        member_attributes: MemberAttributes {
            struct_fields: package
                .member_attributes
                .struct_fields
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, v)| (*id, v.clone()))
                .collect(),
            enum_variants: package
                .member_attributes
                .enum_variants
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, v)| (*id, v.clone()))
                .collect(),
        },
        volatile_storage: VolatileStorage {
            declarations: package
                .volatile_storage
                .declarations
                .iter()
                .copied()
                .filter(|id| keep.contains(id))
                .collect(),
            fields: package
                .volatile_storage
                .fields
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, fields)| (*id, fields.clone()))
                .collect(),
        },
        layout_alignments: LayoutAlignments {
            declarations: package
                .layout_alignments
                .declarations
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, align)| (*id, *align))
                .collect(),
            fields: package
                .layout_alignments
                .fields
                .iter()
                .filter(|((id, _), _)| keep.contains(id))
                .map(|(key, align)| (*key, *align))
                .collect(),
        },
        match_plans: package.match_plans.clone(),
        safety_contracts: SafetyContracts {
            levels: package
                .safety_contracts
                .levels
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, level)| (*id, *level))
                .collect(),
            decreases: package
                .safety_contracts
                .decreases
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, exprs)| (*id, exprs.clone()))
                .collect(),
            predicate_roles: package.safety_contracts.predicate_roles.clone(),
            predicate_labels: package.safety_contracts.predicate_labels.clone(),
        },
        runtime_domains: package
            .runtime_domains
            .iter()
            .filter(|(id, _)| keep_rt.contains(id))
            .map(|(id, term)| (*id, term.clone()))
            .collect(),
        global_runtime_deliveries: package
            .global_runtime_deliveries
            .iter()
            .filter(|(id, _)| keep_rt.contains(id))
            .map(|(id, expr)| (*id, expr.clone()))
            .collect(),
        reflection_spans: ReflectionSpans {
            structs: package
                .reflection_spans
                .structs
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, r)| (*id, *r))
                .collect(),
            struct_fields: package
                .reflection_spans
                .struct_fields
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, v)| (*id, v.clone()))
                .collect(),
            record_fields: package.reflection_spans.record_fields.clone(),
            enums: package
                .reflection_spans
                .enums
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, r)| (*id, *r))
                .collect(),
            enum_variants: package
                .reflection_spans
                .enum_variants
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, v)| (*id, v.clone()))
                .collect(),
            enum_variant_fields: package
                .reflection_spans
                .enum_variant_fields
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, v)| (*id, v.clone()))
                .collect(),
        },
        named_implementations: package
            .named_implementations
            .iter()
            .filter(|(id, _)| keep_impls.contains(id))
            .map(|(id, name)| (*id, name.clone()))
            .collect(),
        impl_slot_keys: package
            .impl_slot_keys
            .iter()
            .filter(|(id, _)| keep_impls.contains(id))
            .map(|(id, key)| (*id, *key))
            .collect(),
        contract_boundaries: package
            .contract_boundaries
            .iter()
            .filter(|(id, _)| keep.contains(id))
            .map(|(id, b)| (*id, *b))
            .collect(),
    }
}

struct Collector<'a> {
    package: &'a Package,
    programs: Option<&'a crate::associated_initializers::MemberPrograms>,
    declarations: BTreeSet<DeclarationId>,
    runtime_ids: BTreeSet<RuntimeId>,
    implementations: BTreeSet<DeclarationId>,
    primitives: BTreeSet<crate::Primitive>,
    structural: StructuralKinds,
    pending_decls: VecDeque<DeclarationId>,
    pending_rt: VecDeque<RuntimeId>,
    functions_by_id: BTreeMap<DeclarationId, Vec<&'a Function>>,
    traits_by_id: BTreeMap<DeclarationId, usize>,
    trait_by_member: BTreeMap<DeclarationId, DeclarationId>,
    impls_by_id: BTreeMap<DeclarationId, usize>,
    impls_by_interface: BTreeMap<DeclarationId, Vec<usize>>,
    impls_by_member: BTreeMap<DeclarationId, Vec<usize>>,
    inherent_impls: Vec<usize>,
    structs_by_id: BTreeMap<DeclarationId, usize>,
    enums_by_id: BTreeMap<DeclarationId, usize>,
    newtypes_by_id: BTreeMap<DeclarationId, usize>,
    normal_forms_by_id: BTreeMap<DeclarationId, usize>,
    aliases_by_id: BTreeMap<DeclarationId, usize>,
    effects_by_id: BTreeMap<DeclarationId, usize>,
    statics_by_id: BTreeMap<DeclarationId, usize>,
    fn_params_by_id: BTreeMap<DeclarationId, Vec<usize>>,
    rt_fn_ids_by_id: BTreeMap<DeclarationId, usize>,
    rt_instances_by_id: BTreeMap<DeclarationId, Vec<usize>>,
    opaque_heads: BTreeSet<DeclarationId>,
    pending_impl_indices: Vec<usize>,
}

impl<'a> Collector<'a> {
    fn new(
        package: &'a Package,
        programs: Option<&'a crate::associated_initializers::MemberPrograms>,
    ) -> Self {
        let mut functions_by_id: BTreeMap<DeclarationId, Vec<&'a Function>> = BTreeMap::new();
        for f in package.functions.iter().chain(&package.quote_templates) {
            functions_by_id.entry(f.declaration).or_default().push(f);
        }
        let mut traits_by_id = BTreeMap::new();
        let mut trait_by_member = BTreeMap::new();
        for (idx, t) in package.traits.iter().enumerate() {
            traits_by_id.insert(t.declaration, idx);
            for m in &t.methods {
                trait_by_member.insert(m.declaration, t.declaration);
            }
            for a in &t.associated {
                trait_by_member.insert(a.declaration, t.declaration);
            }
        }
        let mut impls_by_id = BTreeMap::new();
        let mut impls_by_interface: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        let mut impls_by_member: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        let mut inherent_impls = Vec::new();
        for (idx, imp) in package.implementations.iter().enumerate() {
            impls_by_id.insert(imp.declaration, idx);
            if let Some(iface) = imp.interface {
                impls_by_interface.entry(iface).or_default().push(idx);
            } else {
                inherent_impls.push(idx);
            }
            for (_, m_id) in &imp.methods {
                impls_by_member.entry(*m_id).or_default().push(idx);
            }
            for (a_id, _) in &imp.associated {
                impls_by_member.entry(*a_id).or_default().push(idx);
            }
            for (a_id, _) in &imp.associated_initializers {
                impls_by_member.entry(*a_id).or_default().push(idx);
            }
        }
        let structs_by_id = package
            .structs
            .iter()
            .enumerate()
            .map(|(i, s)| (s.declaration, i))
            .collect();
        let enums_by_id = package
            .enums
            .iter()
            .enumerate()
            .map(|(i, e)| (e.declaration, i))
            .collect();
        let newtypes_by_id = package
            .newtypes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.declaration, i))
            .collect();
        let mut normal_forms_by_id = BTreeMap::new();
        let mut opaque_heads = BTreeSet::new();
        for (i, n) in package.normal_forms.iter().enumerate() {
            normal_forms_by_id.insert(n.declaration, i);
            if n.role == Role::Opaque {
                opaque_heads.insert(n.declaration);
            }
        }
        let aliases_by_id = package
            .alias_contracts
            .iter()
            .enumerate()
            .map(|(i, a)| (a.declaration, i))
            .collect();
        let effects_by_id = package
            .effects
            .iter()
            .enumerate()
            .map(|(i, e)| (e.declaration, i))
            .collect();
        let statics_by_id = package
            .statics
            .iter()
            .enumerate()
            .map(|(i, s)| (s.declaration, i))
            .collect();
        let mut fn_params_by_id: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        for (i, p) in package.function_parameters.iter().enumerate() {
            fn_params_by_id.entry(p.declaration).or_default().push(i);
        }
        let rt_fn_ids_by_id = package
            .runtime_function_identities
            .iter()
            .enumerate()
            .map(|(i, f)| (f.declaration, i))
            .collect();
        let mut rt_instances_by_id: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        for (i, inst) in package.runtime_instances.iter().enumerate() {
            rt_instances_by_id
                .entry(inst.declaration)
                .or_default()
                .push(i);
        }
        Self {
            package,
            programs,
            declarations: BTreeSet::new(),
            runtime_ids: BTreeSet::new(),
            implementations: BTreeSet::new(),
            primitives: BTreeSet::new(),
            structural: StructuralKinds::default(),
            pending_decls: VecDeque::new(),
            pending_rt: VecDeque::new(),
            functions_by_id,
            traits_by_id,
            trait_by_member,
            impls_by_id,
            impls_by_interface,
            impls_by_member,
            inherent_impls,
            structs_by_id,
            enums_by_id,
            newtypes_by_id,
            normal_forms_by_id,
            aliases_by_id,
            effects_by_id,
            statics_by_id,
            fn_params_by_id,
            rt_fn_ids_by_id,
            rt_instances_by_id,
            opaque_heads,
            pending_impl_indices: Vec::new(),
        }
    }

    fn push_declaration(&mut self, id: DeclarationId) {
        if self.declarations.insert(id) {
            self.pending_decls.push_back(id);
        }
        if let Some(&trait_id) = self.trait_by_member.get(&id)
            && self.declarations.insert(trait_id)
        {
            self.pending_decls.push_back(trait_id);
        }
    }

    fn push_runtime(&mut self, id: RuntimeId) {
        if self.runtime_ids.insert(id) {
            self.pending_rt.push_back(id);
        }
    }

    fn push_impl(&mut self, id: DeclarationId) {
        if let Some(&idx) = self.impls_by_id.get(&id) {
            self.visit_impl(idx);
        }
    }

    fn scan_term(&mut self, term: &Term) {
        let mut collected = Collected::default();
        collect_term_ids(term, &mut collected);
        for id in collected.decls {
            self.push_declaration(id);
        }
        for id in collected.rt {
            self.push_runtime(id);
        }
        self.primitives.extend(collected.prims);
        self.structural.merge(collected.structural);
    }

    fn scan_expr(&mut self, expr: &Expr) {
        let mut collected = Collected::default();
        collect_expr_ids(expr, &mut collected);
        for id in collected.decls {
            self.push_declaration(id);
        }
        for id in collected.rt {
            self.push_runtime(id);
        }
        self.primitives.extend(collected.prims);
        self.structural.merge(collected.structural);
    }

    fn scan_contracts(&mut self, predicates: &[TypePredicate], requirements: &[TraitRequirement]) {
        for p in predicates {
            self.scan_predicate(p);
        }
        for r in requirements {
            self.push_declaration(r.interface);
            self.scan_term(&r.subject);
            for a in &r.interface_arguments {
                self.scan_term(a);
            }
        }
    }

    fn scan_predicate(&mut self, predicate: &TypePredicate) {
        let mut stack = vec![predicate];
        while let Some(p) = stack.pop() {
            match p {
                TypePredicate::Bool(_) => {}
                TypePredicate::Trait(req) => {
                    self.push_declaration(req.interface);
                    self.scan_term(&req.subject);
                    for a in &req.interface_arguments {
                        self.scan_term(a);
                    }
                }
                TypePredicate::Equal(a, b) => {
                    self.scan_term(a);
                    self.scan_term(b);
                }
                TypePredicate::IntLe(a, b) => {
                    let _ = (a, b);
                }
                TypePredicate::Kind(t, _)
                | TypePredicate::NotSized(t)
                | TypePredicate::InUniverse(t, _)
                | TypePredicate::Qualified(t, _)
                | TypePredicate::HasSlot { subject: t, .. } => {
                    self.scan_term(t);
                }
                TypePredicate::HasField { subject, field } => {
                    self.scan_term(subject);
                    self.scan_term(field);
                }
                TypePredicate::Matches {
                    subject, pattern, ..
                } => {
                    self.scan_term(subject);
                    let mut patterns = vec![pattern];
                    while let Some(pat) = patterns.pop() {
                        match pat {
                            crate::MatchPattern::Wild => {}
                            crate::MatchPattern::Exact(term) => self.scan_term(term),
                            crate::MatchPattern::Head(decl) => self.push_declaration(*decl),
                            crate::MatchPattern::Tuple(items) | crate::MatchPattern::Or(items) => {
                                patterns.extend(items.iter());
                            }
                        }
                    }
                }
                TypePredicate::Compatible { left, right, .. }
                | TypePredicate::Subtype {
                    sub: left,
                    sup: right,
                }
                | TypePredicate::BvUnsignedLe { left, right, .. }
                | TypePredicate::BvSignedLe { left, right, .. }
                | TypePredicate::RowSubset { left, right, .. }
                | TypePredicate::RowDisjoint { left, right, .. } => {
                    self.scan_term(left);
                    self.scan_term(right);
                }
                TypePredicate::HasHeadShape { subject, head } => {
                    self.scan_term(subject);
                    self.push_declaration(*head);
                }
                TypePredicate::IntCongruent { term, .. } => {
                    if let Some(id) = term.variable {
                        self.push_declaration(id);
                    }
                }
                TypePredicate::RowContains { row, label, .. } => {
                    self.scan_term(row);
                    match label {
                        crate::RowLabel::Error(ty) => self.scan_term(ty),
                        crate::RowLabel::Effect(op) => {
                            self.push_declaration(op.declaration);
                            for arg in &op.arguments {
                                self.scan_term(arg);
                            }
                        }
                    }
                }
                TypePredicate::PredicateCall {
                    definition,
                    arguments,
                } => {
                    self.push_declaration(*definition);
                    for a in arguments {
                        self.scan_term(a);
                    }
                }
                TypePredicate::Not(inner) => stack.push(inner),
                TypePredicate::And(items) | TypePredicate::Or(items) => {
                    stack.extend(items.iter());
                }
            }
        }
    }

    fn scan_function(&mut self, f: &'a Function) {
        self.scan_term(&f.signature);
        for d in &f.type_parameters {
            self.push_declaration(*d);
        }
        self.scan_contracts(&f.requirements, &f.capabilities);
        for env in &f.env_parameters {
            self.push_declaration(env.declaration);
            self.scan_term(&env.ty);
            if let Some(rt) = env.runtime_id {
                self.push_runtime(rt);
            }
        }
        self.scan_expr(&f.body);
        for (_, d) in &f.defaults {
            self.scan_expr(d);
        }
        for pre in &f.preconditions {
            self.scan_expr(pre);
        }
        for post in &f.postconditions {
            self.scan_expr(post);
        }
        if let Some(outcomes) = &f.outcomes {
            for expr in outcomes.expressions() {
                self.scan_expr(expr);
            }
        }
        for target in &f.result_reachability {
            self.scan_expr(&target.view);
        }
        for g in &f.result_guarantees {
            self.scan_predicate(g);
        }
        for (&rt, expr) in &f.runtime_deliveries {
            self.push_runtime(rt);
            self.scan_expr(expr);
        }
        if let Some(decreases) = self.package.safety_contracts.decreases.get(&f.declaration) {
            for expr in decreases {
                self.scan_expr(expr);
            }
        }
    }

    fn visit_impl(&mut self, idx: usize) {
        let imp = &self.package.implementations[idx];
        if !self.implementations.insert(imp.declaration) {
            return;
        }
        self.push_declaration(imp.declaration);
        if let Some(iface) = imp.interface {
            self.push_declaration(iface);
        }
        self.scan_term(&imp.subject);
        for a in &imp.interface_arguments {
            self.scan_term(a);
        }
        for d in &imp.type_parameters {
            self.push_declaration(*d);
        }
        for t in &imp.parameter_types {
            self.scan_term(t);
        }
        self.scan_contracts(&imp.requirements, &imp.capabilities);
        for (a_id, expr) in &imp.associated {
            self.push_declaration(*a_id);
            self.scan_expr(expr);
        }
        for (a_id, init) in crate::associated_initializers::programs_for(imp, self.programs) {
            self.push_declaration(*a_id);
            self.scan_expr(init.expression());
        }
        for (_, m_id) in &imp.methods {
            self.push_declaration(*m_id);
        }
    }

    fn subject_nominals_reachable(&self, subject: &Term) -> bool {
        subject.structural_terms().all(|t| match t {
            Term::Nominal { declaration, .. }
            | Term::TraitObject {
                interface: declaration,
                ..
            } => self.declarations.contains(declaration),
            Term::NormalForm { head, .. } => {
                !self.opaque_heads.contains(head) || self.declarations.contains(head)
            }
            Term::Primitive(primitive) => self.primitives.contains(primitive),
            Term::Optional(_) => self.structural.optional,
            Term::ErrorResult { .. } | Term::DeferredErrorResult { .. } => {
                self.structural.error_result
            }
            Term::Pointer(_) => self.structural.pointer,
            Term::Tuple(_) => self.structural.tuple,
            Term::Record(_) => self.structural.record,
            Term::Function { .. }
            | Term::ComptimeFunction(_)
            | Term::NormalFormFunction(_, _)
            | Term::UnsafeFunction(_)
            | Term::PureFunction(_)
            | Term::Closure { .. }
            | Term::ContextualClosure { .. } => self.structural.function,
            Term::Lift(_) => self.structural.lift,
            Term::Computation { .. } => self.structural.computation,
            _ => true,
        })
    }

    fn run(&mut self) {
        loop {
            let mut progressed = false;
            while let Some(id) = self.pending_decls.pop_front() {
                progressed = true;
                if let Some(funcs) = self.functions_by_id.get(&id).cloned() {
                    for f in funcs {
                        self.scan_function(f);
                    }
                }
                if let Some(&idx) = self.traits_by_id.get(&id) {
                    let t = &self.package.traits[idx];
                    self.push_declaration(t.self_parameter);
                    for p in &t.type_parameters {
                        self.push_declaration(*p);
                    }
                    for ty in &t.parameter_types {
                        self.scan_term(ty);
                    }
                    self.scan_contracts(&t.requirements, &t.capabilities);
                    for parent in &t.parents {
                        self.push_declaration(parent.declaration);
                        for arg in &parent.arguments {
                            self.scan_term(arg);
                        }
                    }
                    for assoc in &t.associated {
                        self.push_declaration(assoc.declaration);
                        self.scan_term(&assoc.ty);
                        if let Some(def) = &assoc.default {
                            self.scan_expr(def);
                        }
                    }
                    for m in &t.methods {
                        self.push_declaration(m.declaration);
                        for tp in &m.type_parameters {
                            self.push_declaration(*tp);
                        }
                        for arg in &m.type_arguments {
                            self.scan_term(arg);
                        }
                        self.scan_contracts(&m.requirements, &m.capabilities);
                        for pre in &m.program.preconditions {
                            self.scan_expr(pre);
                        }
                        for post in &m.program.postconditions {
                            self.scan_expr(post);
                        }
                        if let Some(outcomes) = &m.program.outcomes {
                            for expr in outcomes.expressions() {
                                self.scan_expr(expr);
                            }
                        }
                        for target in &m.program.result_reachability {
                            self.scan_expr(&target.view);
                        }
                        if let Some(def) = m.default {
                            self.push_declaration(def);
                        }
                        scan_method_signature(self, &m.signature);
                    }
                    if let Some(impls) = self.impls_by_interface.get(&id).cloned() {
                        self.pending_impl_indices.extend(impls);
                    }
                }
                if let Some(&idx) = self.impls_by_id.get(&id) {
                    self.visit_impl(idx);
                }
                if let Some(impls) = self.impls_by_member.get(&id).cloned() {
                    for idx in impls {
                        self.visit_impl(idx);
                    }
                }
                if let Some(&idx) = self.structs_by_id.get(&id) {
                    let s = &self.package.structs[idx];
                    for tp in &s.type_parameters {
                        self.push_declaration(*tp);
                    }
                    for pt in &s.parameter_types {
                        self.scan_term(pt);
                    }
                    self.scan_contracts(&s.requirements, &s.capabilities);
                    for (_, ty) in &s.fields {
                        self.scan_term(ty);
                    }
                }
                if let Some(&idx) = self.enums_by_id.get(&id) {
                    let e = &self.package.enums[idx];
                    for tp in &e.type_parameters {
                        self.push_declaration(*tp);
                    }
                    for pt in &e.parameter_types {
                        self.scan_term(pt);
                    }
                    self.scan_contracts(&e.requirements, &e.capabilities);
                    for v in &e.variants {
                        for ty in &v.fields {
                            self.scan_term(ty);
                        }
                    }
                }
                if let Some(&idx) = self.newtypes_by_id.get(&id) {
                    let n = &self.package.newtypes[idx];
                    for tp in &n.type_parameters {
                        self.push_declaration(*tp);
                    }
                    for pt in &n.parameter_types {
                        self.scan_term(pt);
                    }
                    self.scan_contracts(&n.requirements, &n.capabilities);
                    self.scan_term(&n.representation);
                }
                if let Some(&idx) = self.normal_forms_by_id.get(&id) {
                    let n = &self.package.normal_forms[idx];
                    for p in &n.parameters {
                        self.push_declaration(p.declaration);
                        self.scan_term(&p.ty);
                    }
                    self.scan_contracts(&n.requirements, &[]);
                    if let Some(res) = self.package.normal_form_results.get(&id) {
                        self.scan_term(res);
                    }
                }
                if let Some(&idx) = self.aliases_by_id.get(&id) {
                    let a = &self.package.alias_contracts[idx];
                    for p in &a.parameters {
                        self.push_declaration(*p);
                    }
                    for pt in &a.parameter_types {
                        self.scan_term(pt);
                    }
                    self.scan_contracts(&a.requirements, &a.capabilities);
                }
                if let Some(&idx) = self.effects_by_id.get(&id) {
                    let e = &self.package.effects[idx];
                    for tp in &e.type_parameters {
                        self.push_declaration(*tp);
                    }
                    for pt in &e.parameter_types {
                        self.scan_term(pt);
                    }
                    self.scan_term(&e.signature);
                    self.scan_contracts(&e.requirements, &e.capabilities);
                }
                if let Some(&idx) = self.statics_by_id.get(&id) {
                    let s = &self.package.statics[idx];
                    self.scan_term(&s.ty);
                    if let Some(init) = &s.initializer {
                        self.scan_expr(init);
                    }
                }
                if let Some(indices) = self.fn_params_by_id.get(&id).cloned() {
                    for idx in indices {
                        let decl = &self.package.function_parameters[idx];
                        for p in &decl.parameters {
                            self.push_declaration(*p);
                        }
                        for d in &decl.domains {
                            self.scan_term(d);
                        }
                    }
                }
                if let Some(&idx) = self.rt_fn_ids_by_id.get(&id) {
                    let r = &self.package.runtime_function_identities[idx];
                    for tp in &r.type_parameters {
                        self.push_declaration(*tp);
                    }
                    self.scan_term(&r.signature);
                    self.scan_contracts(&r.requirements, &r.capabilities);
                }
                if let Some(indices) = self.rt_instances_by_id.get(&id).cloned() {
                    for idx in indices {
                        let inst = &self.package.runtime_instances[idx];
                        for a in &inst.arguments {
                            self.scan_term(a);
                        }
                        self.scan_function(&inst.function);
                    }
                }
            }
            while let Some(rt) = self.pending_rt.pop_front() {
                progressed = true;
                if let Some(domain) = self.package.runtime_domains.get(&rt) {
                    self.scan_term(domain);
                }
                if let Some(expr) = self.package.global_runtime_deliveries.get(&rt) {
                    self.scan_expr(expr);
                }
            }
            if !self.pending_impl_indices.is_empty() {
                let mut remaining = Vec::new();
                for idx in std::mem::take(&mut self.pending_impl_indices) {
                    let imp = &self.package.implementations[idx];
                    if self.implementations.contains(&imp.declaration) {
                        continue;
                    }
                    if self.subject_nominals_reachable(&imp.subject) {
                        self.visit_impl(idx);
                        progressed = true;
                    } else {
                        remaining.push(idx);
                    }
                }
                self.pending_impl_indices = remaining;
            }
            let inherent_matches: Vec<usize> = self
                .inherent_impls
                .iter()
                .copied()
                .filter(|&idx| {
                    let imp = &self.package.implementations[idx];
                    !self.implementations.contains(&imp.declaration)
                        && matches!(&imp.subject, Term::Nominal { declaration, .. } if self.declarations.contains(declaration))
                })
                .collect();
            let inherent_added = !inherent_matches.is_empty();
            for idx in inherent_matches {
                self.visit_impl(idx);
            }
            if inherent_added {
                progressed = true;
            }
            if !progressed {
                break;
            }
        }
    }
}

fn scan_method_signature(collector: &mut Collector<'_>, sig: &MethodSignature) {
    match sig {
        MethodSignature::Callable(ty) => collector.scan_term(ty),
        MethodSignature::Generator(s) => scan_code_signature(collector, s, |c, o| {
            for ty in o.context.values() {
                c.scan_term(ty);
            }
            c.scan_term(&o.result);
        }),
        MethodSignature::PatternGenerator(s) => scan_code_signature(collector, s, |c, o| {
            c.scan_term(&o.subject);
            for ty in o.outputs.values() {
                c.scan_term(ty);
            }
        }),
        MethodSignature::DataConsumer(s) => {
            scan_code_signature(collector, s, |c, o| c.scan_term(o));
        }
    }
}

fn scan_code_signature<O>(
    collector: &mut Collector<'_>,
    sig: &crate::code_interfaces::CodeFunctionSignature<O>,
    scan_output: impl FnOnce(&mut Collector<'_>, &O),
) {
    for ty in &sig.clause_domains {
        collector.scan_term(ty);
    }
    for param in sig.input_binders.values() {
        collector.push_declaration(param.declaration);
    }
    for (_, input) in &sig.inputs {
        match input {
            CodeInput::Data(ty) => collector.scan_term(ty),
            CodeInput::Code(o) => {
                for ty in o.context.values() {
                    collector.scan_term(ty);
                }
                collector.scan_term(&o.result);
            }
            CodeInput::Pattern(o) => {
                collector.scan_term(&o.subject);
                for ty in o.outputs.values() {
                    collector.scan_term(ty);
                }
            }
        }
    }
    scan_output(collector, &sig.output);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StructuralKinds {
    optional: bool,
    error_result: bool,
    pointer: bool,
    tuple: bool,
    record: bool,
    function: bool,
    lift: bool,
    computation: bool,
}

impl StructuralKinds {
    pub fn merge(&mut self, other: Self) {
        self.optional |= other.optional;
        self.error_result |= other.error_result;
        self.pointer |= other.pointer;
        self.tuple |= other.tuple;
        self.record |= other.record;
        self.function |= other.function;
        self.lift |= other.lift;
        self.computation |= other.computation;
    }

    pub fn is_subset(&self, other: &Self) -> bool {
        (!self.optional || other.optional)
            && (!self.error_result || other.error_result)
            && (!self.pointer || other.pointer)
            && (!self.tuple || other.tuple)
            && (!self.record || other.record)
            && (!self.function || other.function)
            && (!self.lift || other.lift)
            && (!self.computation || other.computation)
    }

    pub fn representative_terms(&self) -> Vec<Term> {
        let void = || Term::Primitive(crate::Primitive::Void);
        let mut terms = Vec::new();
        if self.optional {
            terms.push(Term::Optional(Box::new(void())));
        }
        if self.error_result {
            terms.push(Term::ErrorResult {
                errors: Vec::new(),
                result: Box::new(void()),
            });
        }
        if self.pointer {
            terms.push(Term::Pointer(Box::new(void())));
        }
        if self.tuple {
            terms.push(Term::Tuple(Vec::new()));
        }
        if self.record {
            terms.push(Term::Record(Vec::new()));
        }
        if self.function {
            terms.push(Term::Function {
                parameters: Vec::new(),
                result: Box::new(void()),
            });
        }
        if self.lift {
            terms.push(Term::Lift(Box::new(void())));
        }
        if self.computation {
            terms.push(Term::Computation {
                effects: Vec::new(),
                result: Box::new(void()),
            });
        }
        terms
    }
}

#[derive(Default)]
struct Collected {
    decls: Vec<DeclarationId>,
    rt: Vec<RuntimeId>,
    prims: Vec<crate::Primitive>,
    structural: StructuralKinds,
}

fn collect_term_ids(term: &Term, out: &mut Collected) {
    for t in term.structural_terms() {
        match t {
            Term::Primitive(primitive) => out.prims.push(*primitive),
            Term::Optional(_) => out.structural.optional = true,
            Term::ErrorResult { .. } | Term::DeferredErrorResult { .. } => {
                out.structural.error_result = true;
            }
            Term::Pointer(_) => out.structural.pointer = true,
            Term::Tuple(_) => out.structural.tuple = true,
            Term::Record(_) => out.structural.record = true,
            Term::Function { .. }
            | Term::ComptimeFunction(_)
            | Term::NormalFormFunction(_, _)
            | Term::UnsafeFunction(_)
            | Term::PureFunction(_)
            | Term::Closure { .. }
            | Term::ContextualClosure { .. } => out.structural.function = true,
            Term::Lift(_) => out.structural.lift = true,
            Term::Nominal { declaration, .. }
            | Term::TraitObject {
                interface: declaration,
                ..
            }
            | Term::Rigid { declaration, .. }
            | Term::NormalForm {
                head: declaration, ..
            }
            | Term::FunctionValue { declaration, .. }
            | Term::ClosureSnapshot {
                factory: declaration,
                ..
            } => out.decls.push(*declaration),
            Term::AssociatedType { origin, .. } => {
                out.decls.push(origin.interface);
                out.decls.push(origin.member);
            }
            Term::AssociatedValue(proj) => {
                out.decls.push(proj.origin.interface);
                out.decls.push(proj.origin.member);
            }
            Term::AssociatedTypeCall(call) => {
                out.decls.push(call.origin.interface);
                out.decls.push(call.origin.member);
            }
            Term::ComptimeCall(call) => out.decls.push(call.declaration),
            Term::MethodValue(method) => {
                out.decls.push(method.interface.declaration);
                out.decls.push(method.member);
            }
            Term::Computation { effects, .. } => {
                out.structural.computation = true;
                for op in effects {
                    out.decls.push(op.declaration);
                }
            }
            Term::Runtime(id) => out.rt.push(*id),
            _ => {}
        }
    }
}

fn collect_pattern_ids(pattern: &P, out: &mut Collected) {
    let mut stack = vec![pattern];
    while let Some(pat) = stack.pop() {
        match pat {
            P::NominalType {
                declaration,
                fields,
            }
            | P::Record {
                declaration,
                fields,
            }
            | P::Variant {
                declaration,
                fields,
                ..
            } => {
                out.decls.push(*declaration);
                stack.extend(fields.iter());
            }
            P::NormalForm { head, arguments } => {
                out.decls.push(*head);
                stack.extend(arguments.iter());
            }
            P::ErrorResult { label, inner } => {
                if let Some(label) = label {
                    collect_term_ids(label, out);
                }
                stack.push(inner);
            }
            P::CodeEvidence { outputs } => {
                for (_, ty) in outputs {
                    collect_term_ids(ty, out);
                }
            }
            P::OptionalPresent(inner) | P::Observe { inner, .. } | P::Binding { inner, .. } => {
                stack.push(inner);
            }
            P::Then { first, next, .. } => {
                stack.push(first);
                stack.push(next);
            }
            P::Guard { pattern, .. } | P::Remap { pattern, .. } => stack.push(pattern),
            P::AnonymousRecord { fields, .. }
            | P::Tuple(fields)
            | P::TypeTuple(fields)
            | P::Or(fields) => stack.extend(fields.iter()),
            P::OptionalAbsent | P::Wild | P::Unit | P::Literal(_) => {}
        }
    }
}

fn collect_preparations_ids(_preps: &[NormalFormPreparation], _out: &mut Collected) {}

fn collect_expr_ids(expr: &Expr, out: &mut Collected) {
    let mut unlimited = usize::MAX;
    let _ = visit::retained_expressions_checked(
        std::iter::once(expr),
        &mut unlimited,
        |node, _| -> Result<(), visit::Error> {
            collect_term_ids(&node.ty, out);
            match &node.kind {
                K::Intrinsic { tag, binding, .. } => {
                    out.decls.push(tag.family);
                    if let Some(checked) = binding
                        && let Some(ty) = checked.payload_term()
                    {
                        collect_term_ids(ty, out);
                    }
                }
                K::TraitObjectType { interface, .. } => out.decls.push(*interface),
                K::DynCast(cast) => {
                    out.decls.push(cast.interface.declaration);
                    for arg in &cast.interface.arguments {
                        collect_term_ids(arg, out);
                    }
                    collect_term_ids(&cast.subject, out);
                    for id in &cast.env_identities {
                        collect_term_ids(id, out);
                    }
                }
                K::DynCall(call) => {
                    out.decls.push(call.interface.declaration);
                    for arg in &call.interface.arguments {
                        collect_term_ids(arg, out);
                    }
                    out.decls.push(call.member);
                }
                K::EffectHandle {
                    handlers, outer, ..
                } => {
                    for op in outer {
                        out.decls.push(op.declaration);
                        for arg in &op.arguments {
                            collect_term_ids(arg, out);
                        }
                    }
                    for h in handlers {
                        out.decls.push(h.operation.declaration);
                        for arg in &h.operation.arguments {
                            collect_term_ids(arg, out);
                        }
                        collect_term_ids(&h.signature, out);
                        for arm in &h.arms {
                            collect_pattern_ids(&arm.pattern, out);
                        }
                    }
                }
                K::EffectComputation { effects, .. } => {
                    for op in effects {
                        out.decls.push(op.declaration);
                        for arg in &op.arguments {
                            collect_term_ids(arg, out);
                        }
                    }
                }
                K::EffectRequest {
                    operation,
                    signature,
                    ..
                } => {
                    out.decls.push(operation.declaration);
                    for arg in &operation.arguments {
                        collect_term_ids(arg, out);
                    }
                    collect_term_ids(signature, out);
                }
                K::TypeValue(term) | K::ComptimeValue(term) | K::StagedValue(term) => {
                    collect_term_ids(term, out);
                }
                K::BuildMetadata { entries, .. } => {
                    for (_, _, ty) in entries {
                        if let Some(ty) = ty {
                            collect_term_ids(ty, out);
                        }
                    }
                }
                K::ComptimeFunctionInstance {
                    declaration,
                    inputs,
                } => {
                    out.decls.push(*declaration);
                    for term in inputs.observations.values() {
                        collect_term_ids(term, out);
                    }
                }
                K::PlannedFunctionInstance { declaration, .. } => {
                    out.decls.push(*declaration);
                }
                K::AssociatedValue {
                    interface,
                    member,
                    subject,
                } => {
                    out.decls.push(interface.declaration);
                    for arg in &interface.arguments {
                        collect_term_ids(arg, out);
                    }
                    out.decls.push(*member);
                    collect_term_ids(subject, out);
                }
                K::NominalType {
                    declaration,
                    preparations,
                    ..
                }
                | K::CheckTypeAlias {
                    declaration,
                    preparations,
                    ..
                } => {
                    out.decls.push(*declaration);
                    collect_preparations_ids(preparations, out);
                }
                K::WithTypeInputs { parameters, .. } => {
                    out.decls.extend(parameters.iter().copied());
                }
                K::ConstAddress { declaration, .. }
                | K::StaticAddress(declaration)
                | K::Function(declaration)
                | K::PointerField { declaration, .. }
                | K::Field { declaration, .. }
                | K::Record { declaration, .. }
                | K::Variant { declaration, .. }
                | K::PublishLocalDef {
                    template: declaration,
                    ..
                } => out.decls.push(*declaration),
                K::NormalFormType { head, .. } => out.decls.push(*head),
                K::ApplyNormalForm { input_ids, .. } => out.decls.extend(input_ids.iter().copied()),
                K::TraitMethod {
                    method_arguments,
                    interface_arguments,
                    interface,
                    member,
                    subject,
                } => {
                    out.decls.push(*interface);
                    out.decls.push(*member);
                    collect_term_ids(subject, out);
                    for t in interface_arguments.iter().chain(method_arguments) {
                        collect_term_ids(t, out);
                    }
                }
                K::FunctionInstance {
                    declaration,
                    arguments,
                } => {
                    out.decls.push(*declaration);
                    for a in arguments {
                        collect_term_ids(a, out);
                    }
                }
                K::Closure { captures, .. } => {
                    for c in captures {
                        collect_term_ids(&c.ty, out);
                    }
                }
                K::Match { arms, .. } => {
                    for arm in arms {
                        collect_pattern_ids(&arm.pattern, out);
                    }
                }
                K::LetPattern { pattern, .. } => collect_pattern_ids(pattern, out),
                K::BitUpdate {
                    place,
                    storage_type,
                    ..
                }
                | K::BitAssign {
                    place,
                    storage_type,
                    ..
                } => {
                    collect_term_ids(storage_type, out);
                    for (owner, _) in &place.fields {
                        if let FieldOwner::Nominal(id) = owner {
                            out.decls.push(*id);
                        }
                    }
                }
                K::Assign { place, .. } => {
                    for (owner, _) in &place.fields {
                        if let FieldOwner::Nominal(id) = owner {
                            out.decls.push(*id);
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        },
    );
}
