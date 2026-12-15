//! 100% unit-local speculative rollback (`LocalUndoLog`, `AttemptMode`, `UndoCheckpoint`)
//! replacing legacy global `UndoMatchPlans`, `UndoBTreeMap`, `UndoBTreeSet`, and `decl_remap`
//! (`02-fcu-and-concurrency.md` §2.4).
//!
//! Guarantees:
//! - O(1) `checkpoint()` (copies one flat struct — zero map/set cloning!).
//! - O(delta) `rollback()` (truncates Vecs and replays `UndoOp` trail in reverse).
//! - NEVER mutates or rolls back global `Fcu` tables.
//! - Non-replayable comptime effects (host I/O, `meta.compilation.err`, committed publications)
//!   are guarded while `in_speculative_probe()` is true.
//! - Work budgets (`UnitBudgets`) are NEVER refunded on rollback.

use bitflags::bitflags;
use body_ir::{BodyBuilderCheckpoint, LocalIdx};
use comptime_vm::{SlotsCheckpoint, SynthCheckpoint};
use fcu_ptc::PtcCheckpoint;
use semantic_pool::InferenceCheckpoint;

use crate::locals::{LocalExtra, LocalSlot};
use crate::norm_cont::NormContCheckpoint;

/// Speculative elaboration attempt mode (`02-fcu-and-concurrency.md` §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttemptMode {
    /// Normal checked evaluation: commits on `Ok`, rolls back on `Err`.
    Commit,
    /// Pure speculative probe: ALWAYS rolls back all unit-local mutations on exit (even on `Ok`).
    Probe,
    /// Retains emitted local `BodyIr` / match-plan artifacts on `Ok`, rolls back lexical/modal state.
    RetainCode,
}

bitflags! {
    /// Compact modal flags snapshotted in [`UndoCheckpoint`].
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct UnitModalFlags: u32 {
        const IN_UNSAFE          = 1 << 0;
        const IN_COMPTIME        = 1 << 1;
        const IN_SPEC            = 1 << 2;
        const IN_PURE            = 1 << 3;
        const IN_INLINE_CONTROL  = 1 << 4;
        const IN_QUOTE           = 1 << 5;
        const NUMERIC_DEFAULTS   = 1 << 6;
        const ALLOW_OPEN_DEFER   = 1 << 7;
        const IN_ENSURES         = 1 << 8;
        const HAS_ENTRY_BODY     = 1 << 9;
    }
}

/// Per-unit fuel counters — intentionally excluded from [`UndoCheckpoint`] so failed probes
/// never refund work budget (`02-fcu-and-concurrency.md` §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitBudgets {
    pub probe_steps: u32,
    pub max_probe_steps: u32,
    pub comptime_steps: u32,
    pub max_comptime_steps: u32,
    pub alias_expansions: u32,
    pub max_alias_expansions: u32,
    pub open_instantiations: u32,
    pub max_open_instantiations: u32,
}

impl Default for UnitBudgets {
    fn default() -> Self {
        Self {
            probe_steps: 0,
            max_probe_steps: 100_000,
            comptime_steps: 0,
            max_comptime_steps: 1_000_000,
            alias_expansions: 0,
            max_alias_expansions: 4_096,
            open_instantiations: 0,
            max_open_instantiations: 16_384,
        }
    }
}

impl UnitBudgets {
    #[inline]
    pub fn charge_probe(&mut self) -> Result<(), &'static str> {
        self.probe_steps = self.probe_steps.saturating_add(1);
        if self.probe_steps > self.max_probe_steps {
            Err("speculative probe step budget exhausted")
        } else {
            Ok(())
        }
    }

    #[inline]
    pub fn charge_alias(&mut self) -> Result<(), &'static str> {
        self.alias_expansions = self.alias_expansions.saturating_add(1);
        if self.alias_expansions > self.max_alias_expansions {
            Err("type alias expansion budget exhausted")
        } else {
            Ok(())
        }
    }

    #[inline]
    pub fn charge_open_inst(&mut self) -> Result<(), &'static str> {
        self.open_instantiations = self.open_instantiations.saturating_add(1);
        if self.open_instantiations > self.max_open_instantiations {
            Err("open instantiation budget exhausted")
        } else {
            Ok(())
        }
    }
}

/// Complete O(1) unit-local checkpoint covering inference, PTC, BodyIr, comptime slots,
/// staged synthesis, local slots, overlays, and modal flags.
#[derive(Clone, Copy, Debug)]
pub struct UndoCheckpoint {
    pub log_pos: usize,
    pub inf_cp: InferenceCheckpoint,
    pub ptc_cp: PtcCheckpoint,
    pub body_cp: BodyBuilderCheckpoint,
    pub slots_cp: SlotsCheckpoint,
    pub synth_cp: SynthCheckpoint,
    pub norm_cont_cp: NormContCheckpoint,
    pub locals_len: usize,
    pub local_extras_len: usize,
    pub name_scopes_len: usize,
    pub scope_depth: u16,
    pub next_temp: u32,
    pub warnings_len: usize,
    pub local_impls_len: usize,
    pub mounted_named_len: usize,
    pub occurrence_facts_len: usize,
    pub active_refinements_len: usize,
    pub runtime_atoms_len: usize,
    pub address_taken_locals_len: usize,
    pub pending_static_reads_len: usize,
    pub code_store_len: usize,
    pub control_depth: usize,
    pub effect_depth: usize,
    pub capture_depth: usize,
    pub pending_exit_lengths: (usize, usize),
    pub modal_snapshot: UnitModalFlags,
    pub non_replayable_count: u32,
    pub prev_mode: AttemptMode,
    pub prev_probe_depth: u32,
}

/// Fine-grained reversible mutation entry inside [`LocalUndoLog`].
#[derive(Clone, Debug)]
pub enum UndoOp {
    /// Restore a previously overwritten [`LocalSlot`].
    SetLocalSlot { idx: LocalIdx, prev: LocalSlot },
    /// Restore a previously overwritten sparse [`LocalExtra`].
    SetLocalExtra { extra_idx: u32, prev: LocalExtra },
    /// Restore an entry in `LocalTable::hir_to_local`.
    SetHirLocal {
        hir_local: u32,
        prev: Option<LocalIdx>,
    },
}

/// Unit-local speculative undo log (never touches `Fcu` global tables).
#[derive(Clone, Debug)]
pub struct LocalUndoLog {
    ops: Vec<UndoOp>,
    mode: AttemptMode,
    probe_depth: u32,
    non_replayable_count: u32,
}

impl Default for LocalUndoLog {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalUndoLog {
    pub fn new() -> Self {
        Self {
            ops: Vec::new(),
            mode: AttemptMode::Commit,
            probe_depth: 0,
            non_replayable_count: 0,
        }
    }

    #[inline]
    pub fn mode(&self) -> AttemptMode {
        self.mode
    }

    #[inline]
    pub fn probe_depth(&self) -> u32 {
        self.probe_depth
    }

    /// Returns `true` when executing inside any speculative probe (`AttemptMode::Probe`).
    #[inline]
    pub fn in_speculative_probe(&self) -> bool {
        self.probe_depth > 0
    }

    #[inline]
    pub fn log_pos(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn non_replayable_count(&self) -> u32 {
        self.non_replayable_count
    }

    /// Guard a non-replayable comptime effect (e.g. `meta.compilation.err`, host I/O).
    /// Returns `Err` if currently inside a speculative probe so candidate solving defers it.
    #[inline]
    pub fn record_non_replayable_effect(&mut self) -> Result<(), &'static str> {
        if self.in_speculative_probe() {
            return Err("non-replayable comptime effect forbidden inside speculative probe");
        }
        self.non_replayable_count = self.non_replayable_count.saturating_add(1);
        Ok(())
    }

    /// Enter a nested attempt scope and return `(prev_mode, prev_probe_depth)`.
    #[inline]
    pub fn enter_mode(&mut self, mode: AttemptMode) -> (AttemptMode, u32) {
        let prev_mode = self.mode;
        let prev_depth = self.probe_depth;
        self.mode = mode;
        if mode == AttemptMode::Probe {
            self.probe_depth = self.probe_depth.saturating_add(1);
        }
        (prev_mode, prev_depth)
    }

    /// Restore attempt mode & probe depth on scope exit.
    #[inline]
    pub fn restore_mode(&mut self, prev_mode: AttemptMode, prev_probe_depth: u32) {
        self.mode = prev_mode;
        self.probe_depth = prev_probe_depth;
    }

    /// Record a reversible local mutation only when at least one checkpoint is active
    /// (or unconditionally when tracking).
    #[inline]
    pub fn push_op(&mut self, op: UndoOp) {
        self.ops.push(op);
    }

    /// Drain all [`UndoOp`]s back to `log_pos` in strict reverse order for rollback.
    #[inline]
    pub fn drain_rollback_ops(&mut self, log_pos: usize) -> impl Iterator<Item = UndoOp> + '_ {
        self.ops.drain(log_pos..).rev()
    }

    /// Truncate undo history when committing top-level work (keeps capacity).
    #[inline]
    pub fn truncate(&mut self, log_pos: usize) {
        self.ops.truncate(log_pos);
    }
}
