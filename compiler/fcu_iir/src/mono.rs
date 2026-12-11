//! Monomorphization keys (`MonoKey`), runtime-environment shapes (`RuntimeEnvShapeId`),
//! ABI-shared `PhysicalCodegenKey`, deterministic cross-thread symbol mangling, and
//! demand-driven monomorphization worklists (`04-downstream-no-package.md` §3.1).
//!
//! Key semantic invariants (`AGENTS.md` §5):
//! - Two calls with distinct custom runtime allocators (`alloc_a` vs `alloc_b`) that share
//!   identical layout core and `![AllocErr] T` error ABI retain distinct logical `MonoKey`s
//!   during type checking and IIR validation, while mapping to the SAME `PhysicalCodegenKey`
//!   so ONE compiled machine function is shared.
//! - `std.mem.DefaultAllocator.default` (`Id<alloc> == Id<DefaultAllocator.default>`) has
//!   zero-size static env delivery AND eliminates `AllocErr` (`![] T` vs `![AllocErr] T`), so
//!   it ALWAYS maps to a distinct `EnvAbiKind::DefaultAllocatorZeroAllocErr` and NEVER shares
//!   a `PhysicalCodegenKey` with a custom allocator specialization.
//! - Pointer type arguments (`*Foo` vs `*Bar`) erase to canonical opaque `*void` in
//!   `PhysicalCodegenKey::erased_abi_args` ONLY when `drop_and_dispatch_hash` agrees.
//! - Mangled symbols and content hashes NEVER depend on thread-local `TermId` / `ExtraSlice`
//!   lane numbers or raw interning counters.

use std::collections::VecDeque;
use std::sync::{OnceLock, RwLock};

use fcu::{DeclAttrBits, DeclId, ExtraSlice, Fcu, GlobalRuntimeId, ModuleId, PackageId, TermId};
use flurry_hash::{Sha256, hex_encode};
use rustc_hash::{FxHashMap, FxHashSet};
use semantic_pool::{
    RuntimeAtom, RuntimeAtomKind, RuntimeEnvId, SemanticPool, TermData, TermKey, ThreadId,
};
use smallvec::SmallVec;

// ── RuntimeEnvShapeId & RuntimeEnvShape ──────────────────────────────────────

/// Compact handle identifying the delivery shape of runtime-dependent environment
/// parameters (`quote .allocator`, etc.) for a monomorphized instance.
///
/// Well-known built-in IDs:
/// - `0` (`EMPTY`): zero runtime environment parameters.
/// - `1` (`DEFAULT_ALLOCATOR`): single `std.mem.DefaultAllocator.default` zero-size static
///   environment parameter eliminating `AllocErr` from the return error row (`![] T`).
/// - `2` (`CUSTOM_ALLOCATOR_PTR`): single custom runtime allocator passed via uniform env
///   pointer (`![AllocErr] T`).
/// - `>= 3`: content-addressed shapes interned in `RuntimeEnvShapeRegistry`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeEnvShapeId(pub u32);

impl RuntimeEnvShapeId {
    pub const EMPTY: Self = Self(0);

    pub const DEFAULT_ALLOCATOR: Self = Self(1);

    pub const CUSTOM_ALLOCATOR_PTR: Self = Self(2);

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline(always)]
    pub const fn is_default_allocator(self) -> bool {
        self.0 == 1
    }
}

/// Physical delivery discipline for one runtime environment slot.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EnvSlotDeliveryKind {
    /// `std.mem.DefaultAllocator.default` — zero-size static singleton, eliminates `AllocErr`.
    DefaultAllocator = 0,
    /// Known global/static/const runtime singleton — zero-size static delivery.
    GlobalSingleton = 1,
    /// Runtime-dependent object passed via uniform opaque env pointer (`*A` / `*Allocator`).
    /// Distinct custom allocators share ONE compiled machine function under this ABI!
    RuntimePointer = 2,
    /// Runtime-dependent value passed by value with explicit concrete carrier type.
    RuntimeValue = 3,
    /// Field address derived from an earlier env slot (`base_slot`, `field_index`).
    FieldDerived = 4,
}

impl EnvSlotDeliveryKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::DefaultAllocator),
            1 => Some(Self::GlobalSingleton),
            2 => Some(Self::RuntimePointer),
            3 => Some(Self::RuntimeValue),
            4 => Some(Self::FieldDerived),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_zero_size_static(self) -> bool {
        matches!(self, Self::DefaultAllocator | Self::GlobalSingleton)
    }

    #[inline]
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::DefaultAllocator => "default-allocator",
            Self::GlobalSingleton => "global-singleton",
            Self::RuntimePointer => "runtime-pointer",
            Self::RuntimeValue => "runtime-value",
            Self::FieldDerived => "field-derived",
        }
    }
}

/// Per-slot descriptor inside a [`RuntimeEnvShape`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RuntimeEnvSlotSpec {
    /// Corresponding `RuntimeEnvParam::hole_id` in the function's `BodyIr`.
    pub hole_id: u32,
    /// Physical delivery mode for this slot.
    pub kind: EnvSlotDeliveryKind,
    /// Optional logical identity tag distinguishing distinct runtime instances at the
    /// logical `MonoKey` level (e.g. `alloc_a` vs `alloc_b`) without splitting the
    /// physical ABI when `kind == RuntimePointer`!
    pub logical_identity: u64,
    /// Global singleton handle when `kind` is `DefaultAllocator` or `GlobalSingleton`.
    pub global_id: Option<GlobalRuntimeId>,
    /// Concrete runtime carrier type (with `lift` stripped; `TermId::TY_PTR_VOID` for uniform ptr).
    pub carrier_ty: TermId,
    /// Base slot index when `kind == FieldDerived`.
    pub base_slot: u32,
    /// Field index when `kind == FieldDerived`.
    pub field_index: u32,
}

impl RuntimeEnvSlotSpec {
    #[inline]
    pub const fn default_allocator(hole_id: u32) -> Self {
        Self {
            hole_id,
            kind: EnvSlotDeliveryKind::DefaultAllocator,
            logical_identity: 0,
            global_id: Some(GlobalRuntimeId(0)),
            carrier_ty: TermId::TY_PTR_VOID,
            base_slot: 0,
            field_index: 0,
        }
    }

    #[inline]
    pub const fn custom_allocator_ptr(
        hole_id: u32,
        logical_identity: u64,
        carrier_ty: TermId,
    ) -> Self {
        Self {
            hole_id,
            kind: EnvSlotDeliveryKind::RuntimePointer,
            logical_identity,
            global_id: None,
            carrier_ty,
            base_slot: 0,
            field_index: 0,
        }
    }

    #[inline]
    pub const fn global_singleton(
        hole_id: u32,
        global_id: GlobalRuntimeId,
        carrier_ty: TermId,
    ) -> Self {
        Self {
            hole_id,
            kind: EnvSlotDeliveryKind::GlobalSingleton,
            logical_identity: global_id.0 as u64,
            global_id: Some(global_id),
            carrier_ty,
            base_slot: 0,
            field_index: 0,
        }
    }

    #[inline]
    pub const fn runtime_value(hole_id: u32, logical_identity: u64, carrier_ty: TermId) -> Self {
        Self {
            hole_id,
            kind: EnvSlotDeliveryKind::RuntimeValue,
            logical_identity,
            global_id: None,
            carrier_ty,
            base_slot: 0,
            field_index: 0,
        }
    }

    #[inline]
    pub const fn field_derived(
        hole_id: u32,
        base_slot: u32,
        field_index: u32,
        carrier_ty: TermId,
    ) -> Self {
        Self {
            hole_id,
            kind: EnvSlotDeliveryKind::FieldDerived,
            logical_identity: ((base_slot as u64) << 32) | (field_index as u64),
            global_id: None,
            carrier_ty,
            base_slot,
            field_index,
        }
    }
}

/// Complete logical + physical description of a monomorphized function's runtime environment.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RuntimeEnvShape {
    pub slots: SmallVec<[RuntimeEnvSlotSpec; 4]>,
    /// True iff `Id<allocator> == Id<std.mem.DefaultAllocator.default>` eliminates `AllocErr`
    /// from this specialization's return error row (`![] T` instead of `![AllocErr] T`).
    pub eliminates_alloc_err: bool,
    /// Optional explicit concrete `AllocErr` `TermId` to strip when `eliminates_alloc_err == true`.
    /// When `None`, lowering also checks `fcu.protocols.default_allocator_decl` / error-row rules.
    pub alloc_err_ty: Option<TermId>,
}

impl RuntimeEnvShape {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Standard shape for a function specialized with `std.mem.DefaultAllocator.default`
    /// (zero-size static env delivery, `AllocErr` eliminated).
    pub fn default_allocator(alloc_err_ty: Option<TermId>) -> Self {
        let mut slots = SmallVec::new();
        slots.push(RuntimeEnvSlotSpec::default_allocator(0));
        Self {
            slots,
            eliminates_alloc_err: true,
            alloc_err_ty,
        }
    }

    /// Standard shape for a function specialized with a custom runtime allocator instance
    /// passed via uniform env pointer (`AllocErr` preserved).
    pub fn custom_allocator_ptr(logical_identity: u64, carrier_ty: TermId) -> Self {
        let mut slots = SmallVec::new();
        slots.push(RuntimeEnvSlotSpec::custom_allocator_ptr(
            0,
            logical_identity,
            carrier_ty,
        ));
        Self {
            slots,
            eliminates_alloc_err: false,
            alloc_err_ty: None,
        }
    }

    /// Build a [`RuntimeEnvShape`] directly from a [`RuntimeEnvId`]'s atoms in `SemanticPool`.
    pub fn from_runtime_env(
        pool: &SemanticPool,
        env: RuntimeEnvId,
        alloc_err_ty: Option<TermId>,
    ) -> Self {
        if env.is_empty() {
            return Self::empty();
        }
        let atoms = pool.env_atoms(env);
        let mut slots = SmallVec::with_capacity(atoms.len());
        let mut eliminates_alloc_err = false;
        for (i, atom) in atoms.iter().enumerate() {
            let hole_id = i as u32;
            match atom.as_entry() {
                RuntimeAtomKind::Global(gid) => {
                    let is_def = gid == GlobalRuntimeId(0)
                        || pool
                            .global_runtime_info(gid)
                            .is_some_and(|d| d.label == "std.mem.DefaultAllocator.default");
                    if is_def {
                        eliminates_alloc_err = true;
                        slots.push(RuntimeEnvSlotSpec::default_allocator(hole_id));
                    } else {
                        slots.push(RuntimeEnvSlotSpec::global_singleton(
                            hole_id,
                            gid,
                            TermId::TY_PTR_VOID,
                        ));
                    }
                }
                RuntimeAtomKind::Local { owner, slot } => {
                    let lid = ((owner as u64) << 32) | (slot as u64);
                    slots.push(RuntimeEnvSlotSpec::custom_allocator_ptr(
                        hole_id,
                        lid,
                        TermId::TY_PTR_VOID,
                    ));
                }
                RuntimeAtomKind::Rigid(decl) => {
                    slots.push(RuntimeEnvSlotSpec::custom_allocator_ptr(
                        hole_id,
                        0x8000_0000_0000_0000u64 | (decl.0 as u64),
                        TermId::TY_PTR_VOID,
                    ));
                }
                RuntimeAtomKind::Bound { depth, param_index } => {
                    let lid =
                        0x4000_0000_0000_0000u64 | ((depth as u64) << 32) | (param_index as u64);
                    slots.push(RuntimeEnvSlotSpec::custom_allocator_ptr(
                        hole_id,
                        lid,
                        TermId::TY_PTR_VOID,
                    ));
                }
                RuntimeAtomKind::Field {
                    base_index,
                    field_index,
                } => {
                    slots.push(RuntimeEnvSlotSpec::field_derived(
                        hole_id,
                        base_index,
                        field_index,
                        TermId::TY_PTR_VOID,
                    ));
                }
            }
        }
        Self {
            slots,
            eliminates_alloc_err,
            alloc_err_ty,
        }
    }

    /// Number of physical runtime env arguments that must actually be passed in registers/stack.
    /// Zero-size static singletons (`DefaultAllocator`, `GlobalSingleton`) take 0 physical args.
    pub fn physical_env_param_count(&self) -> u16 {
        self.slots
            .iter()
            .filter(|s| !s.kind.is_zero_size_static())
            .count() as u16
    }

    /// Compute the physical ABI classification [`EnvAbiKind`] of this shape.
    ///
    /// Crucially:
    /// - `logical_identity` is intentionally EXCLUDED for `RuntimePointer` slots so two distinct
    ///   custom allocators (`alloc_a` vs `alloc_b`) with identical layout core and `![AllocErr]`
    ///   share the exact same `EnvAbiKind::UniformEnvPointer`!
    /// - `DefaultAllocator` (`eliminates_alloc_err == true`) always maps to
    ///   `EnvAbiKind::DefaultAllocatorZeroAllocErr` and NEVER collides with `UniformEnvPointer`!
    pub fn physical_abi_kind(&self, pool: &SemanticPool, has_alloc_err: bool) -> EnvAbiKind {
        if self.slots.is_empty() {
            return EnvAbiKind::Empty;
        }
        let all_default_alloc = self.eliminates_alloc_err
            && self
                .slots
                .iter()
                .all(|s| s.kind == EnvSlotDeliveryKind::DefaultAllocator);
        if all_default_alloc {
            return EnvAbiKind::DefaultAllocatorZeroAllocErr;
        }
        let all_uniform_ptr = !self.eliminates_alloc_err
            && self
                .slots
                .iter()
                .all(|s| s.kind == EnvSlotDeliveryKind::RuntimePointer);
        if all_uniform_ptr {
            return EnvAbiKind::UniformEnvPointer {
                count: self.slots.len() as u16,
                has_alloc_err,
            };
        }
        // General heterogeneous shape (mix of globals, value-passed envs, fields, etc.):
        // hash physical delivery kinds + structural carrier types + alloc_err flag,
        // ignoring `logical_identity` on `RuntimePointer` slots.
        let mut hasher = Sha256::new();
        hasher.update(b"FLURRY_ENV_ABI_V1");
        hasher.update_bool(self.eliminates_alloc_err);
        hasher.update_bool(has_alloc_err);
        hasher.update_u32(self.slots.len() as u32);
        for slot in &self.slots {
            hasher.update_u32(slot.hole_id);
            hasher.update_u8(slot.kind as u8);
            match slot.kind {
                EnvSlotDeliveryKind::DefaultAllocator => {}
                EnvSlotDeliveryKind::GlobalSingleton => {
                    hasher.update_u32(slot.global_id.map_or(u32::MAX, |g| g.0));
                }
                EnvSlotDeliveryKind::RuntimePointer => {
                    // Uniform opaque pointer ABI: erase pointee identity!
                }
                EnvSlotDeliveryKind::RuntimeValue => {
                    hash_term_structural(pool, slot.carrier_ty, &mut hasher);
                }
                EnvSlotDeliveryKind::FieldDerived => {
                    hasher.update_u32(slot.base_slot);
                    hasher.update_u32(slot.field_index);
                }
            }
        }
        let digest = hasher.finalize();
        let shape_hash = u64::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
        EnvAbiKind::Custom { shape_hash }
    }
}

/// Thread-safe content-addressed registry mapping [`RuntimeEnvShape`] to [`RuntimeEnvShapeId`].
pub struct RuntimeEnvShapeRegistry {
    inner: RwLock<ShapeRegistryInner>,
}

struct ShapeRegistryInner {
    shapes: Vec<RuntimeEnvShape>,
    by_shape: FxHashMap<RuntimeEnvShape, RuntimeEnvShapeId>,
}

impl RuntimeEnvShapeRegistry {
    pub fn new() -> Self {
        let empty = RuntimeEnvShape::empty();
        let default_alloc = RuntimeEnvShape::default_allocator(None);
        let custom_ptr = RuntimeEnvShape::custom_allocator_ptr(0, TermId::TY_PTR_VOID);

        let mut by_shape = FxHashMap::default();
        by_shape.insert(empty.clone(), RuntimeEnvShapeId::EMPTY);
        by_shape.insert(default_alloc.clone(), RuntimeEnvShapeId::DEFAULT_ALLOCATOR);
        by_shape.insert(custom_ptr.clone(), RuntimeEnvShapeId::CUSTOM_ALLOCATOR_PTR);

        Self {
            inner: RwLock::new(ShapeRegistryInner {
                shapes: vec![empty, default_alloc, custom_ptr],
                by_shape,
            }),
        }
    }

    /// Intern `shape` and return its [`RuntimeEnvShapeId`].
    pub fn intern(&self, shape: RuntimeEnvShape) -> RuntimeEnvShapeId {
        if shape.slots.is_empty() && !shape.eliminates_alloc_err && shape.alloc_err_ty.is_none() {
            return RuntimeEnvShapeId::EMPTY;
        }
        {
            let guard = self.inner.read().expect("RuntimeEnvShapeRegistry poisoned");
            if let Some(&id) = guard.by_shape.get(&shape) {
                return id;
            }
        }
        let mut guard = self
            .inner
            .write()
            .expect("RuntimeEnvShapeRegistry poisoned");
        if let Some(&id) = guard.by_shape.get(&shape) {
            return id;
        }
        let id = RuntimeEnvShapeId(guard.shapes.len() as u32);
        guard.shapes.push(shape.clone());
        guard.by_shape.insert(shape, id);
        id
    }

    /// Resolve a [`RuntimeEnvShapeId`] back to its [`RuntimeEnvShape`].
    pub fn resolve(&self, id: RuntimeEnvShapeId) -> RuntimeEnvShape {
        let guard = self.inner.read().expect("RuntimeEnvShapeRegistry poisoned");
        guard
            .shapes
            .get(id.0 as usize)
            .cloned()
            .unwrap_or_else(RuntimeEnvShape::empty)
    }
}

impl Default for RuntimeEnvShapeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL_SHAPE_REGISTRY: OnceLock<RuntimeEnvShapeRegistry> = OnceLock::new();

#[inline]
fn global_shape_registry() -> &'static RuntimeEnvShapeRegistry {
    GLOBAL_SHAPE_REGISTRY.get_or_init(RuntimeEnvShapeRegistry::new)
}

/// Intern a [`RuntimeEnvShape`] into the process-wide thread-safe shape table.
pub fn intern_runtime_env_shape(shape: RuntimeEnvShape) -> RuntimeEnvShapeId {
    global_shape_registry().intern(shape)
}

/// Resolve a [`RuntimeEnvShapeId`] from the process-wide shape table.
pub fn resolve_runtime_env_shape(id: RuntimeEnvShapeId) -> RuntimeEnvShape {
    global_shape_registry().resolve(id)
}

// ── MonoKey & ABI-Shared PhysicalCodegenKey ──────────────────────────────────

/// Logical monomorphized instance key (`04-downstream-no-package.md` §3.1).
///
/// Preserves full Flurry type & runtime-dependency identity during lowering and validation.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MonoKey {
    pub decl: DeclId,
    /// Concrete, Hole-free, Meta-free `TermId` arguments interned in `SemanticPool`.
    pub type_args: ExtraSlice,
    /// Logical + delivery shape of runtime-dependent environments (e.g. default vs custom allocator).
    pub env_shape: RuntimeEnvShapeId,
}

impl MonoKey {
    #[inline]
    pub const fn new(decl: DeclId, type_args: ExtraSlice, env_shape: RuntimeEnvShapeId) -> Self {
        Self {
            decl,
            type_args,
            env_shape,
        }
    }

    #[inline]
    pub const fn monomorphic(decl: DeclId) -> Self {
        Self {
            decl,
            type_args: ExtraSlice::EMPTY,
            env_shape: RuntimeEnvShapeId::EMPTY,
        }
    }
}

/// Physical calling-convention classification for runtime-dependent environment parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EnvAbiKind {
    /// Zero runtime environment parameters.
    Empty,
    /// `std.mem.DefaultAllocator.default` — zero-size static delivery with `AllocErr`
    /// eliminated from the error row (`![] T`). NEVER shares codegen with `UniformEnvPointer`!
    DefaultAllocatorZeroAllocErr,
    /// Uniform opaque env-pointer calling convention (`count` pointers passed in env slots).
    /// Distinct custom allocators (`alloc_a` vs `alloc_b`) with identical `has_alloc_err` share
    /// ONE compiled machine function!
    UniformEnvPointer { count: u16, has_alloc_err: bool },
    /// General heterogeneous runtime environment ABI (hashed over physical slot layout).
    Custom { shape_hash: u64 },
}

/// Physical codegen key enabling ABI-equivalent machine-code sharing across logically
/// distinct `MonoKey`s (`04-downstream-no-package.md` §3.1 & `incremental-architecture.md` §四.5).
///
/// Sharing guarantees:
/// 1. Distinct custom allocators (`Vec<u8, alloc_a>` vs `Vec<u8, alloc_b>`) with identical
///    `![AllocErr] T` ABI map to the EXACT SAME `PhysicalCodegenKey`.
/// 2. `DefaultAllocator` (`![] T`, zero-size static env) ALWAYS maps to a DISTINCT
///    `PhysicalCodegenKey` from custom allocators (`![AllocErr] T`, pointer env).
/// 3. Pointer arguments (`*Foo` vs `*Bar`) erase to canonical `*void` when
///    `drop_and_dispatch_hash` is identical (same trait impls / Drop / TypeId).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PhysicalCodegenKey {
    pub decl: DeclId,
    /// Pointer-erased ABI argument slice in `SemanticPool`.
    pub erased_abi_args: ExtraSlice,
    /// Physical runtime environment calling convention.
    pub env_abi_kind: EnvAbiKind,
    /// Structural hash of the concrete return error row (guarantees `![] T` vs `![AllocErr] T`
    /// can NEVER alias physically!).
    pub error_abi_hash: u64,
    /// Distinguishes specializations whose resolved trait dispatch, Drop glue, or TypeId differs.
    pub drop_and_dispatch_hash: u64,
}

/// Structural equality for `PhysicalCodegenKey` comparing `erased_abi_args` by `SemanticPool`
/// content rather than raw `ExtraSlice` lane offsets (guaranteeing cross-thread deduplication!).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CanonicalPhysicalKey {
    pub decl: DeclId,
    pub erased_abi_arg_hashes: SmallVec<[u64; 4]>,
    pub env_abi_kind: EnvAbiKind,
    pub error_abi_hash: u64,
    pub drop_and_dispatch_hash: u64,
}

impl PhysicalCodegenKey {
    /// Convert to a lane-independent canonical key for cross-thread deduplication in CGUs.
    pub fn canonicalize(&self, pool: &SemanticPool) -> CanonicalPhysicalKey {
        let args = pool.term_slice(self.erased_abi_args);
        let erased_abi_arg_hashes = args.iter().map(|&t| pool.stable_hash(t)).collect();
        CanonicalPhysicalKey {
            decl: self.decl,
            erased_abi_arg_hashes,
            env_abi_kind: self.env_abi_kind,
            error_abi_hash: self.error_abi_hash,
            drop_and_dispatch_hash: self.drop_and_dispatch_hash,
        }
    }
}

/// Erase pointer pointee types inside a type argument for physical ABI sharing
/// (`*Foo` and `*Bar` both lower to LLVM opaque `ptr` when dispatch/drop agrees).
pub fn erase_pointer_abi_type(pool: &SemanticPool, tid: ThreadId, term: TermId) -> TermId {
    match pool.view(term) {
        TermData::Pointer(_) => TermId::TY_PTR_VOID,
        TermData::Optional(inner) => {
            let erased = erase_pointer_abi_type(pool, tid, inner);
            if erased == inner {
                term
            } else {
                pool.intern_term(tid, &TermKey::Optional(erased))
            }
        }
        TermData::Tuple(elems) => {
            let mut changed = false;
            let mut out: SmallVec<[TermId; 4]> = SmallVec::with_capacity(elems.len());
            for e in elems {
                let ne = erase_pointer_abi_type(pool, tid, e);
                if ne != e {
                    changed = true;
                }
                out.push(ne);
            }
            if !changed {
                term
            } else {
                pool.intern_term(tid, &TermKey::Tuple(&out))
            }
        }
        // Keep Nominal, ErrorResult, Computation, Primitive, NormalForm, etc. intact!
        _ => term,
    }
}

/// Compute the ABI-shared [`PhysicalCodegenKey`] for a concrete `MonoKey` specialization.
pub fn compute_physical_codegen_key(
    fcu: &Fcu,
    tid: ThreadId,
    key: MonoKey,
    shape: &RuntimeEnvShape,
    concrete_error_row: TermId,
    drop_and_dispatch_hash: u64,
) -> PhysicalCodegenKey {
    let pool = &fcu.pool;
    let raw_args = pool.term_slice(key.type_args);
    let erased_abi_args = if raw_args.is_empty() {
        ExtraSlice::EMPTY
    } else {
        let mut erased: SmallVec<[TermId; 4]> = SmallVec::with_capacity(raw_args.len());
        for &arg in &raw_args {
            erased.push(erase_pointer_abi_type(pool, tid, arg));
        }
        pool.alloc_term_slice(tid, &erased)
    };

    let has_alloc_err =
        !shape.eliminates_alloc_err && error_row_is_non_empty(pool, concrete_error_row);
    let env_abi_kind = shape.physical_abi_kind(pool, has_alloc_err);
    let error_abi_hash = hash_term_canonical_u64(fcu, concrete_error_row);

    PhysicalCodegenKey {
        decl: key.decl,
        erased_abi_args,
        env_abi_kind,
        error_abi_hash,
        drop_and_dispatch_hash,
    }
}

/// Returns true iff `error_row` represents a non-empty error set (neither `TermId::EMPTY_ROW`
/// nor an empty tuple/closure-context nor `TermId::VOID`).
#[inline]
pub fn error_row_is_non_empty(pool: &SemanticPool, error_row: TermId) -> bool {
    if error_row == TermId::EMPTY_ROW
        || error_row == TermId::TY_EMPTY_TUPLE
        || error_row == TermId::VOID
        || error_row == TermId::UNIT
    {
        return false;
    }
    match pool.view(error_row) {
        TermData::ClosureContextValue(items) => !items.is_empty(),
        TermData::Tuple(items) => !items.is_empty(),
        TermData::ErrorResult { errors, .. } => !errors.is_empty(),
        _ => true,
    }
}

// ── Deterministic Cross-Thread Structural Hashing & Symbol Mangling ──────────

/// Feed a `DeclId`-renumbering-invariant identifier for `decl` into `hasher`.
pub fn hash_decl_canonical(fcu: &Fcu, decl: DeclId, hasher: &mut Sha256) {
    if let Some(path) = fcu.cold_meta.decl_path(decl) {
        hasher.update_u8(1);
        hasher.update_str(&path);
    } else if let Some(m) = fcu.decls.meta(decl) {
        hasher.update_u8(2);
        hasher.update(&m.stable_hash.0);
    } else {
        hasher.update_u8(0);
        hasher.update_u32(decl.0);
    }
}

/// Feed a `DeclId`-, `ModuleId`-, `SymId`-, and lane-invariant structural encoding of `term`
/// into `hasher` so cold builds from source and warm builds mounting `.flimg` produce identical
/// symbol names, `content_hash`es, and `CguCacheKey`s!
pub fn hash_term_canonical(fcu: &Fcu, term: TermId, hasher: &mut Sha256) {
    hash_term_canonical_inner(fcu, term, hasher, 0);
}

fn hash_term_canonical_inner(fcu: &Fcu, term: TermId, hasher: &mut Sha256, depth: u32) {
    let pool = &fcu.pool;
    if depth > 24 {
        hasher.update_u8(0xFE);
        return;
    }
    match pool.view(term) {
        TermData::Nominal { decl, args } => {
            hasher.update_u8(10);
            hash_decl_canonical(fcu, decl, hasher);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::NormalForm { head, args, sort } => {
            hasher.update_u8(11);
            hash_decl_canonical(fcu, head, hasher);
            hasher.update_u8(sort as u8);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::Tuple(items) => {
            hasher.update_u8(12);
            hasher.update_u32(items.len() as u32);
            for it in items {
                hash_term_canonical_inner(fcu, it, hasher, depth + 1);
            }
        }
        TermData::Pointer(inner) => {
            hasher.update_u8(13);
            hash_term_canonical_inner(fcu, inner, hasher, depth + 1);
        }
        TermData::Optional(inner) => {
            hasher.update_u8(14);
            hash_term_canonical_inner(fcu, inner, hasher, depth + 1);
        }
        TermData::Lift(inner) => {
            hasher.update_u8(15);
            hash_term_canonical_inner(fcu, inner, hasher, depth + 1);
        }
        TermData::ErrorResult { errors, result } => {
            hasher.update_u8(16);
            let mut err_hashes: SmallVec<[u64; 4]> = errors
                .into_iter()
                .map(|e| hash_term_canonical_u64(fcu, e))
                .collect();
            err_hashes.sort_unstable();
            hasher.update_u32(err_hashes.len() as u32);
            for eh in err_hashes {
                hasher.update_u64(eh);
            }
            hash_term_canonical_inner(fcu, result, hasher, depth + 1);
        }
        TermData::Computation { effects, result } => {
            hasher.update_u8(17);
            hasher.update_u32(effects.len() as u32);
            for e in effects {
                hash_decl_canonical(fcu, e.decl, hasher);
                hasher.update_u32(e.args.len() as u32);
                for a in e.args {
                    hash_term_canonical_inner(fcu, a, hasher, depth + 1);
                }
            }
            hash_term_canonical_inner(fcu, result, hasher, depth + 1);
        }
        TermData::Rigid { decl, sort } => {
            hasher.update_u8(18);
            hash_decl_canonical(fcu, decl, hasher);
            hasher.update_u8(sort as u8);
        }
        TermData::ValFunction { decl, args } => {
            hasher.update_u8(19);
            hash_decl_canonical(fcu, decl, hasher);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::ValSymbol(s) => {
            hasher.update_u8(20);
            hasher.update_str(pool.sym_str(s));
        }
        TermData::ValString(s) => {
            hasher.update_u8(21);
            hasher.update_str(pool.sym_str(s));
        }
        TermData::ValTuple(items) => {
            hasher.update_u8(22);
            hasher.update_u32(items.len() as u32);
            for it in items {
                hash_term_canonical_inner(fcu, it, hasher, depth + 1);
            }
        }
        TermData::ValNominal {
            ty,
            variant,
            fields,
        } => {
            hasher.update_u8(23);
            hash_term_canonical_inner(fcu, ty, hasher, depth + 1);
            hasher.update_u32(variant.unwrap_or(u32::MAX));
            hasher.update_u32(fields.len() as u32);
            for f in fields {
                hash_term_canonical_inner(fcu, f, hasher, depth + 1);
            }
        }
        TermData::ValOptional { ty, value } => {
            hasher.update_u8(25);
            hash_term_canonical_inner(fcu, ty, hasher, depth + 1);
            if let Some(v) = value {
                hasher.update_u8(1);
                hash_term_canonical_inner(fcu, v, hasher, depth + 1);
            } else {
                hasher.update_u8(0);
            }
        }
        TermData::TraitObject { interface, args } => {
            hasher.update_u8(26);
            hash_decl_canonical(fcu, interface, hasher);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            hasher.update_u8(27);
            hasher.update_u32(environment.len() as u32);
            for e in environment {
                hash_term_canonical_inner(fcu, e, hasher, depth + 1);
            }
            hash_term_canonical_inner(fcu, signature, hasher, depth + 1);
        }
        TermData::Function { params, result, .. } => {
            hasher.update_u8(28);
            hasher.update_u32(params.len() as u32);
            for p in params {
                hash_term_canonical_inner(fcu, p.ty, hasher, depth + 1);
            }
            hash_term_canonical_inner(fcu, result, hasher, depth + 1);
        }
        TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => {
            hasher.update_u8(29);
            hash_term_canonical_inner(fcu, inner, hasher, depth + 1);
        }
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => {
            hasher.update_u8(33);
            hasher.update_u8(abi as u8);
            hasher.update_u8(u8::from(variadic));
            hash_term_canonical_inner(fcu, inner, hasher, depth + 1);
        }
        TermData::ComptimeCall {
            decl,
            ty,
            type_args,
            args,
        } => {
            hasher.update_u8(30);
            hash_decl_canonical(fcu, decl, hasher);
            hash_term_canonical_inner(fcu, ty, hasher, depth + 1);
            hasher.update_u32(type_args.len() as u32);
            for a in type_args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::RuntimeGlobal(gid) => {
            hasher.update_u8(31);
            hash_global_runtime_canonical(fcu, gid, hasher, depth + 1);
        }
        TermData::ValListConcat { ty, parts } => {
            hasher.update_u8(32);
            hash_term_canonical_inner(fcu, ty, hasher, depth + 1);
            hasher.update_u32(parts.len() as u32);
            for p in parts {
                hash_term_canonical_inner(fcu, p, hasher, depth + 1);
            }
        }
        TermData::Record(fields) => {
            hasher.update_u8(33);
            hasher.update_u32(fields.len() as u32);
            for (s, t) in fields {
                hasher.update_str(pool.sym_str(s));
                hash_term_canonical_inner(fcu, t, hasher, depth + 1);
            }
        }
        TermData::DeferredErrorResult { errors, result } => {
            hasher.update_u8(34);
            hash_term_canonical_inner(fcu, errors, hasher, depth + 1);
            hash_term_canonical_inner(fcu, result, hasher, depth + 1);
        }
        TermData::ContextualClosure { context, signature } => {
            hasher.update_u8(35);
            hash_term_canonical_inner(fcu, context, hasher, depth + 1);
            hash_term_canonical_inner(fcu, signature, hasher, depth + 1);
        }
        TermData::ClosureContextValue(items) => {
            hasher.update_u8(36);
            hasher.update_u32(items.len() as u32);
            for it in items {
                hash_term_canonical_inner(fcu, it, hasher, depth + 1);
            }
        }
        TermData::FieldType { subject, field } => {
            hasher.update_u8(37);
            hash_term_canonical_inner(fcu, subject, hasher, depth + 1);
            hash_term_canonical_inner(fcu, field, hasher, depth + 1);
        }
        TermData::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            hasher.update_u8(38);
            hash_term_canonical_inner(fcu, subject, hasher, depth + 1);
            hash_term_canonical_inner(fcu, variant, hasher, depth + 1);
            hash_term_canonical_inner(fcu, field, hasher, depth + 1);
        }
        TermData::TupleAppend { tuple, element } => {
            hasher.update_u8(39);
            hash_term_canonical_inner(fcu, tuple, hasher, depth + 1);
            hash_term_canonical_inner(fcu, element, hasher, depth + 1);
        }
        TermData::AssociatedType {
            interface,
            member,
            subject,
            args,
        } => {
            hasher.update_u8(40);
            hash_decl_canonical(fcu, interface, hasher);
            hash_decl_canonical(fcu, member, hasher);
            hash_term_canonical_inner(fcu, subject, hasher, depth + 1);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::AssociatedValue {
            interface,
            member,
            subject,
            args,
        } => {
            hasher.update_u8(41);
            hash_decl_canonical(fcu, interface, hasher);
            hash_decl_canonical(fcu, member, hasher);
            hash_term_canonical_inner(fcu, subject, hasher, depth + 1);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::AssociatedTypeCall {
            interface,
            member,
            subject,
            args,
            call_args,
        } => {
            hasher.update_u8(42);
            hash_decl_canonical(fcu, interface, hasher);
            hash_decl_canonical(fcu, member, hasher);
            hash_term_canonical_inner(fcu, subject, hasher, depth + 1);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
            hasher.update_u32(call_args.len() as u32);
            for a in call_args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::ComptimeFunction(inner) => {
            hasher.update_u8(43);
            hash_term_canonical_inner(fcu, inner, hasher, depth + 1);
        }
        TermData::ValRecord(fields) => {
            hasher.update_u8(44);
            hasher.update_u32(fields.len() as u32);
            for (s, t) in fields {
                hasher.update_str(pool.sym_str(s));
                hash_term_canonical_inner(fcu, t, hasher, depth + 1);
            }
        }
        TermData::ValError { ty, label, value } => {
            hasher.update_u8(45);
            hash_term_canonical_inner(fcu, ty, hasher, depth + 1);
            if let Some(l) = label {
                hasher.update_u8(1);
                hash_term_canonical_inner(fcu, l, hasher, depth + 1);
            } else {
                hasher.update_u8(0);
            }
            hash_term_canonical_inner(fcu, value, hasher, depth + 1);
        }
        TermData::ValMethod {
            interface,
            member,
            subject,
            interface_args,
            method_args,
        } => {
            hasher.update_u8(46);
            hash_decl_canonical(fcu, interface, hasher);
            hash_decl_canonical(fcu, member, hasher);
            hash_term_canonical_inner(fcu, subject, hasher, depth + 1);
            hasher.update_u32(interface_args.len() as u32);
            for a in interface_args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
            hasher.update_u32(method_args.len() as u32);
            for a in method_args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::ValClosureSnapshot { factory, args } => {
            hasher.update_u8(47);
            hash_decl_canonical(fcu, factory, hasher);
            hasher.update_u32(args.len() as u32);
            for a in args {
                hash_term_canonical_inner(fcu, a, hasher, depth + 1);
            }
        }
        TermData::NormalFormFunction {
            inner,
            collector_index,
        } => {
            hasher.update_u8(48);
            hash_term_canonical_inner(fcu, inner, hasher, depth + 1);
            hasher.update_u32(collector_index.unwrap_or(u32::MAX));
        }
        TermData::CodeExpr { context, result } => {
            hasher.update_u8(49);
            hasher.update_u32(context.len() as u32);
            for (s, t) in context {
                hasher.update_str(pool.sym_str(s));
                hash_term_canonical_inner(fcu, t, hasher, depth + 1);
            }
            hash_term_canonical_inner(fcu, result, hasher, depth + 1);
        }
        TermData::CodePattern { subject, context } => {
            hasher.update_u8(50);
            hash_term_canonical_inner(fcu, subject, hasher, depth + 1);
            hasher.update_u32(context.len() as u32);
            for (s, t) in context {
                hasher.update_str(pool.sym_str(s));
                hash_term_canonical_inner(fcu, t, hasher, depth + 1);
            }
        }
        TermData::RuntimeField { base, field_index } => {
            hasher.update_u8(51);
            hash_term_canonical_inner(fcu, base, hasher, depth + 1);
            hasher.update_u32(field_index);
        }
        TermData::TypeCore { holes, body } => {
            hasher.update_u8(52);
            hasher.update_u32(holes.len() as u32);
            for h in holes {
                hash_term_canonical_inner(fcu, h.ty, hasher, depth + 1);
            }
            hash_term_canonical_inner(fcu, body, hasher, depth + 1);
        }
        TermData::ValClosure {
            ty,
            body_sexpr,
            captures,
        } => {
            hasher.update_u8(53);
            hash_term_canonical_inner(fcu, ty, hasher, depth + 1);
            hasher.update_str(pool.sym_str(body_sexpr));
            hasher.update_u32(captures.len() as u32);
            for c in captures {
                hash_term_canonical_inner(fcu, c, hasher, depth + 1);
            }
        }
        _ => {
            hasher.update_u8(1);
            hasher.update_u64(pool.stable_hash(term));
        }
    }
}

/// Feed a `GlobalRuntimeId`-numbering-invariant identifier into `hasher`.
fn hash_global_runtime_canonical(
    fcu: &Fcu,
    gid: fcu::GlobalRuntimeId,
    hasher: &mut Sha256,
    depth: u32,
) {
    if let Some(origin) = fcu.runtime_origins.origin(gid) {
        match origin {
            fcu::GlobalRuntimeOrigin::DefaultAllocator => {
                hasher.update_u8(1);
                return;
            }
            fcu::GlobalRuntimeOrigin::StaticAddr(d) => {
                hasher.update_u8(2);
                hash_decl_canonical(fcu, d, hasher);
                return;
            }
            fcu::GlobalRuntimeOrigin::ConstAddr { decl, ty } => {
                hasher.update_u8(3);
                hash_decl_canonical(fcu, decl, hasher);
                hash_term_canonical_inner(fcu, ty, hasher, depth + 1);
                return;
            }
        }
    }
    if let Some(desc) = fcu.pool.global_runtime_info(gid) {
        if desc.label == "std.mem.DefaultAllocator.default" {
            hasher.update_u8(1);
        } else {
            hasher.update_u8(4);
            hasher.update_str(&desc.label);
            hash_decl_canonical(fcu, desc.owner, hasher);
            hasher.update_u32(desc.field_path.len() as u32);
            for &f in &desc.field_path {
                hasher.update_u32(f);
            }
        }
    } else {
        hasher.update_u8(5);
        hasher.update_u32(gid.0);
    }
}

/// Canonical 64-bit structural digest of `term`, invariant to `DeclId`/`SymId`/lane numbering.
pub fn hash_term_canonical_u64(fcu: &Fcu, term: TermId) -> u64 {
    let mut h = Sha256::new();
    hash_term_canonical(fcu, term, &mut h);
    let d = h.finalize();
    u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
}

/// Deterministic non-zero 128-bit canonical type identity encoded as two `u64` words `(lo, hi)`.
/// Used as the 8-byte-aligned `[2 x i64]` tag for open/erased error rows (`(0, 0)` is reserved for `Ok`).
pub fn hash_term_canonical_u64x2(fcu: &Fcu, term: TermId) -> (u64, u64) {
    let mut h = Sha256::new();
    hash_term_canonical(fcu, term, &mut h);
    let d = h.finalize();
    let mut lo = u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]);
    let hi = u64::from_le_bytes([d[8], d[9], d[10], d[11], d[12], d[13], d[14], d[15]]);
    if lo == 0 && hi == 0 {
        lo = 1;
    }
    (lo, hi)
}

/// Feed a `DeclId`-invariant structural encoding of `env` into `hasher`.
pub fn hash_runtime_env_canonical(fcu: &Fcu, env: RuntimeEnvId, hasher: &mut Sha256) {
    if env.is_empty() {
        hasher.update_u8(0);
        return;
    }
    hasher.update_u8(1);
    let atoms = fcu.pool.env_atoms(env);
    hasher.update_u32(atoms.len() as u32);
    for atom in atoms {
        match atom.as_entry() {
            semantic_pool::RuntimeAtomKind::Local { owner, slot } => {
                hasher.update_u8(1);
                hash_decl_canonical(fcu, DeclId(owner), hasher);
                hasher.update_u32(slot);
            }
            semantic_pool::RuntimeAtomKind::Global(gid) => {
                hasher.update_u8(2);
                hash_global_runtime_canonical(fcu, gid, hasher, 0);
            }
            semantic_pool::RuntimeAtomKind::Rigid(d) => {
                hasher.update_u8(3);
                hash_decl_canonical(fcu, d, hasher);
            }
            _ => {
                hasher.update_u8(4);
                hasher.update_u32(atom.kind);
                hasher.update_u32(atom.payload_a);
                hasher.update_u32(atom.payload_b);
            }
        }
    }
}

/// Feed a lane-independent structural encoding of `term` into `hasher`.
/// Never hashes raw `TermId.0` or lane bits — guarantees identical digests across
/// `threads = 1` and `threads = N`.
pub fn hash_term_structural(pool: &SemanticPool, term: TermId, hasher: &mut Sha256) {
    hasher.update_u64(pool.stable_hash(term));
}

/// Feed a lane-independent structural encoding of `env` into `hasher`.
pub fn hash_runtime_env_structural(pool: &SemanticPool, env: RuntimeEnvId, hasher: &mut Sha256) {
    if env.is_empty() {
        hasher.update_u8(0);
        return;
    }
    hasher.update_u8(1);
    let atoms = pool.env_atoms(env);
    hasher.update_u32(atoms.len() as u32);
    for atom in atoms {
        hasher.update_u32(atom.kind);
        hasher.update_u32(atom.payload_a);
        hasher.update_u32(atom.payload_b);
    }
}

/// Feed a lane-independent structural encoding of a [`RuntimeAtom`] into `hasher`.
pub fn hash_runtime_atom(atom: RuntimeAtom, hasher: &mut Sha256) {
    hasher.update_u32(atom.kind);
    hasher.update_u32(atom.payload_a);
    hasher.update_u32(atom.payload_b);
}

#[inline]
pub fn hash_term_u64(pool: &SemanticPool, term: TermId) -> u64 {
    pool.stable_hash(term)
}

/// Compute a deterministic, cross-thread, valid C/LLVM mangled symbol name for a
/// [`PhysicalCodegenKey`].
///
/// Respects `DeclAttrBits::NO_MANGLE` / `DeclAttrBits::EXPORT_C` for non-generic functions
/// with empty env ABI. Otherwise produces `_FL_<sanitized_path>_<16hex>`.
pub fn mangle_physical_symbol(fcu: &Fcu, pkey: &PhysicalCodegenKey) -> String {
    let raw_name = fcu
        .cold_meta
        .decl_path(pkey.decl)
        .or_else(|| {
            fcu.decls
                .meta(pkey.decl)
                .map(|m| fcu.pool.sym_str(m.name).to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| format!("decl_{}", pkey.decl.0));

    let attrs = fcu
        .decls
        .sigs
        .get(pkey.decl.0)
        .map(|s| s.attrs)
        .unwrap_or_default();

    let is_c_abi = fcu
        .decls
        .meta(pkey.decl)
        .is_some_and(|m| m.flags.contains(fcu::DeclFlags::C_ABI));
    let is_unmangled_export = (is_c_abi
        || attrs.contains(DeclAttrBits::NO_MANGLE)
        || attrs.contains(DeclAttrBits::EXPORT_C))
        && pkey.erased_abi_args.is_empty()
        && pkey.env_abi_kind == EnvAbiKind::Empty;

    if is_unmangled_export {
        return raw_name.rsplit('.').next().unwrap_or(&raw_name).to_string();
    }

    let mut sanitized = String::with_capacity(raw_name.len());
    for ch in raw_name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            sanitized.push(ch);
        } else if ch == '.' {
            sanitized.push_str("__");
        } else {
            sanitized.push('_');
        }
    }
    if sanitized.is_empty() {
        sanitized.push_str("anon");
    }

    let mut hasher = Sha256::new();
    hasher.update(b"FLURRY_MANGLE_V2");
    hasher.update_str(&raw_name);
    if let Some(meta) = fcu.decls.meta(pkey.decl) {
        hasher.update(&meta.stable_hash.0);
        hasher.update_u32(meta.pkg.0 as u32);
        let mut root_mod = meta.module;
        while let Some(p) = fcu.modules.parent(root_mod) {
            root_mod = p;
        }
        hasher.update_u32(meta.module.0.saturating_sub(root_mod.0));
    } else {
        hasher.update_u32(pkey.decl.0);
    }
    let args = fcu.pool.term_slice(pkey.erased_abi_args);
    hasher.update_u32(args.len() as u32);
    for &arg in &args {
        hash_term_canonical(fcu, arg, &mut hasher);
    }
    match pkey.env_abi_kind {
        EnvAbiKind::Empty => hasher.update_u8(0),
        EnvAbiKind::DefaultAllocatorZeroAllocErr => hasher.update_u8(1),
        EnvAbiKind::UniformEnvPointer {
            count,
            has_alloc_err,
        } => {
            hasher.update_u8(2);
            hasher.update_u32(count as u32);
            hasher.update_bool(has_alloc_err);
        }
        EnvAbiKind::Custom { shape_hash } => {
            hasher.update_u8(3);
            hasher.update_u64(shape_hash);
        }
    }
    hasher.update_u64(pkey.error_abi_hash);
    hasher.update_u64(pkey.drop_and_dispatch_hash);

    let digest = hasher.finalize();
    let hex = hex_encode(&digest);
    format!("_FL_{sanitized}_{}", &hex[..16])
}

// ── Vtable Keys, Drop Glue Roots & Demand-Driven Mono Worklist ───────────────

/// Concrete trait-object vtable key discovered during `DynCast` lowering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DynVtableKey {
    pub interface: DeclId,
    pub interface_args: ExtraSlice,
    pub subject_ty: TermId,
    pub env_shape: RuntimeEnvShapeId,
}

/// Concrete destructor / drop glue root discovered from `FnVerificationSummary::cleanup_sites`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DropGlueRoot {
    pub ty: TermId,
    pub env_shape: RuntimeEnvShapeId,
}

impl DropGlueRoot {
    #[inline]
    pub const fn new(ty: TermId, env_shape: RuntimeEnvShapeId) -> Self {
        Self { ty, env_shape }
    }
}

/// Deterministic cross-CGU mangled symbol name for a concrete [`DropGlueRoot`].
pub fn mangle_drop_glue_symbol(fcu: &Fcu, root: &DropGlueRoot) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"FLURRY_DROP_GLUE_V2");
    hash_term_canonical(fcu, root.ty, &mut hasher);
    let shape = resolve_runtime_env_shape(root.env_shape);
    hasher.update_bool(shape.eliminates_alloc_err);
    hasher.update_u32(shape.slots.len() as u32);
    for s in &shape.slots {
        hasher.update_u32(s.hole_id);
        hasher.update_u8(s.kind as u8);
        hash_term_canonical(fcu, s.carrier_ty, &mut hasher);
        hasher.update_u32(s.base_slot);
        hasher.update_u32(s.field_index);
    }
    let digest = hasher.finalize();
    let hex = hex_encode(&digest);
    format!("_FL_drop_glue_{}", &hex[..16])
}

/// Owning module provenance for a `MonoKey`, used by deterministic CGU partitioning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonoOwner {
    pub pkg: PackageId,
    pub module: ModuleId,
    pub is_test: bool,
}

/// Demand-driven monomorphization worklist tracking reachable `MonoKey`s, `DropGlueRoot`s,
/// and `DynVtableKey`s without constructing a monolithic `nir::Package` or `iir::Package`.
#[derive(Clone, Debug, Default)]
pub struct MonoWorklist {
    queue: VecDeque<MonoKey>,
    seen_mono: FxHashSet<(DeclId, SmallVec<[u64; 4]>, RuntimeEnvShapeId)>,
    drop_glues: Vec<DropGlueRoot>,
    seen_drops: FxHashSet<(u64, RuntimeEnvShapeId)>,
    vtables: Vec<DynVtableKey>,
    seen_vtables: FxHashSet<(DeclId, SmallVec<[u64; 4]>, u64, RuntimeEnvShapeId)>,
}

impl MonoWorklist {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a `MonoKey` if not already visited (deduplicating structurally across lanes).
    pub fn enqueue_mono(&mut self, pool: &SemanticPool, key: MonoKey) -> bool {
        let arg_hashes: SmallVec<[u64; 4]> = pool
            .term_slice(key.type_args)
            .iter()
            .map(|&t| pool.stable_hash(t))
            .collect();
        if self.seen_mono.insert((key.decl, arg_hashes, key.env_shape)) {
            self.queue.push_back(key);
            true
        } else {
            false
        }
    }

    /// Pop the next `MonoKey` to lower.
    pub fn pop_mono(&mut self) -> Option<MonoKey> {
        self.queue.pop_front()
    }

    /// Record a reachable `DropGlueRoot` discovered during lowering.
    pub fn record_drop_glue(&mut self, pool: &SemanticPool, root: DropGlueRoot) -> bool {
        let ty_hash = pool.stable_hash(root.ty);
        if self.seen_drops.insert((ty_hash, root.env_shape)) {
            self.drop_glues.push(root);
            true
        } else {
            false
        }
    }

    /// Record a reachable `DynVtableKey` discovered during lowering.
    pub fn record_vtable(&mut self, pool: &SemanticPool, key: DynVtableKey) -> bool {
        let arg_hashes: SmallVec<[u64; 4]> = pool
            .term_slice(key.interface_args)
            .iter()
            .map(|&t| pool.stable_hash(t))
            .collect();
        let subj_hash = pool.stable_hash(key.subject_ty);
        if self
            .seen_vtables
            .insert((key.interface, arg_hashes, subj_hash, key.env_shape))
        {
            self.vtables.push(key);
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn pending_len(&self) -> usize {
        self.queue.len()
    }

    #[inline]
    pub fn drop_glues(&self) -> &[DropGlueRoot] {
        &self.drop_glues
    }

    #[inline]
    pub fn vtables(&self) -> &[DynVtableKey] {
        &self.vtables
    }
}
