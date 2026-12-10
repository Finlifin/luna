//! Suspendable `ComptimeVm` continuation frame & `HostRequest`/`HostReply` protocol
//! (`docs/compilation/local-dependencies.md`, `docs/compilation/staging-and-freezing.md`).
//!
//! Enables comptime-prefix evaluation inside `UnitElab` to **suspend** cleanly whenever it
//! encounters an unresolved inference variable, pending sibling type-input, trait obligation,
//! or pending declaration—preserving its complete call stack, register files, `ComptimeSlots`
//! mutable cells, and `VmBudget` WITHOUT restarting or re-executing earlier side effects!
//!
//! Fast-path `ComptimeVm::eval_body` / `call_decl` incurs ZERO overhead when no suspension occurs.

use std::fmt;
use std::sync::Arc;

use body_ir::LocalIdx;
use semantic_pool::{DeclId, MetaId, SymId, TermId};

use crate::arena::ComptimeArena;
use crate::bytecode::ComptimeBc;
use crate::cmtt::CodeStore;
use crate::error::{VmBudget, VmError};
use crate::slots::ComptimeSlots;
use crate::value::{ComptimeVal, VmVal};
use crate::vm::{ActiveEffectHandler, LiveClosure, VmFrame};

/// Request emitted by a suspended [`crate::ComptimeVm`] when comptime evaluation needs an
/// unresolved unit-local dependency resolved by the host elaborator (`UnitElab` `GoalQueue`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HostRequest {
    /// Need the concrete/resolved type (or value) of an active unit-local inference variable.
    ResolveInferVar { meta: MetaId },
    /// Need a declaration whose signature, constant value, or comptime body is still pending.
    ResolvePendingDecl { decl: DeclId },
    /// Need a trait impl or associated member resolved once the subject type is constrained.
    ResolveTraitObligation {
        trait_decl: DeclId,
        subject: TermId,
        member: Option<DeclId>,
    },
    /// Need a clause / type-input slot produced by a later sibling argument in source order
    /// (e.g. `count<.values = do { trace = 1; [1, 255] }, Byte()>`).
    ResolveTypeInput {
        call_site: u32,
        slot: u32,
        label: Option<SymId>,
    },
    /// Need a unit-local variable slot's inferred type or comptime value.
    ResolveLocalValue { local: LocalIdx },
    /// Extensible host observation request (tag + optional semantic payload).
    Custom { tag: u32, payload: TermId },
}

impl fmt::Display for HostRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResolveInferVar { meta } => {
                write!(f, "(host-request infer-var ?{})", meta.0)
            }
            Self::ResolvePendingDecl { decl } => {
                write!(f, "(host-request pending-decl {})", decl.0)
            }
            Self::ResolveTraitObligation {
                trait_decl,
                subject,
                member,
            } => write!(
                f,
                "(host-request trait-obligation (trait {}) (subject {}) (member {:?}))",
                trait_decl.0, subject.0, member
            ),
            Self::ResolveTypeInput {
                call_site,
                slot,
                label,
            } => write!(
                f,
                "(host-request type-input (call-site {call_site}) (slot {slot}) (label {:?}))",
                label
            ),
            Self::ResolveLocalValue { local } => {
                write!(f, "(host-request local-value {})", local.0)
            }
            Self::Custom { tag, payload } => {
                write!(
                    f,
                    "(host-request custom (tag {tag}) (payload {}))",
                    payload.0
                )
            }
        }
    }
}

/// Reply supplied by the host elaborator when waking and resuming a [`SuspendedVmFrame`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostReply {
    /// Resolved immutable semantic term (type or comptime value).
    Term(TermId),
    /// Resolved raw [`VmVal`] (supports `SlotRef` or `Code` handles within the same unit).
    Val(VmVal),
    /// Resolved declaration ID (e.g., selected trait method or pending decl).
    Decl(DeclId),
    /// The underlying dependency is now published in `ComptimeHost`; retry the suspended op.
    Ready,
    /// The producer failed (`local-dependencies.md`: propagate failure instead of hanging).
    Failed(VmError),
}

/// Immediate result of `ComptimeHost::observe_host_request`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostObserve {
    /// Dependency is already available — continue inline without suspending!
    Ready(HostReply),
    /// Dependency is not yet available — suspend the VM cleanly until the host wakes it.
    Suspend(HostRequest),
}

/// How [`crate::ComptimeVm::resume_step`] applies a [`HostReply`] to the top activation frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAction {
    /// `pc` has already advanced past the host-observation instruction; write the resolved
    /// reply value directly into `regs[dst]` and continue from `pc` without re-executing!
    DeliverToReg { dst: usize },
    /// An instruction at `inst_pc` suspended mid-flight via `Err(VmError::Suspended(_))`.
    /// On `HostReply::Ready`, re-execute `inst_pc`; on a concrete value reply with `Some(dst)`,
    /// write directly into `regs[dst]` and continue past `inst_pc`.
    RetryInstruction { inst_pc: usize, dst: Option<usize> },
}

/// One active bytecode call frame saved inside a [`SuspendedVmFrame`].
#[derive(Clone, Debug)]
pub struct BytecodeActivation {
    pub bytecode: Arc<ComptimeBc>,
    pub pc: usize,
    pub regs: [ComptimeVal; 32],
    pub local_slots: Vec<ComptimeVal>,
    /// Register index in the caller activation that receives this frame's return value.
    pub return_dst: usize,
    /// Optional declaration ID if entered via `call_decl_step` / `CALL_DIRECT`.
    pub callee_decl: Option<DeclId>,
}

/// Self-contained `'static` snapshot of a suspended [`crate::ComptimeVm`] execution.
///
/// Owns its entire bytecode call stack, local variable bindings, evaluation-local
/// [`ComptimeArena`], [`ComptimeSlots`] mutable cells, [`CodeStore`], closures, effect handlers,
/// and remaining [`VmBudget`] so it can be parked inside `UnitElab`'s `GoalQueue` without
/// borrowing `&mut PerThread` or `&mut UnitElab`.
///
/// Resuming this frame picks up at the exact suspended instruction/cursor — earlier side effects
/// in the prefix are NEVER re-executed!
#[derive(Clone, Debug)]
pub struct SuspendedVmFrame {
    pub activations: Vec<BytecodeActivation>,
    pub(crate) frames: Vec<VmFrame>,
    pub arena: ComptimeArena,
    pub slots: ComptimeSlots,
    pub budget: VmBudget,
    pub code_store: CodeStore,
    pub(crate) closures: Vec<LiveClosure>,
    pub(crate) effect_handlers: Vec<ActiveEffectHandler>,
    pub allow_memoize: bool,
    pub target_sensitive: bool,
    pub resume_action: ResumeAction,
    pub suspend_count: u32,
}

impl SuspendedVmFrame {
    /// Number of active call frames captured on the suspended VM stack.
    #[inline]
    pub fn stack_depth(&self) -> usize {
        self.activations.len()
    }

    /// Number of times this continuation has suspended so far.
    #[inline]
    pub fn suspend_count(&self) -> u32 {
        self.suspend_count
    }

    /// Instruction cursor (`pc`) of the innermost suspended activation.
    #[inline]
    pub fn active_pc(&self) -> Option<usize> {
        self.activations.last().map(|a| a.pc)
    }

    /// Whether this frame still has at least one resumable activation.
    #[inline]
    pub fn is_resumable(&self) -> bool {
        !self.activations.is_empty()
    }
}

/// Outcome of a suspendable [`crate::ComptimeVm`] evaluation or resumption step.
#[derive(Clone, Debug)]
pub enum VmStepOutcome<T = TermId> {
    /// Execution finished completely and produced `T`.
    Completed(T),
    /// Execution suspended cleanly at `request`, preserving all state in `frame`.
    Suspended {
        frame: SuspendedVmFrame,
        request: HostRequest,
    },
}

impl<T> VmStepOutcome<T> {
    #[inline]
    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed(_))
    }

    #[inline]
    pub fn is_suspended(&self) -> bool {
        matches!(self, Self::Suspended { .. })
    }

    #[inline]
    pub fn into_completed(self) -> Option<T> {
        match self {
            Self::Completed(v) => Some(v),
            Self::Suspended { .. } => None,
        }
    }
}
