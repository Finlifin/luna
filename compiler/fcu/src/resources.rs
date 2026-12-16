//! The ability to transfer a value exactly once is universal. The obligation
//! to do so depends on the owned representation and the caller's evidence.

use semantic_pool::{DeclId, TermData, TermId};

use crate::{DeclKind, Fcu, TypeHeadKey};

/// A nominal field can mention a parameter underneath a wrapper or another
/// nominal application. Resolve each binder in the scope of its argument.
pub struct ExactUseArgs<'a> {
    pub values: &'a [TermId],
    pub parent: Option<&'a ExactUseArgs<'a>>,
}

impl Fcu {
    /// `exact` names abstract inputs for which discardability is unavailable.
    /// A pointer does not own its pointee. A closure owns its captured values.
    pub fn requires_exact_use(&self, ty: TermId, exact: &[TermId]) -> bool {
        self.exact_use_inner(ty, exact, None, 0)
    }

    /// Like `requires_exact_use`, resolving `Bound` variables against an outer
    /// argument environment chain.
    pub fn requires_exact_use_with_args(
        &self,
        ty: TermId,
        exact: &[TermId],
        args: Option<&ExactUseArgs<'_>>,
    ) -> bool {
        self.exact_use_inner(ty, exact, args, 0)
    }

    fn exact_use_inner(
        &self,
        ty: TermId,
        exact: &[TermId],
        args: Option<&ExactUseArgs<'_>>,
        depth: usize,
    ) -> bool {
        if depth > 96 {
            // Exhaustion cannot authorize an implicit discard.
            return true;
        }
        if exact.contains(&ty) {
            return true;
        }
        let owns = |&child: &TermId| self.exact_use_inner(child, exact, args, depth + 1);
        match self.pool.view(ty) {
            TermData::Bound {
                depth: 0, index, ..
            } => args.is_some_and(|env| {
                env.values
                    .get(index as usize)
                    .is_some_and(|&arg| self.exact_use_inner(arg, exact, env.parent, depth + 1))
            }),
            TermData::Optional(inner) | TermData::TypeCore { body: inner, .. } => owns(&inner),
            TermData::Tuple(elems)
            | TermData::Closure {
                environment: elems, ..
            } => elems.iter().any(owns),
            TermData::Record(fields) => fields.iter().any(|(_, field)| owns(field)),
            TermData::ErrorResult { errors, result } => owns(&result) || errors.iter().any(owns),
            TermData::DeferredErrorResult { errors, result } => owns(&result) || owns(&errors),
            TermData::Nominal { decl, args: values } => {
                if let Some(linear) = self.protocols.linear_trait {
                    let matched = if let Some(outer) = args {
                        if outer.parent.is_none() {
                            self.type_satisfies_trait_impl_with_env(linear, ty, outer.values)
                        } else {
                            self.find_matching_trait_impl(linear, ty, &[], exact)
                                .is_some()
                        }
                    } else {
                        self.find_matching_trait_impl(linear, ty, &[], exact)
                            .is_some()
                    };
                    if matched {
                        return true;
                    }
                }
                let env = ExactUseArgs {
                    values: &values,
                    parent: args,
                };
                self.nominal_fields_exact_use(decl, exact, Some(&env), depth + 1)
            }
            TermData::NormalForm { args, .. } => args.iter().any(owns),
            TermData::ValTuple(values)
            | TermData::ValListConcat { parts: values, .. }
            | TermData::ValNominal {
                variant: None,
                fields: values,
                ..
            } => values.iter().any(owns),
            _ => false,
        }
    }

    /// Check the declaration before substitution, e.g. for conflicting impls.
    pub fn nominal_requires_exact_use(&self, decl: DeclId) -> bool {
        self.nominal_exact_use(decl, &[], None, 0)
    }

    fn nominal_exact_use(
        &self,
        decl: DeclId,
        exact: &[TermId],
        args: Option<&ExactUseArgs<'_>>,
        depth: usize,
    ) -> bool {
        if self.protocols.linear_trait.is_some_and(|linear| {
            !self
                .impl_index
                .lookup_bucket(linear, TypeHeadKey::nominal(decl))
                .is_empty()
        }) {
            return true;
        }
        self.nominal_fields_exact_use(decl, exact, args, depth)
    }

    fn nominal_fields_exact_use(
        &self,
        decl: DeclId,
        exact: &[TermId],
        args: Option<&ExactUseArgs<'_>>,
        depth: usize,
    ) -> bool {
        let Some(header) = self.decls.nominals.get(decl.0) else {
            return false;
        };
        let owns_field =
            |pair: &[u32]| self.exact_use_inner(TermId(pair[1]), exact, args, depth + 1);
        match header.kind {
            DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype => self
                .pool
                .extra_slice(header.fields)
                .chunks_exact(2)
                .any(owns_field),
            DeclKind::Enum | DeclKind::SyntheticEnum => {
                let Some((&count, mut words)) =
                    self.pool.extra_slice(header.variants).split_first()
                else {
                    return false;
                };
                for _ in 0..count {
                    let [_, _, len, rest @ ..] = words else {
                        return true;
                    };
                    let Some((fields, tail)) = rest.split_at_checked(*len as usize * 2) else {
                        return true;
                    };
                    if fields.chunks_exact(2).any(owns_field) {
                        return true;
                    }
                    words = tail;
                }
                false
            }
            _ => false,
        }
    }
}
