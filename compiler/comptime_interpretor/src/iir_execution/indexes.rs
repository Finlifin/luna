//! Positions and declaration relationships owned by one immutable IIR session.
//! No invocation values, mutable layouts or solver outcomes are retained here.
use super::*;

mod methods;
mod targets;

use methods::MethodIndex;
use targets::instance_positions;

pub(crate) struct GraphIndexes {
    pub(crate) templates: BTreeMap<DeclarationId, DeterministicMap<Arc<[Term]>, usize>>,
    pub(crate) functions: BTreeMap<DeclarationId, DeterministicMap<Arc<[Term]>, usize>>,
    pub(crate) contracts: MethodIndex,
    pub(crate) dispatch: MethodIndex,
    pub(crate) declarations: BTreeSet<DeclarationId>,
    pub(crate) nominals: DeterministicMap<Term, usize>,
    pub(crate) callables: BTreeMap<DeclarationId, DeterministicMap<Arc<[Term]>, usize>>,
    pub(crate) normal_forms: Arc<declaration_index::PositionMap>,
    pub(crate) implementations: Arc<DeterministicMap<(InterfaceInstance, Term), DeclarationId>>,
}

impl GraphIndexes {
    pub(crate) fn new(graph: &iir::Package, budget: &mut Budget) -> Result<Self, Error> {
        let before = usize::try_from(budget.steps).unwrap_or(usize::MAX);
        let mut fuel = before;
        let result = (|| {
            let callables = instance_positions(
                graph
                    .callable_identities
                    .iter()
                    .enumerate()
                    .map(|(index, identity)| (index, &identity.key)),
                &mut fuel,
            )?;
            let functions = instance_positions(
                graph
                    .functions
                    .iter()
                    .enumerate()
                    .map(|(index, function)| (index, &function.key)),
                &mut fuel,
            )?;
            let templates = instance_positions(
                graph
                    .templates
                    .iter()
                    .enumerate()
                    .flat_map(|(index, table)| table.targets().iter().map(move |key| (index, key))),
                &mut fuel,
            )?;
            let mut nominals = DeterministicMap::new();
            for (index, instance) in graph.nominals.iter().enumerate() {
                fuel = fuel.checked_sub(1).ok_or(())?;
                // Pay for copying and hashing the full instance key once. The
                // immutable graph session shares this index across invocations.
                nir::type_computations::charge_term(&instance.ty, &mut fuel).map_err(|_| ())?;
                nominals.insert(instance.ty.clone(), index);
            }
            let mut normal_forms = declaration_index::PositionMap::with_capacity_and_hasher(
                graph.normal_forms.len(),
                declaration_index::FastIdBuildHasher,
            );
            for (index, head) in graph.normal_forms.iter().enumerate() {
                fuel = fuel.checked_sub(1).ok_or(())?;
                normal_forms.insert(head.declaration, index);
            }
            let mut implementations = DeterministicMap::new();
            for dispatch in &graph.dispatch {
                fuel = fuel.checked_sub(1).ok_or(())?;
                nir::type_computations::charge_term(&dispatch.subject, &mut fuel)
                    .map_err(|_| ())?;
                for argument in &dispatch.interface_arguments {
                    nir::type_computations::charge_term(argument, &mut fuel).map_err(|_| ())?;
                }
                implementations.insert(
                    (dispatch.interface_instance(), dispatch.subject.clone()),
                    dispatch.implementation,
                );
            }
            let contracts = MethodIndex::contracts(graph, &mut fuel)?;
            let dispatch = MethodIndex::dispatch(graph, &mut fuel)?;
            let declarations = super::nominals::declaration_identities(graph, &mut fuel)?;
            Ok(Self {
                templates,
                functions,
                contracts,
                dispatch,
                declarations,
                nominals,
                callables,
                normal_forms: Arc::new(normal_forms),
                implementations: Arc::new(implementations),
            })
        })();
        budget.steps -= (before - fuel) as u64;
        result.map_err(|()| Error {
            kind: ErrorKind::StepsExhausted,
            source: None,
        })
    }
}

impl<'a> Interpreter<'a> {
    /// Exact immutable instance lookup. Callers that already budget traversal of
    /// the type may use this directly; this stores no formation verdicts.
    pub(crate) fn concrete_nominal(&self, ty: &Term) -> Option<ConcreteNominal<'a>> {
        let graph = self.graph?;
        let indexes = self.graph_indexes.as_ref()?;
        if let Some(index) = indexes.nominals.get(ty) {
            return Some(ConcreteNominal::borrowed(
                &graph.nominals[*index].definition,
            ));
        }
        // Published batches are concrete definitions with their own identities.
        // Do not treat a missing generic instance as an empty-telescope type.
        let Term::Nominal {
            declaration,
            arguments,
        } = ty
        else {
            return None;
        };
        if !arguments.is_empty() {
            return None;
        }
        if let Some(definition) = self.structs.handle(declaration) {
            Some(ConcreteNominal::Struct(definition))
        } else if let Some(definition) = self.enums.handle(declaration) {
            Some(ConcreteNominal::Enum(definition))
        } else {
            self.newtypes
                .handle(declaration)
                .map(ConcreteNominal::Newtype)
        }
    }

    pub(crate) fn concrete_nominal_metered(
        &mut self,
        ty: &Term,
    ) -> Result<Option<ConcreteNominal<'a>>, Error> {
        self.tick(None)?;
        let before = usize::try_from(self.budget.steps).unwrap_or(usize::MAX);
        let mut fuel = before;
        let result = nir::type_computations::charge_term(ty, &mut fuel);
        self.budget.steps -= (before - fuel) as u64;
        result.map_err(|_| self.failure(ErrorKind::StepsExhausted, None))?;
        Ok(self.concrete_nominal(ty))
    }
}

#[cfg(test)]
mod tests;
