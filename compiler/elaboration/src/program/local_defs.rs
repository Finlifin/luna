//! Comptime-function-local nominal (`struct`, `enum`, `newtype`) and `impl`
//! declarations lowered under loose normalization via `PublishLocalDef` and
//! instantiated with concrete captures under ordinary normalization.
use super::*;
use crate::ptc::{Budget, Formula, Outcome};

/// Active concrete capture environment for one `prepare_local_def` instantiation.
#[derive(Clone, Default)]
pub(super) struct LocalDefInstantiation {
    /// Captured outer `LocalId -> (value_term, domain_type)`.
    pub(super) local_captures: BTreeMap<n::LocalId, (Term, Term)>,
    /// Preceding comptime-fn-local nominal templates mapped to their fresh nominal `Term`.
    pub(super) template_types: BTreeMap<OwnerId, Term>,
    /// Enclosing clause parameters captured as concrete terms.
    pub(super) clause_captures: BTreeMap<DeclarationId, Term>,
}

/// Dynamically published local `impl` artifacts accumulated during one
/// comptime invocation and committed transactionally on completion.
#[derive(Clone, Default)]
pub(in crate::program) struct PublishedLocalDefs {
    pub(in crate::program) functions: Vec<n::Function>,
    pub(in crate::program) implementations: Vec<n::Implementation>,
    pub(in crate::program) method_templates: Vec<(DeclarationId, OwnerId)>,
}

impl PublishedLocalDefs {
    pub(in crate::program) fn is_empty(&self) -> bool {
        self.functions.is_empty() && self.implementations.is_empty()
    }
}

/// Result of preparing a single `LocalDefBuildRequest` inside `Checker`.
pub(in crate::program) enum PreparedLocalDefPayload {
    Struct(n::Struct),
    Enum(n::Enum),
    Newtype(nir::newtypes::Newtype),
    Impl {
        functions: Vec<n::Function>,
        implementations: Vec<n::Implementation>,
        method_templates: Vec<(DeclarationId, OwnerId)>,
    },
}

/// Collect all owners whose package-level eager elaboration must be skipped
/// because they are `struct`, `enum`, `newtype`, or `impl` items lexically
/// nested inside a `comptime fn` (plus all of their member / nested items).
pub(super) fn collect_comptime_fn_local_owners(package: &hir::Package<'_>) -> BTreeSet<OwnerId> {
    let mut owners = BTreeSet::new();
    for (owner, info) in package.owners() {
        let item = info.node.expect_item();
        if matches!(
            item.kind,
            ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Newtype(..) | ItemKind::Impl(_)
        ) && has_comptime_fn_ancestor(package, owner)
        {
            owners.insert(owner);
        }
    }
    if owners.is_empty() {
        return owners;
    }
    // Transitive closure over impl/struct/enum members and nested lexical children.
    loop {
        let before = owners.len();
        let current: Vec<OwnerId> = owners.iter().copied().collect();
        for owner in current {
            if let Some(item) = package.item(owner) {
                match &item.kind {
                    ItemKind::Impl(def) => {
                        owners.extend(def.items.iter().copied());
                    }
                    ItemKind::Struct(def) => {
                        owners.extend(def.nested_items.iter().copied());
                    }
                    ItemKind::Enum(def) => {
                        owners.extend(def.nested_items.iter().copied());
                    }
                    _ => {}
                }
            }
        }
        for (candidate, _) in package.owners() {
            if owners.contains(&candidate) {
                continue;
            }
            let mut cursor = candidate;
            let mut seen = BTreeSet::new();
            while let Some(parent) = package.lexical_parents.get(&cursor).copied() {
                if !seen.insert(parent) {
                    break;
                }
                if owners.contains(&parent) {
                    owners.insert(candidate);
                    break;
                }
                cursor = parent;
            }
        }
        if owners.len() == before {
            break;
        }
    }
    owners
}

fn has_comptime_fn_ancestor(package: &hir::Package<'_>, mut owner: OwnerId) -> bool {
    let mut seen = BTreeSet::new();
    while let Some(parent) = package.lexical_parents.get(&owner).copied() {
        if !seen.insert(parent) {
            return false;
        }
        if let Some(item) = package.item(parent)
            && matches!(&item.kind, ItemKind::Fn(sig, _) if sig.modifiers.is_comptime)
        {
            return true;
        }
        owner = parent;
    }
    false
}

/// Deterministic, deduplicated free-capture collector for a comptime-fn-local item.
struct CaptureCollector<'a, 'h> {
    package: &'a hir::Package<'h>,
    package_identities: &'a BTreeMap<u32, u64>,
    bound_locals: BTreeSet<hir::HirId>,
    bound_clauses: BTreeSet<DeclarationId>,
    /// Deterministic insertion-order list of captured outer locals/params.
    captured_locals: Vec<n::LocalId>,
    captured_local_set: BTreeSet<n::LocalId>,
    /// Deterministic insertion-order list of referenced preceding local nominal templates.
    captured_templates: Vec<OwnerId>,
    captured_template_set: BTreeSet<OwnerId>,
    /// Deterministic insertion-order list of captured enclosing clause parameters.
    captured_clauses: Vec<DeclarationId>,
    captured_clause_set: BTreeSet<DeclarationId>,
    visited_owners: BTreeSet<OwnerId>,
    budget: usize,
}

impl<'a, 'h> CaptureCollector<'a, 'h> {
    fn new(package: &'a hir::Package<'h>, package_identities: &'a BTreeMap<u32, u64>) -> Self {
        Self {
            package,
            package_identities,
            bound_locals: BTreeSet::new(),
            bound_clauses: BTreeSet::new(),
            captured_locals: Vec::new(),
            captured_local_set: BTreeSet::new(),
            captured_templates: Vec::new(),
            captured_template_set: BTreeSet::new(),
            captured_clauses: Vec::new(),
            captured_clause_set: BTreeSet::new(),
            visited_owners: BTreeSet::new(),
            budget: 100_000,
        }
    }

    fn charge(&mut self, span: Span) -> Result<(), Error> {
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or_else(|| error(span, "local definition capture analysis budget exhausted"))?;
        Ok(())
    }

    fn record_local(&mut self, hir_id: hir::HirId) {
        if self.bound_locals.contains(&hir_id) {
            return;
        }
        let id = local(hir_id);
        if self.captured_local_set.insert(id) {
            self.captured_locals.push(id);
        }
    }

    fn record_clause(&mut self, def_id: hir::common::DefId) {
        let decl = DeclarationId {
            package: semantic_package(self.package_identities, def_id.pkg),
            local: def_id.index,
        };
        if self.bound_clauses.contains(&decl) {
            return;
        }
        if self.captured_clause_set.insert(decl) {
            self.captured_clauses.push(decl);
        }
    }

    fn record_def(&mut self, def_id: hir::common::DefId) {
        if let Some(owner) = self.package.definition_owner(def_id)
            && self.captured_template_set.insert(owner)
        {
            self.captured_templates.push(owner);
        }
    }

    fn bind_clause_params(&mut self, clauses: &[hir::clause::ClauseParam<'h>]) {
        for clause in clauses {
            if let Some(def_id) = clause.definition {
                let decl = DeclarationId {
                    package: semantic_package(self.package_identities, def_id.pkg),
                    local: def_id.index,
                };
                self.bound_clauses.insert(decl);
            }
            self.bound_locals.insert(clause.hir_id);
        }
    }

    fn bind_pattern(&mut self, pat: &hir::Pattern<'h>) {
        let mut stack = vec![pat];
        while let Some(pat) = stack.pop() {
            match &pat.kind {
                hir::PatternKind::Binding(_, _, sub) => {
                    self.bound_locals.insert(pat.hir_id);
                    if let Some(sub) = sub {
                        stack.push(sub);
                    }
                }
                hir::PatternKind::CodeSplice(_, outputs) => {
                    for output in outputs {
                        self.bound_locals.insert(output.hir_id);
                    }
                }
                hir::PatternKind::Then(first, _, next) => {
                    stack.push(first);
                    stack.push(next);
                }
                hir::PatternKind::Guard(inner, _)
                | hir::PatternKind::Projection(inner, _)
                | hir::PatternKind::OptionSome(inner)
                | hir::PatternKind::ErrorOk(inner)
                | hir::PatternKind::ErrorErr(inner)
                | hir::PatternKind::Typed(inner, _)
                | hir::PatternKind::Not(inner)
                | hir::PatternKind::Ref(inner) => stack.push(inner),
                hir::PatternKind::Tuple(items) | hir::PatternKind::Or(items) => {
                    stack.extend(items.iter());
                }
                hir::PatternKind::NormalForm(_, args) => {
                    for arg in *args {
                        stack.push(&arg.pattern);
                    }
                }
                hir::PatternKind::Struct(head, fields, _)
                | hir::PatternKind::AppStruct(head, fields) => {
                    stack.push(head);
                    for field in *fields {
                        stack.push(&field.pat);
                    }
                }
                hir::PatternKind::List(items, rest) => {
                    stack.extend(items.iter());
                    if let Some(rest) = rest {
                        stack.push(rest);
                    }
                }
                hir::PatternKind::AppTuple(head, items) => {
                    stack.push(head);
                    stack.extend(items.iter());
                }
                hir::PatternKind::Concat(left, right) => {
                    stack.push(left);
                    stack.push(right);
                }
                hir::PatternKind::BitVec { segments, .. } => {
                    for seg in segments {
                        if let hir::pattern::BitSegment::Typed { pattern, .. } = seg {
                            stack.push(pattern);
                        }
                    }
                }
                hir::PatternKind::Async(inner) => stack.push(inner),
                hir::PatternKind::Wild
                | hir::PatternKind::Const(_)
                | hir::PatternKind::Comptime(_)
                | hir::PatternKind::OptionNull
                | hir::PatternKind::Range(..)
                | hir::PatternKind::Invalid => {}
            }
        }
    }

    fn walk_pattern_exprs(&mut self, pat: &hir::Pattern<'h>) -> Result<(), Error> {
        self.charge(pat.span)?;
        match &pat.kind {
            hir::PatternKind::CodeSplice(expr, _) => self.walk_expr(expr)?,
            hir::PatternKind::Then(first, value, next) => {
                self.walk_pattern_exprs(first)?;
                self.walk_expr(value)?;
                self.walk_pattern_exprs(next)?;
            }
            hir::PatternKind::Guard(inner, guard) => {
                self.walk_pattern_exprs(inner)?;
                self.walk_expr(guard)?;
            }
            hir::PatternKind::Projection(inner, _)
            | hir::PatternKind::OptionSome(inner)
            | hir::PatternKind::ErrorOk(inner)
            | hir::PatternKind::ErrorErr(inner)
            | hir::PatternKind::Not(inner)
            | hir::PatternKind::Ref(inner) => self.walk_pattern_exprs(inner)?,
            hir::PatternKind::Binding(_, _, sub) => {
                if let Some(sub) = sub {
                    self.walk_pattern_exprs(sub)?;
                }
            }
            hir::PatternKind::Const(expr) | hir::PatternKind::Comptime(expr) => {
                self.walk_expr(expr)?;
            }
            hir::PatternKind::Typed(inner, ty) => {
                self.walk_pattern_exprs(inner)?;
                self.walk_expr(ty)?;
            }
            hir::PatternKind::Tuple(items) | hir::PatternKind::Or(items) => {
                for item in *items {
                    self.walk_pattern_exprs(item)?;
                }
            }
            hir::PatternKind::NormalForm(head, args) => {
                self.walk_expr(head)?;
                for arg in *args {
                    self.walk_pattern_exprs(&arg.pattern)?;
                }
            }
            hir::PatternKind::Struct(head, fields, _)
            | hir::PatternKind::AppStruct(head, fields) => {
                self.walk_pattern_exprs(head)?;
                for field in *fields {
                    self.walk_pattern_exprs(&field.pat)?;
                }
            }
            hir::PatternKind::List(items, rest) => {
                for item in *items {
                    self.walk_pattern_exprs(item)?;
                }
                if let Some(rest) = rest {
                    self.walk_pattern_exprs(rest)?;
                }
            }
            hir::PatternKind::AppTuple(head, items) => {
                self.walk_pattern_exprs(head)?;
                for item in *items {
                    self.walk_pattern_exprs(item)?;
                }
            }
            hir::PatternKind::Concat(left, right) => {
                self.walk_pattern_exprs(left)?;
                self.walk_pattern_exprs(right)?;
            }
            hir::PatternKind::Range(start, end, _) => {
                if let Some(start) = start {
                    self.walk_expr(start)?;
                }
                if let Some(end) = end {
                    self.walk_expr(end)?;
                }
            }
            hir::PatternKind::BitVec { segments, .. } => {
                for seg in segments {
                    match seg {
                        hir::pattern::BitSegment::Literal { .. } => {}
                        hir::pattern::BitSegment::Typed { pattern, ty } => {
                            self.walk_pattern_exprs(pattern)?;
                            self.walk_expr(ty)?;
                        }
                        hir::pattern::BitSegment::Computed(expr) => {
                            self.walk_expr(expr)?;
                        }
                    }
                }
            }
            hir::PatternKind::Async(inner) => self.walk_pattern_exprs(inner)?,
            hir::PatternKind::Wild
            | hir::PatternKind::OptionNull
            | hir::PatternKind::Invalid => {}
        }
        Ok(())
    }

    fn walk_clauses(
        &mut self,
        params: &[hir::clause::ClauseParam<'h>],
        constraints: &[hir::clause::ClauseConstraint<'h>],
    ) -> Result<(), Error> {
        self.bind_clause_params(params);
        for param in params {
            self.charge(param.span)?;
            match param.kind.unquoted() {
                hir::clause::ClauseParamKind::Type(_) => {}
                hir::clause::ClauseParamKind::Positional(_, ty)
                | hir::clause::ClauseParamKind::TraitBound(_, ty)
                | hir::clause::ClauseParamKind::Varadic(_, ty) => self.walk_expr(ty)?,
                hir::clause::ClauseParamKind::Optional(_, ty, default) => {
                    self.walk_expr(ty)?;
                    self.walk_expr(default)?;
                }
                hir::clause::ClauseParamKind::Quote(_) => {}
            }
        }
        for constraint in constraints {
            self.charge(constraint.span)?;
            match constraint.kind {
                hir::clause::ClauseConstraintKind::Requires(e)
                | hir::clause::ClauseConstraintKind::Ensures(e)
                | hir::clause::ClauseConstraintKind::Decreases(e) => self.walk_expr(e)?,
                hir::clause::ClauseConstraintKind::Outcome(outcome) => match outcome {
                    hir::OutcomeExpr::Unconditional(e) => self.walk_expr(e)?,
                    hir::OutcomeExpr::Cases(cases) => {
                        for case in cases {
                            if let Some(cond) = case.condition {
                                self.walk_expr(cond)?;
                            }
                            self.walk_expr(case.effect)?;
                        }
                    }
                },
            }
        }
        Ok(())
    }

    fn walk_ty_param(&mut self, param: &hir::common::TyParam<'h>) -> Result<(), Error> {
        self.charge(param.span)?;
        match &param.kind {
            TyParamKind::Itself { .. } => {}
            TyParamKind::Positional(ty)
            | TyParamKind::Varadic(_, ty)
            | TyParamKind::PositionalDependencyCatched(_, ty) => {
                self.walk_expr(ty)?;
            }
            TyParamKind::Optional(_, ty, default) => {
                self.walk_expr(ty)?;
                self.walk_expr(default)?;
            }
            TyParamKind::Case(pat) => {
                self.bind_pattern(pat);
                self.walk_pattern_exprs(pat)?;
            }
        }
        Ok(())
    }

    fn walk_fn_sig(&mut self, sig: &hir::item::FnSig<'h>) -> Result<(), Error> {
        self.walk_clauses(sig.clause_params, sig.clause_constraints)?;
        for param in sig.params {
            self.bound_locals.insert(param.hir_id);
        }
        if let Some(ret) = sig.return_binding {
            self.bound_locals.insert(ret);
        }
        for param in sig.params {
            self.walk_ty_param(&param.ty)?;
        }
        if let Some(ret_ty) = sig.return_ty {
            self.walk_expr(ret_ty)?;
        }
        Ok(())
    }

    fn walk_fields(&mut self, fields: &[hir::item::FieldDef<'h>]) -> Result<(), Error> {
        for field in fields {
            self.charge(field.span)?;
            self.walk_expr(field.ty)?;
            if let Some(default) = field.default {
                self.walk_expr(default)?;
            }
        }
        Ok(())
    }

    fn walk_variants(&mut self, variants: &[hir::item::Variant<'h>]) -> Result<(), Error> {
        for variant in variants {
            self.charge(variant.span)?;
            match &variant.kind {
                hir::item::VariantKind::Unit => {}
                hir::item::VariantKind::Pattern(pat) => {
                    self.bind_pattern(pat);
                    self.walk_pattern_exprs(pat)?;
                }
                hir::item::VariantKind::Const(expr) => self.walk_expr(expr)?,
                hir::item::VariantKind::Tuple(types) => {
                    for ty in *types {
                        self.walk_expr(ty)?;
                    }
                }
                hir::item::VariantKind::Struct(fields) => self.walk_fields(fields)?,
                hir::item::VariantKind::SubEnum(sub) => self.walk_variants(sub)?,
            }
        }
        Ok(())
    }

    fn walk_owner(&mut self, owner: OwnerId) -> Result<(), Error> {
        if !self.visited_owners.insert(owner) {
            return Ok(());
        }
        let Some(item) = self.package.item(owner) else {
            return Ok(());
        };
        self.charge(item.span)?;
        match &item.kind {
            ItemKind::Struct(def) => {
                self.walk_clauses(def.clause_params, def.clause_constraints)?;
                self.walk_fields(def.fields)?;
                for &nested in &def.nested_items {
                    self.walk_owner(nested)?;
                }
            }
            ItemKind::Enum(def) => {
                self.walk_clauses(def.clause_params, def.clause_constraints)?;
                for cfg in &def.configurations {
                    self.walk_expr(cfg.value)?;
                }
                self.walk_variants(def.variants)?;
                for &nested in &def.nested_items {
                    self.walk_owner(nested)?;
                }
            }
            ItemKind::Newtype(inner, params, constraints)
            | ItemKind::TypeAlias(inner, params, constraints) => {
                self.walk_clauses(params, constraints)?;
                self.walk_expr(inner)?;
            }
            ItemKind::Impl(def) => {
                self.walk_clauses(def.clause_params, def.clause_constraints)?;
                self.walk_expr(def.self_ty)?;
                if let Some(trait_ref) = def.trait_ref {
                    self.walk_expr(trait_ref)?;
                }
                if let Some(gen_trait) = def.generation_trait {
                    self.walk_expr(gen_trait)?;
                }
                for &member in &def.items {
                    self.walk_owner(member)?;
                }
            }
            ItemKind::Fn(sig, body) | ItemKind::Case(sig, body) => {
                self.walk_fn_sig(sig)?;
                self.walk_body(*body)?;
            }
            ItemKind::FnDeclaration(sig) | ItemKind::Effect(sig, _) => {
                self.walk_fn_sig(sig)?;
            }
            ItemKind::Const(ty, value) => {
                self.walk_expr(ty)?;
                self.walk_expr(value)?;
            }
            ItemKind::Static(ty, value) => {
                self.walk_expr(ty)?;
                if let Some(value) = value {
                    self.walk_expr(value)?;
                }
            }
            ItemKind::Associated(def) => {
                self.walk_clauses(def.clause_params, def.clause_constraints)?;
                for param in def.parameters {
                    self.bound_locals.insert(param.hir_id);
                    self.walk_ty_param(&param.ty)?;
                }
                self.walk_expr(def.ty)?;
                if let Some(default) = def.default {
                    self.walk_expr(default)?;
                }
            }
            ItemKind::Trait(def) => {
                self.walk_clauses(def.clause_params, def.clause_constraints)?;
                if let Some(super_traits) = def.super_traits {
                    self.walk_expr(super_traits)?;
                }
                for &member in &def.items {
                    self.walk_owner(member)?;
                }
            }
            ItemKind::Use(_)
            | ItemKind::ImplUse(_)
            | ItemKind::Mod(_)
            | ItemKind::EffectGroup(_)
            | ItemKind::Deriver(_)
            | ItemKind::Derive(_)
            | ItemKind::FunctionTemplateInstance { .. }
            | ItemKind::TestTemplateInstance { .. }
            | ItemKind::Invalid => {}
        }
        Ok(())
    }

    fn walk_body(&mut self, body_id: hir::BodyId) -> Result<(), Error> {
        let Some(body) = self.package.body(body_id) else {
            return Ok(());
        };
        for param in body.params {
            self.bound_locals.insert(param.hir_id);
        }
        self.walk_expr(body.value)
    }

    fn walk_block(&mut self, block: &hir::Block<'h>) -> Result<(), Error> {
        self.charge(block.span)?;
        for stmt in block.stmts {
            self.walk_expr(stmt)?;
        }
        if let Some(expr) = block.expr {
            self.walk_expr(expr)?;
        }
        Ok(())
    }

    fn walk_args(&mut self, args: &[Arg<'h>]) -> Result<(), Error> {
        for arg in args {
            match arg {
                Arg::Positional(e)
                | Arg::Named(_, e)
                | Arg::Expand(e)
                | Arg::Implicit(e)
                | Arg::PostLambda(e) => self.walk_expr(e)?,
            }
        }
        Ok(())
    }

    fn walk_arm(&mut self, arm: &hir::PatternArm<'h>) -> Result<(), Error> {
        self.charge(arm.span)?;
        self.bind_pattern(&arm.pat);
        self.walk_pattern_exprs(&arm.pat)?;
        if let Some(guard) = arm.guard {
            self.walk_expr(guard)?;
        }
        self.walk_expr(arm.body)
    }

    fn walk_expr(&mut self, expr: &Expr<'h>) -> Result<(), Error> {
        self.charge(expr.span)?;
        match &expr.kind {
            H::ResolvedLocal(_, hir_id) | H::ResolvedFnParam(_, hir_id) => {
                self.record_local(*hir_id);
            }
            H::ResolvedClauseParam(_, def_id) => {
                self.record_clause(*def_id);
            }
            H::ResolvedDef { def_id, .. } => {
                self.record_def(*def_id);
            }
            H::Item(nested_owner) => {
                self.walk_owner(*nested_owner)?;
            }
            H::Let(decl) => {
                if let Some(ty) = decl.ty {
                    self.walk_expr(ty)?;
                }
                if let Some(init) = decl.init {
                    self.walk_expr(init)?;
                }
                self.bind_pattern(&decl.pattern);
                self.walk_pattern_exprs(&decl.pattern)?;
                if let Some(guard) = decl.guard {
                    self.walk_expr(guard)?;
                }
                if let Some(otherwise) = decl.otherwise {
                    self.walk_expr(otherwise)?;
                }
            }
            H::Block(block)
            | H::UnsafeBlock(block)
            | H::ComptimeBlock(block)
            | H::Loop(block) => {
                self.walk_block(block)?;
            }
            H::If(cond, then_block, else_expr) => {
                self.walk_expr(cond)?;
                self.walk_block(then_block)?;
                if let Some(else_expr) = else_expr {
                    self.walk_expr(else_expr)?;
                }
            }
            H::When(arms) => {
                for arm in *arms {
                    if let Some(cond) = arm.cond {
                        self.walk_expr(cond)?;
                    }
                    self.walk_expr(arm.body)?;
                }
            }
            H::Match(scrutinee, arms) | H::EffectHandle(scrutinee, arms) => {
                self.walk_expr(scrutinee)?;
                for arm in *arms {
                    self.walk_arm(arm)?;
                }
            }
            H::ErrorHandle {
                value,
                before,
                arms,
                after,
            } => {
                self.walk_expr(value)?;
                if let Some(arm) = before {
                    self.walk_arm(arm)?;
                }
                for arm in *arms {
                    self.walk_arm(arm)?;
                }
                if let Some(arm) = after {
                    self.walk_arm(arm)?;
                }
            }
            H::For {
                pat,
                guard,
                iter,
                body,
                ..
            } => {
                self.walk_expr(iter)?;
                self.bind_pattern(pat);
                self.walk_pattern_exprs(pat)?;
                if let Some(guard) = guard {
                    self.walk_expr(guard)?;
                }
                self.walk_block(body)?;
            }
            H::InlineFor {
                pat, iter, body, ..
            } => {
                self.walk_expr(iter)?;
                self.bind_pattern(pat);
                self.walk_pattern_exprs(pat)?;
                self.walk_expr(body)?;
            }
            H::InlineIf {
                cond,
                then_expr,
                else_expr,
            } => {
                self.walk_expr(cond)?;
                self.walk_expr(then_expr)?;
                if let Some(else_expr) = else_expr {
                    self.walk_expr(else_expr)?;
                }
            }
            H::InlineMatch(arms) => {
                for arm in *arms {
                    self.walk_arm(arm)?;
                }
            }
            H::Closure(params, ret_ty, body) => {
                for param in *params {
                    self.bound_locals.insert(param.hir_id);
                    self.bind_pattern(&param.pat);
                    if let Some(ty) = param.ty {
                        self.walk_expr(ty)?;
                    }
                    self.walk_pattern_exprs(&param.pat)?;
                }
                if let Some(ret_ty) = ret_ty {
                    self.walk_expr(ret_ty)?;
                }
                self.walk_body(*body)?;
            }
            H::PostLambdaBody(body) => self.walk_body(*body)?,
            H::Index(base, args)
            | H::Application(base, args)
            | H::ExtendedApplication(base, args)
            | H::NFApplication(base, args) => {
                self.walk_expr(base)?;
                self.walk_args(args)?;
            }
            H::CollectedProperties(fields) => {
                for field in *fields {
                    self.walk_expr(field.expr)?;
                }
            }
            H::Object(entries) => {
                for entry in entries {
                    match entry {
                        hir::expr::ObjectEntry::Value(e) => self.walk_expr(e)?,
                        hir::expr::ObjectEntry::Property(f) => self.walk_expr(f.expr)?,
                    }
                }
            }
            H::Tuple(items) | H::List(items) => {
                for item in *items {
                    self.walk_expr(item)?;
                }
            }
            H::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.walk_expr(start)?;
                }
                if let Some(end) = end {
                    self.walk_expr(end)?;
                }
            }
            H::Binary(_, a, b)
            | H::Assign(a, b)
            | H::AssignOp(_, a, b)
            | H::HandlerApplication(a, b)
            | H::Cast(a, b)
            | H::DynCast(a, b)
            | H::TyClosure(a, b)
            | H::TyFnArrow(a, b)
            | H::ErrorQualifiedType(a, b)
            | H::EffectQualifiedType(a, b)
            | H::TraitBound(a, b)
            | H::RefinedType {
                requirement: a,
                base: b,
            } => {
                self.walk_expr(a)?;
                self.walk_expr(b)?;
            }
            H::Unary(_, a)
            | H::ConstantObjectEntry(a, _)
            | H::LiteralConversion { literal: a, .. }
            | H::TacticArgument(a)
            | H::EffectRequest(a)
            | H::Await(a)
            | H::Assumes(a)
            | H::Asserts(a)
            | H::Invariant(a)
            | H::Decreases(a)
            | H::Defer(a)
            | H::InlineControl(a)
            | H::OptionPropagate(a)
            | H::Projection(a, _)
            | H::Ref(a)
            | H::Deref(a)
            | H::ErrorNew(a)
            | H::ErrorPropagate(a)
            | H::Semi(a)
            | H::TyPtr(a)
            | H::TyOptional(a)
            | H::TyTraitObject(a)
            | H::LiftType(a)
            | H::TakeOld(a)
            | H::TakeCell(a)
            | H::TakeBitVec(a)
            | H::TakeTagName(a)
            | H::TakeAttribute(a)
            | H::TakeIntrinsic(a)
            | H::TakeTupleEnumerate(a)
            | H::TakeTupleIndexed(a)
            | H::TypeOf(a)
            | H::MultiDeref(a) => self.walk_expr(a)?,
            H::Return(opt) | H::Resume(opt) => {
                if let Some(a) = opt {
                    self.walk_expr(a)?;
                }
            }
            H::CodeQuote(e, subs) | H::CodeSplice(e, subs) => {
                self.walk_expr(e)?;
                for sub in subs {
                    self.walk_expr(sub.binding)?;
                }
            }
            H::CodePatternQuote(pat, subs) => {
                self.bind_pattern(pat);
                self.walk_pattern_exprs(pat)?;
                for sub in subs {
                    self.walk_expr(sub.binding)?;
                }
            }
            H::ContextualExprType(bindings, ty) | H::ContextualPatternType(ty, bindings) => {
                for binding in bindings {
                    self.bound_locals.insert(binding.hir_id);
                    self.walk_expr(binding.ty)?;
                    if let Some(default) = binding.default {
                        self.walk_expr(default)?;
                    }
                }
                self.walk_expr(ty)?;
            }
            H::TyClosureEnvironment(bindings) => {
                for binding in *bindings {
                    self.walk_expr(binding.ty)?;
                    if let Some(val) = binding.value {
                        self.walk_expr(val)?;
                    }
                }
            }
            H::TyFn(params)
            | H::TyComptimeFn(params)
            | H::TyModifiedFn(_, params)
            | H::TyNFFn(params) => {
                for param in *params {
                    self.walk_ty_param(param)?;
                }
            }
            H::TakeRefCell { target, range } => {
                self.walk_expr(target)?;
                if let Some(range) = range {
                    self.walk_expr(range)?;
                }
            }
            H::ReachabilityQualifiedType { targets, inner } => {
                for target in *targets {
                    self.walk_expr(target)?;
                }
                self.walk_expr(inner)?;
            }
            H::DeliveredType(_)
            | H::Lit(_)
            | H::Path(_)
            | H::UnresolvedIdent(_)
            | H::TacticParameter(_)
            | H::ResolvedLoopLabel(..)
            | H::SelfValue
            | H::RefinementSubject
            | H::Break(_)
            | H::BreakTo(_)
            | H::Continue(_)
            | H::ContinueTo(_)
            | H::Undefined
            | H::Null
            | H::Unit
            | H::TyPlaceholder
            | H::TyNoReturn
            | H::TyVoid
            | H::TyAny
            | H::TyType
            | H::TySelf
            | H::TermTypedWith
            | H::LambdaBound
            | H::TermTraitBound
            | H::Implication
            | H::Subtype
            | H::Forall
            | H::Exist
            | H::Builtin(_)
            | H::Invalid => {}
        }
        Ok(())
    }
}

/// Temporarily overlays in-flight definitions created earlier in the same
/// comptime invocation onto `Checker`, and guarantees clean restoration on drop
/// (rollback on error or when returning before the outer invocation commits).
struct OverlayGuard {
    added_structs: Vec<DeclarationId>,
    added_enums: Vec<DeclarationId>,
    added_newtypes: Vec<DeclarationId>,
    saved_declared_theory: crate::ptc::Context,
    saved_context: crate::ptc::Context,
    saved_param_domains: BTreeMap<DeclarationId, Term>,
    saved_runtime_domains: BTreeMap<nir::RuntimeId, Term>,
    saved_checked_impls_len: usize,
    saved_impl_positions: BTreeMap<DeclarationId, usize>,
    saved_generated_checkpoint: generated_functions::Checkpoint,
    saved_published_method_templates: Vec<DeclarationId>,
    saved_interfaces_ready: bool,
}

impl Checker<'_, '_> {
    pub(super) fn local_def_capture(&self, id: n::LocalId) -> Option<&(Term, Term)> {
        self.local_def_instantiations
            .iter()
            .rev()
            .find_map(|inst| inst.local_captures.get(&id))
    }

    pub(super) fn local_def_template_type(&self, owner: OwnerId) -> Option<&Term> {
        self.local_def_instantiations
            .iter()
            .rev()
            .find_map(|inst| inst.template_types.get(&owner))
    }

    /// Lower `H::Item(owner)` inside a `comptime fn` body when `owner` is a
    /// comptime-fn-local `Struct`, `Enum`, `Newtype`, or `Impl`.
    pub(super) fn lower_comptime_local_item(
        &mut self,
        expr: &Expr<'_>,
        owner: OwnerId,
    ) -> Result<Option<(Term, K)>, Error> {
        if !self.comptime_fn_local_owners.contains(&owner) {
            return Ok(None);
        }
        let item = self
            .package
            .item(owner)
            .ok_or_else(|| error(expr.span, "block declaration refers to a missing owner"))?;
        let is_nominal = matches!(
            item.kind,
            ItemKind::Struct(_) | ItemKind::Enum(_) | ItemKind::Newtype(..)
        );
        let is_impl = matches!(item.kind, ItemKind::Impl(_));
        if !is_nominal && !is_impl {
            return Ok(None);
        }
        let mut collector = CaptureCollector::new(self.package, &self.package_identities);
        collector.walk_owner(owner)?;
        let CaptureCollector {
            captured_locals,
            captured_templates,
            captured_clauses,
            ..
        } = collector;

        let mut captures: Vec<(n::LocalId, n::Expr)> = Vec::new();
        let mut seen_capture_ids = BTreeSet::new();

        // 1. Captured outer locals & function params.
        for cap_id in captured_locals {
            let ty = self
                .locals
                .get(&cap_id)
                .cloned()
                .or_else(|| self.signature_comptime_input(cap_id).map(|(_, ty)| ty));
            let Some(ty) = ty else {
                continue;
            };
            if !seen_capture_ids.insert(cap_id) {
                continue;
            }
            self.local_def_capture_types.insert(cap_id, ty.clone());
            self.capture_local_for_publish(cap_id, &ty);
            captures.push((
                cap_id,
                n::Expr {
                    source: source(expr.span),
                    ty,
                    kind: K::Local(cap_id),
                },
            ));
        }

        // 2. Referenced preceding local nominal types (`struct Pair`, etc.).
        for template_owner in captured_templates {
            if let Some(&local_id) = self.local_type_bindings.get(&template_owner) {
                if !seen_capture_ids.insert(local_id) {
                    continue;
                }
                let ty = p(P::Type);
                self.local_def_capture_types.insert(local_id, ty.clone());
                self.capture_local_for_publish(local_id, &ty);
                captures.push((
                    local_id,
                    n::Expr {
                        source: source(expr.span),
                        ty,
                        kind: K::Local(local_id),
                    },
                ));
            }
        }

        // 3. Captured enclosing clause parameters (e.g., `comptime fn F() where T`).
        for clause_decl in captured_clauses {
            let is_enclosing = self
                .signature_owner
                .and_then(|enclosing| self.type_parameters.get(&enclosing))
                .is_some_and(|params| params.contains(&clause_decl));
            if !is_enclosing {
                continue;
            }
            let cap_id =
                if let Some(&existing) = self.local_def_clause_capture_locals.get(&clause_decl) {
                    existing
                } else {
                    let index = self.next_temporary_binding;
                    self.next_temporary_binding = index.checked_add(1).ok_or_else(|| {
                        error(expr.span, "local definition capture binding limit exceeded")
                    })?;
                    let id = n::LocalId {
                        owner: u32::MAX,
                        index,
                    };
                    self.local_def_clause_capture_locals.insert(clause_decl, id);
                    self.local_def_clause_captures.insert(id, clause_decl);
                    id
                };
            if !seen_capture_ids.insert(cap_id) {
                continue;
            }
            let domain = self
                .trait_input_domain(clause_decl)
                .unwrap_or_else(|| p(P::Type));
            let sort = Sort::of_comptime_domain(&domain);
            let kind = if domain == p(P::Type) {
                K::TypeValue(Term::Rigid {
                    declaration: clause_decl,
                    sort,
                })
            } else {
                K::ComptimeValue(Term::Rigid {
                    declaration: clause_decl,
                    sort,
                })
            };
            self.local_def_capture_types.insert(cap_id, domain.clone());
            captures.push((
                cap_id,
                n::Expr {
                    source: source(expr.span),
                    ty: domain,
                    kind,
                },
            ));
        }

        let template_decl = declaration(self.package, &self.package_identities, owner);
        if is_nominal {
            let index = self.next_temporary_binding;
            self.next_temporary_binding = index
                .checked_add(1)
                .ok_or_else(|| error(expr.span, "local definition binding limit exceeded"))?;
            let local_id = n::LocalId {
                owner: u32::MAX,
                index,
            };
            self.locals.insert(local_id, p(P::Type));
            self.immutable.insert(local_id);
            self.local_type_bindings.insert(owner, local_id);
            self.local_def_template_bindings.insert(local_id, owner);
            self.local_def_capture_types.insert(local_id, p(P::Type));
            let publish = n::Expr {
                source: source(expr.span),
                ty: p(P::Type),
                kind: K::PublishLocalDef {
                    template: template_decl,
                    captures,
                },
            };
            Ok(Some((
                p(P::Void),
                K::Let {
                    binding: local_id,
                    value: Box::new(publish),
                },
            )))
        } else {
            Ok(Some((
                p(P::Void),
                K::PublishLocalDef {
                    template: template_decl,
                    captures,
                },
            )))
        }
    }

    fn capture_local_for_publish(&mut self, binding: n::LocalId, ty: &Term) {
        for frame in &mut self.captures {
            if frame.outer.contains(&binding)
                && !frame
                    .values
                    .iter()
                    .any(|capture| capture.binding == binding)
            {
                frame.values.push(n::Capture {
                    value: None,
                    binding,
                    ty: ty.clone(),
                });
            }
        }
    }

    /// Install an in-flight overlay of definitions committed earlier in the
    /// current comptime invocation so `prepare_local_def` can see them.
    fn install_local_def_overlay(
        &mut self,
        in_flight_nominals: &crate::definitions::PublishedDefinitions,
        in_flight_locals: &PublishedLocalDefs,
        span: Span,
    ) -> Result<OverlayGuard, Error> {
        let mut guard = OverlayGuard {
            added_structs: Vec::new(),
            added_enums: Vec::new(),
            added_newtypes: Vec::new(),
            saved_declared_theory: self.declared_theory.clone(),
            saved_context: self.context.clone(),
            saved_param_domains: self.implementation_index.parameter_domains().clone(),
            saved_runtime_domains: self.implementation_index.runtime_domains().clone(),
            saved_checked_impls_len: self.checked_implementations.len(),
            saved_impl_positions: (*self.implementation_positions).clone(),
            saved_generated_checkpoint: self.generated_functions.checkpoint(),
            saved_published_method_templates: Vec::new(),
            saved_interfaces_ready: self.interfaces_ready,
        };
        use nir::normal_forms::NominalValueDeclaration as Nominal;
        for batch in &in_flight_nominals.structs {
            for def in batch.iter() {
                if !self.structs.contains_key(&def.declaration) {
                    self.declared_theory
                        .admit_checked_nominal(Nominal::Struct(def));
                    self.context.admit_checked_nominal(Nominal::Struct(def));
                    self.structs.insert(def.declaration, def.clone());
                    guard.added_structs.push(def.declaration);
                }
            }
        }
        for batch in &in_flight_nominals.enums {
            for def in batch.iter() {
                if !self.enums.contains_key(&def.declaration) {
                    self.declared_theory
                        .admit_checked_nominal(Nominal::Enum(def));
                    self.context.admit_checked_nominal(Nominal::Enum(def));
                    self.enums.insert(def.declaration, def.clone());
                    guard.added_enums.push(def.declaration);
                }
            }
        }
        for batch in &in_flight_nominals.newtypes {
            for def in batch.iter() {
                if !self.newtypes.contains_key(&def.declaration) {
                    self.declared_theory
                        .admit_checked_nominal(Nominal::Newtype(def));
                    self.context.admit_checked_nominal(Nominal::Newtype(def));
                    self.newtypes.insert(def.declaration, def.clone());
                    guard.added_newtypes.push(def.declaration);
                }
            }
        }
        let structs = self.structs.values_snapshot();
        let enums = self.enums.values_snapshot();
        let newtypes = self.newtypes.values_snapshot();
        self.implementation_index.set_nominal_layouts(
            structs.clone(),
            enums.clone(),
            newtypes.clone(),
        );
        self.inherent_index
            .set_nominal_layouts(structs, enums, newtypes);
        for function in &in_flight_locals.functions {
            if self
                .generated_functions
                .body(function.declaration)
                .is_none()
            {
                self.generated_functions.publish(function.clone());
            }
        }
        for &(decl, owner) in &in_flight_locals.method_templates {
            if self
                .published_local_method_templates
                .insert(decl, owner)
                .is_none()
            {
                guard.saved_published_method_templates.push(decl);
            }
        }
        for implementation in &in_flight_locals.implementations {
            self.register_single_local_implementation(implementation, span)?;
        }
        Ok(guard)
    }

    fn restore_local_def_overlay(&mut self, guard: OverlayGuard) {
        let had_added_impls = self.checked_implementations.len() > guard.saved_checked_impls_len;
        let had_added_nominals = !guard.added_structs.is_empty()
            || !guard.added_enums.is_empty()
            || !guard.added_newtypes.is_empty();
        for id in guard.added_structs {
            self.structs.remove(&id);
        }
        for id in guard.added_enums {
            self.enums.remove(&id);
        }
        for id in guard.added_newtypes {
            self.newtypes.remove(&id);
        }
        self.declared_theory = guard.saved_declared_theory;
        self.context = guard.saved_context;
        self.checked_implementations
            .truncate(guard.saved_checked_impls_len);
        *self.implementation_positions = guard.saved_impl_positions;
        self.generated_functions
            .rollback(guard.saved_generated_checkpoint);
        for id in guard.saved_published_method_templates {
            self.published_local_method_templates.remove(&id);
        }
        self.interfaces_ready = guard.saved_interfaces_ready;
        if had_added_impls {
            // Rebuild indices cleanly from the restored `checked_implementations`.
            let mut impl_index = crate::implementation::Index::for_builtin_packages(
                self.target,
                self.protocols
                    .builtin_implementation_packages
                    .iter()
                    .copied(),
            );
            let mut inh_index = crate::implementation::InherentIndex::for_builtin_packages(
                self.target,
                self.protocols
                    .builtin_implementation_packages
                    .iter()
                    .copied(),
            );
            for (id, domain) in &guard.saved_param_domains {
                let _ = impl_index.register_parameter_domain(*id, domain.clone());
                let _ = inh_index.register_parameter_domain(*id, domain.clone());
            }
            for (id, domain) in &guard.saved_runtime_domains {
                let _ = impl_index.register_runtime_domain(*id, domain.clone());
                let _ = inh_index.register_runtime_domain(*id, domain.clone());
            }
            let normal_forms = self.normal_form_metadata();
            let normal_form_results = self.normal_form_results();
            impl_index.set_normal_form_metadata(normal_forms.clone());
            impl_index.set_normal_form_results(normal_form_results.clone());
            inh_index.set_normal_form_metadata(normal_forms);
            inh_index.set_normal_form_results(normal_form_results);
            let structs = self.structs.values_snapshot();
            let enums = self.enums.values_snapshot();
            let newtypes = self.newtypes.values_snapshot();
            impl_index.set_nominal_layouts(structs.clone(), enums.clone(), newtypes.clone());
            inh_index.set_nominal_layouts(structs, enums, newtypes);
            for implementation in &self.checked_implementations {
                if let Some(named) = self.named_implementations.get(&implementation.declaration) {
                    let head = crate::implementation::ImplementationHead {
                        parameter_types: implementation.parameter_types.clone(),
                        declaration: implementation.declaration,
                        interface: implementation.interface,
                        subject: implementation.subject.clone(),
                        type_parameters: implementation.type_parameters.clone(),
                        interface_arguments: implementation.interface_arguments.clone(),
                        requirements: implementation.requirements.clone(),
                    };
                    let _ = impl_index.insert_named(named.name.clone(), head, Budget::default());
                    continue;
                }
                if let Some(interface) = implementation.interface {
                    let head = crate::implementation::ImplementationHead {
                        parameter_types: implementation.parameter_types.clone(),
                        declaration: implementation.declaration,
                        interface: Some(interface),
                        subject: implementation.subject.clone(),
                        type_parameters: implementation.type_parameters.clone(),
                        interface_arguments: implementation.interface_arguments.clone(),
                        requirements: implementation.requirements.clone(),
                    };
                    if implementation.phases.runtime {
                        let _ = impl_index.insert_phase(
                            head.clone(),
                            hir::ImplementationPhase::Runtime,
                            Budget::default(),
                        );
                    }
                    if implementation.phases.comptime {
                        let _ = impl_index.insert_phase(
                            head,
                            hir::ImplementationPhase::Comptime,
                            Budget::default(),
                        );
                    }
                } else {
                    let head = crate::implementation::InherentHead {
                        parameter_types: implementation.parameter_types.clone(),
                        declaration: implementation.declaration,
                        subject: implementation.subject.clone(),
                        type_parameters: implementation.type_parameters.clone(),
                        requirements: implementation.requirements.clone(),
                        members: implementation
                            .methods
                            .iter()
                            .map(|(name, _)| name.clone())
                            .collect(),
                    };
                    let _ = inh_index.insert(head, Budget::default());
                }
            }
            self.implementation_index = impl_index;
            self.inherent_index = inh_index;
        } else if had_added_nominals {
            let structs = self.structs.values_snapshot();
            let enums = self.enums.values_snapshot();
            let newtypes = self.newtypes.values_snapshot();
            self.implementation_index.set_nominal_layouts(
                structs.clone(),
                enums.clone(),
                newtypes.clone(),
            );
            self.inherent_index
                .set_nominal_layouts(structs, enums, newtypes);
        }
    }

    /// Install a dynamically published `n::Implementation` into `checked_implementations`,
    /// `implementation_positions`, and `implementation_index` / `inherent_index`
    /// (enforcing ownership and incremental coherence).
    pub(in crate::program) fn register_single_local_implementation(
        &mut self,
        implementation: &n::Implementation,
        span: Span,
    ) -> Result<(), Error> {
        if self
            .implementation_positions
            .contains_key(&implementation.declaration)
        {
            return Ok(());
        }
        let normal_forms = self.normal_form_metadata();
        let normal_form_results = self.normal_form_results();
        self.implementation_index
            .set_normal_form_metadata(normal_forms.clone());
        self.implementation_index
            .set_normal_form_results(normal_form_results.clone());
        self.inherent_index.set_normal_form_metadata(normal_forms);
        self.inherent_index
            .set_normal_form_results(normal_form_results);
        let structs = self.structs.values_snapshot();
        let enums = self.enums.values_snapshot();
        let newtypes = self.newtypes.values_snapshot();
        self.implementation_index.set_nominal_layouts(
            structs.clone(),
            enums.clone(),
            newtypes.clone(),
        );
        self.inherent_index
            .set_nominal_layouts(structs, enums, newtypes);
        if let Some(interface) = implementation.interface {
            let head = crate::implementation::ImplementationHead {
                parameter_types: implementation.parameter_types.clone(),
                declaration: implementation.declaration,
                interface: Some(interface),
                subject: implementation.subject.clone(),
                type_parameters: implementation.type_parameters.clone(),
                interface_arguments: implementation.interface_arguments.clone(),
                requirements: implementation.requirements.clone(),
            };
            let phase = if implementation.phases.comptime && !implementation.phases.runtime {
                hir::ImplementationPhase::Comptime
            } else {
                hir::ImplementationPhase::Runtime
            };
            self.implementation_index
                .insert_phase(head, phase, Budget::default())
                .map_err(|e| {
                    error(
                        span,
                        format!(
                            "local implementation admission failed: {}",
                            self.fmt_impl_error(&e)
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                })?;
            let coherence_context = self.nominal_context();
            let coherence = self
                .implementation_index
                .check_type_coherence_by_interface(&coherence_context, Budget::default());
            if !self
                .implementation_index
                .verify_type_coherence_by_interface(
                    &coherence,
                    &coherence_context,
                    Budget::default(),
                )
            {
                return Err(error(
                    span,
                    "local trait implementation overlaps an existing implementation",
                )
                .with_code(codes::TRAIT_BOUND_UNSATISFIED));
            }
        } else {
            self.inherent_index
                .check_ownership(&implementation.subject, implementation.declaration.package)
                .map_err(|e| {
                    error(
                        span,
                        format!(
                            "local inherent implementation admission failed: {}",
                            self.fmt_impl_error(&e)
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                })?;
            let head = crate::implementation::InherentHead {
                parameter_types: implementation.parameter_types.clone(),
                declaration: implementation.declaration,
                subject: implementation.subject.clone(),
                type_parameters: implementation.type_parameters.clone(),
                requirements: implementation.requirements.clone(),
                members: implementation
                    .methods
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect(),
            };
            self.inherent_index
                .insert(head, Budget::default())
                .map_err(|e| {
                    error(
                        span,
                        format!(
                            "local inherent implementation admission failed: {}",
                            self.fmt_impl_error(&e)
                        ),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                })?;
            let coherence_context = self.nominal_context();
            self.inherent_index
                .check_coherence(&coherence_context, Budget::default())
                .map_err(|message| {
                    error(
                        span,
                        format!("local inherent implementation coherence failed: {message}"),
                    )
                    .with_code(codes::TRAIT_BOUND_UNSATISFIED)
                })?;
        }
        let slot = self.checked_implementations.len();
        self.checked_implementations.push(implementation.clone());
        self.implementation_positions
            .insert(implementation.declaration, slot);
        Ok(())
    }

    /// Reconstruct `LocalDefInstantiation` from a `LocalDefBuildRequest`.
    fn build_local_def_instantiation(
        &self,
        request: &comptime_interpretor::LocalDefBuildRequest,
    ) -> LocalDefInstantiation {
        let mut inst = LocalDefInstantiation::default();
        for (local_id, term) in &request.captures {
            let domain = self
                .local_def_capture_types
                .get(local_id)
                .cloned()
                .unwrap_or_else(|| {
                    if term.sort() == Sort::Type {
                        p(P::Type)
                    } else {
                        match term {
                            Term::Bool(_) => p(P::Bool),
                            Term::Integer(_) => p(P::Integer),
                            Term::Char(_) => p(P::Char),
                            Term::String(_) => p(P::Str),
                            Term::Symbol(_) => p(P::Symbol),
                            _ => p(P::Type),
                        }
                    }
                });
            if let Some(&template_owner) = self.local_def_template_bindings.get(local_id) {
                inst.template_types.insert(template_owner, term.clone());
            }
            if let Some(&clause_decl) = self.local_def_clause_captures.get(local_id) {
                inst.clause_captures.insert(clause_decl, term.clone());
            }
            inst.local_captures
                .insert(*local_id, (term.clone(), domain));
        }
        inst
    }

    /// Main entry point called from `SessionDefinitionPublisher::prepare_local_def`.
    pub(in crate::program) fn prepare_local_def_request(
        &mut self,
        request: &comptime_interpretor::LocalDefBuildRequest,
        in_flight_nominals: &crate::definitions::PublishedDefinitions,
        in_flight_locals: &PublishedLocalDefs,
        reserve_id: &dyn Fn(n::SourceRange) -> Result<DeclarationId, comptime_interpretor::Error>,
    ) -> Result<PreparedLocalDefPayload, Error> {
        let template_owner = self
            .source_declarations
            .owner(request.template)
            .ok_or_else(|| {
                error(
                    Span::default(),
                    format!("unknown local definition template {}", request.template),
                )
            })?;
        let item = self
            .package
            .item(template_owner)
            .ok_or_else(|| error(Span::default(), "local definition template has no HIR item"))?;
        let span = item.span;

        let overlay = self.install_local_def_overlay(in_flight_nominals, in_flight_locals, span)?;
        let inst = self.build_local_def_instantiation(request);
        let saved_alias_sub = self.alias_substitution.clone();
        for (&clause_decl, term) in &inst.clause_captures {
            self.alias_substitution
                .insert(clause_decl, std::sync::Arc::new(term.clone()));
        }
        self.local_def_instantiations.push(inst);

        let result = match &item.kind {
            ItemKind::Struct(def) => {
                self.prepare_local_def_struct(template_owner, item, def, request.source, reserve_id)
            }
            ItemKind::Enum(def) => {
                self.prepare_local_def_enum(template_owner, item, def, request.source, reserve_id)
            }
            ItemKind::Newtype(inner, params, constraints) => self.prepare_local_def_newtype(
                template_owner,
                item,
                inner,
                params,
                constraints,
                request.source,
                reserve_id,
            ),
            ItemKind::Impl(def) => {
                self.prepare_local_def_impl(template_owner, item, def, request.source, reserve_id)
            }
            _ => Err(error(
                span,
                "unsupported local definition template kind for PublishLocalDef",
            )),
        };

        self.local_def_instantiations.pop();
        self.alias_substitution = saved_alias_sub;
        self.restore_local_def_overlay(overlay);
        result
    }

    fn clear_template_owner_caches(&mut self, owners: &[OwnerId]) {
        for &owner in owners {
            self.signatures.remove(&owner);
            self.interface_signatures.remove(&owner);
            self.type_parameters.remove(&owner);
            self.trait_parameter_types.remove(&owner);
            self.requirements.remove(&owner);
            self.program_requirements.remove(&owner);
            self.result_guarantees.remove(&owner);
            self.capabilities.remove(&owner);
            self.self_types.remove(&owner);
            self.self_containers.remove(&owner);
            self.checked_runtime_functions.remove(&owner);
            self.spec_functions.remove(&owner);
            self.open_functions.remove(&owner);
            self.defaults.remove(&owner);
            self.default_uses
                .retain(|&(key_owner, _), _| key_owner != owner);
            self.contract_uses.remove(&owner);
        }
    }

    fn prepare_local_def_struct(
        &mut self,
        owner: OwnerId,
        item: &hir::Item<'_>,
        def: &hir::item::StructDef<'_>,
        source_range: n::SourceRange,
        reserve_id: &dyn Fn(n::SourceRange) -> Result<DeclarationId, comptime_interpretor::Error>,
    ) -> Result<PreparedLocalDefPayload, Error> {
        if !def.clause_params.is_empty() {
            return Err(error(
                item.span,
                "generic clause parameters on comptime-local struct are not yet implemented",
            ));
        }
        let fresh_id = reserve_id(source_range).map_err(|e| {
            error(
                item.span,
                format!("local struct identity allocation failed: {e}"),
            )
        })?;
        let saved_owner = self.signature_owner.replace(owner);
        let nominal_ctx = self.nominal_context();
        let saved_context = std::mem::replace(&mut self.context, nominal_ctx);
        let saved_required = std::mem::replace(&mut self.in_required_comptime, false);
        let result = (|| {
            let mut names = BTreeSet::new();
            let mut fields = Vec::with_capacity(def.fields.len());
            for field in def.fields {
                let name = field.ident.name.as_str().to_string();
                if !names.insert(name.clone()) {
                    return Err(error(field.span, "duplicate struct field"));
                }
                let ty = self.type_expr(field.ty)?;
                fields.push((name, ty));
            }
            Ok(PreparedLocalDefPayload::Struct(n::Struct {
                declaration: fresh_id,
                name: item.ident.name.as_str().into(),
                type_parameters: Vec::new(),
                parameter_types: Vec::new(),
                requirements: Vec::new(),
                capabilities: Vec::new(),
                fields,
                packed: self
                    .packed_structs
                    .get(&owner)
                    .copied()
                    .unwrap_or(n::PackedMode::None),
            }))
        })();
        self.in_required_comptime = saved_required;
        self.context = saved_context;
        self.signature_owner = saved_owner;
        self.clear_template_owner_caches(&[owner]);
        result
    }

    fn prepare_local_def_enum(
        &mut self,
        owner: OwnerId,
        item: &hir::Item<'_>,
        def: &hir::item::EnumDef<'_>,
        source_range: n::SourceRange,
        reserve_id: &dyn Fn(n::SourceRange) -> Result<DeclarationId, comptime_interpretor::Error>,
    ) -> Result<PreparedLocalDefPayload, Error> {
        if !def.clause_params.is_empty() {
            return Err(error(
                item.span,
                "generic clause parameters on comptime-local enum are not yet implemented",
            ));
        }
        let fresh_id = reserve_id(source_range).map_err(|e| {
            error(
                item.span,
                format!("local enum identity allocation failed: {e}"),
            )
        })?;
        let saved_owner = self.signature_owner.replace(owner);
        let nominal_ctx = self.nominal_context();
        let saved_context = std::mem::replace(&mut self.context, nominal_ctx);
        let saved_required = std::mem::replace(&mut self.in_required_comptime, false);
        let result = (|| {
            let (leaves, groups) = nominal::enum_leaves(def.variants)?;
            let mut names = BTreeSet::new();
            let mut variants = Vec::with_capacity(leaves.len());
            for (variant, full_name) in leaves {
                let (shape, fields) = match &variant.kind {
                    hir::item::VariantKind::Unit => (n::VariantShape::Unit, Vec::new()),
                    hir::item::VariantKind::Tuple(types) => {
                        let mut fields = Vec::with_capacity(types.len());
                        for ty in *types {
                            fields.push(self.type_expr(ty)?);
                        }
                        (n::VariantShape::Tuple, fields)
                    }
                    hir::item::VariantKind::Struct(field_defs) => {
                        let mut field_names = BTreeSet::new();
                        let mut ordered = Vec::with_capacity(field_defs.len());
                        let mut fields = Vec::with_capacity(field_defs.len());
                        for field in *field_defs {
                            let fname = field.ident.name.as_str().to_string();
                            if !field_names.insert(fname.clone()) {
                                return Err(error(field.span, "duplicate enum variant field"));
                            }
                            ordered.push(fname);
                            fields.push(self.type_expr(field.ty)?);
                        }
                        (n::VariantShape::Named(ordered), fields)
                    }
                    _ => {
                        return Err(error(
                            variant.span,
                            "enum variant kind is not yet supported in comptime-local enum",
                        ));
                    }
                };
                if !names.insert(full_name.clone()) {
                    return Err(error(variant.span, "duplicate enum member"));
                }
                variants.push(n::Variant {
                    name: full_name,
                    shape,
                    fields,
                });
            }
            Ok(PreparedLocalDefPayload::Enum(n::Enum {
                declaration: fresh_id,
                name: item.ident.name.to_string(),
                is_intrinsic: def.is_intrinsic || self.intrinsic_enums.contains(&owner),
                type_parameters: Vec::new(),
                parameter_types: Vec::new(),
                requirements: Vec::new(),
                capabilities: Vec::new(),
                variants,
                groups,
                encoding: None,
                symbol_encoding: None,
            }))
        })();
        self.in_required_comptime = saved_required;
        self.context = saved_context;
        self.signature_owner = saved_owner;
        self.clear_template_owner_caches(&[owner]);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_local_def_newtype(
        &mut self,
        owner: OwnerId,
        item: &hir::Item<'_>,
        inner: &Expr<'_>,
        params: &[hir::clause::ClauseParam<'_>],
        _constraints: &[hir::clause::ClauseConstraint<'_>],
        source_range: n::SourceRange,
        reserve_id: &dyn Fn(n::SourceRange) -> Result<DeclarationId, comptime_interpretor::Error>,
    ) -> Result<PreparedLocalDefPayload, Error> {
        if !params.is_empty() {
            return Err(error(
                item.span,
                "generic clause parameters on comptime-local newtype are not yet implemented",
            ));
        }
        let fresh_id = reserve_id(source_range).map_err(|e| {
            error(
                item.span,
                format!("local newtype identity allocation failed: {e}"),
            )
        })?;
        let saved_owner = self.signature_owner.replace(owner);
        let nominal_ctx = self.nominal_context();
        let saved_context = std::mem::replace(&mut self.context, nominal_ctx);
        let saved_required = std::mem::replace(&mut self.in_required_comptime, false);
        let result = (|| {
            let representation = self.type_expr(inner)?;
            Ok(PreparedLocalDefPayload::Newtype(nir::newtypes::Newtype {
                declaration: fresh_id,
                name: item.ident.name.to_string(),
                type_parameters: Vec::new(),
                parameter_types: Vec::new(),
                capture_count: 0,
                requirements: Vec::new(),
                capabilities: Vec::new(),
                representation,
            }))
        })();
        self.in_required_comptime = saved_required;
        self.context = saved_context;
        self.signature_owner = saved_owner;
        self.clear_template_owner_caches(&[owner]);
        result
    }

    fn prepare_local_def_impl(
        &mut self,
        owner: OwnerId,
        item: &hir::Item<'_>,
        def: &hir::item::ImplDef<'_>,
        source_range: n::SourceRange,
        reserve_id: &dyn Fn(n::SourceRange) -> Result<DeclarationId, comptime_interpretor::Error>,
    ) -> Result<PreparedLocalDefPayload, Error> {
        let mut touched_owners = vec![owner];
        touched_owners.extend(def.items.iter().copied());

        let saved_owner = self.signature_owner.replace(owner);
        let nominal_ctx = self.nominal_context();
        let saved_context = std::mem::replace(&mut self.context, nominal_ctx);
        let saved_required = std::mem::replace(&mut self.in_required_comptime, false);
        let saved_staged = std::mem::replace(&mut self.in_staged_input, false);
        let saved_interfaces_ready = self.interfaces_ready;
        // Local impl bodies run under ordinary normalization with the full
        // currently-admitted implementation world available.
        self.interfaces_ready = true;

        let result = (|| -> Result<PreparedLocalDefPayload, Error> {
            let fresh_impl_id = reserve_id(source_range).map_err(|e| {
                error(
                    item.span,
                    format!("local impl identity allocation failed: {e}"),
                )
            })?;

            // 1. Register impl clause parameters (if any).
            let mut impl_params = Vec::new();
            let mut impl_param_domains = Vec::new();
            for clause in def.clause_params {
                let is_quote = clause.kind.is_quote();
                let unquoted = clause.kind.unquoted();
                let domain = match *unquoted {
                    hir::clause::ClauseParamKind::Positional(_, ty)
                    | hir::clause::ClauseParamKind::Optional(_, ty, _)
                    | hir::clause::ClauseParamKind::Varadic(_, ty) => self.type_expr(ty)?,
                    _ => p(P::Type),
                };
                if is_quote && !matches!(domain, Term::Lift(_)) {
                    return Err(error(
                        clause.span,
                        "quote clause parameter requires a lift type domain",
                    ));
                }
                let id = clause
                    .definition
                    .ok_or_else(|| error(clause.span, "missing clause parameter identity"))?;
                let id = DeclarationId {
                    package: semantic_package(&self.package_identities, id.pkg),
                    local: id.index,
                };
                impl_params.push(id);
                impl_param_domains.push(domain.clone());
                self.implementation_index
                    .register_parameter_domain(id, domain.clone())
                    .map_err(|message| error(clause.span, message))?;
                self.inherent_index
                    .register_parameter_domain(id, domain)
                    .map_err(|message| error(clause.span, message))?;
            }
            self.type_parameters.insert(owner, impl_params.clone());
            if !impl_param_domains.is_empty() {
                self.trait_parameter_types
                    .insert(owner, impl_param_domains.clone());
                for &id in &impl_params {
                    self.parameter_domain_owners.entry(id).or_insert(owner);
                }
            }
            self.prepare_parameter_capabilities_prefix(owner, def.clause_params, true)?;
            self.ensure_contract(owner, item.span)?;

            // 2. Elaborate subject type and optional trait reference with concrete captures.
            let subject = self.type_expr(def.self_ty)?;
            let instance = def
                .trait_ref
                .map(|expr| self.interface_expr_for(expr, &subject))
                .transpose()?;
            let interface = instance.as_ref().map(|i| i.declaration);
            let interface_arguments = instance
                .as_ref()
                .map(|i| i.arguments.clone())
                .unwrap_or_default();

            self.self_types.insert(owner, subject.clone());
            for &member in &def.items {
                if matches!(
                    self.package.item(member).map(|i| &i.kind),
                    Some(ItemKind::Use(_) | ItemKind::ImplUse(_) | ItemKind::Mod(_))
                ) {
                    continue;
                }
                self.self_containers.insert(member, owner);
                self.self_types.insert(member, subject.clone());
            }

            // 3. Allocate fresh DeclarationIds for every member item and elaborate signatures.
            let mut member_decls: Vec<(OwnerId, String, DeclarationId)> = Vec::new();
            let mut member_names = BTreeSet::new();
            for &member in &def.items {
                let member_item = self
                    .package
                    .item(member)
                    .ok_or_else(|| error(item.span, "local impl member has no HIR item"))?;
                if matches!(
                    member_item.kind,
                    ItemKind::Use(_) | ItemKind::ImplUse(_) | ItemKind::Mod(_)
                ) {
                    continue;
                }
                let member_name = member_item.ident.name.as_str().to_string();
                if !member_names.insert(member_name.clone()) {
                    return Err(error(member_item.span, "duplicate implementation member"));
                }
                match &member_item.kind {
                    ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) => {
                        let member_clauses: Vec<DeclarationId> = sig
                            .clause_params
                            .iter()
                            .filter_map(|c| {
                                c.definition.map(|id| DeclarationId {
                                    package: semantic_package(&self.package_identities, id.pkg),
                                    local: id.index,
                                })
                            })
                            .collect();
                        self.type_parameters.insert(member, member_clauses);
                        self.signature_owner = Some(member);
                        self.ensure_signature(member, member_item.span)?;
                        self.ensure_contract(member, member_item.span)?;
                        self.signature_owner = Some(owner);
                        // Inherit impl requirements/capabilities onto member.
                        let impl_reqs = self.requirements.get(&owner).cloned().unwrap_or_default();
                        self.requirements
                            .entry(member)
                            .or_default()
                            .extend(impl_reqs);
                        let impl_caps = self.capabilities.get(&owner).cloned().unwrap_or_default();
                        let caps = self.capabilities.entry(member).or_default();
                        for cap in impl_caps {
                            if !caps.contains(&cap) {
                                caps.push(cap);
                            }
                        }
                        let fresh_member_id =
                            reserve_id(source(member_item.span)).map_err(|e| {
                                error(
                                    member_item.span,
                                    format!("local impl member identity allocation failed: {e}"),
                                )
                            })?;
                        member_decls.push((member, member_name, fresh_member_id));
                    }
                    ItemKind::Const(..) => {
                        self.signature_owner = Some(member);
                        self.constant_value(member, member_item.span)?;
                        self.signature_owner = Some(owner);
                    }
                    ItemKind::TypeAlias(value, ..) => {
                        self.signature_owner = Some(member);
                        self.type_parameters.ensure_owner(member);
                        self.completed_alias(member, value, &[], member_item.span)?;
                        self.signature_owner = Some(owner);
                    }
                    ItemKind::Associated(_) => {
                        // Handled during trait conformance below.
                    }
                    _ => {
                        return Err(error(
                            member_item.span,
                            "unsupported member kind inside comptime-local impl",
                        ));
                    }
                }
            }

            // 4. Validate trait conformance (if trait impl) and assemble `n::Implementation`.
            let requirements = self.requirements.get(&owner).cloned().unwrap_or_default();
            let capabilities = self.capabilities.get(&owner).cloned().unwrap_or_default();
            let mut methods: Vec<(String, DeclarationId)> = Vec::new();
            let mut associated_values: Vec<(DeclarationId, n::Expr)> = Vec::new();

            if let Some(interface_id) = interface {
                let trait_def = self
                    .checked_traits
                    .by_id(interface_id)
                    .ok_or_else(|| error(item.span, "unknown trait in local impl"))?
                    .clone();
                if trait_def.comptime_only && def.phase != hir::ImplementationPhase::Comptime {
                    return Err(error(
                        item.span,
                        "comptime-only trait requires comptime impl",
                    ));
                }
                // Verify trait subject requirements.
                let arguments: Vec<_> = std::iter::once(subject.clone())
                    .chain(interface_arguments.iter().cloned())
                    .collect();
                let ctx = self.definition_context(owner);
                for req in &trait_def.requirements {
                    if !req.mentions_rigid(trait_def.self_parameter) {
                        continue;
                    }
                    let instantiated = req
                        .instantiate_parameters(
                            &trait_def
                                .binders_with_self(&mut 100_000)
                                .map_err(|e| error(item.span, e))?,
                            &arguments,
                        )
                        .map_err(|e| error(item.span, e.to_string()))?;
                    if !matches!(
                        ctx.prove(Formula::from_predicate(&instantiated), Budget::default()),
                        Outcome::Entailed(_)
                    ) {
                        return Err(error(
                            item.span,
                            "local implementation does not establish trait subject requirement",
                        ));
                    }
                }
                // Check methods against trait contracts.
                let supplied_by_name: BTreeMap<String, (OwnerId, DeclarationId)> = member_decls
                    .iter()
                    .map(|(m_owner, name, decl)| (name.clone(), (*m_owner, *decl)))
                    .collect();
                for (name, (m_owner, _)) in &supplied_by_name {
                    if !trait_def.methods.iter().any(|m| m.name == *name) {
                        let m_span = self.package.item(*m_owner).unwrap().span;
                        return Err(error(
                            m_span,
                            format!(
                                "method `{name}` is not a member of trait `{}`",
                                trait_def.name
                            ),
                        ));
                    }
                }
                let trait_params = trait_def
                    .binders_with_self(&mut 100_000)
                    .map_err(|e| error(item.span, e))?;
                for contract in &trait_def.methods {
                    let impl_phase = match def.phase {
                        hir::ImplementationPhase::Runtime => n::TraitPhase::Runtime,
                        hir::ImplementationPhase::Comptime => n::TraitPhase::Comptime,
                    };
                    if impl_phase == n::TraitPhase::Runtime
                        && contract.phase == n::TraitPhase::Comptime
                    {
                        if let Some((m_owner, _)) = supplied_by_name.get(&contract.name) {
                            return Err(error(
                                self.package.item(*m_owner).unwrap().span,
                                format!(
                                    "method `{}` belongs to the comptime trait phase",
                                    contract.name
                                ),
                            ));
                        }
                        continue;
                    }
                    if let Some(&(m_owner, fresh_m_decl)) = supplied_by_name.get(&contract.name) {
                        let m_span = self.package.item(m_owner).unwrap().span;
                        let actual_sig = self
                            .declared_signature(m_owner)
                            .ok_or_else(|| error(m_span, "missing local method signature"))?
                            .into_owned();
                        let expected_sig = contract
                            .signature
                            .ordinary()
                            .map_err(|e| error(m_span, e.to_string()))?
                            .instantiate_parameters(&trait_params, &arguments)
                            .map_err(|e| error(m_span, e.to_string()))?;
                        let check_ctx = self.definition_context(m_owner);
                        let (exp_cmp, act_cmp) =
                            align_local_covariant_purity(&expected_sig, &actual_sig);
                        if exp_cmp != act_cmp
                            && !matches!(
                                check_ctx.prove(
                                    Formula::equal(exp_cmp.clone(), act_cmp.clone()),
                                    Budget::default(),
                                ),
                                Outcome::Entailed(_)
                            )
                        {
                            return Err(error(
                                m_span,
                                format!(
                                    "method `{}` does not match its trait signature: expected `{}`, found `{}`",
                                    contract.name,
                                    self.fmt_term(&expected_sig),
                                    self.fmt_term(&actual_sig),
                                ),
                            ));
                        }
                        methods.push((contract.name.clone(), fresh_m_decl));
                    } else if let Some(default_id) = contract.default {
                        methods.push((contract.name.clone(), default_id));
                    } else if contract.is_optional {
                        // Optional protocol methods may be omitted.
                    } else {
                        return Err(error(
                            item.span,
                            format!("missing required trait method `{}`", contract.name),
                        ));
                    }
                }
                // Check associated values (if any).
                for contract in &trait_def.associated {
                    let supplied_assoc = def.items.iter().copied().find(|&m| {
                        self.package.item(m).is_some_and(|i| {
                            matches!(i.kind, ItemKind::Associated(_))
                                && i.ident.name.as_str() == contract.name
                        })
                    });
                    if let Some(assoc_owner) = supplied_assoc {
                        let assoc_item = self.package.item(assoc_owner).unwrap();
                        let ItemKind::Associated(assoc_def) = &assoc_item.kind else {
                            unreachable!();
                        };
                        let value_expr = assoc_def.default.ok_or_else(|| {
                            error(assoc_item.span, "associated value requires an initializer")
                        })?;
                        let expected_ty = contract
                            .ty
                            .instantiate_parameters(&trait_params, &arguments)
                            .map_err(|e| error(assoc_item.span, e.to_string()))?;
                        self.signature_owner = Some(assoc_owner);
                        let checked_val = self.expr(value_expr, Some(&expected_ty))?;
                        self.signature_owner = Some(owner);
                        associated_values.push((contract.declaration, checked_val));
                    } else if let Some(default_val) = &contract.default {
                        let val = default_val
                            .instantiate_parameters(&trait_params, &arguments)
                            .map_err(|e| error(item.span, e.to_string()))?;
                        associated_values.push((contract.declaration, val));
                    } else {
                        return Err(error(
                            item.span,
                            format!("missing required associated value `{}`", contract.name),
                        ));
                    }
                }
            } else {
                for (_, name, fresh_decl) in &member_decls {
                    methods.push((name.clone(), *fresh_decl));
                }
            }

            let phases = match def.phase {
                hir::ImplementationPhase::Runtime => n::ImplementationPhases {
                    runtime: true,
                    comptime: false,
                },
                hir::ImplementationPhase::Comptime => n::ImplementationPhases {
                    runtime: false,
                    comptime: true,
                },
            };
            let implementation = n::Implementation {
                declaration: fresh_impl_id,
                interface,
                phases,
                subject: subject.clone(),
                type_parameters: impl_params,
                parameter_types: impl_param_domains,
                interface_arguments,
                capabilities,
                requirements,
                methods,
                associated: associated_values,
                associated_initializers: Vec::new(),
            };

            // 5. Enforce ownership/orphan rules & incremental coherence BEFORE
            //    checking method bodies, and install into the temporary overlay
            //    so sibling & recursive calls resolve cleanly!
            self.register_single_local_implementation(&implementation, item.span)?;

            // Publish temporary function declarations into `generated_functions`
            // so Pass 2 sibling calls find every method's signature.
            let mut method_templates = Vec::with_capacity(member_decls.len());
            for &(m_owner, ref m_name, fresh_m_decl) in &member_decls {
                let m_item = self.package.item(m_owner).unwrap();
                let (ItemKind::Fn(sig, _) | ItemKind::Case(sig, _)) = &m_item.kind else {
                    unreachable!();
                };
                let m_sig = self
                    .declared_signature(m_owner)
                    .ok_or_else(|| error(m_item.span, "missing local method signature"))?
                    .into_owned();
                let stub = n::FunctionDeclaration {
                    declaration: fresh_m_decl,
                    source: source(m_item.span),
                    signature: m_sig,
                    phase: function_bodies::phase(&sig.modifiers),
                    name: m_name.clone(),
                    inline: sig.modifiers.is_inline,
                    pure: sig.modifiers.is_pure,
                    is_unsafe: sig.modifiers.is_unsafe,
                    type_parameters: self
                        .type_parameters
                        .get(&m_owner)
                        .cloned()
                        .unwrap_or_default(),
                    parameters: Vec::new(),
                    env_parameters: Vec::new(),
                    defaults: Vec::new(),
                    capabilities: self.capabilities.get(&m_owner).cloned().unwrap_or_default(),
                    requirements: self.requirements.get(&m_owner).cloned().unwrap_or_default(),
                    preconditions: Vec::new(),
                    postconditions: Vec::new(),
                    outcomes: None,
                    result_reachability: Vec::new(),
                    result_binding: None,
                    result_type_binder: None,
                    result_guarantees: Vec::new(),
                    entry_snapshots: Vec::new(),
                };
                self.generated_functions.begin_body(stub);
                self.published_local_method_templates
                    .insert(fresh_m_decl, m_owner);
                method_templates.push((fresh_m_decl, m_owner));
            }

            // 6. Pass 2: Elaborate every member body under ordinary normalization.
            let mut functions = Vec::with_capacity(member_decls.len());
            let body_result = (|| -> Result<(), Error> {
                for &(m_owner, _, fresh_m_decl) in &member_decls {
                    let m_item = self.package.item(m_owner).unwrap();
                    self.ensure_defaults(m_owner, m_item.span)?;
                    let m_sig = self
                        .declared_signature(m_owner)
                        .ok_or_else(|| error(m_item.span, "missing local method signature"))?
                        .into_owned();
                    let mut function = self.check_source_function(
                        m_owner,
                        m_sig,
                        function_bodies::SourceBody::Package,
                        m_item.span,
                    )?;
                    let template_m_decl =
                        declaration(self.package, &self.package_identities, m_owner);
                    function.interface.declaration = fresh_m_decl;
                    // Remap any direct self-reference from template_m_decl -> fresh_m_decl.
                    remap_direct_function_id(&mut function.body, template_m_decl, fresh_m_decl);
                    functions.push(function);
                }
                Ok(())
            })();
            for &(decl, _) in &method_templates {
                self.generated_functions.remove_checking(decl);
                self.published_local_method_templates.remove(&decl);
            }
            body_result?;

            Ok(PreparedLocalDefPayload::Impl {
                functions,
                implementations: vec![implementation],
                method_templates,
            })
        })();

        self.interfaces_ready = saved_interfaces_ready;
        self.in_staged_input = saved_staged;
        self.in_required_comptime = saved_required;
        self.context = saved_context;
        self.signature_owner = saved_owner;
        self.clear_template_owner_caches(&touched_owners);
        result
    }
}

fn align_local_covariant_purity<'a>(expected: &'a Term, actual: &'a Term) -> (&'a Term, &'a Term) {
    match (expected, actual) {
        (Term::PureFunction(e), Term::PureFunction(a)) => (e, a),
        (expected, Term::PureFunction(a)) => (expected, a),
        pair => pair,
    }
}

fn remap_direct_function_id(expr: &mut n::Expr, from: DeclarationId, to: DeclarationId) {
    if from == to {
        return;
    }
    let _ = nir::visit::expression_mut(expr, &mut 100_000, |node, _| {
        match &mut node.kind {
            K::Function(id) if *id == from => *id = to,
            K::FunctionInstance { declaration, .. } if *declaration == from => *declaration = to,
            _ => {}
        }
        Ok(())
    });
}
