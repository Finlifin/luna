//! Immutable source layouts with invocation-local generated definitions.
use super::*;

pub(super) struct Catalog<'a, S, T> {
    pub(super) base: Arc<BTreeMap<DeclarationId, T>>,
    indexed: Option<(&'a [S], Arc<declaration_index::PositionMap>)>,
    local: BTreeMap<DeclarationId, T>,
}

impl<S, T> Default for Catalog<'_, S, T> {
    fn default() -> Self {
        Self {
            base: Arc::new(BTreeMap::new()),
            indexed: None,
            local: BTreeMap::new(),
        }
    }
}

impl<'a, S, T> Catalog<'a, S, T> {
    pub(super) fn published(&self) -> &BTreeMap<DeclarationId, T> {
        &self.local
    }

    pub(super) fn from_base(base: Arc<BTreeMap<DeclarationId, T>>) -> Self {
        Self {
            base,
            indexed: None,
            local: BTreeMap::new(),
        }
    }

    pub(super) fn from_indexed(
        slice: &'a [S],
        positions: Arc<declaration_index::PositionMap>,
    ) -> Self {
        Self {
            base: Arc::new(BTreeMap::new()),
            indexed: Some((slice, positions)),
            local: BTreeMap::new(),
        }
    }

    pub(super) fn indexed_positions(&self) -> Option<Arc<declaration_index::PositionMap>> {
        self.indexed.as_ref().map(|(_, pos)| Arc::clone(pos))
    }

    pub(super) fn contains_key(&self, id: &DeclarationId) -> bool {
        self.local.contains_key(id)
            || self.base.contains_key(id)
            || self
                .indexed
                .as_ref()
                .is_some_and(|(_, pos)| pos.contains_key(id))
    }

    pub(super) fn remove(&mut self, id: &DeclarationId) -> Option<T> {
        self.local.remove(id)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.base.len() + self.indexed.as_ref().map_or(0, |(_, pos)| pos.len()) + self.local.len()
    }
}

impl<'a, S, T: std::ops::Deref<Target = S>> Catalog<'a, S, T> {
    pub(super) fn get(&self, id: &DeclarationId) -> Option<&S> {
        self.local
            .get(id)
            .map(std::ops::Deref::deref)
            .or_else(|| self.base.get(id).map(std::ops::Deref::deref))
            .or_else(|| {
                self.indexed
                    .as_ref()
                    .and_then(|(slice, pos)| pos.get(id).map(|&index| &slice[index]))
            })
    }
}

impl<'a, S, T: Clone + From<&'a S>> Catalog<'a, S, T> {
    pub(super) fn handle(&self, id: &DeclarationId) -> Option<T> {
        self.local
            .get(id)
            .cloned()
            .or_else(|| self.base.get(id).cloned())
            .or_else(|| {
                self.indexed
                    .as_ref()
                    .and_then(|(slice, pos)| pos.get(id).map(|&index| T::from(&slice[index])))
            })
    }

    pub(super) fn insert(&mut self, id: DeclarationId, definition: T) -> Option<T> {
        if let Some(existing) = self.base.get(&id) {
            return Some(existing.clone());
        }
        if let Some((slice, pos)) = &self.indexed
            && let Some(&index) = pos.get(&id)
        {
            return Some(T::from(&slice[index]));
        }
        self.local.insert(id, definition)
    }
}

impl<'a, S, T: std::ops::Deref<Target = S>> std::ops::Index<&DeclarationId> for Catalog<'a, S, T> {
    type Output = S;

    fn index(&self, id: &DeclarationId) -> &S {
        self.get(id).expect("registered layout declaration")
    }
}
