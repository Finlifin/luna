//! Shared lexical scope, statement evidence and binding completion for blocks.
//! The tail consumer chooses ordinary checking or retained contextual inputs;
//! neither path executes a producer while preparing this region.
use super::*;
use constants::StagedPatternSnapshot;
pub(super) type StagedStatements<'h> = BTreeMap<usize, (&'h Expr<'h>, StagedPatternSnapshot)>;
mod aggregates;
pub(super) mod arithmetic;
mod comparisons;
mod conditionals;
mod destinations;
mod driver;
mod input_roots;
mod logical;
mod matches;
mod normal_applications;
mod ordinary_calls;
pub(super) use ordinary_calls::{CallPlan, ExplicitInstance};
mod tails;
mod unary;
mod when;
use destinations::{CheckedBlock, Destination};
pub(super) use tails::{ContextualTail, OrdinaryTail};

/// The destination rule survives statement checking as data. Its checked child
/// and final output stay distinct; finishing never checks the source a second
/// time. The driver owns destinations; source references still borrow this region.
pub(super) trait Tail: std::fmt::Display {
    type Checked;
    type Output;

    fn references(
        checked: &Self::Checked,
        fuel: &mut usize,
    ) -> Result<BTreeSet<n::LocalId>, nir::preparation::Error>;
    fn finish(checked: Self::Checked, statements: Vec<n::Expr>, span: Span) -> Self::Output;
}

/// The parent lexical environment, not a checking transaction. Leaving a
/// block restores bindings and premises but keeps invalidated outer inputs.
struct LexicalScope {
    locals: LocalBindings<Term>,
    code: LocalBindings<cmtt::ExpressionCode>,
    patterns: LocalBindings<cmtt::patterns::PatternCode>,
    context: crate::ptc::Context,
    inputs: input_facts::LexicalBoundary,
}

impl LexicalScope {
    fn enter(checker: &mut Checker<'_, '_>, span: Span) -> Result<Self, Error> {
        // Lexical bindings and the PTC context retain shared roots. The
        // input boundary still materializes its membership sets.
        let facts = &checker.input_facts;
        let entries = facts
            .specialized
            .len()
            .saturating_add(facts.types.len())
            .saturating_add(facts.partial.len())
            .saturating_add(facts.values.len())
            .saturating_add(facts.derived.len());
        checker.required_steps = checker
            .required_steps
            .checked_sub(entries as u64)
            .ok_or_else(|| error(span, "lexical scope snapshot budget exhausted"))?;
        Ok(Self {
            locals: checker.locals.clone(),
            code: checker.code_values.clone(),
            patterns: checker.pattern_codes.clone(),
            context: checker.context.clone(),
            inputs: checker.input_facts.lexical_boundary(),
        })
    }

    fn leave(self, checker: &mut Checker<'_, '_>) {
        checker.input_facts.leave_lexical(&self.inputs);
        checker.locals = self.locals;
        checker.code_values = self.code;
        checker.pattern_codes = self.patterns;
        checker.context = self.context;
    }
}

impl std::fmt::Display for LexicalScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(lexical-parent (locals")?;
        for (binding, ty) in &self.locals {
            write!(f, " (binding {binding} {ty})")?;
        }
        f.write_str(") (code")?;
        for (binding, code) in &self.code {
            write!(f, " (binding {binding} {code})")?;
        }
        f.write_str(") (patterns")?;
        for (binding, code) in &self.patterns {
            write!(f, " (binding {binding} {code})")?;
        }
        write!(f, ") {} {})", self.context, self.inputs)
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Statements,
    Child,
    Tail,
    SelectedExit,
    TailChild,
}

/// Owned statement results survive between child checks. Source references
/// borrow this HIR snapshot; they are never published in stable code or worlds.
struct Progress<'h, T> {
    block: hir::Block<'h>,
    phase: Phase,
    statements: Vec<n::Expr>,
    next_statement: usize,
    binding_scopes: scoped_operands::BindingScopes,
    staged_patterns: StagedStatements<'h>,
    diverges: bool,
    tail: T,
}

impl<'h, T: Tail> Progress<'h, T> {
    fn new(block: &hir::Block<'h>, tail: T) -> Self {
        Self {
            block: block.clone(),
            phase: Phase::Statements,
            statements: Vec::new(),
            next_statement: 0,
            binding_scopes: Default::default(),
            staged_patterns: BTreeMap::new(),
            diverges: false,
            tail,
        }
    }

    fn next(&mut self) -> Result<Option<&'h Expr<'h>>, Error> {
        if !matches!(self.phase, Phase::Statements) {
            return Err(error(
                self.block.span,
                "block child check is already pending or complete",
            ));
        }
        let next = self.block.stmts.get(self.next_statement);
        self.phase = if next.is_some() {
            Phase::Child
        } else {
            Phase::Tail
        };
        Ok(next)
    }

    fn accept(
        &mut self,
        checker: &mut Checker<'_, '_>,
        mut value: n::Expr,
        child_exit: bool,
    ) -> Result<(), Error> {
        if !matches!(self.phase, Phase::Child) {
            return Err(error(self.block.span, "block has no pending child result"));
        }
        let statement = &self.block.stmts[self.next_statement];
        if let K::Let { value: init, .. } | K::LetPattern { value: init, .. } = &mut value.kind {
            self.statements
                .extend(checker.take_value_environment(init, statement.span)?);
        }
        let initialized = if let K::LetPattern {
            pattern,
            value: input,
            ..
        } = &value.kind
        {
            checker.completed_pattern_inputs(pattern, input, statement.span)?
        } else {
            None
        };
        let diverges = self.diverges || is_never(&value.ty);
        if !diverges {
            checker.assume_statement_type_facts(&value, statement.span)?;
            if checker
                .signature_owner
                .is_some_and(|owner| checker.open_functions.contains_key(&owner))
            {
                checker.assume_open_continuation(statement)?;
            }
        }
        if let Some(inputs) = initialized {
            self.staged_patterns
                .insert(self.statements.len(), (statement, inputs));
        }
        // A successful const binding yields void. Its diverging result is
        // the selected failure branch, which supplies no success bindings.
        let direct_const = matches!(statement.kind, H::Let(binding) if binding.comptime && binding.otherwise.is_some());
        let runtime_const = direct_const && checker.runtime_value_context();
        let selected = !self.diverges && is_never(&value.ty) && (child_exit || runtime_const);
        // A pure declaration promises its whole ordinary body, even when the
        // successful selection would otherwise erase an impure failure arm.
        let check_behavior = runtime_const
            && checker.definition_refinements.closed_source_body
            && checker.signature_owner.is_some_and(|owner| {
                matches!(
                    checker.package.item(owner).map(|item| &item.kind),
                    Some(ItemKind::Fn(sig, _))
                        if sig.modifiers.is_pure
                            || checker.inherited_pure_methods.contains(&owner)
                )
            });
        let certified = (selected || check_behavior)
            && checker.checked_const_continuation(self.block.hir_id)?;
        let selected_exit = selected && certified;
        self.statements.push(value);
        self.next_statement += 1;
        self.diverges = diverges;
        self.phase = if selected_exit {
            Phase::SelectedExit
        } else {
            Phase::Statements
        };
        Ok(())
    }

    fn request_tail(&mut self) -> Result<&T, Error> {
        if !matches!(self.phase, Phase::Tail) {
            return Err(error(self.block.span, "block tail check is not ready"));
        }
        self.phase = Phase::TailChild;
        Ok(&self.tail)
    }
}

impl Progress<'_, Destination> {
    fn finish(
        self,
        checker: &mut Checker<'_, '_>,
        checked: destinations::CheckedTail,
    ) -> Result<CheckedBlock, Error> {
        if !matches!(self.phase, Phase::TailChild | Phase::SelectedExit) {
            return Err(error(self.block.span, "block has no pending tail result"));
        }
        let mut fuel = usize::try_from(checker.required_steps).unwrap_or(usize::MAX);
        let before = fuel;
        let references =
            if checker.block_binding_liveness_needed(&self.statements, &self.staged_patterns) {
                Destination::references(&checked, &mut fuel)
            } else {
                Ok(BTreeSet::new())
            };
        checker.required_steps -= (before - fuel) as u64;
        let references =
            references.map_err(|failure| error(self.block.span, failure.to_string()))?;
        let mut statements = self.statements;
        checker.finish_block_bindings(
            &mut statements,
            &references,
            &self.block,
            &self.staged_patterns,
        )?;
        let block = Destination::finish(checked, statements, self.block.span);
        if self.binding_scopes.is_empty() {
            return Ok(block);
        }
        self.binding_scopes
            .finish(checker, block.ordinary(self.block.span)?, self.block.span)
            .map(CheckedBlock::Ordinary)
    }
}

impl<T: Tail> std::fmt::Display for Progress<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let phase = match self.phase {
            Phase::Statements => "statements",
            Phase::Child => "child",
            Phase::Tail => "tail",
            Phase::SelectedExit => "selected-exit",
            Phase::TailChild => "tail-child",
        };
        write!(
            f,
            "(block-check (source {}) (phase {phase}) (next {}) (diverges {}) (statements",
            source(self.block.span),
            self.next_statement,
            self.diverges
        )?;
        for statement in &self.statements {
            write!(f, " {statement}")?;
        }
        f.write_str(") (staged-patterns")?;
        for (index, (_, inputs)) in &self.staged_patterns {
            write!(f, " (statement {index} {inputs})")?;
        }
        write!(f, ") {} (tail {}))", self.binding_scopes, self.tail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_dump_keeps_source_progress_separate_from_checked_results() {
        let id = hir::HirId::new(
            hir::OwnerId::new(hir::LocalDefId::new(1)),
            hir::ItemLocalId::new(0),
        );
        let statements = [Expr {
            hir_id: id,
            kind: H::Unit,
            span: Span::default(),
        }];
        let block = hir::Block {
            hir_id: id,
            stmts: &statements,
            expr: None,
            span: Span::default(),
        };
        let mut progress = Progress::new(&block, ContextualTail { depth: 4 });
        assert!(
            progress
                .to_string()
                .contains("(tail (contextual-tail (depth 4)))")
        );
        assert!(progress.request_tail().is_err());
        assert!(progress.to_string().contains("(phase statements) (next 0)"));
        assert_eq!(progress.next().unwrap().unwrap().hir_id, id);
        assert!(progress.to_string().contains("(phase child) (next 0)"));
        assert!(
            progress.next().is_err(),
            "pending source must not be dispatched twice"
        );
        assert!(progress.statements.is_empty());
        let empty = hir::Block {
            stmts: &[],
            ..block
        };
        let mut finished = Progress::new(&empty, ContextualTail { depth: 4 });
        assert!(finished.next().unwrap().is_none());
        assert!(finished.to_string().contains("(phase tail) (next 0)"));
        assert!(
            finished.next().is_err(),
            "tail-ready state cannot restart statements"
        );
        finished.request_tail().unwrap();
        assert!(finished.to_string().contains("(phase tail-child)"));
        assert!(
            finished.request_tail().is_err(),
            "tail must not be dispatched twice"
        );
        assert!(finished.next().is_err());
    }
}

impl Checker<'_, '_> {
    pub(super) fn block_binding_liveness_needed(
        &self,
        statements: &[n::Expr],
        initialized: &StagedStatements<'_>,
    ) -> bool {
        !initialized.is_empty()
            || (!self.input_facts.specialized.is_empty()
                && statements.iter().any(|statement| matches!(
                    &statement.kind,
                    K::Let { value, .. } | K::LetPattern { value, guard: None, otherwise: None, .. }
                        if matches!(value.kind, K::Local(_) | K::Field { .. } | K::AnonymousField { .. })
                )))
    }

    pub(super) fn in_block_scope<R>(
        &mut self,
        span: Span,
        check: impl FnOnce(&mut Self) -> Result<R, Error>,
    ) -> Result<R, Error> {
        let scope = LexicalScope::enter(self, span)?;
        let result = check(self);
        scope.leave(self);
        result
    }

    pub(super) fn finish_block_bindings(
        &mut self,
        statements: &mut Vec<n::Expr>,
        references: &BTreeSet<n::LocalId>,
        block: &hir::Block<'_>,
        staged_patterns: &StagedStatements<'_>,
    ) -> Result<(), Error> {
        self.materialize_mixed_staged_patterns(statements, references, block, staged_patterns)?;
        self.erase_consumed_staged_aliases(statements, references, block.span)?;
        self.stabilize_error_let_bindings(statements, block.span)
    }
}
