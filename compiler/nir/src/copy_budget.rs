//! Shared preflight for materialized constants and contextual input templates.
use crate::{Term, program as n, program::ExprKind as K};

mod callable_inputs;
mod package;

pub use callable_inputs::retained_program_inputs;
pub use package::{
    charge_implementation_metadata, charge_normal_form_payload, charge_representation_metadata,
    charge_trait_metadata, clone_declaration_source, clone_reachable_declaration_source,
};

// Quote expansion retains preparation, parameter and lexical cleanup scopes.
// Its supported 32-frame chain can exceed 128 expression nodes in depth.
// Keep a finite pre-clone bound without conflating this with type term depth.
pub const MAX_COPY_DEPTH: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CopyBudgetExhausted {
    Steps,
    Depth,
}

/// Account for data carried by this node in addition to its structural children.
pub fn charge_term_payload(term: &Term, fuel: &mut usize) -> Result<(), CopyBudgetExhausted> {
    let payload = match term {
        Term::String(value) | Term::Symbol(value) => value.len(),
        Term::Integer(value) => value.bit_len().div_ceil(32),
        Term::Float(value) => value
            .digits()
            .len()
            .saturating_add(value.exponent().bit_len().div_ceil(32)),
        Term::BitVec(value) => value.words().len(),
        Term::Record(fields) | Term::RecordValue(fields) => {
            if fields.len() > *fuel {
                return Err(CopyBudgetExhausted::Steps);
            }
            fields
                .iter()
                .try_fold(0usize, |size, (name, _)| {
                    size.checked_add(name.len()).filter(|size| *size <= *fuel)
                })
                .ok_or(CopyBudgetExhausted::Steps)?
        }
        Term::Computation { effects, .. } => effects.len(),
        _ => 0,
    };
    *fuel = fuel
        .checked_sub(payload)
        .ok_or(CopyBudgetExhausted::Steps)?;
    Ok(())
}

/// Copy an immutable term only after charging all structural edges and payloads.
/// This does not establish scope, formation, value admission or type equality.
/// Failure retains its reason even when some fuel remains; callers must not
/// infer success or the exhausted limit from the remaining counter alone.
pub fn clone_term(value: &Term, fuel: &mut usize) -> Result<Term, CopyBudgetExhausted> {
    charge_term_copy(value, fuel, 128)?;
    Ok(value.clone())
}

/// Preflight a term embedded in a larger owned description. The caller supplies
/// the remaining depth allowance and shares its work budget with other fields.
/// Successful charging permits copying only; it is not a formation proof.
#[inline]
pub fn charge_term_copy(
    value: &Term,
    fuel: &mut usize,
    max_depth: usize,
) -> Result<(), CopyBudgetExhausted> {
    crate::type_computations::charge_term_tree(value, fuel, max_depth)
}

pub fn charge_expression(value: &n::Expr, steps: &mut u64) -> Result<(), CopyBudgetExhausted> {
    charge_tree(value, steps, false)
}

/// Bound the callable fields retained when publishing an identity without code.
pub fn charge_callable_formation(
    value: crate::callable_source::Formation<'_>,
    steps: &mut u64,
) -> Result<(), CopyBudgetExhausted> {
    charge_node(Node::Formation(value), steps, false, None)
}

/// Clone complete code only when its consumer actually needs the body.
pub fn clone_function(
    value: &n::Function,
    steps: &mut u64,
) -> Result<n::Function, CopyBudgetExhausted> {
    charge_node(Node::Function(value), steps, false, None)?;
    Ok(value.clone())
}

pub fn charge_pattern_rewrite(
    value: &n::Pattern,
    steps: &mut u64,
) -> Result<(), CopyBudgetExhausted> {
    charge_node(Node::Pattern(value), steps, true, None)
}

/// Type rewriting enters shared closure bodies and may copy them through Arc::make_mut.
pub fn charge_type_rewrite(value: &n::Expr, steps: &mut u64) -> Result<(), CopyBudgetExhausted> {
    charge_tree(value, steps, true)
}

fn charge_tree(value: &n::Expr, steps: &mut u64, rewrite: bool) -> Result<(), CopyBudgetExhausted> {
    charge_node(Node::Expr(value), steps, rewrite, None)
}

/// Charge actual declaration occurrences in the expanded copy, including shared
/// closure bodies. Inputs are inspected once; unused inputs are not multiplied
/// by expression size. Scope and sort admission remain substitution's duty.
pub fn charge_substitution(
    value: &n::Expr,
    parameters: &[crate::DeclarationParameter],
    arguments: &[Term],
    fuel: &mut usize,
) -> Result<(), CopyBudgetExhausted> {
    charge_node_substitution(Node::Expr(value), parameters, arguments, fuel)
}

/// Preflight every copied function payload, including type-only contracts and
/// signature metadata. Empty substitution inputs also cover staged templates.
pub fn charge_function_substitution(
    value: &n::Function,
    parameters: &[crate::DeclarationParameter],
    arguments: &[Term],
    fuel: &mut usize,
) -> Result<(), CopyBudgetExhausted> {
    charge_node_substitution(Node::Function(value), parameters, arguments, fuel)
}

/// Preflight a projected lexical frame and its body under one substitution.
pub fn charge_region_substitution(
    region: &n::DefinitionRegion,
    parameters: &[crate::DeclarationParameter],
    arguments: &[Term],
    fuel: &mut usize,
) -> Result<(), CopyBudgetExhausted> {
    charge_node_substitution(Node::Region(region), parameters, arguments, fuel)
}

/// Copy declaration metadata after a complete preflight, without inspecting
/// or copying executable bodies. This grants no invocation or proof authority.
pub fn clone_function_declaration(
    value: &n::FunctionDeclaration,
    fuel: &mut usize,
) -> Result<n::FunctionDeclaration, CopyBudgetExhausted> {
    charge_node_substitution(Node::FunctionDeclaration(value), &[], &[], fuel)?;
    Ok(value.clone())
}

pub fn charge_predicate_substitution(
    value: &n::TypePredicate,
    parameters: &[crate::DeclarationParameter],
    arguments: &[Term],
    fuel: &mut usize,
) -> Result<(), CopyBudgetExhausted> {
    charge_node_substitution(Node::Predicate(value), parameters, arguments, fuel)
}

pub fn charge_type_substitution(
    value: &Term,
    parameters: &[crate::DeclarationParameter],
    arguments: &[Term],
    fuel: &mut usize,
) -> Result<(), CopyBudgetExhausted> {
    charge_node_substitution(Node::Type(value), parameters, arguments, fuel)
}

fn charge_node_substitution(
    root: Node<'_>,
    parameters: &[crate::DeclarationParameter],
    arguments: &[Term],
    fuel: &mut usize,
) -> Result<(), CopyBudgetExhausted> {
    if parameters.len() != arguments.len() {
        return Err(CopyBudgetExhausted::Steps);
    }
    *fuel = fuel
        .checked_sub(parameters.len())
        .ok_or(CopyBudgetExhausted::Steps)?;
    for argument in arguments {
        crate::type_computations::visit_expanded_term_for_copy(
            argument,
            fuel,
            128,
            &std::collections::BTreeMap::new(),
            &mut |_| {},
        )?;
    }
    let replacements: std::collections::BTreeMap<_, _> = parameters
        .iter()
        .zip(arguments)
        .map(|(parameter, argument)| (parameter.declaration, argument))
        .collect();
    charge_projected(root, fuel, &|id| replacements.get(&id).copied())
}

/// A previously checked declaration substitution already indexes its arguments.
/// The same whole-node preflight accounts for metadata, shared bodies and
/// repeated replacements before any tree is copied.
pub(crate) fn charge_projected<'a>(
    root: Node<'_>,
    fuel: &mut usize,
    replacement: &dyn Fn(crate::DeclarationId) -> Option<&'a Term>,
) -> Result<(), CopyBudgetExhausted> {
    let mut steps = *fuel as u64;
    let result = charge_node(root, &mut steps, true, Some(replacement));
    *fuel = steps as usize;
    result
}

pub fn charge_argument_type_rewrite(
    value: &n::NormalFormArgument,
    steps: &mut u64,
) -> Result<(), CopyBudgetExhausted> {
    charge_node(Node::Argument(value), steps, true, None)
}

pub(crate) enum Node<'a> {
    EnterLexical(&'a [crate::DeclarationId]),
    LeaveLexical(&'a [crate::DeclarationId]),
    Region(&'a n::DefinitionRegion),
    Function(&'a n::Function),
    FunctionDeclaration(&'a n::FunctionDeclaration),
    Formation(crate::callable_source::Formation<'a>),
    Predicate(&'a n::TypePredicate),
    MatchPattern(&'a crate::MatchPattern),
    Requirement(&'a n::TraitRequirement),
    Expr(&'a n::Expr),
    Type(&'a Term),
    Argument(&'a n::NormalFormArgument),
    Pattern(&'a n::Pattern),
    Arm(&'a n::MatchArm),
    Operation(&'a crate::effects::Operation),
}

fn charge_node<'a>(
    root: Node<'_>,
    steps: &mut u64,
    rewrite: bool,
    replacements: Option<&dyn Fn(crate::DeclarationId) -> Option<&'a Term>>,
) -> Result<(), CopyBudgetExhausted> {
    charge_node_observed(root, steps, rewrite, replacements, &mut |_, _| {})
}

/// Conservatively inspect all embedded type terms, including nested binders,
/// patterns, contracts and shared closure bodies. Holes also require per-call
/// handling. No normal head is unfolded.
/// The same exhaustive walk also preflights the body copy that may follow.
pub fn expression_has_contextual_types(
    value: &n::Expr,
    steps: &mut u64,
) -> Result<bool, CopyBudgetExhausted> {
    Ok(expression_contextual_slots(value, steps)?.is_some())
}

/// None proves independence. A contextual expression may still have no input
/// slots when it contains a hole or a reference beyond this callable's frame.
pub fn expression_contextual_slots(
    value: &n::Expr,
    steps: &mut u64,
) -> Result<Option<std::collections::BTreeSet<usize>>, CopyBudgetExhausted> {
    let mut slots = std::collections::BTreeSet::new();
    let contextual = collect_contextual_slots(Node::Expr(value), steps, &mut slots)?;
    Ok(contextual.then_some(slots))
}

/// Observe original slot positions across one callable telescope. Sort
/// refinement and declaration admission belong to the receiving binder.
pub fn signature_input_slots(
    parameters: &[crate::Parameter],
    result: &Term,
    steps: &mut u64,
) -> Result<std::collections::BTreeSet<usize>, CopyBudgetExhausted> {
    let mut slots = std::collections::BTreeSet::new();
    for ty in parameters.iter().map(|p| &p.ty).chain([result]) {
        collect_contextual_slots(Node::Type(ty), steps, &mut slots)?;
    }
    Ok(slots)
}

fn collect_contextual_slots(
    root: Node<'_>,
    steps: &mut u64,
    slots: &mut std::collections::BTreeSet<usize>,
) -> Result<bool, CopyBudgetExhausted> {
    let mut contextual = false;
    charge_node_observed(root, steps, true, None, &mut |term, nesting| match term {
        Term::Bound { depth, index, .. } if *depth == nesting => {
            contextual = true;
            slots.insert(*index);
        }
        Term::Bound { depth, .. } if *depth > nesting => contextual = true,
        Term::Hole { .. } => contextual = true,
        _ => {}
    })?;
    Ok(contextual)
}

/// Observe rigid declaration inputs in every embedded term, including value
/// payloads, patterns, pending intrinsic bindings and shared closure bodies.
/// This borrows the tree and never runs rewrite callbacks or copies Arc bodies.
/// Accounting deliberately shares the conservative structural bounds used by
/// copy preflight. An exhausted observation returns no partial input set.
pub fn expression_declaration_inputs(
    value: &n::Expr,
    steps: &mut u64,
) -> Result<std::collections::BTreeSet<crate::DeclarationId>, CopyBudgetExhausted> {
    declaration_inputs(Node::Expr(value), steps)
}

fn declaration_inputs(
    root: Node<'_>,
    steps: &mut u64,
) -> Result<std::collections::BTreeSet<crate::DeclarationId>, CopyBudgetExhausted> {
    let mut inputs = std::collections::BTreeSet::new();
    charge_node_observed(root, steps, true, None, &mut |term, _| {
        if let Term::Rigid { declaration, .. } = term {
            inputs.insert(*declaration);
        }
    })?;
    Ok(inputs)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputObservationError {
    Limit(CopyBudgetExhausted),
    Scope(crate::TypeError),
}

impl std::fmt::Display for InputObservationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Limit(CopyBudgetExhausted::Steps) => {
                f.write_str("input observation budget exhausted")
            }
            Self::Limit(CopyBudgetExhausted::Depth) => {
                f.write_str("input observation depth exhausted")
            }
            Self::Scope(error) => write!(f, "invalid input observation scope: {error}"),
        }
    }
}

impl std::error::Error for InputObservationError {}

/// Structural inputs of one term. Declaration identities and the outer
/// substitution frame remain distinct; neither map grants invocation access.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TermInputs {
    pub declarations: std::collections::BTreeMap<crate::DeclarationId, crate::Sort>,
    pub parameters: std::collections::BTreeMap<usize, crate::Sort>,
}

impl std::fmt::Display for TermInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "(term-inputs (declarations")?;
        for (id, sort) in &self.declarations {
            write!(f, " (input {id} {sort})")?;
        }
        write!(f, ") (parameters")?;
        for (slot, sort) in &self.parameters {
            write!(f, " (input {slot} {sort})")?;
        }
        write!(f, "))")
    }
}

/// Collect declaration and scoped inputs in one bounded pass. Repeated
/// identities must agree on their sort; errors publish neither partial map.
pub fn term_inputs(value: &Term, steps: &mut u64) -> Result<TermInputs, InputObservationError> {
    observe_inputs(Node::Type(value), steps, true)
}

/// Declaration inputs and free ordinary slots of a result contract, in the
/// producer's original telescope. Nested callable binders remain local.
pub fn predicate_inputs(
    value: &n::TypePredicate,
    steps: &mut u64,
) -> Result<TermInputs, InputObservationError> {
    observe_inputs(Node::Predicate(value), steps, true)
}

/// Observe the outer substitution frame of every embedded term, accounting
/// for nested function binders. This never rewrites a value or clones shared
/// bodies. All embedded terms must agree on the sort of each outer slot.
pub fn expression_substitution_parameters(
    value: &n::Expr,
    steps: &mut u64,
) -> Result<std::collections::BTreeMap<usize, crate::Sort>, InputObservationError> {
    substitution_parameters(Node::Expr(value), steps)
}

/// The same observation for one term; opaque heads are never unfolded.
pub fn term_substitution_parameters(
    value: &Term,
    steps: &mut u64,
) -> Result<std::collections::BTreeMap<usize, crate::Sort>, InputObservationError> {
    substitution_parameters(Node::Type(value), steps)
}

fn substitution_parameters(
    root: Node<'_>,
    steps: &mut u64,
) -> Result<std::collections::BTreeMap<usize, crate::Sort>, InputObservationError> {
    observe_inputs(root, steps, false).map(|inputs| inputs.parameters)
}

fn observe_inputs(
    root: Node<'_>,
    steps: &mut u64,
    declarations: bool,
) -> Result<TermInputs, InputObservationError> {
    let mut inputs = TermInputs::default();
    let mut conflict = None;
    charge_node_observed(root, steps, true, None, &mut |term, nesting| {
        let (previous, sort) = match term {
            Term::Bound { depth, index, sort } if *depth == nesting => {
                (inputs.parameters.insert(*index, *sort), *sort)
            }
            Term::Rigid { declaration, sort } if declarations => {
                (inputs.declarations.insert(*declaration, *sort), *sort)
            }
            _ => return,
        };
        if let Some(previous) = previous {
            if previous != sort {
                conflict.get_or_insert(crate::TypeError::WrongSort {
                    expected: previous,
                    actual: sort,
                });
            }
        }
    })
    .map_err(InputObservationError::Limit)?;
    if let Some(error) = conflict {
        return Err(InputObservationError::Scope(error));
    }
    Ok(inputs)
}

/// Check that every free input of a stored predicate is its subject.
pub fn closed_refinement(
    predicate: &n::TypePredicate,
    binder: crate::DeclarationParameter,
    steps: &mut u64,
) -> Result<bool, CopyBudgetExhausted> {
    let mut closed = true;
    charge_node_observed(
        Node::Predicate(predicate),
        steps,
        true,
        None,
        &mut |term, nesting| {
            closed &= match term {
                Term::Rigid { declaration, sort } => {
                    *declaration == binder.declaration && *sort == binder.sort
                }
                Term::Bound { depth, .. } => *depth < nesting,
                Term::Runtime(_) | Term::Hole { .. } => false,
                _ => true,
            };
        },
    )?;
    Ok(closed)
}

fn charge_node_observed<'a>(
    root: Node<'_>,
    steps: &mut u64,
    rewrite: bool,
    replacements: Option<&dyn Fn(crate::DeclarationId) -> Option<&'a Term>>,
    observe: &mut dyn FnMut(&Term, u32),
) -> Result<(), CopyBudgetExhausted> {
    walk_node_terms(
        root,
        steps,
        if rewrite { Walk::Rewrite } else { Walk::Copy },
        |ty, depth, fuel, hidden| {
            if hidden.is_empty() {
                return crate::type_computations::visit_expansion(
                    ty,
                    fuel,
                    depth,
                    replacements.unwrap_or(&|_| None),
                    observe,
                );
            }
            crate::type_computations::visit_expansion(
                ty,
                fuel,
                depth,
                &|id| {
                    if hidden.contains_key(&id) {
                        None
                    } else {
                        replacements.and_then(|find| find(id))
                    }
                },
                &mut |term, nesting| {
                    if !matches!(term, Term::Rigid { declaration, .. } if hidden.contains_key(declaration))
                    {
                        observe(term, nesting);
                    }
                },
            )
        },
    )
}

/// Inspect every stored term in its original frame before projecting the
/// demanded slots. The complete term is bounded before recursive scope checks.
fn capture_slots(
    root: Node<'_>,
    frames: &[Vec<crate::Sort>],
    fuel: &mut usize,
) -> Result<std::collections::BTreeSet<usize>, crate::type_computations::Error> {
    use crate::type_computations::Error;
    let mut slots = std::collections::BTreeSet::new();
    let mut steps = *fuel as u64;
    let empty = std::collections::BTreeMap::new();
    let result = walk_node_terms(
        root,
        &mut steps,
        Walk::Rewrite,
        |ty, depth, remaining, _| {
            crate::type_computations::visit_expanded_term_scoped_for_copy(
                ty,
                remaining,
                depth,
                &empty,
                &mut |term, nesting| {
                    if let Term::Bound { depth, index, .. } = term
                        && *depth == nesting
                    {
                        slots.insert(*index);
                    }
                },
            )?;
            ty.check_scope(frames).map_err(Error::Scope)
        },
    );
    *fuel = steps as usize;
    result.map(|()| slots)
}

/// Validate the type predicate in its original telescope and find the ordinary
/// inputs it still needs. Nested callable binders retain their own slots.
pub fn predicate_capture_slots(
    predicate: &n::TypePredicate,
    frames: &[Vec<crate::Sort>],
    fuel: &mut usize,
) -> Result<std::collections::BTreeSet<usize>, crate::type_computations::Error> {
    capture_slots(Node::Predicate(predicate), frames, fuel)
}

pub(crate) fn expression_capture_slots(
    value: &n::Expr,
    frames: &[Vec<crate::Sort>],
    fuel: &mut usize,
) -> Result<std::collections::BTreeSet<usize>, crate::type_computations::Error> {
    capture_slots(Node::Expr(value), frames, fuel)
}

pub(crate) fn domain_capture_slots(
    value: &Term,
    frames: &[Vec<crate::Sort>],
    fuel: &mut usize,
) -> Result<std::collections::BTreeSet<usize>, crate::type_computations::Error> {
    capture_slots(Node::Type(value), frames, fuel)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Walk {
    Copy,
    Rewrite,
    Inspect,
}

/// Check terms that live inside the declaration's ordinary frame. The signature
/// itself introduces that frame and is projected separately in the closed world.
pub(crate) fn check_retained_body(
    function: &n::Function,
    substitution: &crate::DeclarationSubstitution<'_>,
    fuel: &mut usize,
) -> Result<(), crate::type_computations::Error> {
    let expressions = std::iter::once(&function.body)
        .chain(&function.preconditions)
        .chain(&function.postconditions)
        .chain(
            function
                .outcomes
                .iter()
                .flat_map(|outcomes| outcomes.expressions()),
        )
        .chain(
            function
                .result_reachability
                .iter()
                .map(|target| &target.view),
        )
        .chain(function.defaults.iter().map(|(_, value)| value));
    let mut roots = function
        .requirements
        .iter()
        .chain(&function.result_guarantees)
        .map(Node::Predicate)
        .chain(function.capabilities.iter().map(Node::Requirement))
        .chain(expressions.map(Node::Expr));
    let mut steps = *fuel as u64;
    let checked = roots.try_for_each(|root| {
        walk_node_terms(root, &mut steps, Walk::Inspect, |ty, _, fuel, _| {
            substitution.instantiate_bounded(ty, fuel).map(drop)
        })
    });
    *fuel = steps as usize;
    checked
}

fn walk_node_terms<E: From<CopyBudgetExhausted>>(
    root: Node<'_>,
    steps: &mut u64,
    walk: Walk,
    term: impl FnMut(
        &Term,
        usize,
        &mut usize,
        &std::collections::BTreeMap<crate::DeclarationId, usize>,
    ) -> Result<(), E>,
) -> Result<(), E> {
    stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
        walk_node_terms_inner(root, steps, walk, term)
    })
}

fn walk_node_terms_inner<E: From<CopyBudgetExhausted>>(
    root: Node<'_>,
    steps: &mut u64,
    walk: Walk,
    mut term: impl FnMut(
        &Term,
        usize,
        &mut usize,
        &std::collections::BTreeMap<crate::DeclarationId, usize>,
    ) -> Result<(), E>,
) -> Result<(), E> {
    fn charge_width(steps: &mut u64, width: usize) -> Result<(), CopyBudgetExhausted> {
        *steps = steps
            .checked_sub(width as u64)
            .ok_or_else(|| CopyBudgetExhausted::Steps)?;
        Ok(())
    }
    fn literal_size(literal: &n::Literal) -> usize {
        match literal {
            n::Literal::PendingFloat { spelling, .. }
            | n::Literal::PendingInteger { spelling, .. } => spelling.len(),
            n::Literal::Symbol(s)
            | n::Literal::String(s)
            | n::Literal::Integer(s)
            | n::Literal::Float(s) => s.len(),
            n::Literal::BitVec { words, .. } => words.len(),
            _ => 0,
        }
    }
    let mut hidden = std::collections::BTreeMap::new();
    let mut work = vec![(root, 0usize)];
    while let Some((node, depth)) = work.pop() {
        // Inspection iterates borrowed syntax. Its term consumer bounds each
        // projected term independently, without cloning the enclosing tree.
        let term_depth = match walk {
            Walk::Inspect => 128,
            _ if depth >= MAX_COPY_DEPTH => return Err(CopyBudgetExhausted::Depth.into()),
            _ => (MAX_COPY_DEPTH - depth).min(128),
        };
        if *steps == 0 {
            return Err(CopyBudgetExhausted::Steps.into());
        }
        if let Node::Type(ty) = node {
            let before = usize::try_from(*steps).unwrap_or(usize::MAX);
            let mut fuel = before;
            let inspected = term(ty, term_depth, &mut fuel, &hidden);
            *steps -= (before - fuel) as u64;
            inspected?;
            continue;
        }
        *steps -= 1;
        let size = match node {
            Node::EnterLexical(ids) => {
                charge_width(steps, ids.len())?;
                for &id in ids {
                    *hidden.entry(id).or_insert(0) += 1;
                }
                0
            }
            Node::LeaveLexical(ids) => {
                for id in ids {
                    let count = hidden.get_mut(id).expect("paired lexical scope");
                    *count -= 1;
                    if *count == 0 {
                        hidden.remove(id);
                    }
                }
                0
            }
            Node::Region(region) => {
                for width in [
                    region.parameters.len(),
                    region.type_parameters.len(),
                    region.requirements.len(),
                    region.capabilities.len(),
                ] {
                    charge_width(steps, width)?;
                }
                work.push((Node::Expr(&region.body), depth));
                work.push((Node::Type(&region.signature), depth));
                work.extend(
                    region
                        .requirements
                        .iter()
                        .map(|p| (Node::Predicate(p), depth)),
                );
                work.extend(
                    region
                        .capabilities
                        .iter()
                        .map(|r| (Node::Requirement(r), depth)),
                );
                0
            }
            Node::Formation(formation) => {
                charge_width(steps, formation.parameters.len())?;
                charge_width(steps, formation.requirements.len())?;
                charge_width(steps, formation.capabilities.len())?;
                work.push((Node::Type(formation.signature), depth));
                work.extend(
                    formation
                        .requirements
                        .iter()
                        .map(|p| (Node::Predicate(p), depth)),
                );
                work.extend(
                    formation
                        .capabilities
                        .iter()
                        .map(|r| (Node::Requirement(r), depth)),
                );
                0
            }
            Node::Function(function) => {
                charge_width(steps, function.runtime_deliveries.len())?;
                work.extend(
                    function
                        .runtime_deliveries
                        .values()
                        .map(|expr| (Node::Expr(expr), depth)),
                );
                work.push((Node::Expr(&function.body), depth));
                work.push((Node::FunctionDeclaration(&function.interface), depth));
                0
            }
            Node::FunctionDeclaration(function) => {
                let outcome_exprs: Vec<&n::Expr> = function
                    .outcomes
                    .as_ref()
                    .map(|outcomes| outcomes.expressions())
                    .unwrap_or_default();
                for width in [
                    function.name.len(),
                    function.parameters.len(),
                    function.env_parameters.len(),
                    function.type_parameters.len(),
                    function.entry_snapshots.len(),
                    function.preconditions.len(),
                    function.postconditions.len(),
                    outcome_exprs.len(),
                    function.result_reachability.len(),
                    function.defaults.len(),
                    function.requirements.len(),
                    function.result_guarantees.len(),
                    function.capabilities.len(),
                ] {
                    charge_width(steps, width)?;
                }
                work.push((Node::Type(&function.signature), depth));
                work.extend(
                    function
                        .env_parameters
                        .iter()
                        .map(|env| (Node::Type(&env.ty), depth)),
                );
                work.extend(
                    function
                        .preconditions
                        .iter()
                        .chain(&function.postconditions)
                        .chain(outcome_exprs)
                        .chain(
                            function
                                .result_reachability
                                .iter()
                                .map(|target| &target.view),
                        )
                        .chain(function.defaults.iter().map(|(_, expr)| expr))
                        .map(|expr| (Node::Expr(expr), depth)),
                );
                work.extend(
                    function
                        .requirements
                        .iter()
                        .chain(&function.result_guarantees)
                        .map(|p| (Node::Predicate(p), depth)),
                );
                work.extend(
                    function
                        .capabilities
                        .iter()
                        .map(|r| (Node::Requirement(r), depth)),
                );
                0
            }
            Node::Predicate(predicate) => {
                use n::TypePredicate as P;
                match predicate {
                    P::Bool(_) | P::IntLe(..) => {}
                    P::Equal(a, b)
                    | P::Compatible {
                        left: a, right: b, ..
                    }
                    | P::Subtype { sub: a, sup: b }
                    | P::BvUnsignedLe {
                        left: a, right: b, ..
                    }
                    | P::BvSignedLe {
                        left: a, right: b, ..
                    } => {
                        work.push((Node::Type(a), depth + 1));
                        work.push((Node::Type(b), depth + 1));
                    }
                    P::Kind(ty, _)
                    | P::NotSized(ty)
                    | P::InUniverse(ty, _)
                    | P::Qualified(ty, _)
                    | P::HasHeadShape { subject: ty, .. } => work.push((Node::Type(ty), depth + 1)),
                    P::IntCongruent { .. } => {}
                    P::RowSubset { left, right, .. } | P::RowDisjoint { left, right, .. } => {
                        work.push((Node::Type(left), depth + 1));
                        work.push((Node::Type(right), depth + 1));
                    }
                    P::RowContains { row, label, .. } => {
                        work.push((Node::Type(row), depth + 1));
                        match label {
                            crate::RowLabel::Error(ty) => {
                                work.push((Node::Type(ty), depth + 1));
                            }
                            crate::RowLabel::Effect(op) => {
                                charge_width(steps, op.arguments.len().saturating_add(1))?;
                                work.extend(op.arguments.iter().map(|ty| (Node::Type(ty), depth + 1)));
                            }
                        }
                    }
                    P::HasField { subject, field } => {
                        work.push((Node::Type(subject), depth + 1));
                        work.push((Node::Type(field), depth + 1));
                    }
                    P::HasSlot { subject, slot } => {
                        work.push((Node::Type(subject), depth + 1));
                        if walk != Walk::Inspect {
                            match slot {
                                crate::SlotSelector::Field(name)
                                | crate::SlotSelector::Variant(name) => {
                                    charge_width(steps, name.len())?;
                                }
                                crate::SlotSelector::Index(_) => {}
                            }
                        }
                    }
                    P::Matches {
                        subject, pattern, ..
                    } => {
                        work.push((Node::Type(subject), depth + 1));
                        work.push((Node::MatchPattern(pattern), depth + 1));
                    }
                    P::PredicateCall { arguments, .. } => {
                        charge_width(steps, arguments.len().saturating_add(1))?;
                        work.extend(arguments.iter().map(|ty| (Node::Type(ty), depth + 1)));
                    }
                    P::Trait(requirement) => work.push((Node::Requirement(requirement), depth + 1)),
                    P::Not(inner) => work.push((Node::Predicate(inner), depth + 1)),
                    P::And(items) | P::Or(items) => {
                        charge_width(steps, items.len())?;
                        work.extend(items.iter().map(|p| (Node::Predicate(p), depth + 1)));
                    }
                }
                0
            }
            Node::MatchPattern(pattern) => {
                use crate::MatchPattern as MP;
                match pattern {
                    MP::Wild | MP::Head(_) => 0,
                    MP::Exact(term) => {
                        work.push((Node::Type(term), depth + 1));
                        0
                    }
                    MP::Tuple(items) | MP::Or(items) => {
                        charge_width(steps, items.len())?;
                        work.extend(items.iter().map(|p| (Node::MatchPattern(p), depth + 1)));
                        0
                    }
                }
            }
            Node::Requirement(requirement) => {
                charge_width(steps, requirement.interface_arguments.len())?;
                work.push((Node::Type(&requirement.subject), depth + 1));
                work.extend(
                    requirement
                        .interface_arguments
                        .iter()
                        .map(|ty| (Node::Type(ty), depth + 1)),
                );
                0
            }
            Node::Expr(expr) => {
                work.push((Node::Type(&expr.ty), depth + 1));
                if let K::Intrinsic {
                    binding: Some(binding),
                    ..
                } = &expr.kind
                {
                    charge_width(steps, 1)?;
                    if let Some(ty) = binding.pending_type() {
                        work.push((Node::Type(ty), depth + 1));
                    }
                }
                match &expr.kind {
                    K::NominalType {
                        preparations,
                        arguments,
                        order,
                        bindings,
                        ..
                    } => {
                        charge_width(steps, preparations.len())?;
                        work.extend(
                            preparations
                                .iter()
                                .map(|p| (Node::Expr(&p.expression), depth + 1)),
                        );
                        charge_width(steps, arguments.len())?;
                        work.extend(
                            arguments
                                .iter()
                                .map(|argument| (Node::Argument(argument), depth + 1)),
                        );
                        order
                            .as_ref()
                            .map_or(0, Vec::len)
                            .saturating_add(bindings.as_ref().map_or(0, Vec::len))
                    }
                    K::PlannedFunctionInstance {
                        arguments, plan, ..
                    }
                    | K::NormalFormType {
                        arguments, plan, ..
                    }
                    | K::ApplyNormalForm {
                        arguments, plan, ..
                    } => {
                        charge_width(steps, arguments.len())?;
                        work.extend(
                            arguments
                                .iter()
                                .map(|argument| (Node::Argument(argument), depth + 1)),
                        );
                        if let Some(plan) = plan {
                            charge_width(steps, plan.preparations.len())?;
                            if walk != Walk::Inspect {
                                charge_width(
                                    steps,
                                    plan.order.len().saturating_add(plan.bindings.len()),
                                )?;
                            }
                            work.extend(
                                plan.preparations
                                    .iter()
                                    .map(|p| (Node::Expr(&p.expression), depth + 1)),
                            );
                        }
                        if let K::ApplyNormalForm {
                            callee, input_ids, ..
                        } = &expr.kind
                        {
                            if walk != Walk::Inspect {
                                charge_width(steps, input_ids.len())?;
                            }
                            if walk != Walk::Copy {
                                work.push((Node::Expr(callee), depth + 1));
                            }
                        }
                        0
                    }
                    K::Call {
                        callee,
                        arguments,
                        parameter_bindings,
                        env_arguments,
                    } => {
                        charge_width(steps, arguments.len())?;
                        charge_width(steps, env_arguments.len())?;
                        work.push((Node::Expr(callee), depth + 1));
                        work.extend(
                            arguments
                                .iter()
                                .map(|argument| (Node::Expr(&argument.value), depth + 1)),
                        );
                        work.extend(
                            env_arguments
                                .iter()
                                .map(|argument| (Node::Expr(argument), depth + 1)),
                        );
                        parameter_bindings.len()
                    }
                    K::TraitObjectType { arguments, .. } => {
                        charge_width(steps, arguments.len())?;
                        work.extend(
                            arguments
                                .iter()
                                .map(|argument| (Node::Expr(argument), depth + 1)),
                        );
                        0
                    }
                    K::DynCast(cast) => {
                        charge_width(steps, cast.interface.arguments.len())?;
                        charge_width(steps, cast.env_arguments.len())?;
                        charge_width(steps, cast.env_identities.len())?;
                        work.push((Node::Type(&cast.subject), depth + 1));
                        work.extend(
                            cast.interface
                                .arguments
                                .iter()
                                .map(|ty| (Node::Type(ty), depth + 1)),
                        );
                        work.push((Node::Expr(&cast.value), depth + 1));
                        work.extend(
                            cast.env_arguments
                                .iter()
                                .map(|argument| (Node::Expr(argument), depth + 1)),
                        );
                        work.extend(
                            cast.env_identities
                                .iter()
                                .map(|ty| (Node::Type(ty), depth + 1)),
                        );
                        0
                    }
                    K::DynCall(call) => {
                        charge_width(steps, call.interface.arguments.len())?;
                        charge_width(steps, call.arguments.len())?;
                        work.extend(
                            call.interface
                                .arguments
                                .iter()
                                .map(|ty| (Node::Type(ty), depth + 1)),
                        );
                        work.push((Node::Expr(&call.receiver), depth + 1));
                        work.extend(
                            call.arguments
                                .iter()
                                .map(|argument| (Node::Expr(&argument.value), depth + 1)),
                        );
                        call.parameter_bindings.len()
                    }
                    K::ComptimeFunctionInstance { inputs, .. } => {
                        charge_width(steps, inputs.observations.len())?;
                        work.extend(
                            inputs
                                .observations
                                .values()
                                .map(|term| (Node::Type(term), depth + 1)),
                        );
                        charge_width(steps, inputs.statements.len())?;
                        charge_width(steps, inputs.arguments.len())?;
                        work.extend(
                            inputs
                                .expressions()
                                .map(|expr| (Node::Expr(expr), depth + 1)),
                        );
                        0
                    }
                    K::Block { statements, result } | K::CallPreparation { statements, result } => {
                        charge_width(steps, statements.len())?;
                        work.extend(statements.iter().map(|expr| (Node::Expr(expr), depth + 1)));
                        if let Some(result) = result {
                            work.push((Node::Expr(result), depth + 1));
                        }
                        0
                    }
                    K::Let { value, .. } => {
                        work.push((Node::Expr(value), depth + 1));
                        0
                    }
                    K::Closure {
                        parameters,
                        captures,
                        body,
                    } => {
                        if walk != Walk::Copy {
                            work.push((Node::Expr(body), depth + 1));
                        }
                        charge_width(steps, captures.len().saturating_mul(2))?;
                        for capture in captures {
                            work.push((Node::Type(&capture.ty), depth + 1));
                            if let Some(value) = &capture.value {
                                work.push((Node::Expr(value), depth + 1));
                            }
                        }
                        // Expr::clone shares the immutable Arc body. Captured
                        // initializers and parameter bindings are actual copies.
                        parameters.len()
                    }
                    K::FunctionInstance { arguments, .. } => {
                        charge_width(steps, arguments.len())?;
                        work.extend(arguments.iter().map(|ty| (Node::Type(ty), depth + 1)));
                        0
                    }
                    K::TraitMethod {
                        subject,
                        interface_arguments,
                        method_arguments,
                        ..
                    } => {
                        charge_width(
                            steps,
                            interface_arguments
                                .len()
                                .saturating_add(method_arguments.len()),
                        )?;
                        work.push((Node::Type(subject), depth + 1));
                        work.extend(
                            interface_arguments
                                .iter()
                                .chain(method_arguments)
                                .map(|ty| (Node::Type(ty), depth + 1)),
                        );
                        0
                    }
                    K::BuildMetadata {
                        selector, entries, ..
                    } => {
                        charge_width(steps, entries.len())?;
                        work.push((Node::Expr(selector), depth + 1));
                        for (alias, _, value) in entries {
                            if walk != Walk::Inspect {
                                charge_width(steps, alias.len())?;
                            }
                            if let Some(value) = value {
                                work.push((Node::Type(value), depth + 1));
                            }
                        }
                        0
                    }
                    K::TypeValue(ty) | K::ComptimeValue(ty) | K::StagedValue(ty) => {
                        work.push((Node::Type(ty), depth + 1));
                        0
                    }
                    K::Object { names, fields } => {
                        charge_width(steps, fields.len())?;
                        if walk != Walk::Inspect {
                            charge_width(steps, names.len())?;
                            for name in names.iter().flatten() {
                                charge_width(steps, name.len())?;
                            }
                        }
                        work.extend(fields.iter().map(|field| (Node::Expr(field), depth + 1)));
                        0
                    }
                    K::WithTypeInputs {
                        projections,
                        preparations,
                        parameters,
                        arguments,
                        body,
                    } => {
                        charge_width(steps, projections.0.len())?;
                        for path in projections.0.values() {
                            charge_width(steps, path.len())?;
                        }
                        charge_width(steps, preparations.len())?;
                        work.extend(
                            preparations
                                .iter()
                                .map(|p| (Node::Expr(&p.expression), depth + 1)),
                        );
                        charge_width(steps, arguments.len())?;
                        let scoped = |e: &&n::NormalFormArgument| e.is_lexical_snapshot();
                        work.extend(
                            arguments
                                .iter()
                                .filter(|e| !scoped(e))
                                .map(|e| (Node::Argument(e), depth + 1)),
                        );
                        work.push((Node::LeaveLexical(parameters), depth));
                        work.push((Node::Expr(body), depth + 1));
                        work.extend(
                            arguments
                                .iter()
                                .filter(scoped)
                                .map(|e| (Node::Argument(e), depth + 1)),
                        );
                        work.push((Node::EnterLexical(parameters), depth));
                        parameters.len()
                    }
                    K::CheckTypeAlias {
                        arguments,
                        body,
                        preparations,
                        bindings,
                        order,
                        ..
                    } => {
                        charge_width(steps, arguments.len().saturating_add(preparations.len()))?;
                        work.extend(arguments.iter().map(|e| (Node::Argument(e), depth + 1)));
                        work.extend(
                            preparations
                                .iter()
                                .map(|p| (Node::Expr(&p.expression), depth + 1)),
                        );
                        if let Some(body) = body {
                            work.push((Node::Expr(body), depth + 1));
                        }
                        order
                            .as_ref()
                            .map_or(0, Vec::len)
                            .saturating_add(bindings.as_ref().map_or(0, Vec::len))
                    }
                    K::FunctionType {
                        parameters,
                        comptime_parameters,
                        ..
                    } => {
                        charge_width(steps, parameters.len())?;
                        work.extend(parameters.iter().map(|e| (Node::Expr(e), depth + 1)));
                        comptime_parameters.len()
                    }
                    K::TypeList(items)
                    | K::Array(items)
                    | K::Intrinsic { inputs: items, .. }
                    | K::Tuple(items)
                    | K::AnonymousRecord { fields: items }
                    | K::Record { fields: items, .. }
                    | K::Variant { fields: items, .. } => {
                        charge_width(steps, items.len())?;
                        work.extend(items.iter().map(|e| (Node::Expr(e), depth + 1)));
                        0
                    }
                    K::Literal(value) => literal_size(value),
                    K::OptionalAbsent
                    | K::Unit
                    | K::Local(_)
                    | K::Function(_)
                    | K::Break(_)
                    | K::Continue(_) => 0,
                    K::If {
                        condition,
                        then_branch,
                        else_branch,
                    } => {
                        work.push((Node::Expr(condition), depth + 1));
                        work.push((Node::Expr(then_branch), depth + 1));
                        if let Some(branch) = else_branch {
                            work.push((Node::Expr(branch), depth + 1));
                        }
                        0
                    }
                    K::Match { value, arms } => {
                        charge_width(steps, arms.len())?;
                        work.push((Node::Expr(value), depth + 1));
                        work.extend(arms.iter().map(|arm| (Node::Arm(arm), depth + 1)));
                        0
                    }
                    K::LetPattern {
                        pattern,
                        value,
                        guard,
                        otherwise,
                    } => {
                        work.push((Node::Pattern(pattern), depth + 1));
                        work.push((Node::Expr(value), depth + 1));
                        work.extend(
                            guard
                                .iter()
                                .chain(otherwise)
                                .map(|value| (Node::Expr(value), depth + 1)),
                        );
                        0
                    }
                    K::Return(value) => {
                        if let Some(value) = value {
                            work.push((Node::Expr(value), depth + 1));
                        }
                        0
                    }
                    K::EffectResume(value)
                    | K::OptionalPresent(value)
                    | K::OptionalType(value)
                    | K::PointerType(value)
                    | K::AddressOf(value)
                    | K::ConstAddress { value, .. }
                    | K::ReadPointer(value)
                    | K::ListLength(value)
                    | K::TupleLen(value)
                    | K::TupleElem(value)
                    | K::CompileError(value)
                    | K::EmitDiagnostic(value)
                    | K::BoundedStackBytes(value)
                    | K::NewtypeRepresentation(value)
                    | K::DefinitionAttributes(value)
                    | K::StructFieldTypes(value)
                    | K::RecordFieldTypes(value)
                    | K::ReflectCallable(value)
                    | K::TypeId(value)
                    | K::TypeName(value)
                    | K::BuildStruct(value)
                    | K::BuildNewtype(value)
                    | K::BuildEnum(value)
                    | K::EnumStructure { subject: value, .. }
                    | K::ObjectQuery { subject: value, .. }
                    | K::ObjectEdit { subject: value, .. }
                    | K::StructFieldNames(value)
                    | K::RecordFieldNames(value)
                    | K::ImplicitQuery { operand: value, .. }
                    | K::ConstructStruct { fields: value }
                    | K::EnumVariantIndex(value)
                    | K::StructFieldSpans(value)
                    | K::StructFieldAttributes(value)
                    | K::RecordFieldSpans(value)
                    | K::DeclarationSpan(value)
                    | K::EnumVariantSpans(value)
                    | K::EnumVariantAttributes(value)
                    | K::EnumVariantFieldSpans(value)
                    | K::ComptimeEnumVariantIndex(value)
                    | K::ComptimeEnumVariantFieldValues(value)
                    | K::BitVecType(value)
                    | K::FloatNegate(value)
                    | K::IntegerNegate(value)
                    | K::RequirePredicate(value)
                    | K::EnsurePredicate(value)
                    | K::CheckPredicate(value)
                    | K::UnsafeScope(value)
                    | K::Discard(value)
                    | K::BitConvert(value)
                    | K::ErrorConvert { value, .. }
                    | K::NewtypeConvert(value)
                    | K::Snapshot(value)
                    | K::TakeBits(value)
                    | K::TextQuery { subject: value, .. }
                    | K::IntegerRepresentation(value)
                    | K::TryIntegerConvert(value)
                    | K::PrimitiveConvert(value)
                    | K::ComptimeIntegerConvert(value)
                    | K::ComptimeFloatConvert(value)
                    | K::SymbolName(value)
                    | K::EnumName(value)
                    | K::TypeKind { operand: value, .. }
                    | K::TypeQualified { operand: value, .. }
                    | K::TypeNotSized { operand: value }
                    | K::TypeLayout { operand: value, .. }
                    | K::Not(value)
                    | K::Loop { body: value, .. }
                    | K::Field { value, .. }
                    | K::BitSlice { value, .. }
                    | K::PointerField { pointer: value, .. } => {
                        work.push((Node::Expr(value), depth + 1));
                        0
                    }
                    K::ListConcat(left, right)
                    | K::TypeListIndex(left, right)
                    | K::TypeHasField {
                        subject: left,
                        field: right,
                    }
                    | K::TypeFieldType {
                        subject: left,
                        field: right,
                    }
                    | K::StructFieldType {
                        subject: left,
                        field: right,
                    }
                    | K::FieldPtr {
                        pointer: left,
                        field: right,
                    }
                    | K::FieldValue {
                        value: left,
                        field: right,
                    }
                    | K::ConstructEnum {
                        variant: left,
                        fields: right,
                    }
                    | K::TupleAppend {
                        tuple: left,
                        element: right,
                    }
                    | K::TypeEqual(left, right)
                    | K::TemplateEqual(left, right)
                    | K::ScalarEqual(left, right)
                    | K::ScalarLessEqual(left, right)
                    | K::ScalarLess(left, right)
                    | K::ScalarGreater(left, right)
                    | K::ScalarGreaterEqual(left, right)
                    | K::BitIndex(left, right)
                    | K::BitEqual(left, right)
                    | K::BitConcat(left, right)
                    | K::And(left, right)
                    | K::Or(left, right)
                    | K::IntegerBinary { left, right, .. }
                    | K::FloatBinary { left, right, .. }
                    | K::FunctionResultType {
                        signature: left,
                        result: right,
                    }
                    | K::WritePointer {
                        pointer: left,
                        value: right,
                    } => {
                        work.push((Node::Expr(left), depth + 1));
                        work.push((Node::Expr(right), depth + 1));
                        0
                    }
                    K::AnonymousField { value, name, .. }
                    | K::NamedField { value, name }
                    | K::PointerAnonymousField {
                        pointer: value,
                        name,
                        ..
                    } => {
                        work.push((Node::Expr(value), depth + 1));
                        name.len()
                    }
                    K::EnumVariantFieldPtr {
                        pointer,
                        variant,
                        field,
                    }
                    | K::VariantFieldType {
                        subject: pointer,
                        variant,
                        field,
                    }
                    | K::ComptimeFieldEntry {
                        value: pointer,
                        field: variant,
                        ty: field,
                    } => {
                        work.push((Node::Expr(pointer), depth + 1));
                        work.push((Node::Expr(variant), depth + 1));
                        work.push((Node::Expr(field), depth + 1));
                        0
                    }
                    K::BitWindow { value, start, end } => {
                        for value in [value, start, end] {
                            work.push((Node::Expr(value), depth + 1));
                        }
                        0
                    }
                    K::Assign { place, value } => {
                        work.push((Node::Expr(value), depth + 1));
                        place.fields.len()
                    }
                    K::BitAssign {
                        place,
                        storage_type,
                        value,
                        ..
                    } => {
                        work.push((Node::Expr(value), depth + 1));
                        work.push((Node::Type(storage_type), depth + 1));
                        place.fields.len()
                    }
                    K::BitUpdate {
                        place,
                        storage_type,
                        selections,
                        value,
                    } => {
                        charge_width(steps, selections.len().saturating_mul(2))?;
                        work.push((Node::Expr(value), depth + 1));
                        work.push((Node::Type(storage_type), depth + 1));
                        work.extend(
                            selections
                                .iter()
                                .flat_map(n::BitSelection::expressions)
                                .map(|value| (Node::Expr(value), depth + 1)),
                        );
                        place.fields.len()
                    }
                    K::BitWritePointer {
                        pointer,
                        selections,
                        value,
                    } => {
                        charge_width(steps, selections.len().saturating_mul(2))?;
                        work.push((Node::Expr(pointer), depth + 1));
                        work.push((Node::Expr(value), depth + 1));
                        work.extend(
                            selections
                                .iter()
                                .flat_map(n::BitSelection::expressions)
                                .map(|value| (Node::Expr(value), depth + 1)),
                        );
                        0
                    }
                    K::AssociatedValue {
                        interface, subject, ..
                    } => {
                        charge_width(steps, interface.arguments.len())?;
                        work.push((Node::Type(subject), depth + 1));
                        work.extend(
                            interface
                                .arguments
                                .iter()
                                .map(|ty| (Node::Type(ty), depth + 1)),
                        );
                        0
                    }
                    K::ClosureType {
                        environment,
                        signature,
                    } => {
                        charge_width(steps, environment.len())?;
                        work.push((Node::Expr(signature), depth + 1));
                        work.extend(
                            environment
                                .iter()
                                .map(|value| (Node::Expr(value), depth + 1)),
                        );
                        0
                    }
                    K::EffectRun { computation, slots } => {
                        work.push((Node::Expr(computation), depth + 1));
                        slots.len()
                    }
                    K::EffectComputation { effects, body } => {
                        charge_width(steps, effects.len())?;
                        work.push((Node::Expr(body), depth + 1));
                        work.extend(effects.iter().map(|op| (Node::Operation(op), depth + 1)));
                        0
                    }
                    K::EffectRequest {
                        operation,
                        signature,
                        arguments,
                        ..
                    } => {
                        charge_width(steps, arguments.len())?;
                        work.push((Node::Operation(operation), depth + 1));
                        work.push((Node::Type(signature), depth + 1));
                        work.extend(arguments.iter().map(|value| (Node::Expr(value), depth + 1)));
                        0
                    }
                    K::EffectHandle {
                        computation,
                        handlers,
                        outer,
                    } => {
                        charge_width(steps, handlers.len().saturating_add(outer.len()))?;
                        work.push((Node::Expr(computation), depth + 1));
                        work.extend(outer.iter().map(|op| (Node::Operation(op), depth + 1)));
                        for handler in handlers {
                            charge_width(steps, handler.arms.len())?;
                            work.push((Node::Operation(&handler.operation), depth + 1));
                            work.push((Node::Type(&handler.signature), depth + 1));
                            work.extend(handler.arms.iter().map(|arm| (Node::Arm(arm), depth + 1)));
                        }
                        0
                    }
                    K::StaticAddress(_) => 0,
                    K::PublishLocalDef { captures, .. } => {
                        charge_width(steps, captures.len().saturating_add(1))?;
                        work.extend(
                            captures
                                .iter()
                                .map(|(_, value)| (Node::Expr(value), depth + 1)),
                        );
                        1
                    }
                    K::MemoryCellView(v) | K::MemoryStrView(v) | K::MemoryAddrPtr(v) => {
                        work.push((Node::Expr(v), depth + 1));
                        1
                    }
                    K::MemoryRefCellView { target, range } => {
                        work.push((Node::Expr(target), depth + 1));
                        if let Some(r) = range {
                            work.push((Node::Expr(r), depth + 1));
                        }
                        1
                    }
                    K::MemoryViewRoot(_) | K::MemoryViewEmpty => 0,
                    K::MemoryViewUnion(views) => {
                        charge_width(steps, views.len())?;
                        work.extend(views.iter().map(|v| (Node::Expr(v), depth + 1)));
                        1
                    }
                    K::MemoryEffectAtomic { view, target, .. } => {
                        if let Some(v) = view {
                            work.push((Node::Expr(v), depth + 1));
                        }
                        if let Some(t) = target {
                            work.push((Node::Expr(t), depth + 1));
                        }
                        1
                    }
                    K::MemoryEffectJoin(a, b) | K::MemorySeparated(a, b) => {
                        work.push((Node::Expr(a), depth + 1));
                        work.push((Node::Expr(b), depth + 1));
                        1
                    }
                    K::AssertReachability { value, targets } => {
                        charge_width(steps, targets.len().saturating_add(1))?;
                        work.push((Node::Expr(value), depth + 1));
                        work.extend(targets.iter().map(|t| (Node::Expr(t), depth + 1)));
                        1
                    }
                }
            }
            Node::Argument(argument) => {
                use n::NormalFormArgument as A;
                match argument {
                    A::Value(value) | A::ListSpread(value) => {
                        work.push((Node::Expr(value), depth + 1));
                        0
                    }
                    A::Literal { value, .. } => value.text_len(),
                    A::Tuple { items, .. } | A::List { items, .. } => {
                        charge_width(steps, items.len())?;
                        work.extend(items.iter().map(|value| (Node::Argument(value), depth + 1)));
                        0
                    }
                    A::If {
                        condition,
                        then_input,
                        else_input,
                        ..
                    } => {
                        work.push((Node::Expr(condition), depth + 1));
                        work.push((Node::Argument(then_input), depth + 1));
                        work.push((Node::Argument(else_input), depth + 1));
                        0
                    }
                    A::Block {
                        statements, result, ..
                    } => {
                        charge_width(steps, statements.len())?;
                        work.extend(
                            statements
                                .iter()
                                .map(|value| (Node::Expr(value), depth + 1)),
                        );
                        if let Some(result) = result {
                            work.push((Node::Argument(result), depth + 1));
                        }
                        0
                    }
                    A::Match { value, arms, .. } => {
                        charge_width(steps, arms.len().saturating_mul(3))?;
                        work.push((Node::Expr(value), depth + 1));
                        for arm in arms {
                            work.push((Node::Pattern(&arm.pattern), depth + 1));
                            if let Some(guard) = &arm.guard {
                                work.push((Node::Expr(guard), depth + 1));
                            }
                            work.push((Node::Argument(&arm.body), depth + 1));
                        }
                        0
                    }
                }
            }
            Node::Pattern(pattern) => {
                use n::Pattern as P;
                match pattern {
                    P::ErrorResult { label, inner } => {
                        if let Some(label) = label {
                            work.push((Node::Type(label), depth + 1));
                        }
                        work.push((Node::Pattern(inner), depth + 1));
                        0
                    }
                    P::OptionalPresent(inner)
                    | P::Observe { inner, .. }
                    | P::Binding { inner, .. } => {
                        work.push((Node::Pattern(inner), depth + 1));
                        0
                    }
                    P::Then { first, value, next } => {
                        work.push((Node::Pattern(first), depth + 1));
                        work.push((Node::Expr(value), depth + 1));
                        work.push((Node::Pattern(next), depth + 1));
                        0
                    }
                    P::Guard { pattern, condition } => {
                        work.push((Node::Pattern(pattern), depth + 1));
                        work.push((Node::Expr(condition), depth + 1));
                        0
                    }
                    P::Remap { pattern, bindings } => {
                        work.push((Node::Pattern(pattern), depth + 1));
                        bindings.len()
                    }
                    P::AnonymousRecord { names, fields } => {
                        charge_width(steps, fields.len())?;
                        if walk != Walk::Inspect {
                            charge_width(steps, names.len())?;
                            for name in names {
                                charge_width(steps, name.len())?;
                            }
                        }
                        work.extend(fields.iter().map(|value| (Node::Pattern(value), depth + 1)));
                        0
                    }
                    P::NominalType { fields, .. }
                    | P::Record { fields, .. }
                    | P::Variant { fields, .. }
                    | P::Tuple(fields)
                    | P::TypeTuple(fields)
                    | P::Or(fields)
                    | P::NormalForm {
                        arguments: fields, ..
                    } => {
                        charge_width(steps, fields.len())?;
                        work.extend(fields.iter().map(|value| (Node::Pattern(value), depth + 1)));
                        0
                    }
                    P::Literal(value) => literal_size(value),
                    P::CodeEvidence { outputs } => {
                        charge_width(steps, outputs.len())?;
                        work.extend(outputs.iter().map(|(_, ty)| (Node::Type(ty), depth + 1)));
                        0
                    }
                    P::OptionalAbsent | P::Wild | P::Unit => 0,
                }
            }
            Node::Type(_) => unreachable!(),
            Node::Arm(arm) => {
                work.push((Node::Pattern(&arm.pattern), depth + 1));
                if let Some(guard) = &arm.guard {
                    work.push((Node::Expr(guard), depth + 1));
                }
                work.push((Node::Expr(&arm.body), depth + 1));
                0
            }
            Node::Operation(operation) => {
                charge_width(steps, operation.arguments.len())?;
                work.extend(
                    operation
                        .arguments
                        .iter()
                        .map(|ty| (Node::Type(ty), depth + 1)),
                );
                0
            }
        };
        if walk != Walk::Inspect {
            charge_width(steps, size)?;
        }
        if work.len() as u64 > *steps {
            return Err(CopyBudgetExhausted::Steps.into());
        }
    }
    Ok(())
}
