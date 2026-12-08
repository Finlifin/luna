//! Equality and evidence-based refutation for error-result types. Error labels
//! form a set, unlike ordered repeated effect occurrences. Failed matching is
//! never evidence that a label is absent or distinct.
use super::*;

impl Search<'_> {
    pub(super) fn error_result_distinct(
        &mut self,
        left: usize,
        right: usize,
        classes: &Classes,
        assignment: &[Option<bool>],
    ) -> Result<bool, UnknownReason> {
        if !matches!(self.terms.nodes[left], Term::ErrorResult { .. })
            && !matches!(self.terms.nodes[right], Term::ErrorResult { .. })
        {
            return Ok(false);
        }
        let Some((left, lr)) = self.error_result_view(left, classes)? else {
            return Ok(false);
        };
        let Some((right, rr)) = self.error_result_view(right, classes)? else {
            return Ok(false);
        };
        // An opaque success can add labels, but cannot remove an explicit one.
        // Absence needs a closed destination, not a closed source residual.
        let mut closed = [false; 2];
        for (slot, root) in [lr, rr].into_iter().enumerate() {
            for index in classes.ordered_members(root, &mut self.steps)? {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                let term = &self.terms.nodes[index];
                closed[slot] |= constructor(term).is_some()
                    || matches!(term, Term::Record(_))
                    || self.context.is_builtin_normal_type(term);
            }
            if !closed[slot] {
                for (atom, value) in self.atoms.iter().zip(assignment) {
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    match (atom, value) {
                        (Atom::Qualified(query), Some(truth))
                            if self
                                .terms
                                .ids
                                .get(&query.ty)
                                .is_some_and(|&id| classes.root(id) == root)
                                && ((query.qualifier == TypeQualifier::ErrorResult && !*truth)
                                    || (query.qualifier != TypeQualifier::ErrorResult
                                        && *truth)) =>
                        {
                            closed[slot] = true;
                            break;
                        }
                        (Atom::Kind(query), Some(true))
                            if self
                                .terms
                                .ids
                                .get(&query.ty)
                                .is_some_and(|&id| classes.root(id) == root) =>
                        {
                            closed[slot] = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        if closed.into_iter().all(|known| known)
            && self.distinct_type_classes(lr, rr, classes, assignment, &mut BTreeSet::new(), 0)?
        {
            return Ok(true);
        }
        for (source, destination, destination_closed) in
            [(&left, &right, closed[1]), (&right, &left, closed[0])]
        {
            if !destination_closed {
                continue;
            }
            for label in source {
                let mut absent = true;
                for candidate in destination {
                    self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                    if label == candidate
                        || !self.distinct_type_classes(
                            *label,
                            *candidate,
                            classes,
                            assignment,
                            &mut BTreeSet::new(),
                            0,
                        )?
                    {
                        absent = false;
                        break;
                    }
                }
                if absent {
                    return Ok(true);
                }
            }
            // Pigeonhole / bipartite matching over provably pairwise-distinct
            // source labels: a closed destination cannot absorb extra labels
            // into its success tail, so any pairwise-distinct source subset must
            // map injectively into compatible destination slots.
            if source.len() > 1 && source.len() <= 32 && destination.len() <= 32 {
                let src: Vec<usize> = source.iter().copied().collect();
                let dst: Vec<usize> = destination.iter().copied().collect();
                let n = src.len();
                let mut distinct_pairs = vec![vec![false; n]; n];
                let mut degrees = vec![0usize; n];
                for i in 0..n {
                    for j in (i + 1)..n {
                        self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                        if self.distinct_type_classes(
                            src[i],
                            src[j],
                            classes,
                            assignment,
                            &mut BTreeSet::new(),
                            0,
                        )? {
                            distinct_pairs[i][j] = true;
                            distinct_pairs[j][i] = true;
                            degrees[i] += 1;
                            degrees[j] += 1;
                        }
                    }
                }
                let mut order: Vec<usize> = (0..n).collect();
                order.sort_by(|&a, &b| degrees[b].cmp(&degrees[a]).then_with(|| a.cmp(&b)));
                let mut clique = Vec::new();
                for idx in order {
                    if clique.iter().all(|&member| distinct_pairs[idx][member]) {
                        clique.push(idx);
                    }
                }
                if clique.len() > dst.len() {
                    return Ok(true);
                }
                if clique.len() > 1 {
                    let mut adj = vec![Vec::new(); clique.len()];
                    for (ci, &si) in clique.iter().enumerate() {
                        for (dj, &d) in dst.iter().enumerate() {
                            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                            if src[si] == d
                                || !self.distinct_type_classes(
                                    src[si],
                                    d,
                                    classes,
                                    assignment,
                                    &mut BTreeSet::new(),
                                    0,
                                )?
                            {
                                adj[ci].push(dj);
                            }
                        }
                    }
                    let mut match_dst = vec![None; dst.len()];
                    let mut matched = 0usize;
                    for ci in 0..clique.len() {
                        let mut seen = vec![false; dst.len()];
                        if self.error_row_augment(ci, &adj, &mut match_dst, &mut seen)? {
                            matched += 1;
                        } else {
                            break;
                        }
                    }
                    if matched < clique.len() {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn error_row_augment(
        &mut self,
        u: usize,
        adj: &[Vec<usize>],
        match_dst: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> Result<bool, UnknownReason> {
        for &v in &adj[u] {
            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
            if seen[v] {
                continue;
            }
            seen[v] = true;
            if match_dst[v].is_none()
                || self.error_row_augment(match_dst[v].unwrap(), adj, match_dst, seen)?
            {
                match_dst[v] = Some(u);
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(super) fn error_result_congruent(
        &mut self,
        left: usize,
        right: usize,
        classes: &Classes,
    ) -> Result<bool, UnknownReason> {
        if !matches!(self.terms.nodes[left], Term::ErrorResult { .. })
            && !matches!(self.terms.nodes[right], Term::ErrorResult { .. })
        {
            return Ok(false);
        }
        let Some(left) = self.error_result_view(left, classes)? else {
            return Ok(false);
        };
        let Some(right) = self.error_result_view(right, classes)? else {
            return Ok(false);
        };
        Ok(left == right)
    }

    /// Follow only branch-proved aliases. A cyclic tail remains open: error
    /// labels are idempotent, so such an equation is not itself contradictory.
    pub(super) fn error_result_view(
        &mut self,
        start: usize,
        classes: &Classes,
    ) -> Result<Option<(BTreeSet<usize>, usize)>, UnknownReason> {
        let terms = self.terms;
        let mut labels = BTreeSet::new();
        let mut current = start;
        let mut seen = BTreeSet::new();
        for _ in 0..self.max_depth.min(128) {
            self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
            let Term::ErrorResult { errors, result } = &terms.nodes[current] else {
                return Ok(Some((labels, classes.root(current))));
            };
            for error in errors {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                labels.insert(classes.root(terms.ids[error]));
            }
            let result = terms.ids[result.as_ref()];
            let root = classes.root(result);
            if !seen.insert(root) {
                return Ok(None);
            }
            let mut next = None;
            let mut cyclic = false;
            for index in
                std::iter::once(result).chain(classes.ordered_members(root, &mut self.steps)?)
            {
                self.tick().map_err(|()| UnknownReason::BudgetExhausted)?;
                // An ordinary representative closes the residual even when a
                // contradictory branch also equates it with an error wrapper.
                // Following that wrapper would hide the contradiction in a
                // spurious cycle instead of checking its explicit labels.
                let term = &terms.nodes[index];
                if constructor(term).is_some()
                    || matches!(term, Term::Record(_))
                    || self.context.is_builtin_normal_type(term)
                {
                    return Ok(Some((labels, root)));
                }
                let Term::ErrorResult { errors, result } = &terms.nodes[index] else {
                    continue;
                };
                let target = classes.root(terms.ids[result.as_ref()]);
                if seen.contains(&target) {
                    cyclic |= !errors.is_empty();
                    continue;
                }
                next.get_or_insert(index);
            }
            match next {
                Some(index) => current = index,
                None if cyclic => return Ok(None),
                None => return Ok(Some((labels, root))),
            }
        }
        Err(UnknownReason::BudgetExhausted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frozen_types(fields: Vec<nir::Term>) -> nir::Term {
        nir::Term::NominalValue {
            ty: Box::new(nir::Term::NormalForm {
                head: nir::DeclarationId {
                    package: 87,
                    local: 3,
                },
                sort: nir::Sort::Type,
                arguments: vec![nir::Term::Primitive(nir::Primitive::Type)],
            }),
            variant: None,
            fields,
        }
    }

    #[test]
    fn tuple_error_absence_requires_registration_without_unpacking_the_head() {
        let head = DeclarationId {
            package: 87,
            local: 1,
        };
        let tuple = |field| Term::NormalForm {
            head,
            sort: Sort::Type,
            arguments: vec![frozen_types(vec![field])],
        };
        let boolean = Term::Primitive(nir::Primitive::Bool);
        let character = Term::Primitive(nir::Primitive::Char);
        let open = Term::error_result(
            vec![boolean.clone()],
            Term::Rigid {
                declaration: DeclarationId {
                    package: 87,
                    local: 2,
                },
                sort: Sort::Type,
            },
        );
        let nested = tuple(Term::error_result(vec![boolean.clone()], character.clone()));
        let mut context = Context::default();
        context.admit_congruence(head);
        context.admit_tuple_head(head);
        for goal in [
            Formula::equal(open.clone(), nested.clone()).negate(),
            Formula::equal(nested, open).negate(),
        ] {
            let Outcome::Entailed(proof) = context.prove(goal.clone(), Budget::default()) else {
                panic!("Tuple itself is ordinary even when one element is error-qualified");
            };
            context.verify_proof(&proof, Budget::default()).unwrap();
            let mut opaque = context.fork();
            std::sync::Arc::make_mut(&mut opaque.theory.constructors.tuple_heads).clear();
            assert!(opaque.verify_proof(&proof, Budget::default()).is_err());
            assert!(!matches!(
                opaque.prove(goal, Budget::default()),
                Outcome::Entailed(_)
            ));
        }
        assert!(
            !matches!(
                context.prove(
                    Formula::equal(tuple(boolean), tuple(character)).negate(),
                    Budget::default()
                ),
                Outcome::Entailed(_)
            ),
            "classification must not introduce Tuple injectivity"
        );
    }
}
