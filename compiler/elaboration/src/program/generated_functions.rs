//! Recursive instance reservations, checked interfaces and completed bodies.
use super::*;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct InstanceKey {
    pub owner: OwnerId,
    pub declaration_inputs: Vec<Term>,
    pub ordinary_inputs: Vec<Option<Term>>,
    pub signature: Term,
}

#[derive(Clone, Copy)]
pub(super) struct Checkpoint {
    reservations: usize,
    bodies: usize,
}

impl Checkpoint {
    pub(super) fn reservations_count(self) -> usize {
        self.reservations
    }

    pub(super) fn bodies_count(self) -> usize {
        self.bodies
    }
}

impl std::fmt::Display for Checkpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(generated-functions-checkpoint (reservations {}) (bodies {}))",
            self.reservations, self.bodies
        )
    }
}

#[derive(Default)]
pub(super) struct GeneratedFunctions {
    next: u32,
    instances: HashMap<Arc<InstanceKey>, usize>,
    reservations: Vec<(Arc<InstanceKey>, nir::function_parameters::Declaration)>,
    checking: BTreeMap<DeclarationId, n::FunctionDeclaration>,
    bodies: Vec<n::Function>,
    positions: BTreeMap<DeclarationId, usize>,
}

impl GeneratedFunctions {
    pub(super) fn fork_shared(&self) -> Self {
        Self {
            next: self.next,
            instances: self.instances.clone(),
            reservations: self.reservations.clone(),
            checking: self.checking.clone(),
            bodies: self.bodies.clone(),
            positions: self.positions.clone(),
        }
    }

    pub(super) fn reset_to_checkpoint(&mut self, checkpoint: Checkpoint, next: u32) {
        for function in self.bodies.drain(checkpoint.bodies..) {
            self.positions.remove(&function.declaration);
        }
        for (key, inputs) in self.reservations.drain(checkpoint.reservations..) {
            self.checking.remove(&inputs.declaration);
            self.instances.remove(&key);
        }
        self.next = next;
    }

    pub(super) fn snapshot_counts(&self) -> (u32, usize, usize) {
        (self.next, self.bodies.len(), self.reservations.len())
    }

    pub(super) fn next_identity(&self) -> u32 {
        self.next
    }

    pub(super) fn advance_next(&mut self, delta: u32) {
        self.next = self
            .next
            .checked_add(delta)
            .expect("generated function identity overflow");
    }

    pub(super) fn bodies_len(&self) -> usize {
        self.bodies.len()
    }

    pub(super) fn reservations_len(&self) -> usize {
        self.reservations.len()
    }

    pub(super) fn checking_len(&self) -> usize {
        self.checking.len()
    }

    pub(super) fn bodies_since(&self, start: usize) -> &[n::Function] {
        &self.bodies[start..]
    }

    pub(super) fn bodies_slice(&self) -> &[n::Function] {
        &self.bodies
    }

    pub(super) fn reservations_since(
        &self,
        start: usize,
    ) -> &[(Arc<InstanceKey>, nir::function_parameters::Declaration)] {
        &self.reservations[start..]
    }

    pub(super) fn replay_bundle(
        &mut self,
        reservations: &[(Arc<InstanceKey>, nir::function_parameters::Declaration)],
        bodies: &[n::Function],
    ) -> bool {
        for (key, inputs) in reservations {
            if self.instances.contains_key(key)
                || self.checking.contains_key(&inputs.declaration)
                || self.positions.contains_key(&inputs.declaration)
            {
                return false;
            }
        }
        for function in bodies {
            if self.positions.contains_key(&function.declaration) {
                return false;
            }
        }
        for (key, inputs) in reservations {
            let slot = self.reservations.len();
            self.instances.insert(Arc::clone(key), slot);
            self.reservations.push((Arc::clone(key), inputs.clone()));
        }
        for function in bodies {
            self.publish(function.clone());
        }
        true
    }

    pub(super) fn restore_hydrated(&mut self, next: u32, bodies: Vec<n::Function>) {
        self.next = next;
        for body in bodies {
            self.publish(body);
        }
    }

    pub(super) fn fresh_identity(&mut self, span: Span) -> Result<DeclarationId, Error> {
        let local = self.next;
        self.next = local
            .checked_add(1)
            .ok_or_else(|| error(span, "generated function identity exhausted"))?;
        Ok(DeclarationId {
            package: u64::MAX - 1,
            local,
        })
    }

    pub(super) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            reservations: self.reservations.len(),
            bodies: self.bodies.len(),
        }
    }

    pub(super) fn instance(&self, key: &InstanceKey) -> Option<DeclarationId> {
        let &slot = self.instances.get(key)?;
        Some(self.reservations[slot].1.declaration)
    }

    pub(super) fn instance_owner(&self, id: DeclarationId) -> Option<OwnerId> {
        (id.package == u64::MAX - 1).then(|| {
            self.reservations
                .iter()
                .rev()
                .find(|(_, inputs)| inputs.declaration == id)
                .map(|(key, _)| key.owner)
        })?
    }

    pub(super) fn reserve(
        &mut self,
        key: InstanceKey,
        inputs: nir::function_parameters::Declaration,
    ) -> Arc<InstanceKey> {
        let key = Arc::new(key);
        let previous = self.instances.insert(key.clone(), self.reservations.len());
        debug_assert!(previous.is_none());
        self.reservations.push((key.clone(), inputs));
        key
    }

    pub(super) fn parameter_declarations(
        &self,
    ) -> impl Iterator<Item = &nir::function_parameters::Declaration> {
        self.reservations.iter().map(|(_, inputs)| inputs)
    }

    /// Make the checked interface visible while its owner elaborates the body.
    /// It belongs to the same transaction as the instance reservation.
    pub(super) fn begin_body(&mut self, interface: n::FunctionDeclaration) {
        let previous = self.checking.insert(interface.declaration, interface);
        debug_assert!(previous.is_none());
    }

    pub(super) fn remove_checking(&mut self, id: DeclarationId) {
        self.checking.remove(&id);
    }

    pub(super) fn finish_body(
        &mut self,
        id: DeclarationId,
        body: n::Expr,
        runtime_deliveries: BTreeMap<nir::RuntimeId, n::Expr>,
    ) {
        let interface = self
            .checking
            .remove(&id)
            .expect("active instance interface");
        self.publish(n::Function {
            interface,
            body,
            runtime_deliveries,
        });
    }

    pub(super) fn declaration(&self, id: DeclarationId) -> Option<&n::FunctionDeclaration> {
        self.checking
            .get(&id)
            .or_else(|| self.body(id).map(|f| &f.interface))
    }

    pub(super) fn publish(&mut self, function: n::Function) {
        let previous = self
            .positions
            .insert(function.declaration, self.bodies.len());
        debug_assert!(previous.is_none());
        self.bodies.push(function);
    }

    pub(super) fn body(&self, id: DeclarationId) -> Option<&n::Function> {
        self.positions.get(&id).map(|slot| &self.bodies[*slot])
    }

    // Nested successes belong to their enclosing attempt. Identities already
    // issued may occur in diagnostics or retained work and are never recycled.
    pub(super) fn rollback(&mut self, checkpoint: Checkpoint) {
        if self.reservations.len() > checkpoint.reservations {
            let dropped = self.reservations.len() - checkpoint.reservations;
            crate::timings::count(|| format!("gen_fn_rollback_entries:{dropped}"));
            let _t = crate::timings::detail("open.rollback_nonempty");
        }
        for function in self.bodies.drain(checkpoint.bodies..) {
            self.positions.remove(&function.declaration);
        }
        for (key, inputs) in self.reservations.drain(checkpoint.reservations..) {
            self.checking.remove(&inputs.declaration);
            self.instances.remove(&key);
        }
    }

    pub(super) fn into_bodies(self) -> Vec<n::Function> {
        self.bodies
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(owner: u32) -> InstanceKey {
        InstanceKey {
            owner: OwnerId::new(hir::hir_id::LocalDefId::new(owner)),
            declaration_inputs: vec![],
            ordinary_inputs: vec![],
            signature: Term::Function {
                parameters: vec![],
                result: Box::new(p(P::Bool)),
            },
        }
    }

    fn declaration(id: DeclarationId) -> n::FunctionDeclaration {
        n::FunctionDeclaration {
            declaration: id,
            source: n::SourceRange::generated(id.local),
            signature: key(0).signature,
            phase: n::FunctionPhase::Runtime,
            name: "example".into(),
            inline: false,
            pure: false,
            is_unsafe: false,
            type_parameters: vec![],
            parameters: vec![],
            env_parameters: vec![],
            defaults: vec![],
            capabilities: vec![],
            requirements: vec![],
            preconditions: vec![],
            postconditions: vec![],
            outcomes: None,
            result_reachability: vec![],
            result_binding: None,
            result_type_binder: None,
            result_guarantees: vec![],
            entry_snapshots: vec![],
        }
    }

    #[test]
    fn enclosing_failure_retires_nested_reservations_without_reusing_identities() {
        let mut generated = GeneratedFunctions::default();
        let reserve = |generated: &mut GeneratedFunctions, owner| {
            let id = generated.fresh_identity(Span::default()).unwrap();
            generated.reserve(
                key(owner),
                nir::function_parameters::Declaration {
                    declaration: id,
                    parameters: vec![],
                    domains: vec![],
                },
            );
            id
        };
        let committed = reserve(&mut generated, 1);
        let outer = generated.checkpoint();
        let recursive = reserve(&mut generated, 2);
        assert!(generated.declaration(recursive).is_none());
        generated.begin_body(declaration(recursive));
        assert_eq!(
            generated.declaration(recursive),
            Some(&declaration(recursive))
        );
        assert!(generated.body(recursive).is_none());
        let inner = generated.checkpoint();
        let failed = reserve(&mut generated, 3);
        generated.begin_body(declaration(failed));
        generated.rollback(inner);
        assert!(generated.declaration(failed).is_none());
        assert!(generated.declaration(recursive).is_some());
        assert_eq!(generated.instance(&key(2)), Some(recursive));
        assert_eq!(generated.instance(&key(3)), None);
        let retried = reserve(&mut generated, 3);
        assert_ne!(failed, retried);
        generated.begin_body(declaration(retried));
        generated.finish_body(
            retried,
            n::Expr {
                ty: p(P::Bool),
                source: n::SourceRange::generated(retried.local),
                kind: K::Literal(n::Literal::Bool(true)),
            },
            BTreeMap::new(),
        );
        assert_eq!(
            generated.declaration(retried),
            Some(&generated.body(retried).unwrap().interface)
        );
        generated.rollback(outer);
        assert!(generated.declaration(recursive).is_none());
        assert!(generated.declaration(retried).is_none());
        assert!(generated.body(retried).is_none());
        assert_eq!(generated.instance(&key(1)), Some(committed));
        assert_eq!(generated.instance(&key(2)), None);
        assert_eq!(generated.instance(&key(3)), None);
        let retained: Vec<_> = generated
            .parameter_declarations()
            .map(|d| d.declaration)
            .collect();
        assert_eq!(retained, [committed]);
    }
}
