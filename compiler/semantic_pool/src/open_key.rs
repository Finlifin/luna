//! Content-addressed [`OpenInstanceKey`] canonicalization.
//!
//! Raises open-function cache hit rate from ~2% to >90% while strictly honoring
//! Flurry's allocator & runtime-dependent type semantics (`01-semantic-pool.md` §5.2):
//! - `RuntimeGlobal` singletons (e.g. `std.mem.DefaultAllocator.default`) are
//!   preserved VERBATIM so `Id<allocator> == Id<DefaultAllocator.default>` and
//!   `DecideAllocErr(allocator)` evaluate to `[]` (zero `AllocErr`).
//! - Non-global runtime dependencies (`Local`, caller `RigidRuntime`, `Bound`,
//!   `Field` roots) are alpha-canonicalized in deterministic left-to-right
//!   first-occurrence order into `Hole(0, Runtime)`, `Hole(1, Runtime)`, ...
//! - Aliasing equivalence classes are preserved strictly:
//!   - identical call-site object (`a1 == a1`) -> `(Hole(0), Hole(0))`
//!   - distinct call-site objects (`a1 != a2`) -> `(Hole(0), Hole(1))`

use crate::handles::{
    DeclId, ExtraSlice, OptTermId, RuntimeEnvId, Sort, TermId, ThreadId, TypeRef,
};
use crate::hash::{StableHasher, domains};
use crate::pool::SemanticPool;
use crate::runtime_env::{RuntimeAtom, RuntimeAtomKind, map_children};
use crate::term::{TermData, TermKey};
use smallvec::SmallVec;

/// Content-addressed canonical open-function specialization key (`Fcu.open_instances`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpenInstanceKey {
    /// Open function source declaration ID.
    pub owner: DeclId,
    /// Canonicalized declaration arguments (`&[TermId]` in `SemanticPool::extra`).
    pub decl_inputs: ExtraSlice,
    /// Canonicalized ordinary staged arguments (`&[OptTermId]`; `NONE` = runtime ordinary arg).
    pub ordinary_inputs: ExtraSlice,
    /// Call signature canonicalized under the exact same alpha map.
    pub signature: TermId,
    /// Canonicalized dependency domains for each abstracted `Hole(0..k)` (e.g. `[Lift(*Arena)]`).
    pub hole_domains: ExtraSlice,
}

impl OpenInstanceKey {
    /// A staged ordinary argument requires instance-specific verification
    /// even when the generic declaration has already been verified.
    pub fn has_staged_ordinary_input(&self, pool: &SemanticPool) -> bool {
        pool.extra_slice(self.ordinary_inputs)
            .iter()
            .any(|&word| word != OptTermId::NONE.0)
    }

    /// Deterministic thread- and lane-independent 64-bit hash of this key.
    pub fn stable_hash(&self, pool: &SemanticPool) -> u64 {
        let mut h = StableHasher::new(domains::OPEN_KEY);
        h.write_u32(self.owner.0);

        let decls = pool.term_slice(self.decl_inputs);
        h.write_u32(decls.len() as u32);
        for &t in &decls {
            h.write_u64(pool.stable_hash(t));
        }

        let ords = pool.extra_slice(self.ordinary_inputs);
        h.write_u32(ords.len() as u32);
        for &raw in ords {
            match OptTermId(raw).get() {
                Some(t) => {
                    h.write_u8(1);
                    h.write_u64(pool.stable_hash(t));
                }
                None => h.write_u8(0),
            }
        }

        h.write_u64(pool.stable_hash(self.signature));

        let domains = pool.term_slice(self.hole_domains);
        h.write_u32(domains.len() as u32);
        for &d in &domains {
            h.write_u64(pool.stable_hash(d));
        }

        h.finish()
    }

    /// Semantic equality check across two `OpenInstanceKey`s (independent of `ExtraSlice` offsets).
    pub fn semantic_eq(&self, other: &Self, pool: &SemanticPool) -> bool {
        if self.owner != other.owner
            || self.signature != other.signature
            || self.decl_inputs.len != other.decl_inputs.len
            || self.ordinary_inputs.len != other.ordinary_inputs.len
            || self.hole_domains.len != other.hole_domains.len
        {
            return false;
        }
        pool.term_slice(self.decl_inputs) == pool.term_slice(other.decl_inputs)
            && pool.extra_slice(self.ordinary_inputs) == pool.extra_slice(other.ordinary_inputs)
            && pool.term_slice(self.hole_domains) == pool.term_slice(other.hole_domains)
    }
}

/// Output of canonicalizing an open-function call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalizedOpenInstance {
    /// Shared content-addressed specialization key (identical across call sites with
    /// isomorphic runtime dependency aliasing).
    pub key: OpenInstanceKey,
    /// Call-site runtime argument vector matching `Hole(0..k)` in `key`, to be stored
    /// on the caller's `BodyIr` `Call` instruction so runtime passes the caller's real objects.
    pub call_site_env: RuntimeEnvId,
}

/// Internal canonical runtime identity used during alpha-canonicalization so that
/// equivalent runtime atoms (including nested `Field` chains) unify into the exact
/// same `Hole` or `RuntimeField(Hole, idx)` representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ResolvedRoot {
    Global(crate::handles::GlobalRuntimeId),
    Rigid(DeclId),
    Bound { depth: u32, param_index: u32 },
    Local { owner: u32, slot: u32 },
}

/// Stateful left-to-right alpha canonicalizer for one open-function instantiation site.
pub struct OpenInstanceCanonicalizer<'a> {
    pool: &'a SemanticPool,
    tid: ThreadId,
    /// Ordered list of distinct non-global root identities mapped to `Hole(0..k, Runtime)`.
    roots: SmallVec<[ResolvedRoot; 4]>,
    /// Corresponding `RuntimeAtom` emitted into the call site's `RuntimeEnvId`.
    call_site_atoms: SmallVec<[RuntimeAtom; 4]>,
}

impl<'a> OpenInstanceCanonicalizer<'a> {
    pub fn new(pool: &'a SemanticPool, tid: ThreadId) -> Self {
        Self {
            pool,
            tid,
            roots: SmallVec::new(),
            call_site_atoms: SmallVec::new(),
        }
    }

    /// Canonicalize a complete open-function call site.
    ///
    /// `domain_of` supplies the dependency domain `TypeRef` (e.g. `Lift(*Arena)`) for each
    /// non-global root `RuntimeAtom` discovered during traversal.
    pub fn canonicalize(
        mut self,
        owner: DeclId,
        decl_inputs: &[TypeRef],
        ordinary_inputs: &[Option<TypeRef>],
        signature: TypeRef,
        mut domain_of: impl FnMut(RuntimeAtom) -> TypeRef,
    ) -> CanonicalizedOpenInstance {
        let mut canon_decl: SmallVec<[TermId; 8]> = SmallVec::with_capacity(decl_inputs.len());
        for &inp in decl_inputs {
            canon_decl.push(self.canon_type_ref(inp));
        }

        let mut canon_ord_words: SmallVec<[u32; 8]> =
            SmallVec::with_capacity(ordinary_inputs.len());
        for &opt_inp in ordinary_inputs {
            match opt_inp {
                Some(tr) => canon_ord_words.push(self.canon_type_ref(tr).0),
                None => canon_ord_words.push(OptTermId::NONE.0),
            }
        }

        let canon_sig = self.canon_type_ref(signature);

        // Canonicalize each discovered hole's domain under the SAME alpha map.
        // Loop with index because a hole's domain could itself reference an earlier/new runtime dep.
        let mut canon_domains: SmallVec<[TermId; 4]> = SmallVec::new();
        let mut idx = 0usize;
        while idx < self.call_site_atoms.len() {
            let atom = self.call_site_atoms[idx];
            let dom_tr = domain_of(atom);
            let dom_canon = self.canon_type_ref(dom_tr);
            canon_domains.push(dom_canon);
            idx += 1;
        }

        let decl_slice = self.pool.alloc_term_slice(self.tid, &canon_decl);
        let ord_slice = self.pool.alloc_extra(self.tid, &canon_ord_words);
        let dom_slice = self.pool.alloc_term_slice(self.tid, &canon_domains);
        let call_site_env = self.call_site_env();

        CanonicalizedOpenInstance {
            key: OpenInstanceKey {
                owner,
                decl_inputs: decl_slice,
                ordinary_inputs: ord_slice,
                signature: canon_sig,
                hole_domains: dom_slice,
            },
            call_site_env,
        }
    }

    /// The shared environment for all terms canonicalized so far.
    pub fn call_site_env(&self) -> RuntimeEnvId {
        self.pool.intern_env(self.tid, &self.call_site_atoms)
    }

    /// Canonicalize a single `TypeRef` within the current alpha-mapping state.
    pub fn canon_type_ref(&mut self, tr: TypeRef) -> TermId {
        let atoms = self.pool.env_atoms(tr.env);
        self.canon_term(tr.core, &atoms)
    }

    fn alloc_hole_for_root(&mut self, root: ResolvedRoot) -> TermId {
        if let ResolvedRoot::Global(g) = root {
            // CRITICAL: Global runtime singletons (e.g. `DefaultAllocator.default`)
            // are NEVER abstracted into Holes!
            return self.pool.intern_term(self.tid, &TermKey::RuntimeGlobal(g));
        }
        if let Some(pos) = self.roots.iter().position(|r| *r == root) {
            return self.pool.intern_term(
                self.tid,
                &TermKey::Hole {
                    index: pos as u16,
                    sort: Sort::Runtime,
                },
            );
        }
        let pos = self.roots.len();
        assert!(pos <= u16::MAX as usize, "too many distinct runtime holes");
        self.roots.push(root);
        let atom = match root {
            ResolvedRoot::Global(g) => RuntimeAtom::global(g),
            ResolvedRoot::Rigid(d) => RuntimeAtom::rigid(d),
            ResolvedRoot::Bound { depth, param_index } => RuntimeAtom::bound(depth, param_index),
            ResolvedRoot::Local { owner, slot } => RuntimeAtom::local(owner, slot),
        };
        self.call_site_atoms.push(atom);
        self.pool.intern_term(
            self.tid,
            &TermKey::Hole {
                index: pos as u16,
                sort: Sort::Runtime,
            },
        )
    }

    fn resolve_env_atom(&mut self, atoms: &[RuntimeAtom], idx: usize) -> TermId {
        let atom = atoms[idx];
        match atom.as_entry() {
            RuntimeAtomKind::Global(g) => self.alloc_hole_for_root(ResolvedRoot::Global(g)),
            RuntimeAtomKind::Rigid(d) => self.alloc_hole_for_root(ResolvedRoot::Rigid(d)),
            RuntimeAtomKind::Bound { depth, param_index } => {
                self.alloc_hole_for_root(ResolvedRoot::Bound { depth, param_index })
            }
            RuntimeAtomKind::Local { owner, slot } => {
                self.alloc_hole_for_root(ResolvedRoot::Local { owner, slot })
            }
            RuntimeAtomKind::Field {
                base_index,
                field_index,
            } => {
                debug_assert!(
                    (base_index as usize) < idx,
                    "Field base must precede derived field"
                );
                let base_term = self.resolve_env_atom(atoms, base_index as usize);
                self.pool.intern_term(
                    self.tid,
                    &TermKey::RuntimeField {
                        base: base_term,
                        field_index,
                    },
                )
            }
        }
    }

    fn canon_term(&mut self, term: TermId, atoms: &[RuntimeAtom]) -> TermId {
        if term.is_preinterned() {
            return term;
        }
        match self.pool.view(term) {
            // Preserve canonical global runtime singletons verbatim.
            TermData::RuntimeGlobal(_) => term,

            // Resolve core-local Runtime holes through the call site's `env`.
            TermData::Hole {
                index,
                sort: Sort::Runtime,
            } => {
                if (index as usize) < atoms.len() {
                    self.resolve_env_atom(atoms, index as usize)
                } else {
                    term
                }
            }

            // Caller-side RigidRuntime parameters are non-global dependencies and
            // must also be alpha-canonicalized into Holes so generic callers share instances!
            TermData::Rigid {
                decl,
                sort: Sort::Runtime,
            } => self.alloc_hole_for_root(ResolvedRoot::Rigid(decl)),

            // Structural recursion over all other 60+ variants (left-to-right deterministic).
            other => map_children(self.pool, self.tid, term, other, |child, _extra_binders| {
                self.canon_term(child, atoms)
            }),
        }
    }
}
