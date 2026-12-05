//! Storage observations belong to one borrowed, immutable declaration world.
//! A failed budget is not a reusable statement about a type's storage phase.
use super::{
    Package, Sort, StorageError, Term, runtime_storage,
    storage_domains::Domains,
    storage_key::{OrderedSort, OrderedTerm, ordered_frames},
};
use std::collections::BTreeMap;

type Entries = BTreeMap<OrderedTerm, BTreeMap<usize, Result<(), StorageError>>>;

#[derive(Clone, Copy)]
enum Phase {
    Runtime,
    Comptime,
}

pub(super) struct StorageQueries<'a> {
    package: &'a Package,
    frames: BTreeMap<Vec<Vec<OrderedSort>>, usize>,
    runtime_entries: Entries,
    comptime_entries: Entries,
    domains: Domains<'a>,
}

impl<'a> StorageQueries<'a> {
    #[cfg(test)]
    pub(super) fn new(package: &'a Package) -> Self {
        Self {
            package,
            frames: BTreeMap::new(),
            runtime_entries: BTreeMap::new(),
            comptime_entries: BTreeMap::new(),
            domains: Domains::new(package),
        }
    }

    pub(super) fn with_declarations(
        package: &'a Package,
        declarations: &'a super::declarations::Declarations,
    ) -> Self {
        Self {
            package,
            frames: BTreeMap::new(),
            runtime_entries: BTreeMap::new(),
            comptime_entries: BTreeMap::new(),
            domains: Domains::admitted(package, declarations),
        }
    }

    /// Intern a complete sort environment once at the callable boundary. The
    /// query handle borrows the frames that were actually admitted for this ID.
    pub(super) fn scope<'s>(
        &'s mut self,
        frames: &'s [Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<StorageScope<'s, 'a>, StorageError> {
        *fuel = fuel
            .checked_sub(frames.len().saturating_add(1))
            .ok_or(StorageError::Budget)?;
        for frame in frames {
            *fuel = fuel.checked_sub(frame.len()).ok_or(StorageError::Budget)?;
        }
        let id = if frames.is_empty() {
            0
        } else {
            let key = ordered_frames(frames);
            if let Some(id) = self.frames.get(&key) {
                *id
            } else {
                let id = self.frames.len() + 1;
                self.frames.insert(key, id);
                id
            }
        };
        Ok(StorageScope {
            queries: self,
            frames,
            id,
        })
    }
}

pub(super) struct StorageScope<'s, 'a> {
    queries: &'s mut StorageQueries<'a>,
    frames: &'s [Vec<Sort>],
    id: usize,
}

impl StorageScope<'_, '_> {
    pub(super) fn check_runtime(
        &mut self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<(), StorageError> {
        self.check(Phase::Runtime, ty, fuel)
    }

    pub(super) fn check_comptime(
        &mut self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<(), StorageError> {
        self.check(Phase::Comptime, ty, fuel)
    }

    fn check(&mut self, phase: Phase, ty: &Term, fuel: &mut usize) -> Result<(), StorageError> {
        crate::type_computations::charge_term(ty, fuel)?;
        let entries = match phase {
            Phase::Runtime => &mut self.queries.runtime_entries,
            Phase::Comptime => &mut self.queries.comptime_entries,
        };
        let key = OrderedTerm(ty.clone());
        if let Some(scopes) = entries.get(&key) {
            if let Some(result) = scopes.get(&self.id) {
                return *result;
            }
            // A runtime domain admitted without ambient binders stays valid
            // under weakening. Rejections and open-domain evidence stay local.
            if matches!(phase, Phase::Runtime) && scopes.get(&0) == Some(&Ok(())) {
                return Ok(());
            }
        }
        let result = match phase {
            Phase::Runtime => runtime_storage::validate(
                ty,
                self.queries.package,
                self.frames,
                None,
                &self.queries.domains,
                fuel,
            ),
            Phase::Comptime => super::comptime_storage::validate_resolved(
                ty,
                self.queries.package,
                self.frames,
                None,
                fuel,
            ),
        };
        if !matches!(result, Err(StorageError::Budget)) {
            entries.entry(key).or_default().insert(self.id, result);
        }
        result
    }
}

#[cfg(test)]
impl StorageQueries<'_> {
    pub(super) fn check_runtime(
        &mut self,
        ty: &Term,
        frames: &[Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<(), StorageError> {
        self.scope(frames, fuel)?.check_runtime(ty, fuel)
    }

    pub(super) fn check_comptime(
        &mut self,
        ty: &Term,
        frames: &[Vec<Sort>],
        fuel: &mut usize,
    ) -> Result<(), StorageError> {
        self.scope(frames, fuel)?.check_comptime(ty, fuel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeclarationId, Primitive as P, program::Struct};

    #[test]
    fn closed_runtime_evidence_weakens_but_outer_binder_rejections_do_not() {
        let package = Package::default();
        let mut queries = StorageQueries::new(&package);
        let reference = Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        };
        let function = Term::Function {
            parameters: vec![crate::Parameter {
                sort: Sort::Type,
                ty: Term::Primitive(P::Type),
            }],
            result: Box::new(reference.clone()),
        };
        queries.check_runtime(&function, &[], &mut 1000).unwrap();
        assert!(matches!(
            queries.check_runtime(&reference, &[], &mut 1000),
            Err(StorageError::Invalid(_))
        ));
        let frames = [vec![Sort::Type]];
        let mut scope = queries.scope(&frames, &mut 1000).unwrap();
        // A full key traversal pays for the lookup; no layout walk remains.
        let mut remaining = 1000;
        crate::type_computations::charge_term(&function, &mut remaining).unwrap();
        let mut lookup = 1000 - remaining;
        scope.check_runtime(&function, &mut lookup).unwrap();
        assert_eq!(lookup, 0);
        scope.check_runtime(&reference, &mut 1000).unwrap();
        assert!(
            queries
                .check_runtime(&reference, &[vec![Sort::Runtime]], &mut 1000)
                .is_err()
        );
    }

    #[test]
    fn a_callable_checks_many_domains_in_the_same_admitted_sort_frame() {
        let package = Package::default();
        let mut queries = StorageQueries::new(&package);
        let mut slots = vec![Sort::Runtime; 512];
        slots[511] = Sort::Type;
        let frames = [slots];
        let bound = Term::Bound {
            depth: 0,
            index: 511,
            sort: Sort::Type,
        };
        let mut scope = queries.scope(&frames, &mut 1000).unwrap();
        let mut fuel = 64;
        for _ in 0..12 {
            scope.check_runtime(&bound, &mut fuel).unwrap();
        }
        let wrong_sort = [vec![Sort::Runtime; 512]];
        let mut other = queries.scope(&wrong_sort, &mut 1000).unwrap();
        assert!(matches!(
            other.check_runtime(&bound, &mut 64),
            Err(StorageError::Invalid(_))
        ));
    }

    #[test]
    fn failed_expansions_are_not_cached_and_warm_keys_still_cost_work() {
        let parameter = DeclarationId {
            package: 98,
            local: 1,
        };
        let declaration = DeclarationId {
            package: 98,
            local: 2,
        };
        let package = Package {
            structs: vec![Struct {
                declaration,
                name: "Container".into(),
                type_parameters: vec![parameter],
                parameter_types: vec![Term::Primitive(P::Type)],
                fields: (0..64)
                    .map(|i| {
                        (
                            format!("field{i}"),
                            Term::Rigid {
                                declaration: parameter,
                                sort: Sort::Type,
                            },
                        )
                    })
                    .collect(),
                requirements: vec![],
                capabilities: vec![],
                packed: crate::program::PackedMode::None,
            }]
            .into(),
            ..Default::default()
        };
        let ty = Term::Nominal {
            declaration,
            arguments: vec![Term::Record(
                (0..32)
                    .map(|i| (format!("input{i}"), Term::Primitive(P::Bool)))
                    .collect(),
            )],
        };
        let mut queries = StorageQueries::new(&package);
        assert_eq!(
            queries.check_runtime(&ty, &[], &mut 2000),
            Err(StorageError::Budget)
        );
        assert!(queries.runtime_entries.is_empty());
        queries.check_runtime(&ty, &[], &mut 100_000).unwrap();
        assert_eq!(queries.runtime_entries.len(), 1);
        // The same expansion is bounded in comptime storage too. A failed
        // query cannot reuse the successful runtime-phase evidence.
        assert_eq!(
            queries.check_comptime(&ty, &[], &mut 2000),
            Err(StorageError::Budget)
        );
        assert!(queries.comptime_entries.is_empty());
        queries.check_comptime(&ty, &[], &mut 100_000).unwrap();
        assert_eq!(queries.comptime_entries.len(), 1);
        assert_eq!(
            queries.check_comptime(&ty, &[], &mut 0),
            Err(StorageError::Budget)
        );
        queries.check_comptime(&ty, &[], &mut 2000).unwrap();
        let mut fuel = 2000;
        queries.check_runtime(&ty, &[], &mut fuel).unwrap();
        assert!(fuel < 2000);
        assert_eq!(
            queries.check_runtime(&ty, &[], &mut 0),
            Err(StorageError::Budget)
        );
        queries.check_runtime(&ty, &[], &mut 2000).unwrap();
    }

    #[test]
    fn frame_and_world_identity_are_part_of_storage_evidence() {
        let package = Package::default();
        let mut queries = StorageQueries::new(&package);
        let bound = Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        };
        queries
            .check_runtime(&bound, &[vec![Sort::Type]], &mut 1000)
            .unwrap();
        assert!(matches!(
            queries.check_runtime(&bound, &[], &mut 1000),
            Err(StorageError::Invalid(_))
        ));
        queries
            .check_runtime(&bound, &[vec![Sort::Type]], &mut 1000)
            .unwrap();
        assert_eq!(
            queries.runtime_entries[&OrderedTerm(bound.clone())].len(),
            2
        );
        let mut fuel = 16;
        assert_eq!(
            queries.check_runtime(&bound, &[vec![Sort::Type; 100]], &mut fuel),
            Err(StorageError::Budget)
        );
        assert!(fuel > 0 && fuel < 16);
        assert_eq!(queries.runtime_entries[&OrderedTerm(bound)].len(), 2);

        let declaration = DeclarationId {
            package: 98,
            local: 3,
        };
        let a = Package {
            structs: vec![Struct {
                declaration,
                name: "Value".into(),
                type_parameters: vec![],
                parameter_types: vec![],
                fields: vec![("value".into(), Term::Primitive(P::Bool))],
                requirements: vec![],
                capabilities: vec![],
                packed: crate::program::PackedMode::None,
            }]
            .into(),
            ..Default::default()
        };
        let mut b = a.clone();
        b.structs[0].fields[0].1 = Term::Primitive(P::Type);
        let nominal = Term::Nominal {
            declaration,
            arguments: vec![],
        };
        StorageQueries::new(&a)
            .check_runtime(&nominal, &[], &mut 1000)
            .unwrap();
        assert!(matches!(
            StorageQueries::new(&b).check_runtime(&nominal, &[], &mut 1000),
            Err(StorageError::Invalid(_))
        ));
    }

    #[test]
    fn storage_phase_and_world_cannot_share_incompatible_evidence() {
        let package = Package::default();
        let mut queries = StorageQueries::new(&package);
        let pointer = Term::Pointer(Box::new(Term::Primitive(P::Bool)));
        queries.check_runtime(&pointer, &[], &mut 1000).unwrap();
        assert!(matches!(
            queries.check_comptime(&pointer, &[], &mut 1000),
            Err(StorageError::Invalid(_))
        ));
        queries
            .check_comptime(&Term::Primitive(P::Type), &[], &mut 1000)
            .unwrap();
        assert!(matches!(
            queries.check_runtime(&Term::Primitive(P::Type), &[], &mut 1000),
            Err(StorageError::Invalid(_))
        ));
        queries.check_runtime(&pointer, &[], &mut 1000).unwrap();
        let mut fuel = 10;
        assert_eq!(
            queries.check_comptime(&pointer, &[vec![Sort::Type; 100]], &mut fuel),
            Err(StorageError::Budget)
        );
        assert!(fuel > 0);
        assert_eq!(
            queries.comptime_entries[&OrderedTerm(pointer.clone())].len(),
            1
        );

        let declaration = DeclarationId {
            package: 98,
            local: 4,
        };
        let a = Package {
            structs: vec![Struct {
                declaration,
                name: "Payload".into(),
                type_parameters: vec![],
                parameter_types: vec![],
                requirements: vec![],
                capabilities: vec![],
                fields: vec![("data".into(), Term::Primitive(P::Bool))],
                packed: crate::program::PackedMode::None,
            }]
            .into(),
            ..Default::default()
        };
        let mut b = a.clone();
        b.structs[0].fields[0].1 = pointer;
        let nominal = Term::Nominal {
            declaration,
            arguments: vec![],
        };
        StorageQueries::new(&a)
            .check_comptime(&nominal, &[], &mut 1000)
            .unwrap();
        assert!(matches!(
            StorageQueries::new(&b).check_comptime(&nominal, &[], &mut 1000),
            Err(StorageError::Invalid(_))
        ));
    }
}
