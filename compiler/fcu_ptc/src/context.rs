//! `LocalPtcStack` (O(1) checkpoint / rollback for `UnitElab::LocalUndoLog` and `inline when`)
//! and `FcuPtcWorld<'fcu>` implementing `semantic_pool::PtcWorld` directly over `Fcu::decls`
//! and `Fcu::impl_index` (replacing legacy `DeclarationTheory::from_package_metered`).

use fcu::{DeclFlags, DeclKind, Fcu, TypeHeadKey, TypeHeadKind};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{
    DeclId, ExtraSlice, NominalKind, NormalFormRole, PredicateRuleRef, Primitive, PtcWorld,
    SemanticPool, Sort, StructFieldSummaryRef, SymId, TermData, TermId, TypeRef,
};
use smallvec::SmallVec;

use crate::formula::{Atom, Budget, Formula, QueryOutcome, TypeKind};
use crate::solver;

// ── Extended World Query Trait ───────────────────────────────────────────────

/// Extended PTC world trait layered directly over [`semantic_pool::PtcWorld`].
///
/// All extra methods have sound defaults so any `PtcWorld` can be wrapped via
/// [`PlainPtcWorld`] or implement `PtcQueryWorld` with an empty `impl` block,
/// while [`FcuPtcWorld`] hooks directly into `Fcu::decls` and `Fcu::impl_index`.
pub trait PtcQueryWorld: PtcWorld {
    /// Whether `head` is an admitted `Tuple` normal-form head.
    #[inline]
    fn is_tuple_head(&mut self, head: DeclId) -> bool {
        self.normal_form_role(head) == Some(NormalFormRole::Tuple)
    }

    /// Whether `head` is an admitted `List` normal-form head.
    #[inline]
    fn is_list_head(&mut self, head: DeclId) -> bool {
        self.normal_form_role(head) == Some(NormalFormRole::List)
    }

    /// Whether `head` is a declared normal-form head that is injective
    /// (`H<A> == H<B> => A == B`). Note: even injective normal-form heads NEVER unfold!
    #[inline]
    fn is_injective_normal_form_head(&mut self, head: DeclId) -> bool {
        matches!(
            self.normal_form_role(head),
            Some(
                NormalFormRole::Tuple
                    | NormalFormRole::List
                    | NormalFormRole::Array
                    | NormalFormRole::MaybeUninitStorage
                    | NormalFormRole::ManuallyDropStorage
                    | NormalFormRole::SimdVector
            )
        )
    }

    /// Whether `head` is a declared normal-form head that supports congruence
    /// (`A == B => H<A> == H<B>`).
    #[inline]
    fn is_congruent_normal_form_head(&mut self, head: DeclId) -> bool {
        self.normal_form_role(head).is_some()
    }

    /// Type parameters of a nominal declaration (for substituting struct field types).
    fn nominal_type_params(&mut self, _decl: DeclId) -> SmallVec<[TermId; 4]> {
        SmallVec::new()
    }

    /// Immediate super-traits implied by `trait_decl` (e.g. `Ord => Eq`).
    fn super_traits(&mut self, _trait_decl: DeclId) -> SmallVec<[DeclId; 4]> {
        SmallVec::new()
    }

    /// Query whether the world's frozen trait impl catalog directly proves (or refutes)
    /// `subject :- interface<args...>`.
    ///
    /// Returns `Some(true)` only when an unconditional (no unmet clauses), unnamed impl
    /// in the world matches `subject`; `None` when undecided by world impl lookup alone.
    fn lookup_trait_impl(
        &mut self,
        _subject: TermId,
        _interface: DeclId,
        _args: &[TermId],
    ) -> Option<bool> {
        None
    }

    /// Returns `true` iff `decl` is a registered concentrated `.BitVec'builtin` binding.
    fn is_builtin_bitvec_head(&self, _decl: DeclId) -> bool {
        false
    }
}

/// Zero-overhead adapter exposing any [`semantic_pool::PtcWorld`] as a [`PtcQueryWorld`].
pub struct PlainPtcWorld<'a, W: PtcWorld + ?Sized>(pub &'a mut W);

impl<W: PtcWorld + ?Sized> PtcWorld for PlainPtcWorld<'_, W> {
    #[inline]
    fn pool(&self) -> &SemanticPool {
        self.0.pool()
    }

    #[inline]
    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind> {
        self.0.nominal_kind(decl)
    }

    #[inline]
    fn normal_form_role(&mut self, decl: DeclId) -> Option<NormalFormRole> {
        self.0.normal_form_role(decl)
    }

    #[inline]
    fn struct_fields(&mut self, decl: DeclId) -> Option<StructFieldSummaryRef<'_>> {
        self.0.struct_fields(decl)
    }

    #[inline]
    fn enum_variants(&mut self, decl: DeclId) -> Option<&[SymId]> {
        self.0.enum_variants(decl)
    }

    #[inline]
    fn is_sized_nominal(&mut self, decl: DeclId) -> Option<bool> {
        self.0.is_sized_nominal(decl)
    }

    #[inline]
    fn is_comptime_only_nominal(&mut self, decl: DeclId) -> Option<bool> {
        self.0.is_comptime_only_nominal(decl)
    }

    #[inline]
    fn is_formed_nullary_nominal(&mut self, decl: DeclId) -> bool {
        self.0.is_formed_nullary_nominal(decl)
    }

    #[inline]
    fn predicate_rule(&mut self, decl: DeclId) -> Option<PredicateRuleRef<'_>> {
        self.0.predicate_rule(decl)
    }
}

impl<W: PtcWorld + ?Sized> PtcQueryWorld for PlainPtcWorld<'_, W> {}

// ── FcuPtcWorld<'fcu> ────────────────────────────────────────────────────────

/// Read-only PTC world backed directly by `&'fcu Fcu` (`Fcu::decls` + `Fcu::impl_index`).
///
/// Replaces legacy `DeclarationTheory::from_package_metered(&nir::Package)` with O(1)
/// lock-free slab reads and zero whole-package copying.
pub struct FcuPtcWorld<'fcu> {
    fcu: &'fcu Fcu,
    normal_form_roles: FxHashMap<DeclId, NormalFormRole>,
    injective_normal_forms: FxHashSet<DeclId>,
    congruent_normal_forms: FxHashSet<DeclId>,
    predicate_rules: FxHashMap<DeclId, (Vec<Sort>, TermId)>,
    /// Lazily unpacked struct field caches (decoded on demand from `NominalHeaderData.fields`).
    struct_field_cache: FxHashMap<DeclId, (Vec<SymId>, Vec<TermId>)>,
    /// Lazily unpacked enum variant caches (decoded on demand from `NominalHeaderData.variants`).
    enum_variant_cache: FxHashMap<DeclId, Vec<SymId>>,
}

impl<'fcu> FcuPtcWorld<'fcu> {
    /// Create a read-only PTC world over `fcu`.
    #[inline]
    pub fn new(fcu: &'fcu Fcu) -> Self {
        Self {
            fcu,
            normal_form_roles: FxHashMap::default(),
            injective_normal_forms: FxHashSet::default(),
            congruent_normal_forms: FxHashSet::default(),
            predicate_rules: FxHashMap::default(),
            struct_field_cache: FxHashMap::default(),
            enum_variant_cache: FxHashMap::default(),
        }
    }

    #[inline]
    pub fn fcu(&self) -> &'fcu Fcu {
        self.fcu
    }

    /// Register a `NormalFormRole` for a normal-form declaration (e.g. `Tuple`, `List`, `Array`).
    pub fn register_normal_form_role(&mut self, decl: DeclId, role: NormalFormRole) {
        self.normal_form_roles.insert(decl, role);
        self.congruent_normal_forms.insert(decl);
        if matches!(
            role,
            NormalFormRole::Tuple
                | NormalFormRole::List
                | NormalFormRole::Array
                | NormalFormRole::MaybeUninitStorage
                | NormalFormRole::ManuallyDropStorage
                | NormalFormRole::SimdVector
        ) {
            self.injective_normal_forms.insert(decl);
        }
    }

    /// Explicitly mark a normal-form head as injective (`H<T> == H<U> => T == U`).
    /// Never unfolds `H<T>` to `T`!
    pub fn register_injective_normal_form(&mut self, decl: DeclId) {
        self.injective_normal_forms.insert(decl);
        self.congruent_normal_forms.insert(decl);
    }

    /// Explicitly mark a normal-form head as congruent (`T == U => H<T> == H<U>`).
    pub fn register_congruent_normal_form(&mut self, decl: DeclId) {
        self.congruent_normal_forms.insert(decl);
    }

    /// Register a comptime type-predicate rule body.
    pub fn register_predicate_rule(&mut self, decl: DeclId, param_sorts: Vec<Sort>, body: TermId) {
        self.predicate_rules.insert(decl, (param_sorts, body));
    }

    fn match_impl_subject(
        &self,
        pattern: TermId,
        subject: TermId,
        type_params: &[DeclId],
        bound_param_count: u32,
        bindings: &mut FxHashMap<DeclId, TermId>,
        bound_bindings: &mut FxHashMap<u32, TermId>,
        depth: usize,
    ) -> bool {
        if depth > 32 {
            return false;
        }
        if pattern == subject {
            return true;
        }
        let pool = &self.fcu.pool;
        match pool.view(pattern) {
            TermData::Rigid { decl, .. } if type_params.contains(&decl) => {
                if let Some(&prev) = bindings.get(&decl) {
                    prev == subject
                } else {
                    bindings.insert(decl, subject);
                    true
                }
            }
            TermData::Bound {
                depth: 0, index, ..
            } if index < bound_param_count => {
                if let Some(&prev) = bound_bindings.get(&index) {
                    prev == subject
                } else {
                    bound_bindings.insert(index, subject);
                    true
                }
            }
            TermData::Optional(p) => match pool.view(subject) {
                TermData::Optional(s) => self.match_impl_subject(
                    p,
                    s,
                    type_params,
                    bound_param_count,
                    bindings,
                    bound_bindings,
                    depth + 1,
                ),
                _ => false,
            },
            TermData::Pointer(p) => match pool.view(subject) {
                TermData::Pointer(s) => self.match_impl_subject(
                    p,
                    s,
                    type_params,
                    bound_param_count,
                    bindings,
                    bound_bindings,
                    depth + 1,
                ),
                _ => false,
            },
            TermData::Nominal {
                decl: pd,
                args: pargs,
            } => match pool.view(subject) {
                TermData::Nominal {
                    decl: sd,
                    args: sargs,
                } if pd == sd && pargs.len() == sargs.len() => {
                    pargs.iter().zip(sargs.iter()).all(|(&p, &s)| {
                        self.match_impl_subject(
                            p,
                            s,
                            type_params,
                            bound_param_count,
                            bindings,
                            bound_bindings,
                            depth + 1,
                        )
                    })
                }
                _ => false,
            },
            TermData::NormalForm {
                head: ph,
                sort: ps,
                args: pargs,
            } => match pool.view(subject) {
                TermData::NormalForm {
                    head: sh,
                    sort: ss,
                    args: sargs,
                } if ph == sh && ps == ss && pargs.len() == sargs.len() => {
                    pargs.iter().zip(sargs.iter()).all(|(&p, &s)| {
                        self.match_impl_subject(
                            p,
                            s,
                            type_params,
                            bound_param_count,
                            bindings,
                            bound_bindings,
                            depth + 1,
                        )
                    })
                }
                _ => false,
            },
            TermData::Tuple(pitems) => match pool.view(subject) {
                TermData::Tuple(sitems) if pitems.len() == sitems.len() => {
                    pitems.iter().zip(sitems.iter()).all(|(&p, &s)| {
                        self.match_impl_subject(
                            p,
                            s,
                            type_params,
                            bound_param_count,
                            bindings,
                            bound_bindings,
                            depth + 1,
                        )
                    })
                }
                _ => false,
            },
            _ => false,
        }
    }
}

impl PtcWorld for FcuPtcWorld<'_> {
    #[inline]
    fn pool(&self) -> &SemanticPool {
        &self.fcu.pool
    }

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind> {
        if let Some(nom) = self.fcu.decls.nominals.get(decl.0) {
            return nom.kind.nominal_kind();
        }
        self.fcu
            .decls
            .meta
            .get(decl.0)
            .and_then(|m| m.kind.nominal_kind())
    }

    fn normal_form_role(&mut self, decl: DeclId) -> Option<NormalFormRole> {
        if let Some(&role) = self.normal_form_roles.get(&decl) {
            return Some(role);
        }
        if self.fcu.protocols.tuple_nf_decl == Some(decl) {
            return Some(NormalFormRole::Tuple);
        }
        if self.fcu.protocols.list_nf_decl == Some(decl) {
            return Some(NormalFormRole::List);
        }
        if let Some(meta) = self.fcu.decls.meta.get(decl.0) {
            if meta.kind == DeclKind::NormalFormHead {
                return Some(NormalFormRole::Other);
            }
        }
        if let Some(nom) = self.fcu.decls.nominals.get(decl.0) {
            if nom.kind == DeclKind::NormalFormHead {
                return Some(NormalFormRole::Other);
            }
        }
        None
    }

    fn struct_fields(&mut self, decl: DeclId) -> Option<StructFieldSummaryRef<'_>> {
        if !self.struct_field_cache.contains_key(&decl) {
            let nom = self.fcu.decls.nominals.get(decl.0)?;
            if !matches!(
                nom.kind,
                DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Union
            ) {
                return None;
            }
            let raw = self.fcu.pool.extra_slice(nom.fields);
            if raw.len() % 2 != 0 {
                return None;
            }
            let count = raw.len() / 2;
            let mut names = Vec::with_capacity(count);
            let mut types = Vec::with_capacity(count);
            for pair in raw.chunks_exact(2) {
                names.push(SymId(pair[0]));
                types.push(TermId(pair[1]));
            }
            self.struct_field_cache.insert(decl, (names, types));
        }
        let (names, types) = self.struct_field_cache.get(&decl)?;
        Some(StructFieldSummaryRef {
            names: names.as_slice(),
            types: types.as_slice(),
        })
    }

    fn enum_variants(&mut self, decl: DeclId) -> Option<&[SymId]> {
        if !self.enum_variant_cache.contains_key(&decl) {
            let nom = self.fcu.decls.nominals.get(decl.0)?;
            if !matches!(nom.kind, DeclKind::Enum | DeclKind::SyntheticEnum) {
                return None;
            }
            let raw = self.fcu.pool.extra_slice(nom.variants);
            let variants: Vec<SymId> = raw.iter().copied().map(SymId).collect();
            self.enum_variant_cache.insert(decl, variants);
        }
        self.enum_variant_cache.get(&decl).map(Vec::as_slice)
    }

    fn is_sized_nominal(&mut self, decl: DeclId) -> Option<bool> {
        self.fcu.decls.nominals.get(decl.0).map(|nom| nom.is_sized)
    }

    fn is_comptime_only_nominal(&mut self, decl: DeclId) -> Option<bool> {
        self.fcu
            .decls
            .nominals
            .get(decl.0)
            .map(|nom| nom.is_comptime_only)
    }

    fn is_formed_nullary_nominal(&mut self, decl: DeclId) -> bool {
        if let Some(layout) = self.fcu.decls.layouts.get(decl.0) {
            if layout.is_formed_nullary {
                return true;
            }
        }
        self.fcu
            .decls
            .meta
            .get(decl.0)
            .is_some_and(|m| m.flags.contains(DeclFlags::IS_FORMED_NULLARY))
    }

    fn predicate_rule(&mut self, decl: DeclId) -> Option<PredicateRuleRef<'_>> {
        let (sorts, body) = self.predicate_rules.get(&decl)?;
        Some(PredicateRuleRef {
            decl,
            param_sorts: sorts.as_slice(),
            body: *body,
        })
    }
}

impl PtcQueryWorld for FcuPtcWorld<'_> {
    #[inline]
    fn is_builtin_bitvec_head(&self, decl: DeclId) -> bool {
        self.fcu.decls.is_builtin_bitvec(decl)
    }

    fn is_injective_normal_form_head(&mut self, head: DeclId) -> bool {
        if self.injective_normal_forms.contains(&head) {
            return true;
        }
        matches!(
            self.normal_form_role(head),
            Some(
                NormalFormRole::Tuple
                    | NormalFormRole::List
                    | NormalFormRole::Array
                    | NormalFormRole::MaybeUninitStorage
                    | NormalFormRole::ManuallyDropStorage
                    | NormalFormRole::SimdVector
            )
        )
    }

    fn is_congruent_normal_form_head(&mut self, head: DeclId) -> bool {
        self.congruent_normal_forms.contains(&head) || self.normal_form_role(head).is_some()
    }

    fn nominal_type_params(&mut self, decl: DeclId) -> SmallVec<[TermId; 4]> {
        let Some(nom) = self.fcu.decls.nominals.get(decl.0) else {
            return SmallVec::new();
        };
        let raw = self.fcu.pool.extra_slice(nom.type_params);
        raw.iter().copied().map(TermId).collect()
    }

    fn super_traits(&mut self, trait_decl: DeclId) -> SmallVec<[DeclId; 4]> {
        let Some(header) = self.fcu.decls.traits.get(trait_decl.0) else {
            return SmallVec::new();
        };
        self.fcu
            .pool
            .extra_slice(header.super_capabilities)
            .iter()
            .copied()
            .map(DeclId)
            .collect()
    }

    fn lookup_trait_impl(
        &mut self,
        subject: TermId,
        interface: DeclId,
        args: &[TermId],
    ) -> Option<bool> {
        // Multi-parameter trait matching requires explicit impl args matching; currently
        // `ImplHeaderData` indexes single-interface buckets, so check non-parameterized or
        // exact matches cleanly without guessing.
        if !args.is_empty() {
            return None;
        }
        if self.fcu.protocols.linear_trait == Some(interface) {
            return Some(true);
        }
        if self.fcu.protocols.once_trait == Some(interface)
            && self.fcu.requires_exact_use(subject, &[])
        {
            return Some(false);
        }
        let head = type_head_key(&self.fcu.pool, subject);
        let is_closure_subject = head.kind == fcu::TypeHeadKind::Closure;
        let trait_is_pure_comptime = self
            .fcu
            .decls
            .sigs
            .get(interface.0)
            .is_some_and(|s| s.attrs.contains(fcu::DeclAttrBits::PURE_COMPTIME))
            || self.fcu.decls.meta(interface).is_some_and(|m| {
                m.flags.contains(fcu::DeclFlags::IS_COMPTIME)
                    && m.flags.contains(fcu::DeclFlags::IS_PURE)
            });
        let mut candidates = self.fcu.impl_index.lookup_bucket(interface, head);
        candidates.extend(self.fcu.impl_index.lookup_blankets(interface));

        for impl_decl in candidates {
            let Some(header) = self.fcu.decls.impls.get(impl_decl.0) else {
                continue;
            };
            if header.trait_decl != interface || header.named_impl.is_some() {
                continue;
            }
            if trait_is_pure_comptime && header.phase != fcu::ImplPhase::Comptime {
                continue;
            }
            if is_closure_subject {
                let impl_is_builtin = self.fcu.decls.meta(impl_decl).is_some_and(|m| {
                    self.fcu.packages.is_builtin_impl_exempt(m.pkg)
                        || self
                            .fcu
                            .protocols
                            .builtin_implementation_packages
                            .contains(&m.pkg)
                });
                if !impl_is_builtin {
                    continue;
                }
            }
            // Only unconditionally satisfied impls (no pending clauses) discharge the bound directly.
            if header.clauses.len != 0 {
                continue;
            }
            let raw_words = self.fcu.pool.extra_slice(header.type_params);
            // `fcu_elab` encodes `ImplHeaderData::type_params` via `encode_param_decls`:
            // 4 words per param `[sort (0..=2), domain: TermId, default_val: TermId, name: OptSymId]`,
            // with `header.subject` referencing params via `TermData::Bound { depth: 0, index }`.
            // Never pass `OptSymId` or `sort` words into `pool.view(TermId(raw))`!
            let is_encoded_param_decls = !raw_words.is_empty()
                && raw_words.len() % 4 == 0
                && raw_words.chunks_exact(4).all(|chunk| chunk[0] <= 2);
            let (type_params, bound_param_count): (SmallVec<[DeclId; 4]>, u32) =
                if is_encoded_param_decls {
                    (SmallVec::new(), (raw_words.len() / 4) as u32)
                } else {
                    let params = raw_words
                        .iter()
                        .copied()
                        .map(|raw| {
                            if let TermData::Rigid { decl, .. } = self.fcu.pool.view(TermId(raw)) {
                                decl
                            } else {
                                DeclId(raw)
                            }
                        })
                        .collect();
                    (params, 0)
                };
            let mut bindings = FxHashMap::default();
            let mut bound_bindings = FxHashMap::default();
            if self.match_impl_subject(
                header.subject,
                subject,
                &type_params,
                bound_param_count,
                &mut bindings,
                &mut bound_bindings,
                0,
            ) {
                return Some(true);
            }
        }
        None
    }
}

/// Extract the canonical [`TypeHeadKey`] for `term` (zero special-casing for `Tuple`/`List`).
pub fn type_head_key(pool: &SemanticPool, term: TermId) -> TypeHeadKey {
    match pool.view(term) {
        TermData::Nominal { decl, .. } => TypeHeadKey::nominal(decl),
        TermData::NormalForm { head, .. } => TypeHeadKey::normal_form(head),
        TermData::TraitObject { interface, .. } => TypeHeadKey::trait_object(interface),
        TermData::Primitive(Primitive::BitVec(_)) => {
            TypeHeadKey::new(TypeHeadKind::PrimitiveBitVec, 0)
        }
        TermData::Primitive(p) => TypeHeadKey::primitive(p.fixed_id().unwrap_or(u32::MAX)),
        TermData::Pointer(_) => TypeHeadKey::pointer(),
        TermData::Optional(_) => TypeHeadKey::optional(),
        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. } => {
            TypeHeadKey::new(TypeHeadKind::ErrorResult, 0)
        }
        TermData::Computation { .. } => TypeHeadKey::new(TypeHeadKind::Computation, 0),
        TermData::Tuple(_) => TypeHeadKey::new(TypeHeadKind::Tuple, 0),
        TermData::Record(_) => TypeHeadKey::new(TypeHeadKind::Record, 0),
        TermData::Function { .. }
        | TermData::ComptimeFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::PureFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::NormalFormFunction { .. } => TypeHeadKey::new(TypeHeadKind::Function, 0),
        TermData::Closure { .. } | TermData::ContextualClosure { .. } => {
            TypeHeadKey::new(TypeHeadKind::Closure, 0)
        }
        TermData::CodeExpr { .. } => TypeHeadKey::new(TypeHeadKind::CodeExpr, 0),
        TermData::CodePattern { .. } => TypeHeadKey::new(TypeHeadKind::CodePattern, 0),
        _ => TypeHeadKey::new(TypeHeadKind::Any, 0),
    }
}

// ── LocalPtcStack & PtcCheckpoint ────────────────────────────────────────────

/// O(1) Copy checkpoint handle for [`LocalPtcStack`], stored directly inside `UnitElab::LocalUndoLog`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PtcCheckpoint {
    pub assumptions_len: u32,
    pub scopes_len: u32,
    pub injective_len: u32,
    pub congruence_len: u32,
    pub super_traits_len: u32,
}

/// Stack-local PTC premise stack owned by `UnitElab<'pt>`.
///
/// Supports O(1) [`checkpoint`](Self::checkpoint) / [`rollback`](Self::rollback) for
/// `inline when` occurrence-typing branches and speculative candidate probing with ZERO
/// global mutation and ZERO `Arc<BTreeMap>` cloning.
#[derive(Clone, Debug, Default)]
pub struct LocalPtcStack {
    assumptions: Vec<Formula>,
    scopes: Vec<SmallVec<[Sort; 4]>>,
    admitted_injective: Vec<DeclId>,
    admitted_congruence: Vec<DeclId>,
    admitted_super_traits: Vec<(DeclId, DeclId)>,
}

impl LocalPtcStack {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Capture an O(1) rollback checkpoint (zero allocations).
    #[inline]
    pub fn checkpoint(&self) -> PtcCheckpoint {
        PtcCheckpoint {
            assumptions_len: self.assumptions.len() as u32,
            scopes_len: self.scopes.len() as u32,
            injective_len: self.admitted_injective.len() as u32,
            congruence_len: self.admitted_congruence.len() as u32,
            super_traits_len: self.admitted_super_traits.len() as u32,
        }
    }

    /// Roll back all premises, scopes, and local admissions pushed since `cp` in O(delta).
    #[inline]
    pub fn rollback(&mut self, cp: PtcCheckpoint) {
        self.assumptions.truncate(cp.assumptions_len as usize);
        self.scopes.truncate(cp.scopes_len as usize);
        self.admitted_injective.truncate(cp.injective_len as usize);
        self.admitted_congruence
            .truncate(cp.congruence_len as usize);
        self.admitted_super_traits
            .truncate(cp.super_traits_len as usize);
    }

    /// Clear all local state while retaining allocated backing capacity for unit reuse.
    #[inline]
    pub fn clear(&mut self) {
        self.assumptions.clear();
        self.scopes.clear();
        self.admitted_injective.clear();
        self.admitted_congruence.clear();
        self.admitted_super_traits.clear();
    }

    /// Push a lexical binder scope frame (outermost first).
    #[inline]
    pub fn push_scope(&mut self, sorts: &[Sort]) {
        self.scopes.push(SmallVec::from_slice(sorts));
    }

    /// Pop the innermost lexical binder scope frame.
    #[inline]
    pub fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    #[inline]
    pub fn scopes(&self) -> &[SmallVec<[Sort; 4]>] {
        &self.scopes
    }

    #[inline]
    pub fn assumptions(&self) -> &[Formula] {
        &self.assumptions
    }

    #[inline]
    pub fn assumption_count(&self) -> usize {
        self.assumptions.len()
    }

    /// Push a local assumption onto the stack.
    #[inline]
    pub fn assume(&mut self, formula: Formula) {
        if formula != Formula::True {
            self.assumptions.push(formula);
        }
    }

    /// Push multiple local assumptions onto the stack.
    pub fn assume_all(&mut self, formulas: impl IntoIterator<Item = Formula>) {
        for f in formulas {
            self.assume(f);
        }
    }

    #[inline]
    pub fn assume_type_eq(&mut self, left: TypeRef, right: TypeRef) {
        self.assume(Formula::type_eq(left, right));
    }

    #[inline]
    pub fn assume_type_neq(&mut self, left: TypeRef, right: TypeRef) {
        self.assume(Formula::type_neq(left, right));
    }

    #[inline]
    pub fn assume_subtype(&mut self, sub: TypeRef, sup: TypeRef) {
        self.assume(Formula::subtype(sub, sup));
    }

    #[inline]
    pub fn assume_trait(&mut self, subject: TermId, interface: DeclId, args: ExtraSlice) {
        self.assume(Formula::has_trait(subject, interface, args));
    }

    #[inline]
    pub fn assume_kind(&mut self, subject: TermId, kind: TypeKind) {
        self.assume(Formula::has_kind(subject, kind));
    }

    /// Locally admit a normal-form head as injective (`H<T> == H<U> => T == U`).
    /// Never unfolds `H<T>` to `T`. Rolled back automatically on [`rollback`](Self::rollback).
    #[inline]
    pub fn admit_injective_head(&mut self, head: DeclId) {
        self.admitted_injective.push(head);
        self.admitted_congruence.push(head);
    }

    /// Locally admit a normal-form head as congruent (`T == U => H<T> == H<U>`).
    #[inline]
    pub fn admit_congruence_head(&mut self, head: DeclId) {
        self.admitted_congruence.push(head);
    }

    /// Locally admit a super-trait implication (`sub_trait => sup_trait`).
    #[inline]
    pub fn admit_super_trait(&mut self, sub_trait: DeclId, sup_trait: DeclId) {
        self.admitted_super_traits.push((sub_trait, sup_trait));
    }

    #[inline]
    pub(crate) fn admitted_injective(&self) -> &[DeclId] {
        &self.admitted_injective
    }

    #[inline]
    pub(crate) fn admitted_congruence(&self) -> &[DeclId] {
        &self.admitted_congruence
    }

    #[inline]
    pub(crate) fn admitted_super_traits(&self) -> &[(DeclId, DeclId)] {
        &self.admitted_super_traits
    }

    /// Execute `f` inside a lexical branch refinement that automatically rolls back on exit.
    #[inline]
    pub fn with_branch<R>(&mut self, refinement: Formula, f: impl FnOnce(&mut Self) -> R) -> R {
        let cp = self.checkpoint();
        self.assume(refinement);
        let result = f(self);
        self.rollback(cp);
        result
    }

    // ── Primary Query Entrypoints ────────────────────────────────────────────

    /// Decide whether `self.assumptions ⊨ formula` in `world` within `budget`.
    ///
    /// - `Valid`: `assumptions ∧ ¬formula` is unsatisfiable (provably entailed).
    /// - `Refuted`: `assumptions ∧ formula` is unsatisfiable (provably false).
    /// - `Unknown`: contingent / open / incomplete theory.
    /// - `BudgetExhausted`: deterministic step or depth limit reached.
    pub fn entails<W: PtcQueryWorld + ?Sized>(
        &self,
        world: &mut W,
        formula: &Formula,
        budget: Budget,
    ) -> QueryOutcome {
        solver::entails(self, world, formula, budget)
    }

    /// Decide whether `self.assumptions ∧ formula` is satisfiable in `world` within `budget`.
    ///
    /// - `Valid`: satisfiable (consistent assignment found).
    /// - `Refuted`: unsatisfiable (contradiction derived).
    /// - `Unknown`: incomplete / invalid domain prerequisite.
    /// - `BudgetExhausted`: deterministic step or depth limit reached.
    pub fn is_satisfiable<W: PtcQueryWorld + ?Sized>(
        &self,
        world: &mut W,
        formula: &Formula,
        budget: Budget,
    ) -> QueryOutcome {
        solver::is_satisfiable(self, world, formula, budget)
    }

    /// Convenience entrypoint for `TypeEq(left, right)` entailment.
    /// Strictly requires BOTH `core` equivalence AND `RuntimeEnvId` equivalence!
    pub fn prove_type_eq<W: PtcQueryWorld + ?Sized>(
        &self,
        world: &mut W,
        left: TypeRef,
        right: TypeRef,
        budget: Budget,
    ) -> QueryOutcome {
        // Fast path: identical `(core, env)` and non-empty assumptions can only strengthen validity.
        if left == right {
            return QueryOutcome::Valid;
        }
        let goal = Formula::Atom(Atom::TypeEq(left, right));
        self.entails(world, &goal, budget)
    }

    /// Convenience entrypoint for directional subtyping `sub <: sup`.
    pub fn prove_subtype<W: PtcQueryWorld + ?Sized>(
        &self,
        world: &mut W,
        sub: TypeRef,
        sup: TypeRef,
        budget: Budget,
    ) -> QueryOutcome {
        if sub == sup || sub.core == TermId::NEVER {
            return QueryOutcome::Valid;
        }
        let goal = Formula::Atom(Atom::Subtype(sub, sup));
        self.entails(world, &goal, budget)
    }

    /// Convenience entrypoint for trait bound `subject :- interface<args...>`.
    pub fn prove_trait_bound<W: PtcQueryWorld + ?Sized>(
        &self,
        world: &mut W,
        subject: TermId,
        interface: DeclId,
        args: ExtraSlice,
        budget: Budget,
    ) -> QueryOutcome {
        let goal = Formula::Atom(Atom::HasTrait {
            subject,
            interface,
            args,
        });
        self.entails(world, &goal, budget)
    }
}
