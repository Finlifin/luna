//! Dynamic trait object (`dyn Trait<args>`) dispatch catalog, object-safety validation,
//! deterministic vtable slot layout, and coercion checking.
//!
//! Operates directly over `Fcu::decls` (`TraitHeaderData`, `DeclSigData`, `DeclMeta`) and
//! `PerThread` (automatically recording `Dependee::TraitHeader` & `Dependee::DeclSig` edges!).

use std::fmt;

use fcu::{
    DeclFlags, DeclId, DeclKind, Dependee, ElabError, ImplPhase, PerThread, SymId, TermId, TypeRef,
    UnitExecutor,
};
use semantic_pool::{TermData, subst_term};
use smallvec::SmallVec;

use crate::capabilities::{CapabilityEnv, CapabilityOutcome, TraitGoal, discharge_trait_goal};
use crate::codec::{ClauseItem, decode_clauses, decode_decl_slice, decode_phase_slice};
use crate::error::{Budget, QueryPhase};
use crate::impl_select::ImplQueryContext;
use crate::ptc_bridge::PtcOracle;

/// Reason a trait is not object-safe for `dyn Trait<args>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectSafetyError {
    /// Trait declaration header is missing or not a trait.
    NotATrait(DeclId),
    /// Method has no receiver (`self` / `*self`) and cannot be dynamically dispatched.
    MissingReceiver { trait_id: DeclId, member: DeclId },
    /// Method is generic (has its own type/comptime parameters, preventing fixed vtable slots).
    GenericMethod { trait_id: DeclId, member: DeclId },
    /// Method is comptime-only and cannot appear in a runtime `dyn Trait` vtable.
    ComptimeOnlyMember { trait_id: DeclId, member: DeclId },
    /// `Self` appears by value in a non-receiver parameter or return position.
    NonReceiverSelf { trait_id: DeclId, member: DeclId },
    /// Cyclic super-trait hierarchy detected while assembling vtable layout.
    SuperTraitCycle(DeclId),
    /// Single-flight elaboration error.
    ElabError(ElabError),
}

impl fmt::Display for ObjectSafetyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotATrait(d) => write!(f, "declaration {} is not a trait", d.0),
            Self::MissingReceiver { trait_id, member } => write!(
                f,
                "trait (decl {}) is not object-safe: method (decl {}) has no self receiver",
                trait_id.0, member.0
            ),
            Self::GenericMethod { trait_id, member } => write!(
                f,
                "trait (decl {}) is not object-safe: method (decl {}) has generic parameters",
                trait_id.0, member.0
            ),
            Self::ComptimeOnlyMember { trait_id, member } => write!(
                f,
                "trait (decl {}) is not object-safe: member (decl {}) is comptime-only",
                trait_id.0, member.0
            ),
            Self::NonReceiverSelf { trait_id, member } => write!(
                f,
                "trait (decl {}) is not object-safe: method (decl {}) uses Self outside receiver",
                trait_id.0, member.0
            ),
            Self::SuperTraitCycle(d) => {
                write!(f, "cyclic super-trait hierarchy at trait (decl {})", d.0)
            }
            Self::ElabError(e) => write!(f, "elaboration error: {e:?}"),
        }
    }
}

impl std::error::Error for ObjectSafetyError {}

/// One deterministic virtual dispatch slot in a `dyn Trait<args>` vtable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchSlot {
    pub slot_index: u32,
    pub origin_trait: DeclId,
    pub member_decl: DeclId,
    pub name: SymId,
    /// Instantiated method signature with `Self` replaced by `*void` (opaque receiver pointer).
    pub erased_signature: TermId,
    pub phase: ImplPhase,
}

/// Complete deterministic vtable dispatch catalog for `dyn trait_decl<trait_args>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VtableLayout {
    pub trait_decl: DeclId,
    pub trait_args: SmallVec<[TermId; 4]>,
    /// Linearized super-trait `DeclId`s in deterministic declaration order.
    pub super_traits: Vec<DeclId>,
    /// Deterministic virtual method slots (super-trait slots followed by own trait slots).
    pub slots: Vec<DispatchSlot>,
}

impl VtableLayout {
    /// Lookup a virtual method slot by member `SymId` name.
    pub fn find_method(&self, name: SymId) -> Option<&DispatchSlot> {
        self.slots.iter().find(|s| s.name == name)
    }

    /// Lookup a virtual method slot by its trait member `DeclId`.
    pub fn find_by_decl(&self, member_decl: DeclId) -> Option<&DispatchSlot> {
        self.slots.iter().find(|s| s.member_decl == member_decl)
    }
}

/// Validate object safety and build the deterministic [`VtableLayout`] for `dyn trait_decl<trait_args>`.
///
/// Automatically records `Dependee::TraitHeader` and `Dependee::DeclSig` edges on `PerThread`.
pub fn build_vtable_layout<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    trait_decl: DeclId,
    trait_args: &[TermId],
) -> Result<VtableLayout, ObjectSafetyError> {
    let mut visited = SmallVec::<[DeclId; 8]>::new();
    let mut active = SmallVec::<[DeclId; 8]>::new();
    let mut super_traits = Vec::new();
    let mut slots = Vec::new();

    collect_trait_vtable(
        pt,
        exec,
        trait_decl,
        trait_args,
        true,
        &mut visited,
        &mut active,
        &mut super_traits,
        &mut slots,
    )?;

    Ok(VtableLayout {
        trait_decl,
        trait_args: SmallVec::from_slice(trait_args),
        super_traits,
        slots,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_trait_vtable<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    trait_decl: DeclId,
    trait_args: &[TermId],
    is_root: bool,
    visited: &mut SmallVec<[DeclId; 8]>,
    active: &mut SmallVec<[DeclId; 8]>,
    super_traits: &mut Vec<DeclId>,
    slots: &mut Vec<DispatchSlot>,
) -> Result<(), ObjectSafetyError> {
    if active.contains(&trait_decl) {
        return Err(ObjectSafetyError::SuperTraitCycle(trait_decl));
    }
    if visited.contains(&trait_decl) {
        return Ok(());
    }

    pt.record_dep(Dependee::TraitHeader(trait_decl));
    let hdr = if let Some(h) = pt.fcu.decls.traits.get(trait_decl.0).copied() {
        h
    } else if let Some(ex) = exec {
        *pt.ensure_trait_header(trait_decl, ex)
            .map_err(ObjectSafetyError::ElabError)?
    } else {
        return Err(ObjectSafetyError::NotATrait(trait_decl));
    };

    active.push(trait_decl);

    // 1. Recursively collect super-trait slots first (deterministic declaration order).
    let mut subst_frame: SmallVec<[TermId; 4]> = SmallVec::with_capacity(1 + trait_args.len());
    subst_frame.push(TermId::TY_PTR_VOID);
    subst_frame.extend_from_slice(trait_args);

    let super_clauses = decode_clauses(&pt.fcu.pool, hdr.super_capabilities);
    for clause in super_clauses {
        if let ClauseItem::TraitBound {
            trait_id: super_id,
            trait_args: super_args,
            ..
        } = clause
        {
            let inst_super_args: SmallVec<[TermId; 4]> = super_args
                .iter()
                .map(|&a| subst_term(&pt.fcu.pool, pt.tid, a, 0, &subst_frame))
                .collect();
            collect_trait_vtable(
                pt,
                exec,
                super_id,
                &inst_super_args,
                false,
                visited,
                active,
                super_traits,
                slots,
            )?;
        }
    }

    if !is_root {
        super_traits.push(trait_decl);
    }

    // 2. Validate & append this trait's own runtime dispatchable methods.
    let members = decode_decl_slice(&pt.fcu.pool, hdr.members);
    let phases = decode_phase_slice(&pt.fcu.pool, hdr.member_phases);

    for (idx, member_decl) in members.into_iter().enumerate() {
        let Some(meta) = pt.fcu.decls.meta(member_decl).copied() else {
            continue;
        };
        if !matches!(meta.kind, DeclKind::Method | DeclKind::Function) {
            continue;
        }
        let phase = phases.get(idx).copied().unwrap_or(ImplPhase::Runtime);
        if phase == ImplPhase::Comptime || meta.flags.contains(DeclFlags::IS_COMPTIME) {
            return Err(ObjectSafetyError::ComptimeOnlyMember {
                trait_id: trait_decl,
                member: member_decl,
            });
        }
        if meta.flags.contains(DeclFlags::IS_GENERIC) {
            return Err(ObjectSafetyError::GenericMethod {
                trait_id: trait_decl,
                member: member_decl,
            });
        }

        pt.record_dep(Dependee::DeclSig(member_decl));
        let sig_data = if let Some(s) = pt.fcu.decls.sigs.get(member_decl.0).copied() {
            s
        } else if let Some(ex) = exec {
            *pt.ensure_decl_sig(member_decl, ex)
                .map_err(ObjectSafetyError::ElabError)?
        } else {
            return Err(ObjectSafetyError::MissingReceiver {
                trait_id: trait_decl,
                member: member_decl,
            });
        };

        // Check receiver presence & object safety on signature.
        validate_object_safe_method_sig(
            &pt.fcu.pool,
            trait_decl,
            member_decl,
            hdr.self_param,
            sig_data.sig,
        )?;

        // Erase `Self` -> `*void` and instantiate trait args into the vtable signature.
        let erased_sig = subst_term(&pt.fcu.pool, pt.tid, sig_data.sig, 0, &subst_frame);
        let slot_index = slots.len() as u32;
        slots.push(DispatchSlot {
            slot_index,
            origin_trait: trait_decl,
            member_decl,
            name: meta.name,
            erased_signature: erased_sig,
            phase,
        });
    }

    active.pop();
    visited.push(trait_decl);
    Ok(())
}

fn validate_object_safe_method_sig(
    pool: &semantic_pool::SemanticPool,
    trait_id: DeclId,
    member: DeclId,
    self_param: TermId,
    sig: TermId,
) -> Result<(), ObjectSafetyError> {
    let fn_core = match pool.view(sig) {
        TermData::PureFunction(i)
        | TermData::UnsafeFunction(i)
        | TermData::AbiFunction { inner: i, .. } => i,
        _ => sig,
    };
    let TermData::Function { params, result } = pool.view(fn_core) else {
        return Err(ObjectSafetyError::MissingReceiver { trait_id, member });
    };
    let Some(first) = params.first() else {
        return Err(ObjectSafetyError::MissingReceiver { trait_id, member });
    };

    // First parameter must be `*Self` (or `Self` receiver pointer).
    let first_is_ptr_self = match pool.view(first.ty) {
        TermData::Pointer(inner) => {
            inner == self_param || matches!(pool.view(inner), TermData::Bound { index: 0, .. })
        }
        _ => false,
    };
    if !first_is_ptr_self {
        return Err(ObjectSafetyError::MissingReceiver { trait_id, member });
    }

    // Remaining parameters and return type must not mention `Self` directly by value.
    for p in params.iter().skip(1) {
        if p.ty == self_param {
            return Err(ObjectSafetyError::NonReceiverSelf { trait_id, member });
        }
    }
    if result == self_param {
        return Err(ObjectSafetyError::NonReceiverSelf { trait_id, member });
    }

    Ok(())
}

/// Resolve a virtual method call on a `dyn Trait<args>` type (`TermData::TraitObject`).
pub fn resolve_dyn_method<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    dyn_ty: TypeRef,
    method_name: SymId,
) -> Result<Option<DispatchSlot>, ObjectSafetyError> {
    let TermData::TraitObject { interface, args } = pt.fcu.pool.view(dyn_ty.core) else {
        return Ok(None);
    };
    let layout = build_vtable_layout(pt, exec, interface, &args)?;
    Ok(layout.find_method(method_name).copied())
}

/// Verify that a concrete value of type `concrete_ty` can coerce to `dyn trait_decl<trait_args>`:
/// 1. Validates object safety & builds the [`VtableLayout`].
/// 2. Discharges `concrete_ty :- trait_decl<trait_args>` in `QueryPhase::Runtime`.
#[allow(clippy::too_many_arguments)]
pub fn verify_dyn_coercion<E: UnitExecutor>(
    pt: &mut PerThread<'_>,
    exec: Option<&E>,
    qctx: &ImplQueryContext<'_>,
    caps: &CapabilityEnv,
    concrete_ty: TypeRef,
    trait_decl: DeclId,
    trait_args: &[TermId],
    ptc: &mut dyn PtcOracle,
    budget: &mut Budget,
) -> Result<(VtableLayout, CapabilityOutcome), ObjectSafetyError> {
    let layout = build_vtable_layout(pt, exec, trait_decl, trait_args)?;
    let goal = TraitGoal::new(
        concrete_ty,
        trait_decl,
        SmallVec::from_slice(trait_args),
        QueryPhase::Runtime,
    );
    let outcome = discharge_trait_goal(pt, exec, qctx, caps, &goal, ptc, budget);
    Ok((layout, outcome))
}
