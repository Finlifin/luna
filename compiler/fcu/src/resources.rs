//! The ability to transfer a value exactly once is universal. The obligation
//! to do so depends on the owned representation and the caller's evidence.

use semantic_pool::{DeclId, RawTag, TermData, TermId};

use crate::{DeclKind, Fcu, TypeHeadKey};

const TYPE_PROP_LINEAR_KNOWN: u8 = 1 << 2;
const TYPE_PROP_LINEAR_VAL: u8 = 1 << 3;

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
        // Only a top-level query has the full depth budget. Subqueries
        // additionally depend on the enclosing binder and must not share
        // answers with a standalone query for the same term.
        if !exact.is_empty() {
            return self.exact_use_inner(ty, exact, None, 0);
        }
        if matches!(
            self.pool.raw_tag(ty),
            RawTag::PRIMITIVE | RawTag::PRIMITIVE_BIT_VEC | RawTag::POINTER
        ) {
            return false;
        }
        if let Some(cached) =
            self.cached_type_prop(ty, TYPE_PROP_LINEAR_KNOWN, TYPE_PROP_LINEAR_VAL)
        {
            return cached;
        }
        let epoch = self.type_props_epoch();
        let result = self.exact_use_inner(ty, &[], None, 0);
        self.cache_type_prop(
            epoch,
            ty,
            TYPE_PROP_LINEAR_KNOWN,
            TYPE_PROP_LINEAR_VAL,
            result,
        );
        result
    }

    /// Like `requires_exact_use`, resolving `Bound` variables against an outer
    /// argument environment chain.
    pub fn requires_exact_use_with_args(
        &self,
        ty: TermId,
        exact: &[TermId],
        args: Option<&ExactUseArgs<'_>>,
    ) -> bool {
        match args {
            None => self.requires_exact_use(ty, exact),
            Some(_) => self.exact_use_inner(ty, exact, args, 0),
        }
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
            self.impl_index
                .has_bucket_entries(linear, TypeHeadKey::nominal(decl))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExtraSlice, ImplHeaderData, ImplPhase, OptSymId, Sort, ThreadId};
    use semantic_pool::TermKey;

    #[test]
    fn exact_use_tracks_impl_publication_and_keeps_local_evidence_private() {
        let mut fcu = Fcu::new(2);
        let linear = DeclId(1);
        let decl = DeclId(2);
        let impl_decl = DeclId(3);
        fcu.protocols.linear_trait = Some(linear);
        let ty = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::Nominal { decl, args: &[] });
        let wrapper = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::Optional(ty));
        let bound = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            },
        );
        let args = ExactUseArgs {
            values: &[wrapper],
            parent: None,
        };
        assert!(!fcu.requires_exact_use(wrapper, &[]));
        assert!(fcu.requires_exact_use(wrapper, &[ty]));
        assert!(!fcu.requires_exact_use(wrapper, &[]));
        fcu.decls.impls.publish(
            impl_decl.0,
            ImplHeaderData {
                trait_decl: linear,
                subject: ty,
                type_params: ExtraSlice::EMPTY,
                clauses: ExtraSlice::EMPTY,
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: ExtraSlice::EMPTY,
            },
        );
        let head = TypeHeadKey::nominal(decl);
        assert!(!fcu.requires_exact_use(wrapper, &[]));
        std::thread::scope(|s| {
            s.spawn(|| fcu.impl_index.publish_bucket(linear, head, vec![impl_decl]));
        });
        assert!(fcu.requires_exact_use(wrapper, &[]));
        assert!(!fcu.requires_exact_use(bound, &[]));
        assert!(fcu.requires_exact_use_with_args(bound, &[], Some(&args)));
        assert!(!fcu.requires_exact_use(bound, &[]));
        fcu.impl_index.publish_bucket(linear, head, Vec::new());
        assert!(!fcu.requires_exact_use(wrapper, &[]));
    }

    #[test]
    fn worker_properties_observe_other_lanes_and_keep_compilations_separate() {
        let a = Fcu::new(2);
        let b = Fcu::new(1);
        let ty = TermId::TY_OPT_U8;
        let epoch = a.type_props_epoch();
        a.cache_type_prop(epoch, ty, 1, 2, true);
        assert_eq!(a.cached_type_prop(ty, 1, 2), Some(true));
        assert_eq!(b.cached_type_prop(ty, 1, 2), None);
        std::thread::scope(|s| {
            s.spawn(|| a.cache_type_prop(epoch, ty, 16, 32, false));
        });
        assert_eq!(a.cached_type_prop(ty, 16, 32), Some(false));
        assert_eq!(a.cached_type_prop(ty, 1, 2), Some(true));
    }
}
