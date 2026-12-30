//! Two-layer runtime-dependent type substitutions (`RuntimeAtom`, `RuntimeEnvId`),
//! capture-avoiding `subst_term`, and lazy O(|env|) `compose_env`.
//!
//! Enforces `AGENTS.md` §5 and `docs/compilation/runtime-dependent-types.md`:
//! - Shared `core: TermId` NEVER implies full type equality when `env: RuntimeEnvId` differs.
//! - `compose_env` composes substitutions over `env` without rewriting immutable `core`.
//! - `subst_term` is capture-avoiding across `Function` and `TypeCore` binders and
//!   NEVER unfolds `NormalForm` heads.

use crate::handles::{DeclId, GlobalRuntimeId, RuntimeEnvId, Sort, TermId, ThreadId, TypeRef};
use crate::pool::SemanticPool;
use crate::term::{ParamSpec, TermData, TermKey};
use bitflags::bitflags;
use smallvec::SmallVec;

bitflags! {
    /// Summary bitflags stored alongside each interned [`RuntimeEnvId`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
    pub struct RuntimeEnvFlags: u16 {
        const HAS_GLOBAL = 1 << 0;
        const HAS_RIGID  = 1 << 1;
        const HAS_BOUND  = 1 << 2;
        const HAS_LOCAL  = 1 << 3;
        const HAS_FIELD  = 1 << 4;
    }
}

/// Tag values for [`RuntimeAtom::kind`].
pub mod atom_kind {
    pub const GLOBAL: u32 = 0;

    pub const RIGID: u32 = 1;

    pub const BOUND: u32 = 2;

    pub const LOCAL: u32 = 3;

    pub const FIELD: u32 = 4;
}

/// Compact `#[repr(C)]` runtime substitution entry stored in `SemanticPool`'s `extra` pool
/// (3 `u32` words = 12 bytes per atom).
///
/// Represents object identity ONLY — never runtime values, memory addresses, or
/// access delivery paths (`EnvironmentPlan` lives separately in `BodyIr` / `FnVerify`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeAtom {
    pub kind: u32,
    pub payload_a: u32,
    pub payload_b: u32,
}

/// Decoded enum view of a [`RuntimeAtom`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuntimeAtomKind {
    /// Canonical global runtime singleton (e.g. `std.mem.DefaultAllocator.default`).
    Global(GlobalRuntimeId),
    /// Enclosing generic declaration's `quote` runtime parameter.
    Rigid(DeclId),
    /// Bound `quote` runtime parameter in an enclosing telescope (`depth`, `param_index`).
    Bound { depth: u32, param_index: u32 },
    /// Function-body local binding identity `(owner_unit_or_instance, local_slot)`.
    Local { owner: u32, slot: u32 },
    /// Field address identity rooted at an earlier atom index in the SAME `RuntimeEnvId`.
    Field { base_index: u32, field_index: u32 },
}

/// Alias matching the naming in `01-semantic-pool.md` and task briefs.
pub type RuntimeEnvEntry = RuntimeAtomKind;

impl RuntimeAtom {
    #[inline(always)]
    pub const fn global(id: GlobalRuntimeId) -> Self {
        Self {
            kind: atom_kind::GLOBAL,
            payload_a: id.0,
            payload_b: 0,
        }
    }

    #[inline(always)]
    pub const fn rigid(decl: DeclId) -> Self {
        Self {
            kind: atom_kind::RIGID,
            payload_a: decl.0,
            payload_b: 0,
        }
    }

    #[inline(always)]
    pub const fn bound(depth: u32, param_index: u32) -> Self {
        Self {
            kind: atom_kind::BOUND,
            payload_a: depth,
            payload_b: param_index,
        }
    }

    #[inline(always)]
    pub const fn local(owner: u32, slot: u32) -> Self {
        Self {
            kind: atom_kind::LOCAL,
            payload_a: owner,
            payload_b: slot,
        }
    }

    #[inline(always)]
    pub const fn field(base_index: u32, field_index: u32) -> Self {
        Self {
            kind: atom_kind::FIELD,
            payload_a: base_index,
            payload_b: field_index,
        }
    }

    #[inline(always)]
    pub const fn from_entry(entry: RuntimeAtomKind) -> Self {
        match entry {
            RuntimeAtomKind::Global(g) => Self::global(g),
            RuntimeAtomKind::Rigid(d) => Self::rigid(d),
            RuntimeAtomKind::Bound { depth, param_index } => Self::bound(depth, param_index),
            RuntimeAtomKind::Local { owner, slot } => Self::local(owner, slot),
            RuntimeAtomKind::Field {
                base_index,
                field_index,
            } => Self::field(base_index, field_index),
        }
    }

    #[inline(always)]
    pub const fn as_entry(self) -> RuntimeAtomKind {
        match self.kind {
            atom_kind::GLOBAL => RuntimeAtomKind::Global(GlobalRuntimeId(self.payload_a)),
            atom_kind::RIGID => RuntimeAtomKind::Rigid(DeclId(self.payload_a)),
            atom_kind::BOUND => RuntimeAtomKind::Bound {
                depth: self.payload_a,
                param_index: self.payload_b,
            },
            atom_kind::LOCAL => RuntimeAtomKind::Local {
                owner: self.payload_a,
                slot: self.payload_b,
            },
            atom_kind::FIELD => RuntimeAtomKind::Field {
                base_index: self.payload_a,
                field_index: self.payload_b,
            },
            _ => RuntimeAtomKind::Local {
                owner: self.payload_a,
                slot: self.payload_b,
            },
        }
    }

    #[inline(always)]
    pub const fn env_flag(self) -> RuntimeEnvFlags {
        match self.kind {
            atom_kind::GLOBAL => RuntimeEnvFlags::HAS_GLOBAL,
            atom_kind::RIGID => RuntimeEnvFlags::HAS_RIGID,
            atom_kind::BOUND => RuntimeEnvFlags::HAS_BOUND,
            atom_kind::LOCAL => RuntimeEnvFlags::HAS_LOCAL,
            atom_kind::FIELD => RuntimeEnvFlags::HAS_FIELD,
            _ => RuntimeEnvFlags::empty(),
        }
    }

    #[inline(always)]
    pub const fn is_global(self) -> bool {
        self.kind == atom_kind::GLOBAL
    }
}

impl From<RuntimeAtomKind> for RuntimeAtom {
    #[inline(always)]
    fn from(entry: RuntimeAtomKind) -> Self {
        Self::from_entry(entry)
    }
}

// ── Capture-Avoiding Bound Shifting & Substitution ───────────────────────────

/// Shift free `Bound { depth, index, sort }` references with `depth >= cutoff` by `delta`.
///
/// Negative `delta` decreases depth (when peeling off a binder frame); positive `delta`
/// lifts a term when moving it underneath `delta` additional binders (capture avoidance).
pub fn shift_bound(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    delta: i32,
    cutoff: u32,
) -> TermId {
    if delta == 0 || term.is_preinterned() {
        return term;
    }
    shift_bound_inner(pool, tid, term, delta, cutoff)
}

fn shift_bound_inner(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    delta: i32,
    cutoff: u32,
) -> TermId {
    if term.is_preinterned() {
        return term;
    }
    match pool.view(term) {
        TermData::Bound { depth, index, sort } => {
            if depth >= cutoff {
                let new_depth = (depth as i64 + delta as i64).max(0) as u32;
                if new_depth == depth {
                    term
                } else {
                    pool.intern_term(
                        tid,
                        &TermKey::Bound {
                            depth: new_depth,
                            index,
                            sort,
                        },
                    )
                }
            } else {
                term
            }
        }
        other => map_children(pool, tid, term, other, |child, extra_binders| {
            shift_bound_inner(pool, tid, child, delta, cutoff + extra_binders)
        }),
    }
}

/// Capture-avoiding substitution of binder frame `target_depth` with `args`.
///
/// - Any `Bound { depth, index, .. }` with `depth == target_depth` is replaced by
///   `shift_bound(args[index], target_depth, 0)` (avoiding variable capture under nested binders).
/// - Any `Bound { depth, .. }` with `depth > target_depth` has its depth decremented by 1
///   (closing the eliminated binder frame).
/// - Any `Bound { depth, .. }` with `depth < target_depth` is left untouched (bound inside).
/// - `NormalForm` heads are NEVER unfolded; substitution acts only on their arguments.
pub fn subst_term(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    target_depth: u32,
    args: &[TermId],
) -> TermId {
    if term.is_preinterned() {
        return term;
    }
    subst_term_inner(pool, tid, term, target_depth, 0, args)
}

fn subst_term_inner(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    target_depth: u32,
    under_binders: u32,
    args: &[TermId],
) -> TermId {
    if term.is_preinterned() {
        return term;
    }
    match pool.view(term) {
        TermData::Bound { depth, index, sort } => {
            let effective_target = target_depth + under_binders;
            if depth == effective_target {
                if let Some(&replacement) = args.get(index as usize) {
                    shift_bound(pool, tid, replacement, under_binders as i32, 0)
                } else {
                    term
                }
            } else if depth > effective_target {
                pool.intern_term(
                    tid,
                    &TermKey::Bound {
                        depth: depth - 1,
                        index,
                        sort,
                    },
                )
            } else {
                term
            }
        }
        other => map_children(pool, tid, term, other, |child, extra_binders| {
            subst_term_inner(
                pool,
                tid,
                child,
                target_depth,
                under_binders + extra_binders,
                args,
            )
        }),
    }
}

/// Substitute `Hole(index, sort)` nodes inside `term` using `hole_map`.
/// Leaves any unmapped hole intact.
pub fn subst_holes(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    hole_map: &mut impl FnMut(u16, Sort) -> Option<TermId>,
) -> TermId {
    if term.is_preinterned() {
        return term;
    }
    match pool.view(term) {
        TermData::Hole { index, sort } => hole_map(index, sort).unwrap_or(term),
        other => map_children(pool, tid, term, other, |child, _extra_binders| {
            subst_holes(pool, tid, child, hole_map)
        }),
    }
}

/// Substitute `Rigid { decl, sort }` nodes inside `term` using `rigid_map`.
pub fn subst_rigids(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    rigid_map: &mut impl FnMut(DeclId, Sort) -> Option<TermId>,
) -> TermId {
    if term.is_preinterned() {
        return term;
    }
    match pool.view(term) {
        TermData::Rigid { decl, sort } => rigid_map(decl, sort).unwrap_or(term),
        other => map_children(pool, tid, term, other, |child, _extra_binders| {
            subst_rigids(pool, tid, child, rigid_map)
        }),
    }
}

/// Lazy O(|env|) runtime environment composition (`compose_env(σ, θ)`).
///
/// Transforms each [`RuntimeAtom`] in `env` via `map_atom` without touching any
/// `TermId` core. If `env` is `RuntimeEnvId::EMPTY`, returns `EMPTY` in O(1).
///
/// When `map_atom` maps a `Bound` / `Rigid` atom to a replacement `RuntimeAtom`
/// (or shifts `Bound.depth` when crossing a binder), `Field { base_index, field_index }`
/// entries automatically keep pointing to their transformed `base_index` inside the
/// same composed environment!
pub fn compose_env(
    pool: &SemanticPool,
    tid: ThreadId,
    env: RuntimeEnvId,
    mut map_atom: impl FnMut(RuntimeAtom) -> RuntimeAtom,
) -> RuntimeEnvId {
    if env == RuntimeEnvId::EMPTY {
        return RuntimeEnvId::EMPTY;
    }
    let atoms = pool.env_atoms(env);
    let mut changed = false;
    let mut out: SmallVec<[RuntimeAtom; 4]> = SmallVec::with_capacity(atoms.len());
    for &atom in &atoms {
        let mapped = map_atom(atom);
        if mapped != atom {
            changed = true;
        }
        out.push(mapped);
    }
    if !changed {
        env
    } else {
        pool.intern_env(tid, &out)
    }
}

/// Compose a `TypeRef` across a binder substitution that transforms `env` lazily
/// (O(|env|)) without touching `ty_ref.core`.
#[inline]
pub fn compose_type_ref_env(
    pool: &SemanticPool,
    tid: ThreadId,
    ty_ref: TypeRef,
    map_atom: impl FnMut(RuntimeAtom) -> RuntimeAtom,
) -> TypeRef {
    TypeRef {
        core: ty_ref.core,
        env: compose_env(pool, tid, ty_ref.env, map_atom),
    }
}

/// Apply a binder substitution at `target_depth` to a full [`TypeRef`] (`core` + `env`).
///
/// - `core` undergoes capture-avoiding `subst_term` with `core_args`.
/// - `env` undergoes `compose_env`: any `Bound { depth == target_depth, param_index }`
///   is replaced by `runtime_args[param_index]` (if provided), and deeper `Bound`
///   depths are decremented by 1 to close the eliminated binder frame.
pub fn subst_type_ref(
    pool: &SemanticPool,
    tid: ThreadId,
    ty_ref: TypeRef,
    target_depth: u32,
    core_args: &[TermId],
    runtime_args: &[Option<RuntimeAtom>],
) -> TypeRef {
    let new_core = subst_term(pool, tid, ty_ref.core, target_depth, core_args);
    let new_env = compose_env(pool, tid, ty_ref.env, |atom| match atom.as_entry() {
        RuntimeAtomKind::Bound { depth, param_index } => {
            if depth == target_depth {
                runtime_args
                    .get(param_index as usize)
                    .copied()
                    .flatten()
                    .unwrap_or(atom)
            } else if depth > target_depth {
                RuntimeAtom::bound(depth - 1, param_index)
            } else {
                atom
            }
        }
        _ => atom,
    });
    TypeRef {
        core: new_core,
        env: new_env,
    }
}

/// Shift `Bound` references in both `core` and `env` of a [`TypeRef`].
pub fn shift_type_ref_bound(
    pool: &SemanticPool,
    tid: ThreadId,
    ty_ref: TypeRef,
    delta: i32,
    cutoff: u32,
) -> TypeRef {
    if delta == 0 {
        return ty_ref;
    }
    let new_core = shift_bound(pool, tid, ty_ref.core, delta, cutoff);
    let new_env = compose_env(pool, tid, ty_ref.env, |atom| match atom.as_entry() {
        RuntimeAtomKind::Bound { depth, param_index } if depth >= cutoff => {
            let new_depth = (depth as i64 + delta as i64).max(0) as u32;
            RuntimeAtom::bound(new_depth, param_index)
        }
        _ => atom,
    });
    TypeRef {
        core: new_core,
        env: new_env,
    }
}

// ── Generic Structural Child Mapper (All 62 Variants) ────────────────────────

/// Transform the immediate children of a term, reporting the number of
/// additional binders enclosing each child. Preserve unmodified identities.
pub fn map_term_children(
    pool: &SemanticPool,
    tid: ThreadId,
    term: TermId,
    f: impl FnMut(TermId, u32) -> TermId,
) -> TermId {
    map_children(pool, tid, term, pool.view(term), f)
}

/// Map direct child `TermId`s of `data`. The callback receives `(child, extra_binders)`
/// where `extra_binders == 1` for bodies inside `Function` and `TypeCore` telescopes.
/// Returns `orig` unchanged (without re-interning) if no child changed.
pub(crate) fn map_children(
    pool: &SemanticPool,
    tid: ThreadId,
    orig: TermId,
    data: TermData,
    mut f: impl FnMut(TermId, u32) -> TermId,
) -> TermId {
    match data {
        // Leaves (zero child TermIds):
        TermData::Primitive(_)
        | TermData::DomainMarker(_)
        | TermData::Hole { .. }
        | TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::RuntimeGlobal(_)
        | TermData::ValUnit
        | TermData::ValBool(_)
        | TermData::ValChar(_)
        | TermData::ValFloat16(_)
        | TermData::ValBFloat16(_)
        | TermData::ValFloat32(_)
        | TermData::ValFloat64(_)
        | TermData::ValInt(_)
        | TermData::ValDecimal(_)
        | TermData::ValBitVec(_)
        | TermData::ValString(_)
        | TermData::ValSymbol(_)
        | TermData::ValStoreHandle { .. } => orig,

        TermData::Optional(a) => {
            let na = f(a, 0);
            if na == a {
                orig
            } else {
                pool.intern_term(tid, &TermKey::Optional(na))
            }
        }
        TermData::Pointer(a) => {
            let na = f(a, 0);
            if na == a {
                orig
            } else {
                pool.intern_term(tid, &TermKey::Pointer(na))
            }
        }
        TermData::Lift(a) => {
            let na = f(a, 0);
            if na == a {
                orig
            } else {
                pool.intern_term(tid, &TermKey::Lift(na))
            }
        }
        TermData::ComptimeFunction(a) => {
            let na = f(a, 0);
            if na == a {
                orig
            } else {
                pool.intern_term(tid, &TermKey::ComptimeFunction(na))
            }
        }
        TermData::UnsafeFunction(a) => {
            let na = f(a, 0);
            if na == a {
                orig
            } else {
                pool.intern_term(tid, &TermKey::UnsafeFunction(na))
            }
        }
        TermData::PureFunction(a) => {
            let na = f(a, 0);
            if na == a {
                orig
            } else {
                pool.intern_term(tid, &TermKey::PureFunction(na))
            }
        }
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => {
            let ni = f(inner, 0);
            if ni == inner {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::AbiFunction {
                        abi,
                        variadic,
                        inner: ni,
                    },
                )
            }
        }
        TermData::NormalFormFunction {
            inner,
            collector_index,
        } => {
            let ni = f(inner, 0);
            if ni == inner {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::NormalFormFunction {
                        inner: ni,
                        collector_index,
                    },
                )
            }
        }
        TermData::Nominal { decl, mut args } => {
            let mut changed = false;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(tid, &TermKey::Nominal { decl, args: &args })
            }
        }
        TermData::TraitObject {
            interface,
            mut args,
        } => {
            let mut changed = false;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::TraitObject {
                        interface,
                        args: &args,
                    },
                )
            }
        }
        TermData::RefinedTrait {
            base,
            interface,
            mut args,
        } => {
            let nb = f(base, 0);
            let mut changed = nb != base;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::RefinedTrait {
                        base: nb,
                        interface,
                        args: &args,
                    },
                )
            }
        }
        TermData::RefinedCallback { base, guarantees } => {
            let nb = f(base, 0);
            if nb == base {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::RefinedCallback {
                        base: nb,
                        guarantees,
                    },
                )
            }
        }
        TermData::NormalForm {
            head,
            sort,
            mut args,
        } => {
            let mut changed = false;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::NormalForm {
                        head,
                        sort,
                        args: &args,
                    },
                )
            }
        }
        TermData::Function { mut params, result } => {
            // Parameter types live in the binder's own telescope (later params may reference earlier ones
            // at depth 0, so the entire frame introduces 1 de Bruijn level for both params and result
            // in Flurry's dependent function telescope; note param 0's domain is outer or telescope-shifted
            // per Flurry NIR convention: parameters and result share the function's 1-level binder frame).
            let mut changed = false;
            for p in &mut params {
                let nt = f(p.ty, 1);
                if nt != p.ty {
                    p.ty = nt;
                    changed = true;
                }
            }
            let nr = f(result, 1);
            if nr != result {
                changed = true;
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::Function {
                        params: &params,
                        result: nr,
                    },
                )
            }
        }
        TermData::TypeCore { mut holes, body } => {
            let mut changed = false;
            for h in &mut holes {
                let nt = f(h.ty, 1);
                if nt != h.ty {
                    h.ty = nt;
                    changed = true;
                }
            }
            let nb = f(body, 1);
            if nb != body {
                changed = true;
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::TypeCore {
                        holes: &holes,
                        body: nb,
                    },
                )
            }
        }
        TermData::ErrorResult { mut errors, result } => {
            let mut changed = false;
            for e in &mut errors {
                let ne = f(*e, 0);
                if ne != *e {
                    *e = ne;
                    changed = true;
                }
            }
            let nr = f(result, 0);
            if nr != result {
                changed = true;
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ErrorResult {
                        errors: &errors,
                        result: nr,
                    },
                )
            }
        }
        TermData::DeferredErrorResult { errors, result } => {
            let ne = f(errors, 0);
            let nr = f(result, 0);
            if ne == errors && nr == result {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::DeferredErrorResult {
                        errors: ne,
                        result: nr,
                    },
                )
            }
        }
        TermData::Computation { effects, result } => {
            let mut mapped = effects.clone();
            for op in &mut mapped {
                for arg in &mut op.args {
                    *arg = f(*arg, 0);
                }
            }
            let nr = f(result, 0);
            if nr == result && mapped == effects {
                orig
            } else {
                pool.instantiate_effect_row(tid, &effects, &mapped, nr)
            }
        }
        TermData::ContextualClosure { context, signature } => {
            let nc = f(context, 0);
            let ns = f(signature, 0);
            if nc == context && ns == signature {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ContextualClosure {
                        context: nc,
                        signature: ns,
                    },
                )
            }
        }
        TermData::Closure {
            mut environment,
            signature,
        } => {
            let mut changed = false;
            for e in &mut environment {
                let ne = f(*e, 0);
                if ne != *e {
                    *e = ne;
                    changed = true;
                }
            }
            let ns = f(signature, 0);
            if ns != signature {
                changed = true;
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::Closure {
                        environment: &environment,
                        signature: ns,
                    },
                )
            }
        }
        TermData::ClosureContextValue(mut tys) => {
            let mut changed = false;
            for t in &mut tys {
                let nt = f(*t, 0);
                if nt != *t {
                    *t = nt;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(tid, &TermKey::ClosureContextValue(&tys))
            }
        }
        TermData::Tuple(mut items) => {
            let mut changed = false;
            for t in &mut items {
                let nt = f(*t, 0);
                if nt != *t {
                    *t = nt;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(tid, &TermKey::Tuple(&items))
            }
        }
        TermData::Record(mut fields) => {
            let mut changed = false;
            for (_, ty) in &mut fields {
                let nt = f(*ty, 0);
                if nt != *ty {
                    *ty = nt;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(tid, &TermKey::Record(&fields))
            }
        }
        TermData::FieldType { subject, field } => {
            let ns = f(subject, 0);
            let nf = f(field, 0);
            if ns == subject && nf == field {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::FieldType {
                        subject: ns,
                        field: nf,
                    },
                )
            }
        }
        TermData::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            let ns = f(subject, 0);
            let nv = f(variant, 0);
            let nf = f(field, 0);
            if ns == subject && nv == variant && nf == field {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::VariantFieldType {
                        subject: ns,
                        variant: nv,
                        field: nf,
                    },
                )
            }
        }
        TermData::AssociatedType {
            interface,
            member,
            subject,
            mut args,
        } => {
            let ns = f(subject, 0);
            let mut changed = ns != subject;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::AssociatedType {
                        interface,
                        member,
                        subject: ns,
                        args: &args,
                    },
                )
            }
        }
        TermData::AssociatedValue {
            interface,
            member,
            subject,
            mut args,
        } => {
            let ns = f(subject, 0);
            let mut changed = ns != subject;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::AssociatedValue {
                        interface,
                        member,
                        subject: ns,
                        args: &args,
                    },
                )
            }
        }
        TermData::AssociatedTypeCall {
            interface,
            member,
            subject,
            mut args,
            mut call_args,
        } => {
            let ns = f(subject, 0);
            let mut changed = ns != subject;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            for ca in &mut call_args {
                let nca = f(*ca, 0);
                if nca != *ca {
                    *ca = nca;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::AssociatedTypeCall {
                        interface,
                        member,
                        subject: ns,
                        args: &args,
                        call_args: &call_args,
                    },
                )
            }
        }
        TermData::ComptimeCall {
            decl,
            ty,
            mut type_args,
            mut args,
        } => {
            let nty = f(ty, 0);
            let mut changed = nty != ty;
            for ta in &mut type_args {
                let nta = f(*ta, 0);
                if nta != *ta {
                    *ta = nta;
                    changed = true;
                }
            }
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ComptimeCall {
                        decl,
                        ty: nty,
                        type_args: &type_args,
                        args: &args,
                    },
                )
            }
        }
        TermData::CodeExpr {
            mut context,
            result,
        } => {
            let mut changed = false;
            for (_, ty) in &mut context {
                let nt = f(*ty, 0);
                if nt != *ty {
                    *ty = nt;
                    changed = true;
                }
            }
            let nr = f(result, 0);
            if nr != result {
                changed = true;
            }
            if !changed {
                orig
            } else {
                pool.intern_code_expr(tid, &context, nr, pool.is_code_expr_unsafe(orig))
            }
        }
        TermData::CodePattern {
            subject,
            mut context,
        } => {
            let ns = f(subject, 0);
            let mut changed = ns != subject;
            for (_, ty) in &mut context {
                let nt = f(*ty, 0);
                if nt != *ty {
                    *ty = nt;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::CodePattern {
                        subject: ns,
                        context: &context,
                    },
                )
            }
        }
        TermData::RuntimeField { base, field_index } => {
            let nb = f(base, 0);
            if nb == base {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::RuntimeField {
                        base: nb,
                        field_index,
                    },
                )
            }
        }
        TermData::ValTuple(mut items) => {
            let mut changed = false;
            for item in &mut items {
                let ni = f(*item, 0);
                if ni != *item {
                    *item = ni;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(tid, &TermKey::ValTuple(&items))
            }
        }
        TermData::ValRecord(mut fields) => {
            if let Some(mut typed) = pool.view_typed_record(orig) {
                let mut changed = false;
                for (_, ty, val) in &mut typed {
                    let nt = f(*ty, 0);
                    let nv = f(*val, 0);
                    if nt != *ty || nv != *val {
                        *ty = nt;
                        *val = nv;
                        changed = true;
                    }
                }
                return if !changed {
                    orig
                } else {
                    pool.intern_term(tid, &TermKey::ValTypedRecord(&typed))
                };
            }
            let mut changed = false;
            for (_, val) in &mut fields {
                let nv = f(*val, 0);
                if nv != *val {
                    *val = nv;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(tid, &TermKey::ValRecord(&fields))
            }
        }
        TermData::ValBuiltinAttr { id, payload } => {
            let np = f(payload, 0);
            if np == payload {
                orig
            } else {
                pool.intern_term(tid, &TermKey::ValBuiltinAttr { id, payload: np })
            }
        }
        TermData::ValNominal {
            ty,
            variant,
            mut fields,
        } => {
            let nty = f(ty, 0);
            let mut changed = nty != ty;
            for field in &mut fields {
                let nf = f(*field, 0);
                if nf != *field {
                    *field = nf;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ValNominal {
                        ty: nty,
                        variant,
                        fields: &fields,
                    },
                )
            }
        }
        TermData::ValListConcat { ty, mut parts } => {
            let nty = f(ty, 0);
            let mut changed = nty != ty;
            for part in &mut parts {
                let np = f(*part, 0);
                if np != *part {
                    *part = np;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: nty,
                        parts: &parts,
                    },
                )
            }
        }
        TermData::ValOptional { ty, value } => {
            let nty = f(ty, 0);
            let nv = value.map(|v| f(v, 0));
            if nty == ty && nv == value {
                orig
            } else {
                pool.intern_term(tid, &TermKey::ValOptional { ty: nty, value: nv })
            }
        }
        TermData::ValError { ty, label, value } => {
            let nty = f(ty, 0);
            let nl = label.map(|l| f(l, 0));
            let nv = f(value, 0);
            if nty == ty && nl == label && nv == value {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ValError {
                        ty: nty,
                        label: nl,
                        value: nv,
                    },
                )
            }
        }
        TermData::ValFunction { decl, mut args } => {
            let mut changed = false;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(tid, &TermKey::ValFunction { decl, args: &args })
            }
        }
        TermData::ValMethod {
            interface,
            member,
            subject,
            mut interface_args,
            mut method_args,
        } => {
            let ns = f(subject, 0);
            let mut changed = ns != subject;
            for a in &mut interface_args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            for a in &mut method_args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ValMethod {
                        interface,
                        member,
                        subject: ns,
                        interface_args: &interface_args,
                        method_args: &method_args,
                    },
                )
            }
        }
        TermData::ValClosureSnapshot { factory, mut args } => {
            let mut changed = false;
            for a in &mut args {
                let na = f(*a, 0);
                if na != *a {
                    *a = na;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ValClosureSnapshot {
                        factory,
                        args: &args,
                    },
                )
            }
        }
        TermData::ValClosure {
            ty,
            body_sexpr,
            mut captures,
        } => {
            let nty = f(ty, 0);
            let mut changed = nty != ty;
            for c in &mut captures {
                let nc = f(*c, 0);
                if nc != *c {
                    *c = nc;
                    changed = true;
                }
            }
            if !changed {
                orig
            } else {
                pool.intern_term(
                    tid,
                    &TermKey::ValClosure {
                        ty: nty,
                        body_sexpr,
                        captures: &captures,
                    },
                )
            }
        }
    }
}

/// Construct a `TypeCore` telescope helper.
pub fn make_type_core(
    pool: &SemanticPool,
    tid: ThreadId,
    holes: &[ParamSpec],
    body: TermId,
) -> TermId {
    pool.intern_term(tid, &TermKey::TypeCore { holes, body })
}
