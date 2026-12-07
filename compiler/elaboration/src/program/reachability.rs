//! Exhaustive reachability closure for on-demand hydration of deferred upstream
//! NIR function bodies in `check_only_reachable_upstream` mode.
//!
//! All `nir::program::ExprKind`, `nir::Term`, `nir::program::Pattern`, and
//! `nir::program::TypePredicate` matches are intentionally exhaustive (no catch-all
//! wildcards) so any future declaration-bearing NIR node causes a compile error
//! here instead of silently missing a reachable callee.
use super::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum TypeHead {
    Primitive(P),
    Nominal(DeclarationId),
    NormalForm(DeclarationId),
    TraitObject(DeclarationId),
    Tuple,
    Record,
    Optional,
    ErrorResult,
    Pointer,
    Function,
    Closure,
    Computation,
    Lift,
    /// Blanket/abstract subject (matches any concrete type head on an impl).
    Blanket,
}

fn term_head(term: &Term) -> TypeHead {
    match term {
        Term::Primitive(prim) => TypeHead::Primitive(*prim),
        Term::Nominal { declaration, .. } => TypeHead::Nominal(*declaration),
        Term::NormalForm { head, .. } => TypeHead::NormalForm(*head),
        Term::TraitObject { interface, .. } => TypeHead::TraitObject(*interface),
        Term::Tuple(_) | Term::TupleAppend { .. } => TypeHead::Tuple,
        Term::Record(_) => TypeHead::Record,
        Term::Optional(_) => TypeHead::Optional,
        Term::ErrorResult { .. } | Term::DeferredErrorResult { .. } => TypeHead::ErrorResult,
        Term::Pointer(_) => TypeHead::Pointer,
        Term::Function { .. }
        | Term::ComptimeFunction(_)
        | Term::NormalFormFunction(..)
        | Term::UnsafeFunction(_)
        | Term::PureFunction(_) => TypeHead::Function,
        Term::Closure { .. } | Term::ContextualClosure { .. } => TypeHead::Closure,
        Term::Computation { .. } => TypeHead::Computation,
        Term::Lift(_) => TypeHead::Lift,
        Term::FieldType { .. }
        | Term::VariantFieldType { .. }
        | Term::AssociatedType { .. }
        | Term::AssociatedTypeCall(_)
        | Term::AssociatedValue(_)
        | Term::CodeExpr(_)
        | Term::CodePattern(_)
        | Term::ComptimeCall(_)
        | Term::ClosureContextType
        | Term::EffectRowType
        | Term::ErrorRowType
        | Term::ReachabilityType
        | Term::AnyType
        | Term::ClosureContextValue(_)
        | Term::TupleValue(_)
        | Term::ListConcat { .. }
        | Term::RecordValue(_)
        | Term::NominalValue { .. }
        | Term::OptionalValue { .. }
        | Term::ErrorValue { .. }
        | Term::Hole { .. }
        | Term::Bound { .. }
        | Term::Rigid { .. }
        | Term::Runtime(_)
        | Term::RuntimeField { .. }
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
        | Term::MethodValue(_)
        | Term::FunctionValue { .. }
        | Term::ClosureSnapshot { .. }
        | Term::ClosureValue { .. }
        | Term::Integer(_)
        | Term::Float(_)
        | Term::Value { .. } => TypeHead::Blanket,
    }
}

pub(super) struct ReachabilityState {
    /// Function declarations already scanned for outgoing references.
    scanned_functions: BTreeSet<DeclarationId>,
    /// Quote template indices already scanned for outgoing references.
    scanned_quote_templates: BTreeSet<usize>,
    /// Non-function declarations (structs/enums/newtypes/statics/etc.) already scanned.
    scanned_decls: BTreeSet<DeclarationId>,
    /// Runtime delivery/domain IDs already scanned.
    scanned_runtime_ids: BTreeSet<nir::RuntimeId>,
    /// Traits already marked reachable (defaults + matching impls activated).
    reachable_traits: BTreeSet<DeclarationId>,
    /// Concrete type heads observed in reachable code/types.
    reachable_heads: BTreeSet<TypeHead>,
    /// Implementation indices already scanned.
    scanned_impls: BTreeSet<usize>,
    /// Pre-indexed lookup tables built once from `output` (and incrementally synced).
    fn_indices: BTreeMap<DeclarationId, usize>,
    quote_template_indices: BTreeMap<DeclarationId, usize>,
    trait_indices: BTreeMap<DeclarationId, usize>,
    member_to_trait: BTreeMap<DeclarationId, DeclarationId>,
    impl_indices: BTreeMap<DeclarationId, usize>,
    impls_by_trait_head: BTreeMap<(DeclarationId, TypeHead), Vec<usize>>,
    impls_by_member: BTreeMap<DeclarationId, Vec<usize>>,
    inherent_impls_by_nominal: BTreeMap<DeclarationId, Vec<usize>>,
    struct_indices: BTreeMap<DeclarationId, usize>,
    enum_indices: BTreeMap<DeclarationId, usize>,
    newtype_indices: BTreeMap<DeclarationId, usize>,
    normal_form_indices: BTreeMap<DeclarationId, usize>,
    alias_indices: BTreeMap<DeclarationId, usize>,
    effect_indices: BTreeMap<DeclarationId, usize>,
    static_indices: BTreeMap<DeclarationId, usize>,
    fn_param_indices: BTreeMap<DeclarationId, Vec<usize>>,
    rt_fn_id_indices: BTreeMap<DeclarationId, usize>,
    rt_instance_indices: BTreeMap<DeclarationId, Vec<usize>>,
    /// High-water marks for incremental index synchronization across passes.
    indexed_quote_templates: usize,
    indexed_implementations: usize,
    indexed_fn_params: usize,
    indexed_rt_instances: usize,
    /// Queue of `DeclarationId`s discovered as reachable.
    decl_queue: VecDeque<DeclarationId>,
    /// Queue of `nir::RuntimeId`s discovered as reachable.
    runtime_id_queue: VecDeque<nir::RuntimeId>,
    /// Queue of `output.functions` indices pending full body/interface scan.
    fn_index_queue: VecDeque<usize>,
    /// Queue of `output.quote_templates` indices pending full body/interface scan.
    quote_template_index_queue: VecDeque<usize>,
    /// Queue of `output.implementations` indices pending scan.
    impl_index_queue: VecDeque<usize>,
}

impl ReachabilityState {
    pub(super) fn new(output: &n::Package, protocols: &Protocols) -> Self {
        let fn_indices = output
            .functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.declaration, i))
            .collect();
        let quote_template_indices = output
            .quote_templates
            .iter()
            .enumerate()
            .map(|(i, f)| (f.declaration, i))
            .collect();
        let mut trait_indices = BTreeMap::new();
        let mut member_to_trait = BTreeMap::new();
        for (idx, tr) in output.traits.iter().enumerate() {
            trait_indices.insert(tr.declaration, idx);
            for method in &tr.methods {
                member_to_trait.insert(method.declaration, tr.declaration);
            }
            for assoc in &tr.associated {
                member_to_trait.insert(assoc.declaration, tr.declaration);
            }
        }
        let mut impl_indices = BTreeMap::new();
        let mut impls_by_trait_head: BTreeMap<(DeclarationId, TypeHead), Vec<usize>> =
            BTreeMap::new();
        let mut impls_by_member: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        let mut inherent_impls_by_nominal: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        for (idx, imp) in output.implementations.iter().enumerate() {
            impl_indices.insert(imp.declaration, idx);
            if let Some(tr_id) = imp.interface {
                let head = term_head(&imp.subject);
                impls_by_trait_head
                    .entry((tr_id, head))
                    .or_default()
                    .push(idx);
            } else if let Term::Nominal { declaration, .. } = &imp.subject {
                inherent_impls_by_nominal
                    .entry(*declaration)
                    .or_default()
                    .push(idx);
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
        let struct_indices = output
            .structs
            .iter()
            .enumerate()
            .map(|(i, s)| (s.declaration, i))
            .collect();
        let enum_indices = output
            .enums
            .iter()
            .enumerate()
            .map(|(i, e)| (e.declaration, i))
            .collect();
        let newtype_indices = output
            .newtypes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.declaration, i))
            .collect();
        let normal_form_indices = output
            .normal_forms
            .iter()
            .enumerate()
            .map(|(i, n)| (n.declaration, i))
            .collect();
        let alias_indices = output
            .alias_contracts
            .iter()
            .enumerate()
            .map(|(i, a)| (a.declaration, i))
            .collect();
        let effect_indices = output
            .effects
            .iter()
            .enumerate()
            .map(|(i, e)| (e.declaration, i))
            .collect();
        let static_indices = output
            .statics
            .iter()
            .enumerate()
            .map(|(i, s)| (s.declaration, i))
            .collect();
        let mut fn_param_indices: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        for (i, p) in output.function_parameters.iter().enumerate() {
            fn_param_indices.entry(p.declaration).or_default().push(i);
        }
        let rt_fn_id_indices = output
            .runtime_function_identities
            .iter()
            .enumerate()
            .map(|(i, f)| (f.declaration, i))
            .collect();
        let mut rt_instance_indices: BTreeMap<DeclarationId, Vec<usize>> = BTreeMap::new();
        for (i, inst) in output.runtime_instances.iter().enumerate() {
            rt_instance_indices
                .entry(inst.declaration)
                .or_default()
                .push(i);
        }

        let mut state = Self {
            scanned_functions: BTreeSet::new(),
            scanned_quote_templates: BTreeSet::new(),
            scanned_decls: BTreeSet::new(),
            scanned_runtime_ids: BTreeSet::new(),
            reachable_traits: BTreeSet::new(),
            reachable_heads: BTreeSet::new(),
            scanned_impls: BTreeSet::new(),
            fn_indices,
            quote_template_indices,
            trait_indices,
            member_to_trait,
            impl_indices,
            impls_by_trait_head,
            impls_by_member,
            inherent_impls_by_nominal,
            struct_indices,
            enum_indices,
            newtype_indices,
            normal_form_indices,
            alias_indices,
            effect_indices,
            static_indices,
            fn_param_indices,
            rt_fn_id_indices,
            rt_instance_indices,
            indexed_quote_templates: output.quote_templates.len(),
            indexed_implementations: output.implementations.len(),
            indexed_fn_params: output.function_parameters.len(),
            indexed_rt_instances: output.runtime_instances.len(),
            decl_queue: VecDeque::new(),
            runtime_id_queue: VecDeque::new(),
            fn_index_queue: VecDeque::new(),
            quote_template_index_queue: VecDeque::new(),
            impl_index_queue: VecDeque::new(),
        };

        // Copy/Drop protocols are queried by program_verification for every
        // concrete type appearing in downstream functions.
        if let Some(copy_id) = protocols.copy {
            state.note_decl(copy_id);
        }
        if let Some(drop_id) = protocols.drop {
            state.note_decl(drop_id);
        }
        // Non-opaque normal forms participate in type normalization unconditionally.
        for nf in &output.normal_forms {
            if nf.role != nir::normal_forms::Role::Opaque {
                state.note_decl(nf.declaration);
            }
        }
        state
    }

    fn sync_new_output_entries(&mut self, output: &n::Package) {
        if self.indexed_quote_templates < output.quote_templates.len() {
            for idx in self.indexed_quote_templates..output.quote_templates.len() {
                let decl = output.quote_templates[idx].declaration;
                self.quote_template_indices.insert(decl, idx);
            }
            self.indexed_quote_templates = output.quote_templates.len();
        }
        if self.indexed_implementations < output.implementations.len() {
            for idx in self.indexed_implementations..output.implementations.len() {
                let imp = &output.implementations[idx];
                self.impl_indices.insert(imp.declaration, idx);
                if let Some(tr_id) = imp.interface {
                    let head = term_head(&imp.subject);
                    self.impls_by_trait_head
                        .entry((tr_id, head))
                        .or_default()
                        .push(idx);
                    if self.reachable_traits.contains(&tr_id)
                        && (head == TypeHead::Blanket || self.reachable_heads.contains(&head))
                        && self.scanned_impls.insert(idx)
                    {
                        self.impl_index_queue.push_back(idx);
                    }
                } else if let Term::Nominal { declaration, .. } = &imp.subject {
                    self.inherent_impls_by_nominal
                        .entry(*declaration)
                        .or_default()
                        .push(idx);
                    if self.scanned_decls.contains(declaration) && self.scanned_impls.insert(idx) {
                        self.impl_index_queue.push_back(idx);
                    }
                }
                for (_, m_id) in &imp.methods {
                    self.impls_by_member.entry(*m_id).or_default().push(idx);
                }
                for (a_id, _) in &imp.associated {
                    self.impls_by_member.entry(*a_id).or_default().push(idx);
                }
                for (a_id, _) in &imp.associated_initializers {
                    self.impls_by_member.entry(*a_id).or_default().push(idx);
                }
            }
            self.indexed_implementations = output.implementations.len();
        }
        if self.indexed_fn_params < output.function_parameters.len() {
            for idx in self.indexed_fn_params..output.function_parameters.len() {
                let decl = output.function_parameters[idx].declaration;
                self.fn_param_indices.entry(decl).or_default().push(idx);
                if self.scanned_decls.contains(&decl) {
                    let params = &output.function_parameters[idx];
                    for &p in &params.parameters {
                        self.note_decl(p);
                    }
                    for d in &params.domains {
                        self.scan_term(d);
                    }
                }
            }
            self.indexed_fn_params = output.function_parameters.len();
        }
        if self.indexed_rt_instances < output.runtime_instances.len() {
            for idx in self.indexed_rt_instances..output.runtime_instances.len() {
                let decl = output.runtime_instances[idx].declaration;
                self.rt_instance_indices.entry(decl).or_default().push(idx);
            }
            self.indexed_rt_instances = output.runtime_instances.len();
        }
    }

    fn note_decl(&mut self, id: DeclarationId) {
        self.decl_queue.push_back(id);
    }

    fn note_runtime(&mut self, id: nir::RuntimeId) {
        if self.scanned_runtime_ids.insert(id) {
            self.runtime_id_queue.push_back(id);
        }
    }

    fn note_head(&mut self, head: TypeHead) {
        if head == TypeHead::Blanket {
            return;
        }
        if self.reachable_heads.insert(head) {
            for &tr_id in &self.reachable_traits {
                if let Some(indices) = self.impls_by_trait_head.get(&(tr_id, head)) {
                    for &idx in indices {
                        if self.scanned_impls.insert(idx) {
                            self.impl_index_queue.push_back(idx);
                        }
                    }
                }
            }
        }
    }

    fn activate_trait(&mut self, tr_id: DeclarationId, output: &n::Package) {
        if !self.reachable_traits.insert(tr_id) {
            return;
        }
        if let Some(&tr_idx) = self.trait_indices.get(&tr_id) {
            let tr = &output.traits[tr_idx];
            self.note_decl(tr.self_parameter);
            for &tp in &tr.type_parameters {
                self.note_decl(tp);
            }
            for ty in &tr.parameter_types {
                self.scan_term(ty);
            }
            for parent in &tr.parents {
                self.note_decl(parent.declaration);
                for arg in &parent.arguments {
                    self.scan_term(arg);
                }
            }
            for req in &tr.requirements {
                self.scan_predicate(req);
            }
            for cap in &tr.capabilities {
                self.scan_trait_requirement(cap);
            }
            for assoc in &tr.associated {
                self.note_decl(assoc.declaration);
                self.scan_term(&assoc.ty);
                if let Some(default_expr) = &assoc.default {
                    self.scan_expr(default_expr);
                }
            }
            for method in &tr.methods {
                self.note_decl(method.declaration);
                for &tp in &method.type_parameters {
                    self.note_decl(tp);
                }
                if let Some(default_body) = method.default {
                    self.note_decl(default_body);
                }
                for ty in &method.type_arguments {
                    self.scan_term(ty);
                }
                for req in &method.requirements {
                    self.scan_predicate(req);
                }
                for cap in &method.capabilities {
                    self.scan_trait_requirement(cap);
                }
                for pre in &method.program.preconditions {
                    self.scan_expr(pre);
                }
                for post in &method.program.postconditions {
                    self.scan_expr(post);
                }
                if let Some(outcomes) = &method.program.outcomes {
                    for expr in outcomes.expressions() {
                        self.scan_expr(expr);
                    }
                }
                for target in &method.program.result_reachability {
                    self.scan_expr(&target.view);
                }
                self.scan_method_signature(&method.signature);
            }
        }
        // Activate blanket impls of this trait immediately.
        if let Some(indices) = self.impls_by_trait_head.get(&(tr_id, TypeHead::Blanket)) {
            for &idx in indices {
                if self.scanned_impls.insert(idx) {
                    self.impl_index_queue.push_back(idx);
                }
            }
        }
        // Activate concrete impls matching already-observed reachable type heads.
        let heads: Vec<TypeHead> = self.reachable_heads.iter().copied().collect();
        for head in heads {
            if let Some(indices) = self.impls_by_trait_head.get(&(tr_id, head)) {
                for &idx in indices {
                    if self.scanned_impls.insert(idx) {
                        self.impl_index_queue.push_back(idx);
                    }
                }
            }
        }
    }

    fn scan_method_signature(&mut self, sig: &nir::code_interfaces::MethodSignature) {
        use nir::code_interfaces::MethodSignature as MS;
        match sig {
            MS::Callable(ty) => self.scan_term(ty),
            MS::Generator(s) => self.scan_code_signature(s, |state, o| {
                for ty in o.context.values() {
                    state.scan_term(ty);
                }
                state.scan_term(&o.result);
            }),
            MS::PatternGenerator(s) => self.scan_code_signature(s, |state, o| {
                state.scan_term(&o.subject);
                for ty in o.outputs.values() {
                    state.scan_term(ty);
                }
            }),
            MS::DataConsumer(s) => {
                self.scan_code_signature(s, |state, o| state.scan_term(o));
            }
        }
    }

    fn scan_code_signature<O>(
        &mut self,
        sig: &nir::code_interfaces::CodeFunctionSignature<O>,
        scan_output: impl FnOnce(&mut Self, &O),
    ) {
        use nir::code_interfaces::CodeInput;
        for ty in &sig.clause_domains {
            self.scan_term(ty);
        }
        for param in sig.input_binders.values() {
            self.note_decl(param.declaration);
        }
        for (_, input) in &sig.inputs {
            match input {
                CodeInput::Data(ty) => self.scan_term(ty),
                CodeInput::Code(o) => {
                    for ty in o.context.values() {
                        self.scan_term(ty);
                    }
                    self.scan_term(&o.result);
                }
                CodeInput::Pattern(o) => {
                    self.scan_term(&o.subject);
                    for ty in o.outputs.values() {
                        self.scan_term(ty);
                    }
                }
            }
        }
        scan_output(self, &sig.output);
    }

    fn scan_trait_requirement(&mut self, req: &n::TraitRequirement) {
        self.note_decl(req.interface);
        self.scan_term(&req.subject);
        for arg in &req.interface_arguments {
            self.scan_term(arg);
        }
    }

    fn scan_integer_term(&mut self, term: &nir::IntegerTerm) {
        if let Some(var) = term.variable {
            self.note_decl(var);
        }
    }

    fn scan_predicate(&mut self, pred: &n::TypePredicate) {
        match pred {
            n::TypePredicate::Bool(_) => {}
            n::TypePredicate::Trait(req) => self.scan_trait_requirement(req),
            n::TypePredicate::Equal(a, b) => {
                self.scan_term(a);
                self.scan_term(b);
            }
            n::TypePredicate::IntLe(a, b) => {
                self.scan_integer_term(a);
                self.scan_integer_term(b);
            }
            n::TypePredicate::Kind(t, _)
            | n::TypePredicate::NotSized(t)
            | n::TypePredicate::InUniverse(t, _)
            | n::TypePredicate::Qualified(t, _) => self.scan_term(t),
            n::TypePredicate::HasField { subject, field } => {
                self.scan_term(subject);
                self.scan_term(field);
            }
            n::TypePredicate::HasSlot { subject, slot } => {
                self.scan_term(subject);
                match slot {
                    nir::SlotSelector::Field(_)
                    | nir::SlotSelector::Index(_)
                    | nir::SlotSelector::Variant(_) => {}
                }
            }
            n::TypePredicate::Matches {
                domain: _,
                subject,
                pattern,
            } => {
                self.scan_term(subject);
                let mut patterns = vec![pattern];
                while let Some(pat) = patterns.pop() {
                    match pat {
                        nir::MatchPattern::Wild => {}
                        nir::MatchPattern::Exact(term) => self.scan_term(term),
                        nir::MatchPattern::Head(decl) => self.note_decl(*decl),
                        nir::MatchPattern::Tuple(items) | nir::MatchPattern::Or(items) => {
                            patterns.extend(items.iter());
                        }
                    }
                }
            }
            n::TypePredicate::Compatible {
                domain: _,
                left,
                right,
            } => {
                self.scan_term(left);
                self.scan_term(right);
            }
            n::TypePredicate::Subtype { sub, sup } => {
                self.scan_term(sub);
                self.scan_term(sup);
            }
            n::TypePredicate::BvUnsignedLe { left, right, .. }
            | n::TypePredicate::BvSignedLe { left, right, .. }
            | n::TypePredicate::RowSubset { left, right, .. }
            | n::TypePredicate::RowDisjoint { left, right, .. } => {
                self.scan_term(left);
                self.scan_term(right);
            }
            n::TypePredicate::HasHeadShape { subject, head } => {
                self.scan_term(subject);
                self.note_decl(*head);
            }
            n::TypePredicate::IntCongruent { term, .. } => {
                self.scan_integer_term(term);
            }
            n::TypePredicate::RowContains { row, label, .. } => {
                self.scan_term(row);
                match label {
                    nir::RowLabel::Error(ty) => self.scan_term(ty),
                    nir::RowLabel::Effect(op) => {
                        self.note_decl(op.declaration);
                        for arg in &op.arguments {
                            self.scan_term(arg);
                        }
                    }
                }
            }
            n::TypePredicate::PredicateCall {
                definition,
                arguments,
            } => {
                self.note_decl(*definition);
                for arg in arguments {
                    self.scan_term(arg);
                }
            }
            n::TypePredicate::Not(inner) => self.scan_predicate(inner),
            n::TypePredicate::And(items) | n::TypePredicate::Or(items) => {
                for item in items {
                    self.scan_predicate(item);
                }
            }
        }
    }

    fn scan_term(&mut self, root: &Term) {
        let mut stack = vec![root];
        while let Some(term) = stack.pop() {
            let head = term_head(term);
            if head != TypeHead::Blanket {
                self.note_head(head);
            }
            match term {
                Term::Primitive(_)
                | Term::ClosureContextType
                | Term::EffectRowType
                | Term::ErrorRowType
                | Term::ReachabilityType
                | Term::AnyType
                | Term::Hole { .. }
                | Term::Bound { .. }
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
                Term::Runtime(rt) => {
                    self.note_runtime(*rt);
                }
                Term::Rigid { declaration, .. } => {
                    self.note_decl(*declaration);
                }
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
                Term::Computation { effects, result } => {
                    stack.push(result);
                    for op in effects {
                        self.note_decl(op.declaration);
                        for arg in &op.arguments {
                            stack.push(arg);
                        }
                    }
                }
                Term::AssociatedType {
                    origin,
                    arguments,
                    subject,
                } => {
                    self.note_decl(origin.interface);
                    self.note_decl(origin.member);
                    for arg in arguments {
                        stack.push(arg);
                    }
                    stack.push(subject);
                }
                Term::AssociatedTypeCall(call) => {
                    self.note_decl(call.origin.interface);
                    self.note_decl(call.origin.member);
                    for arg in &call.arguments {
                        stack.push(arg);
                    }
                    stack.push(&call.subject);
                    for arg in &call.call_arguments {
                        stack.push(arg);
                    }
                }
                Term::AssociatedValue(proj) => {
                    self.note_decl(proj.origin.interface);
                    self.note_decl(proj.origin.member);
                    for arg in &proj.arguments {
                        stack.push(arg);
                    }
                    stack.push(&proj.subject);
                }
                Term::CodeExpr(code) => {
                    for (_, ty) in &code.context {
                        stack.push(ty);
                    }
                    stack.push(&code.result);
                }
                Term::CodePattern(code) => {
                    stack.push(&code.subject);
                    for (_, ty) in &code.context {
                        stack.push(ty);
                    }
                }
                Term::ComptimeCall(call) => {
                    self.note_decl(call.declaration);
                    for arg in &call.type_arguments {
                        stack.push(arg);
                    }
                    for arg in &call.arguments {
                        stack.push(arg);
                    }
                    stack.push(&call.ty);
                }
                Term::Nominal {
                    declaration,
                    arguments,
                } => {
                    self.note_decl(*declaration);
                    for arg in arguments {
                        stack.push(arg);
                    }
                }
                Term::TraitObject {
                    interface,
                    arguments,
                } => {
                    self.note_decl(*interface);
                    for arg in arguments {
                        stack.push(arg);
                    }
                }
                Term::NormalForm {
                    head, arguments, ..
                } => {
                    self.note_decl(*head);
                    for arg in arguments {
                        stack.push(arg);
                    }
                }
                Term::ClosureContextValue(items) | Term::Tuple(items) | Term::TupleValue(items) => {
                    for item in items {
                        stack.push(item);
                    }
                }
                Term::ContextualClosure { context, signature } => {
                    stack.push(context);
                    stack.push(signature);
                }
                Term::Closure {
                    environment,
                    signature,
                } => {
                    stack.push(signature);
                    for item in environment {
                        stack.push(item);
                    }
                }
                Term::Record(fields) | Term::RecordValue(fields) => {
                    for (_, ty) in fields {
                        stack.push(ty);
                    }
                }
                Term::ListConcat { ty, parts } => {
                    stack.push(ty);
                    for part in parts {
                        stack.push(part);
                    }
                }
                Term::NominalValue { ty, fields, .. } => {
                    stack.push(ty);
                    for f in fields {
                        stack.push(f);
                    }
                }
                Term::OptionalValue { ty, value } => {
                    stack.push(ty);
                    if let Some(v) = value {
                        stack.push(v);
                    }
                }
                Term::ErrorValue { ty, label, value } => {
                    stack.push(ty);
                    if let Some(l) = label {
                        stack.push(l);
                    }
                    stack.push(value);
                }
                Term::Optional(inner)
                | Term::Pointer(inner)
                | Term::Lift(inner)
                | Term::ComptimeFunction(inner)
                | Term::NormalFormFunction(inner, _)
                | Term::UnsafeFunction(inner)
                | Term::PureFunction(inner) => {
                    stack.push(inner);
                }
                Term::Function { parameters, result } => {
                    stack.push(result);
                    for param in parameters {
                        stack.push(&param.ty);
                    }
                }
                Term::RuntimeField { base, .. } => stack.push(base),
                Term::MethodValue(mv) => {
                    self.note_decl(mv.interface.declaration);
                    self.note_decl(mv.member);
                    for arg in &mv.interface.arguments {
                        stack.push(arg);
                    }
                    stack.push(&mv.subject);
                    for arg in &mv.method_arguments {
                        stack.push(arg);
                    }
                }
                Term::FunctionValue {
                    declaration,
                    arguments,
                } => {
                    self.note_decl(*declaration);
                    for arg in arguments {
                        stack.push(arg);
                    }
                }
                Term::ClosureSnapshot { factory, arguments } => {
                    self.note_decl(*factory);
                    for arg in arguments {
                        stack.push(arg);
                    }
                }
                Term::ClosureValue { ty, captures, .. } => {
                    stack.push(ty);
                    for cap in captures {
                        stack.push(cap);
                    }
                }
            }
        }
    }

    fn scan_pattern(&mut self, root: &n::Pattern) {
        let mut stack = vec![root];
        while let Some(pat) = stack.pop() {
            match pat {
                n::Pattern::OptionalPresent(inner)
                | n::Pattern::Observe { inner, .. }
                | n::Pattern::Binding { inner, .. } => stack.push(inner),
                n::Pattern::OptionalAbsent
                | n::Pattern::Wild
                | n::Pattern::Unit
                | n::Pattern::Literal(_) => {}
                n::Pattern::ErrorResult { label, inner } => {
                    if let Some(l) = label {
                        self.scan_term(l);
                    }
                    stack.push(inner);
                }
                n::Pattern::CodeEvidence { outputs } => {
                    for (_, ty) in outputs {
                        self.scan_term(ty);
                    }
                }
                n::Pattern::NominalType {
                    declaration,
                    fields,
                }
                | n::Pattern::Record {
                    declaration,
                    fields,
                }
                | n::Pattern::Variant {
                    declaration,
                    fields,
                    ..
                } => {
                    self.note_decl(*declaration);
                    for f in fields {
                        stack.push(f);
                    }
                }
                n::Pattern::NormalForm { head, arguments } => {
                    self.note_decl(*head);
                    for a in arguments {
                        stack.push(a);
                    }
                }
                n::Pattern::Then { first, value, next } => {
                    stack.push(first);
                    self.scan_expr(value);
                    stack.push(next);
                }
                n::Pattern::Guard { pattern, condition } => {
                    stack.push(pattern);
                    self.scan_expr(condition);
                }
                n::Pattern::Remap { pattern, .. } => stack.push(pattern),
                n::Pattern::AnonymousRecord { fields, .. }
                | n::Pattern::Tuple(fields)
                | n::Pattern::TypeTuple(fields)
                | n::Pattern::Or(fields) => {
                    for f in fields {
                        stack.push(f);
                    }
                }
            }
        }
    }

    fn scan_place(&mut self, place: &n::Place) {
        for (owner, _) in &place.fields {
            if let n::FieldOwner::Nominal(id) = owner {
                self.note_decl(*id);
            }
        }
    }

    fn scan_expr(&mut self, expr: &n::Expr) {
        let mut fuel = usize::MAX / 2;
        let _ = nir::visit::retained_expressions_checked(
            std::iter::once(expr),
            &mut fuel,
            |node, _| -> Result<(), nir::visit::Error> {
                self.visit_expr_node(node);
                Ok(())
            },
        );
    }

    fn visit_expr_node(&mut self, expr: &n::Expr) {
        self.scan_term(&expr.ty);
        match &expr.kind {
            K::OptionalPresent(_)
            | K::OptionalAbsent
            | K::OptionalType(_)
            | K::EffectResume(_)
            | K::EffectRun { .. }
            | K::TypeList(_)
            | K::Array(_)
            | K::TypeListIndex(..)
            | K::ListLength(_)
            | K::TupleLen(_)
            | K::TupleElem(_)
            | K::CompileError(_)
            | K::EmitDiagnostic(_)
            | K::BoundedStackBytes(_)
            | K::NewtypeRepresentation(_)
            | K::DefinitionAttributes(_)
            | K::StructFieldTypes(_)
            | K::StructFieldNames(_)
            | K::RecordFieldTypes(_)
            | K::RecordFieldNames(_)
            | K::ReflectCallable(_)
            | K::TypeId(_)
            | K::TypeName(_)
            | K::ImplicitQuery { .. }
            | K::TypeHasField { .. }
            | K::TypeFieldType { .. }
            | K::StructFieldType { .. }
            | K::VariantFieldType { .. }
            | K::FieldPtr { .. }
            | K::FieldValue { .. }
            | K::ComptimeFieldEntry { .. }
            | K::NamedField { .. }
            | K::ConstructStruct { .. }
            | K::ConstructEnum { .. }
            | K::EnumVariantIndex(_)
            | K::EnumVariantFieldPtr { .. }
            | K::TupleAppend { .. }
            | K::StructFieldSpans(_)
            | K::StructFieldAttributes(_)
            | K::RecordFieldSpans(_)
            | K::DeclarationSpan(_)
            | K::EnumVariantSpans(_)
            | K::EnumVariantAttributes(_)
            | K::EnumVariantFieldSpans(_)
            | K::ComptimeEnumVariantIndex(_)
            | K::ComptimeEnumVariantFieldValues(_)
            | K::BuildStruct(_)
            | K::BuildNewtype(_)
            | K::BuildEnum(_)
            | K::EnumStructure { .. }
            | K::ObjectEdit { .. }
            | K::ObjectQuery { .. }
            | K::ListConcat(..)
            | K::BitVecType(_)
            | K::TypeEqual(..)
            | K::TypeKind { .. }
            | K::TypeQualified { .. }
            | K::TypeNotSized { .. }
            | K::TypeLayout { .. }
            | K::ScalarEqual(..)
            | K::TemplateEqual(..)
            | K::ScalarLessEqual(..)
            | K::ScalarLess(..)
            | K::ScalarGreater(..)
            | K::ScalarGreaterEqual(..)
            | K::PointerType(_)
            | K::AddressOf(_)
            | K::ReadPointer(_)
            | K::PointerAnonymousField { .. }
            | K::WritePointer { .. }
            | K::ClosureType { .. }
            | K::FunctionType { .. }
            | K::FunctionResultType { .. }
            | K::FloatNegate(_)
            | K::FloatBinary { .. }
            | K::IntegerNegate(_)
            | K::IntegerBinary { .. }
            | K::Literal(_)
            | K::Local(_)
            | K::Unit
            | K::Tuple(_)
            | K::AnonymousRecord { .. }
            | K::Object { .. }
            | K::AnonymousField { .. }
            | K::Block { .. }
            | K::CallPreparation { .. }
            | K::Let { .. }
            | K::BitWritePointer { .. }
            | K::Loop { .. }
            | K::Break(_)
            | K::Continue(_)
            | K::RequirePredicate(_)
            | K::EnsurePredicate(_)
            | K::CheckPredicate(_)
            | K::UnsafeScope(_)
            | K::Discard(_)
            | K::If { .. }
            | K::Return(_)
            | K::Call { .. }
            | K::BitIndex(..)
            | K::BitWindow { .. }
            | K::BitSlice { .. }
            | K::BitConvert(_)
            | K::NewtypeConvert(_)
            | K::BitEqual(..)
            | K::Snapshot(_)
            | K::TakeBits(_)
            | K::SymbolName(_)
            | K::IntegerRepresentation(_)
            | K::TryIntegerConvert(_)
            | K::PrimitiveConvert(_)
            | K::ComptimeIntegerConvert(_)
            | K::ComptimeFloatConvert(_)
            | K::TextQuery { .. }
            | K::EnumName(_)
            | K::Not(_)
            | K::BitConcat(..)
            | K::And(..)
            | K::Or(..) => {}
            K::Intrinsic { tag, binding, .. } => {
                self.note_decl(tag.family);
                if let Some(checked) = binding
                    && let Some(ty) = checked.payload_term()
                {
                    self.scan_term(ty);
                }
            }
            K::TraitObjectType { interface, .. } => self.note_decl(*interface),
            K::DynCast(cast) => {
                self.note_decl(cast.interface.declaration);
                for arg in &cast.interface.arguments {
                    self.scan_term(arg);
                }
                self.scan_term(&cast.subject);
                for ty in &cast.env_identities {
                    self.scan_term(ty);
                }
            }
            K::DynCall(call) => {
                self.note_decl(call.interface.declaration);
                self.note_decl(call.member);
                for arg in &call.interface.arguments {
                    self.scan_term(arg);
                }
            }
            K::ErrorConvert { conversion, .. } => {
                let _ = conversion;
            }
            K::EffectHandle {
                handlers, outer, ..
            } => {
                for handler in handlers {
                    self.note_decl(handler.operation.declaration);
                    for arg in &handler.operation.arguments {
                        self.scan_term(arg);
                    }
                    self.scan_term(&handler.signature);
                    for arm in &handler.arms {
                        self.scan_pattern(&arm.pattern);
                    }
                }
                for op in outer {
                    self.note_decl(op.declaration);
                    for arg in &op.arguments {
                        self.scan_term(arg);
                    }
                }
            }
            K::EffectComputation { effects, .. } => {
                for op in effects {
                    self.note_decl(op.declaration);
                    for arg in &op.arguments {
                        self.scan_term(arg);
                    }
                }
            }
            K::EffectRequest {
                operation,
                signature,
                ..
            } => {
                self.note_decl(operation.declaration);
                for arg in &operation.arguments {
                    self.scan_term(arg);
                }
                self.scan_term(signature);
            }
            K::TypeValue(term) | K::ComptimeValue(term) | K::StagedValue(term) => {
                self.scan_term(term);
            }
            K::BuildMetadata { entries, .. } => {
                for (_, _, ty) in entries {
                    if let Some(ty) = ty {
                        self.scan_term(ty);
                    }
                }
            }
            K::ComptimeFunctionInstance {
                declaration,
                inputs,
            } => {
                self.note_decl(*declaration);
                for term in inputs.observations.values() {
                    self.scan_term(term);
                }
            }
            K::PlannedFunctionInstance { declaration, .. } => {
                self.note_decl(*declaration);
            }
            K::AssociatedValue {
                interface,
                member,
                subject,
            } => {
                self.note_decl(interface.declaration);
                self.note_decl(*member);
                for arg in &interface.arguments {
                    self.scan_term(arg);
                }
                self.scan_term(subject);
            }
            K::NominalType { declaration, .. } => self.note_decl(*declaration),
            K::WithTypeInputs { parameters, .. } => {
                for id in parameters {
                    self.note_decl(*id);
                }
            }
            K::CheckTypeAlias { declaration, .. } => self.note_decl(*declaration),
            K::ConstAddress { declaration, .. }
            | K::StaticAddress(declaration)
            | K::PointerField { declaration, .. }
            | K::Function(declaration)
            | K::Variant { declaration, .. }
            | K::Record { declaration, .. }
            | K::Field { declaration, .. } => self.note_decl(*declaration),
            K::NormalFormType { head, .. } => {
                self.note_decl(*head);
            }
            K::ApplyNormalForm { input_ids, .. } => {
                for id in input_ids {
                    self.note_decl(*id);
                }
            }
            K::TraitMethod {
                method_arguments,
                interface_arguments,
                interface,
                member,
                subject,
            } => {
                self.note_decl(*interface);
                self.note_decl(*member);
                for arg in method_arguments {
                    self.scan_term(arg);
                }
                for arg in interface_arguments {
                    self.scan_term(arg);
                }
                self.scan_term(subject);
            }
            K::FunctionInstance {
                declaration,
                arguments,
            } => {
                self.note_decl(*declaration);
                for arg in arguments {
                    self.scan_term(arg);
                }
            }
            K::Closure { captures, .. } => {
                for cap in captures {
                    self.scan_term(&cap.ty);
                }
            }
            K::Match { arms, .. } => {
                for arm in arms {
                    self.scan_pattern(&arm.pattern);
                }
            }
            K::LetPattern { pattern, .. } => self.scan_pattern(pattern),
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
                self.scan_place(place);
                self.scan_term(storage_type);
            }
            K::Assign { place, .. } => self.scan_place(place),
            K::PublishLocalDef { template, .. } => self.note_decl(*template),
            K::MemoryCellView(_)
            | K::MemoryRefCellView { .. }
            | K::MemoryViewRoot(_)
            | K::MemoryViewUnion(_)
            | K::MemoryViewEmpty
            | K::MemoryStrView(_)
            | K::MemoryAddrPtr(_)
            | K::MemoryEffectAtomic { .. }
            | K::MemoryEffectJoin(_, _)
            | K::MemorySeparated(_, _)
            | K::AssertReachability { .. } => {}
        }
    }

    fn scan_function_body(
        &mut self,
        func: &n::Function,
        checker: &Checker<'_, '_>,
        output_decreases: Option<&[n::Expr]>,
    ) {
        for &tp in &func.type_parameters {
            self.note_decl(tp);
        }
        self.scan_term(&func.interface.signature);
        for env in &func.interface.env_parameters {
            self.note_decl(env.declaration);
            self.scan_term(&env.ty);
            if let Some(rt) = env.runtime_id {
                self.note_runtime(rt);
            }
        }
        for req in &func.interface.requirements {
            self.scan_predicate(req);
        }
        for cap in &func.interface.capabilities {
            self.scan_trait_requirement(cap);
        }
        for pred in &func.interface.result_guarantees {
            self.scan_predicate(pred);
        }
        for (&rt, expr) in &func.runtime_deliveries {
            self.note_runtime(rt);
            self.scan_expr(expr);
        }
        let mut fuel = usize::MAX / 2;
        let _ = nir::visit::retained_expressions_checked(
            std::iter::once(&func.body)
                .chain(func.defaults.iter().map(|(_, d)| d))
                .chain(&func.preconditions)
                .chain(&func.postconditions)
                .chain(
                    func.outcomes
                        .iter()
                        .flat_map(|outcomes| outcomes.expressions()),
                )
                .chain(func.result_reachability.iter().map(|target| &target.view)),
            &mut fuel,
            |node, _| -> Result<(), nir::visit::Error> {
                self.visit_expr_node(node);
                Ok(())
            },
        );
        // Scan any decreases clauses owned by this function (before or after
        // `checker.safety_contracts` is moved onto `output`).
        if let Some(decreases) = checker.safety_contracts.decreases.get(&func.declaration) {
            for expr in decreases {
                self.scan_expr(expr);
            }
        }
        if let Some(decreases) = output_decreases {
            for expr in decreases {
                self.scan_expr(expr);
            }
        }
    }

    fn scan_function(
        &mut self,
        func: &n::Function,
        checker: &Checker<'_, '_>,
        output_decreases: Option<&[n::Expr]>,
    ) {
        if !self.scanned_functions.insert(func.declaration) {
            return;
        }
        self.scan_function_body(func, checker, output_decreases);
    }

    fn scan_impl(&mut self, imp: &n::Implementation) {
        self.note_decl(imp.declaration);
        if let Some(tr_id) = imp.interface {
            self.note_decl(tr_id);
        }
        self.scan_term(&imp.subject);
        for arg in &imp.interface_arguments {
            self.scan_term(arg);
        }
        for &tp in &imp.type_parameters {
            self.note_decl(tp);
        }
        for ty in &imp.parameter_types {
            self.scan_term(ty);
        }
        for req in &imp.requirements {
            self.scan_predicate(req);
        }
        for cap in &imp.capabilities {
            self.scan_trait_requirement(cap);
        }
        for (_, body) in &imp.methods {
            self.note_decl(*body);
        }
        for (member, expr) in &imp.associated {
            self.note_decl(*member);
            self.scan_expr(expr);
        }
        for (member, init) in &imp.associated_initializers {
            self.note_decl(*member);
            self.scan_expr(init.expression());
        }
    }

    fn drain(
        &mut self,
        checker: &mut Checker<'_, '_>,
        output: &mut n::Package,
        incremental: &IncrementalOptions,
        deferred: &mut BTreeMap<DeclarationId, incremental::DeferredUpstreamFunction>,
        verified_upstream: &mut crate::verification::flow::VerifiedUpstream,
        sync_output_side_tables: bool,
    ) -> Result<usize, Error> {
        let mut hydrated_count = 0usize;
        loop {
            if let Some(fn_idx) = self.fn_index_queue.pop_front() {
                // Borrow carefully: `output.functions` is immutable while scanning.
                let func = &output.functions[fn_idx];
                let out_dec = output
                    .safety_contracts
                    .decreases
                    .get(&func.declaration)
                    .map(Vec::as_slice);
                self.scan_function(func, checker, out_dec);
                continue;
            }
            if let Some(qt_idx) = self.quote_template_index_queue.pop_front() {
                if self.scanned_quote_templates.insert(qt_idx) {
                    let func = &output.quote_templates[qt_idx];
                    let out_dec = output
                        .safety_contracts
                        .decreases
                        .get(&func.declaration)
                        .map(Vec::as_slice);
                    self.scan_function_body(func, checker, out_dec);
                }
                continue;
            }
            if let Some(imp_idx) = self.impl_index_queue.pop_front() {
                let imp = &output.implementations[imp_idx];
                self.scan_impl(imp);
                continue;
            }
            if let Some(rt) = self.runtime_id_queue.pop_front() {
                if let Some(domain) = checker.runtime_domains.get(&rt) {
                    self.scan_term(domain);
                }
                if let Some(domain) = output.runtime_domains.get(&rt) {
                    self.scan_term(domain);
                }
                if let Some(expr) = checker.global_runtime_deliveries.get(&rt) {
                    self.scan_expr(expr);
                }
                if let Some(expr) = output.global_runtime_deliveries.get(&rt) {
                    self.scan_expr(expr);
                }
                continue;
            }
            let Some(decl_id) = self.decl_queue.pop_front() else {
                break;
            };
            let mut hydrated_now = false;
            if let Some(entry) = deferred.remove(&decl_id) {
                let fn_idx = output.functions.len();
                let (verified, extra_indices) = incremental::hydrate_deferred_function(
                    checker,
                    output,
                    incremental,
                    entry,
                    sync_output_side_tables,
                )?;
                if verified {
                    verified_upstream.functions.insert(decl_id);
                }
                verified_upstream.deferred_functions.remove(&decl_id);
                hydrated_count += 1;
                hydrated_now = true;
                self.fn_indices.insert(decl_id, fn_idx);
                self.fn_index_queue.push_back(fn_idx);
                if !extra_indices.is_empty() {
                    let extras = output.functions.split_off(fn_idx + 1);
                    for extra_fn in extras {
                        let extra_id = extra_fn.declaration;
                        if self.fn_indices.contains_key(&extra_id) {
                            continue;
                        }
                        let extra_idx = output.functions.len();
                        output.functions.push(extra_fn);
                        if verified {
                            verified_upstream.functions.insert(extra_id);
                        }
                        self.fn_indices.insert(extra_id, extra_idx);
                        self.fn_index_queue.push_back(extra_idx);
                    }
                }
            }
            if !hydrated_now
                && let Some(&fn_idx) = self.fn_indices.get(&decl_id)
                && !self.scanned_functions.contains(&decl_id)
            {
                self.fn_index_queue.push_back(fn_idx);
            }
            if let Some(&qt_idx) = self.quote_template_indices.get(&decl_id)
                && !self.scanned_quote_templates.contains(&qt_idx)
            {
                self.quote_template_index_queue.push_back(qt_idx);
            }
            if let Some(&tr_id) = self.member_to_trait.get(&decl_id) {
                self.activate_trait(tr_id, output);
            }
            if self.trait_indices.contains_key(&decl_id) {
                self.activate_trait(decl_id, output);
                self.note_head(TypeHead::TraitObject(decl_id));
            }
            if let Some(&imp_idx) = self.impl_indices.get(&decl_id)
                && self.scanned_impls.insert(imp_idx)
            {
                self.impl_index_queue.push_back(imp_idx);
            }
            if let Some(indices) = self.impls_by_member.get(&decl_id) {
                for &imp_idx in indices {
                    if self.scanned_impls.insert(imp_idx) {
                        self.impl_index_queue.push_back(imp_idx);
                    }
                }
            }
            if !self.scanned_decls.insert(decl_id) {
                continue;
            }
            if let Some(indices) = self.inherent_impls_by_nominal.get(&decl_id) {
                for &imp_idx in indices {
                    if self.scanned_impls.insert(imp_idx) {
                        self.impl_index_queue.push_back(imp_idx);
                    }
                }
            }
            if let Some(&s_idx) = self.struct_indices.get(&decl_id) {
                self.note_head(TypeHead::Nominal(decl_id));
                let s = &output.structs[s_idx];
                for &tp in &s.type_parameters {
                    self.note_decl(tp);
                }
                for ty in &s.parameter_types {
                    self.scan_term(ty);
                }
                for req in &s.requirements {
                    self.scan_predicate(req);
                }
                for cap in &s.capabilities {
                    self.scan_trait_requirement(cap);
                }
                for (_, field_ty) in &s.fields {
                    self.scan_term(field_ty);
                }
            }
            if let Some(&e_idx) = self.enum_indices.get(&decl_id) {
                self.note_head(TypeHead::Nominal(decl_id));
                let e = &output.enums[e_idx];
                for &tp in &e.type_parameters {
                    self.note_decl(tp);
                }
                for ty in &e.parameter_types {
                    self.scan_term(ty);
                }
                for req in &e.requirements {
                    self.scan_predicate(req);
                }
                for cap in &e.capabilities {
                    self.scan_trait_requirement(cap);
                }
                for variant in &e.variants {
                    for field_ty in &variant.fields {
                        self.scan_term(field_ty);
                    }
                }
            }
            if let Some(&n_idx) = self.newtype_indices.get(&decl_id) {
                self.note_head(TypeHead::Nominal(decl_id));
                let nt = &output.newtypes[n_idx];
                for &tp in &nt.type_parameters {
                    self.note_decl(tp);
                }
                for ty in &nt.parameter_types {
                    self.scan_term(ty);
                }
                for req in &nt.requirements {
                    self.scan_predicate(req);
                }
                for cap in &nt.capabilities {
                    self.scan_trait_requirement(cap);
                }
                self.scan_term(&nt.representation);
            }
            if let Some(&nf_idx) = self.normal_form_indices.get(&decl_id) {
                self.note_head(TypeHead::NormalForm(decl_id));
                let nf = &output.normal_forms[nf_idx];
                for p in &nf.parameters {
                    self.note_decl(p.declaration);
                    self.scan_term(&p.ty);
                }
                for req in &nf.requirements {
                    self.scan_predicate(req);
                }
                if let Some(res) = output.normal_form_results.get(&decl_id) {
                    self.scan_term(res);
                }
            }
            if let Some(&a_idx) = self.alias_indices.get(&decl_id) {
                let alias = &output.alias_contracts[a_idx];
                for &p in &alias.parameters {
                    self.note_decl(p);
                }
                for ty in &alias.parameter_types {
                    self.scan_term(ty);
                }
                for req in &alias.requirements {
                    self.scan_predicate(req);
                }
                for cap in &alias.capabilities {
                    self.scan_trait_requirement(cap);
                }
            }
            if let Some(&ef_idx) = self.effect_indices.get(&decl_id) {
                let eff = &output.effects[ef_idx];
                for &tp in &eff.type_parameters {
                    self.note_decl(tp);
                }
                for ty in &eff.parameter_types {
                    self.scan_term(ty);
                }
                self.scan_term(&eff.signature);
                for req in &eff.requirements {
                    self.scan_predicate(req);
                }
                for cap in &eff.capabilities {
                    self.scan_trait_requirement(cap);
                }
            }
            if let Some(&st_idx) = self.static_indices.get(&decl_id) {
                let st = &output.statics[st_idx];
                self.scan_term(&st.ty);
                if let Some(init) = &st.initializer {
                    self.scan_expr(init);
                }
            }
            if let Some(indices) = self.fn_param_indices.get(&decl_id).cloned() {
                for idx in indices {
                    let params = &output.function_parameters[idx];
                    for &p in &params.parameters {
                        self.note_decl(p);
                    }
                    for d in &params.domains {
                        self.scan_term(d);
                    }
                }
            }
            if let Some(&r_idx) = self.rt_fn_id_indices.get(&decl_id) {
                let r = &output.runtime_function_identities[r_idx];
                for &tp in &r.type_parameters {
                    self.note_decl(tp);
                }
                self.scan_term(&r.signature);
                for req in &r.requirements {
                    self.scan_predicate(req);
                }
                for cap in &r.capabilities {
                    self.scan_trait_requirement(cap);
                }
            }
            if let Some(indices) = self.rt_instance_indices.get(&decl_id).cloned() {
                for idx in indices {
                    let inst = &output.runtime_instances[idx];
                    for arg in &inst.arguments {
                        self.scan_term(arg);
                    }
                    let out_dec = output
                        .safety_contracts
                        .decreases
                        .get(&inst.function.declaration)
                        .map(Vec::as_slice);
                    self.scan_function_body(&inst.function, checker, out_dec);
                }
            }
        }
        Ok(hydrated_count)
    }
}

/// Pass 1 hydration: seed reachability from all currently present functions
/// (downstream + eager non-deferred upstream), downstream declarations
/// (statics, impls, traits, nominals, normal forms, effects, aliases, tests),
/// global runtime deliveries, and any upstream runtime functions already
/// hydrated on-demand by `required.rs`.
pub(super) fn hydrate_initial_reachable_upstream(
    checker: &mut Checker<'_, '_>,
    output: &mut n::Package,
    incremental: &IncrementalOptions,
    deferred: &mut BTreeMap<DeclarationId, incremental::DeferredUpstreamFunction>,
    verified_upstream: &mut crate::verification::flow::VerifiedUpstream,
) -> Result<ReachabilityState, Error> {
    let mut state = ReachabilityState::new(output, &checker.protocols);
    let verified_pkgs = &incremental.verified_upstream_packages;

    // Seed only unverified (downstream / newly generated) functions already in
    // `output.functions`. Already-present verified upstream functions (e.g.
    // quote templates or eager side-output functions) are indexed in
    // `state.fn_indices` and scanned lazily only if reachable from downstream.
    for (idx, func) in output.functions.iter().enumerate() {
        if !verified_upstream.functions.contains(&func.declaration) {
            state.fn_index_queue.push_back(idx);
            state.note_decl(func.declaration);
        }
    }
    for (idx, func) in output.quote_templates.iter().enumerate() {
        if !verified_pkgs.contains(&func.declaration.package) {
            state.quote_template_index_queue.push_back(idx);
            state.note_decl(func.declaration);
        }
    }
    // Seed unverified ordinary behavior witness functions (e.g. downstream templates).
    for func in &checker.ordinary_behavior_functions {
        if !verified_upstream.functions.contains(&func.declaration) {
            state.scan_function(func, checker, None);
            state.note_decl(func.declaration);
        }
    }
    // Seed any deferred upstream function that `required.rs` already hydrated
    // into `checker.checked_runtime_functions` during downstream comptime.
    let pre_hydrated: Vec<DeclarationId> = deferred
        .iter()
        .filter(|(_, entry)| checker.checked_runtime_functions.contains_key(&entry.owner))
        .map(|(&id, _)| id)
        .collect();
    for id in pre_hydrated {
        state.note_decl(id);
    }
    // Seed downstream statics, impls, traits, structs, enums, newtypes,
    // normal forms, effects, aliases, runtime instances, and tests.
    for st in &output.statics {
        if !verified_pkgs.contains(&st.declaration.package) {
            state.note_decl(st.declaration);
        }
    }
    for (idx, imp) in output.implementations.iter().enumerate() {
        if !verified_pkgs.contains(&imp.declaration.package) && state.scanned_impls.insert(idx) {
            state.impl_index_queue.push_back(idx);
        }
    }
    for tr in &output.traits {
        if !verified_pkgs.contains(&tr.declaration.package) {
            state.note_decl(tr.declaration);
        }
    }
    for s in &output.structs {
        if !verified_pkgs.contains(&s.declaration.package) {
            state.note_decl(s.declaration);
        }
    }
    for e in &output.enums {
        if !verified_pkgs.contains(&e.declaration.package) {
            state.note_decl(e.declaration);
        }
    }
    for nt in &output.newtypes {
        if !verified_pkgs.contains(&nt.declaration.package) {
            state.note_decl(nt.declaration);
        }
    }
    for nf in &output.normal_forms {
        if !verified_pkgs.contains(&nf.declaration.package) {
            state.note_decl(nf.declaration);
        }
    }
    for eff in &output.effects {
        if !verified_pkgs.contains(&eff.declaration.package) {
            state.note_decl(eff.declaration);
        }
    }
    for alias in &output.alias_contracts {
        if !verified_pkgs.contains(&alias.declaration.package) {
            state.note_decl(alias.declaration);
        }
    }
    for inst in &output.runtime_instances {
        if !verified_pkgs.contains(&inst.declaration.package) {
            state.note_decl(inst.declaration);
        }
    }
    for &test_id in &output.tests {
        if !verified_pkgs.contains(&test_id.package) {
            state.note_decl(test_id);
        }
    }
    for (&rt, expr) in &checker.global_runtime_deliveries {
        state.note_runtime(rt);
        state.scan_expr(expr);
    }
    for (&rt, expr) in &output.global_runtime_deliveries {
        state.note_runtime(rt);
        state.scan_expr(expr);
    }

    state.drain(
        checker,
        output,
        incremental,
        deferred,
        verified_upstream,
        false,
    )?;
    Ok(state)
}

/// Pass 2 hydration: after quote expansion (`cmtt::expand_quote_functions`) or
/// concrete dispatch materialization (`dispatch_instances_incremental`), ensure
/// any newly introduced calls or selected dispatch method bodies are hydrated.
///
/// Returns the number of newly hydrated upstream functions.
pub(super) fn hydrate_post_pass_reachable_upstream(
    state: &mut ReachabilityState,
    checker: &mut Checker<'_, '_>,
    output: &mut n::Package,
    incremental: &IncrementalOptions,
    deferred: &mut BTreeMap<DeclarationId, incremental::DeferredUpstreamFunction>,
    verified_upstream: &mut crate::verification::flow::VerifiedUpstream,
    rescan_unverified_functions: bool,
    dispatch_seed_len: Option<usize>,
) -> Result<usize, Error> {
    if deferred.is_empty() {
        return Ok(0);
    }
    state.sync_new_output_entries(output);
    if rescan_unverified_functions {
        for (idx, func) in output.functions.iter().enumerate() {
            state.fn_indices.entry(func.declaration).or_insert(idx);
            if !verified_upstream.functions.contains(&func.declaration) {
                state.scanned_functions.remove(&func.declaration);
                state.fn_index_queue.push_back(idx);
                state.note_decl(func.declaration);
            }
        }
        for (idx, func) in output.quote_templates.iter().enumerate() {
            if !incremental
                .verified_upstream_packages
                .contains(&func.declaration.package)
                && !state.scanned_quote_templates.contains(&idx)
            {
                state.quote_template_index_queue.push_back(idx);
                state.note_decl(func.declaration);
            }
        }
    }
    if let Some(seed_len) = dispatch_seed_len {
        for (idx, inst) in output.dispatch_instances.iter().enumerate() {
            let is_new = idx >= seed_len;
            let matches_reachable = state.reachable_traits.contains(&inst.interface)
                && (term_head(&inst.subject) == TypeHead::Blanket
                    || state.reachable_heads.contains(&term_head(&inst.subject)));
            if is_new || matches_reachable {
                for method in &inst.methods {
                    state.note_decl(method.body);
                }
                for (_, expr) in &inst.associated {
                    state.scan_expr(expr);
                }
                for (_, init) in &inst.associated_initializers {
                    state.scan_expr(init.expression());
                }
            }
        }
    }
    state.drain(
        checker,
        output,
        incremental,
        deferred,
        verified_upstream,
        true,
    )
}
