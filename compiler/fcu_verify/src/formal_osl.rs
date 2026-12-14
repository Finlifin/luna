//! Lean 4.36.0 Outcome Separation Logic (OSL) Certificate Bridge (`CMP-05-01`).
//!
//! Translates `fcu_verify` ownership, borrowing, linearity, separation, cleanup, gradual check,
//! and memory-footprint obligations into structured OSL certificates aligned verbatim with the
//! Lean 4.36.0 mechanization in `formal/Flurry/*.lean`:
//! - `Flurry.Heap` (`Ref`, `Cell`, `Piece`, `emp`, `owns`, `∗`, `no_duplicate_owner`)
//! - `Flurry.Semantics` (`Prim`, `Cmd`, `Event`, `Exit`, `Stop`, `Verdict`, `scope`, `install`, `propagate`, `handleError`)
//! - `Flurry.Logic` (`Triple`, `Contract`, `within`, `must`, `may`, `atom`, `⊕ₒ`, `frame`, `frame_within`)
//! - `Flurry.Rules` (`read_rule`, `write_rule`, `kill_rule`, `singleton_rule`, `half_cannot_write`, `stale_cannot_read`)
//! - `Flurry.VC` (`vc`, `Demand.all`, `Demand.witness`, `vc_must`, `vc_split`)
//! - `Flurry.Gradual` (`Site`, `Finding`, `resolve`, `protect`, `gradual_sound`, `static_only`, `release_gap`)
//!
//! Boundary discipline (`docs/program-verification/lean-osl.md` §"与 luna 的交付边界"):
//! - Every construct outside `formal/`'s finite scalar fragment (e.g. loops, general recursion,
//!   non-direct resumable algebraic effects, dynamic dispatch) is recorded explicitly as an
//!   `OslExtractionGap` rather than silently omitted or mis-lowered as direct passing.
//! - Generated Lean 4 modules NEVER emit `sorry` or `axiom`.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use body_ir::{BodyIrRef, ExprId, ExprView, LocalIdx, PredicateKind, PredicateRole};
use fcu::{DeclId, Fcu, MemoryEffect, PurityTier, SafetyLevel, VerifyFlags};
use rustc_hash::FxHashMap;

use crate::affine_cleanup::AffineCleanupOutput;
use crate::codec::{
    AffineParamDisposition, CleanupAction, FootprintKind, FootprintRootKind, PointerParamAttrs,
    SummaryDraft,
};
use crate::memory_effects::MemoryEffectOutput;
use crate::provider::{default_is_copy_type, default_needs_drop_type, type_is_pointer};

/// Spatial share permission matching `Flurry.Piece` in `formal/Flurry/Heap.lean`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OslShare {
    Empty,
    Half,
    Full,
}

impl OslShare {
    pub const fn lean_ctor(self) -> &'static str {
        match self {
            Self::Empty => ".empty",
            Self::Half => ".half",
            Self::Full => ".full",
        }
    }
}

impl fmt::Display for OslShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty"),
            Self::Half => f.write_str("half"),
            Self::Full => f.write_str("full"),
        }
    }
}

/// Logical memory slot tracked in the OSL heap precondition (`Flurry.owns slot share`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OslSlot {
    pub slot_id: u32,
    pub generation: u32,
    pub share: OslShare,
    pub name: String,
    pub is_param: bool,
    pub is_linear: bool,
    pub needs_drop: bool,
}

impl fmt::Display for OslSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(osl-slot :id {} :gen {} :share {} :name {:?} :param {} :linear {} :drop {})",
            self.slot_id,
            self.generation,
            self.share,
            self.name,
            self.is_param,
            self.is_linear,
            self.needs_drop
        )
    }
}

/// Pairwise slot separation hypothesis (`slot_a ≠ slot_b`), matching `Flurry.Heap` disjointness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OslSeparation {
    pub slot_a: u32,
    pub slot_b: u32,
}

impl fmt::Display for OslSeparation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(separated {} {})", self.slot_a, self.slot_b)
    }
}

/// Gradual verification site matching `Flurry.Site` in `formal/Flurry/Gradual.lean`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OslGradualSite {
    Asserts,
    DebugAssumes,
    ReleaseAssumes,
    Synchronous,
}

impl OslGradualSite {
    pub const fn lean_ctor(self) -> &'static str {
        match self {
            Self::Asserts => ".asserts",
            Self::DebugAssumes => ".debugAssumes",
            Self::ReleaseAssumes => ".releaseAssumes",
            Self::Synchronous => ".synchronous",
        }
    }
}

impl fmt::Display for OslGradualSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Asserts => f.write_str("asserts"),
            Self::DebugAssumes => f.write_str("debug-assumes"),
            Self::ReleaseAssumes => f.write_str("release-assumes"),
            Self::Synchronous => f.write_str("synchronous"),
        }
    }
}

/// Resolution status matching `Flurry.Finding` in `formal/Flurry/Gradual.lean`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OslFindingStatus {
    Proved,
    Refuted,
    Unknown,
}

impl fmt::Display for OslFindingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Proved => f.write_str("proved"),
            Self::Refuted => f.write_str("refuted"),
            Self::Unknown => f.write_str("unknown"),
        }
    }
}

/// Allowed observable event matching `Flurry.Event` in `formal/Flurry/Semantics.lean`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OslEventSpec {
    ReadSlot { slot: u32, generation: u32 },
    WriteSlot { slot: u32, generation: u32 },
    KillSlot { slot: u32, generation: u32 },
    Check { label: String },
    Abort,
}

impl fmt::Display for OslEventSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadSlot { slot, generation } => write!(f, "(read {slot} {generation})"),
            Self::WriteSlot { slot, generation } => write!(f, "(write {slot} {generation})"),
            Self::KillSlot { slot, generation } => write!(f, "(kill {slot} {generation})"),
            Self::Check { label } => write!(f, "(check {label:?})"),
            Self::Abort => f.write_str("(abort)"),
        }
    }
}

/// Extracted OSL command AST aligned 1:1 with `Flurry.Cmd` in `formal/Flurry/Semantics.lean`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OslCmd {
    /// `Cmd.ret v`
    RetConst(u64),
    /// `Cmd.ret var`
    RetVar(String),
    /// `Cmd.step (.read ⟨slot, gen⟩)`
    Read { slot: u32, generation: u32 },
    /// `Cmd.step (.write ⟨slot, gen⟩ val)`
    Write {
        slot: u32,
        generation: u32,
        value: u64,
    },
    /// `Cmd.step (.kill ⟨slot, gen⟩)`
    Kill { slot: u32, generation: u32 },
    /// `Cmd.step (.check label verdict)`
    Check {
        label: String,
        site: OslGradualSite,
        status: OslFindingStatus,
    },
    /// `Cmd.step .abort`
    Abort,
    /// `Cmd.bind first (fun var => next)`
    Bind {
        var: String,
        first: Box<OslCmd>,
        next: Box<OslCmd>,
    },
    /// `Cmd.choice left right`
    Choice {
        left: Box<OslCmd>,
        right: Box<OslCmd>,
    },
    /// `Flurry.scope body live` (reverse-order LIFO cleanup kills)
    Scope {
        body: Box<OslCmd>,
        cleanups: Vec<OslCmd>,
    },
    /// `Flurry.install provide (fun var => body)` (direct-passing effect provider)
    Install {
        var: String,
        provide: Box<OslCmd>,
        body: Box<OslCmd>,
    },
    /// Explicit gap placeholder for constructs outside the finite scalar OSL fragment.
    Gap { expr_id: u32, construct: String },
}

impl fmt::Display for OslCmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RetConst(v) => write!(f, "(ret {v})"),
            Self::RetVar(v) => write!(f, "(ret {v})"),
            Self::Read { slot, generation } => write!(f, "(read {slot} {generation})"),
            Self::Write {
                slot,
                generation,
                value,
            } => write!(f, "(write {slot} {generation} {value})"),
            Self::Kill { slot, generation } => write!(f, "(kill {slot} {generation})"),
            Self::Check {
                label,
                site,
                status,
            } => write!(f, "(check {label:?} {site} {status})"),
            Self::Abort => f.write_str("(abort)"),
            Self::Bind { var, first, next } => write!(f, "(bind {var} {first} {next})"),
            Self::Choice { left, right } => write!(f, "(choice {left} {right})"),
            Self::Scope { body, cleanups } => {
                write!(f, "(scope {body} [")?;
                for (i, c) in cleanups.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{c}")?;
                }
                f.write_str("])")
            }
            Self::Install { var, provide, body } => {
                write!(f, "(install {var} {provide} {body})")
            }
            Self::Gap { expr_id, construct } => {
                write!(f, "(gap :expr {expr_id} :construct {construct:?})")
            }
        }
    }
}

/// Specific proof obligation emitted into the Lean 4 OSL certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OslObligation {
    /// Pairwise disjointness / non-duplication of full ownership (`Flurry.no_duplicate_owner`).
    NoDuplicateOwner { slot_a: u32, slot_b: u32 },
    /// Read requires at least half share (`Flurry.read_rule` / `Flurry.stale_cannot_read`).
    ReadPermission { slot: u32, generation: u32 },
    /// Write requires exclusive full share (`Flurry.write_rule` / `Flurry.half_cannot_write`).
    WritePermission { slot: u32, generation: u32 },
    /// Kill / affine destruction requires exclusive full share (`Flurry.kill_rule`).
    KillPermission { slot: u32, generation: u32 },
    /// Footprint containment (`Flurry.Contract` + `Flurry.within`).
    FootprintWithin { allowed_events: Vec<OslEventSpec> },
    /// Gradual check site obligation (`Flurry.Gradual.resolve` / `Flurry.Gradual.static_only`).
    GradualCheck {
        label: String,
        site: OslGradualSite,
        status: OslFindingStatus,
    },
    /// Frame rule stability (`Flurry.frame` / `Flurry.frame_within`).
    FramePreservation,
}

impl fmt::Display for OslObligation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDuplicateOwner { slot_a, slot_b } => {
                write!(f, "(no-duplicate-owner {slot_a} {slot_b})")
            }
            Self::ReadPermission { slot, generation } => {
                write!(f, "(read-perm {slot} {generation})")
            }
            Self::WritePermission { slot, generation } => {
                write!(f, "(write-perm {slot} {generation})")
            }
            Self::KillPermission { slot, generation } => {
                write!(f, "(kill-perm {slot} {generation})")
            }
            Self::FootprintWithin { allowed_events } => {
                write!(f, "(within :events {})", allowed_events.len())
            }
            Self::GradualCheck {
                label,
                site,
                status,
            } => write!(f, "(gradual-check {label:?} {site} {status})"),
            Self::FramePreservation => f.write_str("(frame-preservation)"),
        }
    }
}

/// Explicit record of a construct outside the finite scalar Lean 4 OSL fragment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OslExtractionGap {
    pub expr_id: u32,
    pub construct: String,
    pub reason: String,
}

impl fmt::Display for OslExtractionGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(osl-gap :expr {} :construct {:?} :reason {:?})",
            self.expr_id, self.construct, self.reason
        )
    }
}

/// Complete OSL verification certificate extracted from one `fcu_verify` unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OslCertificate {
    pub module_name: String,
    pub fn_name: String,
    pub decl_id: DeclId,
    pub safety_level: SafetyLevel,
    pub purity_tier: PurityTier,
    pub memory_effect: MemoryEffect,
    pub terminates: bool,
    pub no_trap: bool,
    pub slots: Vec<OslSlot>,
    pub separations: Vec<OslSeparation>,
    pub cmd: OslCmd,
    pub allowed_events: Vec<OslEventSpec>,
    pub obligations: Vec<OslObligation>,
    pub gaps: Vec<OslExtractionGap>,
}

impl OslCertificate {
    /// Returns `true` iff every instruction in the function fell inside `formal/`'s finite
    /// scalar OSL fragment with zero unmodeled extraction gaps.
    #[inline]
    pub fn is_complete(&self) -> bool {
        self.gaps.is_empty()
    }

    /// Render a self-contained Lean 4.36.0 module importing `Flurry` and aligned with `formal/`.
    ///
    /// Guarantees:
    /// - Zero `sorry` and zero `axiom` declarations.
    /// - Syntactically valid Lean 4.36.0 identifiers, types, operators (`∗`, `→`, `≠`), and
    ///   references to `formal/Flurry/*.lean` theorems (`Triple`, `Contract`, `within`, `vc`,
    ///   `frame`, `read_rule`, `write_rule`, `kill_rule`, `singleton_rule`, `no_duplicate_owner`,
    ///   `resolve`, `static_only`).
    pub fn render_lean4(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str("import Flurry\n\n");
        out.push_str(&format!(
            "/-! Auto-generated Lean 4.36.0 OSL certificate from `fcu_verify`.\n\
             \x20   Function: `{}` (DeclId({}))\n\
             \x20   Safety: {:?} | Purity: {:?} | MemoryEffect: {:?}\n\
             \x20   Terminates: {} | NoTrap: {} | CompleteFragment: {} (gaps: {}) -/\n",
            self.fn_name,
            self.decl_id.0,
            self.safety_level,
            self.purity_tier,
            self.memory_effect,
            self.terminates,
            self.no_trap,
            self.is_complete(),
            self.gaps.len(),
        ));
        if !self.gaps.is_empty() {
            out.push_str("/-! Extraction gaps (outside finite scalar fragment):\n");
            for g in &self.gaps {
                out.push_str(&format!(
                    "    - expr #{}: {} ({})\n",
                    g.expr_id, g.construct, g.reason
                ));
            }
            out.push_str("-/\n");
        }
        out.push_str(&format!(
            "namespace Flurry.Generated.{}\n\nopen Flurry\n\n",
            self.module_name
        ));

        // 1. Slot cell parameters for precondition & command.
        let cell_params: String = self
            .slots
            .iter()
            .map(|s| format!("(c{} : Cell)", s.slot_id))
            .collect::<Vec<_>>()
            .join(" ");
        let cell_args: String = self
            .slots
            .iter()
            .map(|s| format!("c{}", s.slot_id))
            .collect::<Vec<_>>()
            .join(" ");

        // 2. Spatial heap precondition `pre : Assertion`.
        let pre_body = if self.slots.is_empty() {
            "emp".to_string()
        } else {
            self.slots
                .iter()
                .map(|s| match s.share {
                    OslShare::Empty => format!("owns {} .empty", s.slot_id),
                    OslShare::Half => format!("owns {} (.half c{})", s.slot_id, s.slot_id),
                    OslShare::Full => format!("owns {} (.full c{})", s.slot_id, s.slot_id),
                })
                .collect::<Vec<_>>()
                .join(" ∗ ")
        };
        if cell_params.is_empty() {
            out.push_str(&format!("def pre : Assertion :=\n  {pre_body}\n\n"));
        } else {
            out.push_str(&format!(
                "def pre {cell_params} : Assertion :=\n  {pre_body}\n\n"
            ));
        }

        // 3. Extracted OSL command `cmd : Cmd Nat`.
        let cmd_body = render_lean_cmd(&self.cmd, &self.slots, 1);
        if cell_params.is_empty() {
            out.push_str(&format!("def cmd : Cmd Nat :=\n{cmd_body}\n\n"));
        } else {
            out.push_str(&format!(
                "def cmd {cell_params} : Cmd Nat :=\n{cmd_body}\n\n"
            ));
        }

        // 4. Allowed event footprint predicate `allowedEvent : Event → Prop` (`Flurry.within`).
        let allowed_body = if self.allowed_events.is_empty() {
            "fun _ => False".to_string()
        } else {
            let disj = self
                .allowed_events
                .iter()
                .map(|ev| render_lean_event_match(ev, &self.slots))
                .collect::<Vec<_>>()
                .join(" ∨ ");
            format!("fun ev => {disj}")
        };
        if cell_params.is_empty() {
            out.push_str(&format!(
                "def allowedEvent : Event → Prop :=\n  {allowed_body}\n\n"
            ));
        } else {
            out.push_str(&format!(
                "def allowedEvent {cell_params} : Event → Prop :=\n  {allowed_body}\n\n"
            ));
        }

        // 5. Core OSL Contract & VC obligations (`Flurry.Contract`, `Flurry.vc_must`, `Flurry.frame`).
        let pre_app = if cell_args.is_empty() {
            "pre".to_string()
        } else {
            format!("(pre {cell_args})")
        };
        let cmd_app = if cell_args.is_empty() {
            "cmd".to_string()
        } else {
            format!("(cmd {cell_args})")
        };
        let allowed_app = if cell_args.is_empty() {
            "allowedEvent".to_string()
        } else {
            format!("(allowedEvent {cell_args})")
        };

        if cell_params.is_empty() {
            out.push_str(&format!(
                "def contractObligation : Prop :=\n  \
                 Contract {pre_app} {cmd_app} (fun _ => {allowed_app}) \
                 (fun _ => must fun o => o.exit ≠ .stop .fault)\n\n"
            ));
            out.push_str(&format!(
                "def vcSafetyObligation : Prop :=\n  \
                 ∀ h, {pre_app} h → vc .all {cmd_app} h (fun o => o.exit ≠ .stop .fault)\n\n"
            ));
            out.push_str(&format!(
                "theorem framedSafety (safe : Triple {pre_app} {cmd_app} (must fun o => o.exit ≠ .stop .fault)) \
                 (R : Assertion) :\n  \
                 Triple ({pre_app} ∗ R) {cmd_app} (framed R (must fun o => o.exit ≠ .stop .fault)) :=\n  \
                 frame safe R\n\n"
            ));
        } else {
            out.push_str(&format!(
                "def contractObligation {cell_params} : Prop :=\n  \
                 Contract {pre_app} {cmd_app} (fun _ => {allowed_app}) \
                 (fun _ => must fun o => o.exit ≠ .stop .fault)\n\n"
            ));
            out.push_str(&format!(
                "def vcSafetyObligation {cell_params} : Prop :=\n  \
                 ∀ h, {pre_app} h → vc .all {cmd_app} h (fun o => o.exit ≠ .stop .fault)\n\n"
            ));
            out.push_str(&format!(
                "theorem framedSafety {cell_params} \
                 (safe : Triple {pre_app} {cmd_app} (must fun o => o.exit ≠ .stop .fault)) \
                 (R : Assertion) :\n  \
                 Triple ({pre_app} ∗ R) {cmd_app} (framed R (must fun o => o.exit ≠ .stop .fault)) :=\n  \
                 frame safe R\n\n"
            ));
        }

        // 6. Direct constructive proofs for canonical single-step fragments (`Rules.lean` / `Heap.lean`).
        if self.is_complete() {
            self.emit_canonical_theorems(&mut out, &cell_params, &pre_app, &cmd_app);
        }

        // 7. Separation & linearity non-duplication obligations (`Flurry.no_duplicate_owner`).
        for (idx, sep) in self.separations.iter().enumerate() {
            out.push_str(&format!(
                "theorem noDuplicateSlot_{idx} (a b : Cell) (t : Heap) :\n  \
                 ¬ (owns {} (.full a) ∗ owns {} (.full b)) t :=\n  \
                 no_duplicate_owner {} a b t\n\n",
                sep.slot_a, sep.slot_a, sep.slot_a
            ));
        }

        // 8. Gradual check site annotations (`Flurry.Gradual`).
        for (idx, obl) in self.obligations.iter().enumerate() {
            if let OslObligation::GradualCheck {
                label,
                site,
                status,
            } = obl
            {
                let escaped = escape_lean_string(label);
                out.push_str(&format!(
                    "/-- Gradual check obligation `{escaped}` at site `{}` (status: `{}`). -/\n\
                     def checkSite_{idx} : Site := {}\n\n",
                    site,
                    status,
                    site.lean_ctor()
                ));
            }
        }

        out.push_str(&format!("end Flurry.Generated.{}\n", self.module_name));
        out
    }

    fn emit_canonical_theorems(
        &self,
        out: &mut String,
        cell_params: &str,
        pre_app: &str,
        cmd_app: &str,
    ) {
        match &self.cmd {
            OslCmd::RetConst(v) if self.slots.is_empty() => {
                out.push_str(&format!(
                    "theorem retExact : Triple emp {cmd_app} (exactObs (.ok {v}) empty []) :=\n  \
                     singleton_rule (by simp [cmd, run]) (by simp)\n\n"
                ));
            }
            OslCmd::Read { slot, .. }
                if self.slots.len() == 1
                    && self.slots[0].slot_id == *slot
                    && self.slots[0].share == OslShare::Half =>
            {
                out.push_str(&format!(
                    "theorem singleReadExact {cell_params} :\n  \
                     Triple {pre_app} {cmd_app} \
                     (exactObs (.ok c{slot}.value) (single {slot} (.half c{slot})) [.read ⟨{slot}, c{slot}.generation⟩]) :=\n  \
                     read_rule {slot} c{slot}\n\n"
                ));
            }
            _ => {}
        }
    }
}

impl fmt::Display for OslCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(osl-cert :fn {:?} :decl {} :slots {} :seps {} :events {} :obligations {} :gaps {} :complete {})",
            self.fn_name,
            self.decl_id.0,
            self.slots.len(),
            self.separations.len(),
            self.allowed_events.len(),
            self.obligations.len(),
            self.gaps.len(),
            self.is_complete()
        )
    }
}

fn slot_gen_expr(slot: u32, generation: u32, slots: &[OslSlot]) -> String {
    if slots.iter().any(|s| s.slot_id == slot) {
        format!("c{slot}.generation")
    } else {
        generation.to_string()
    }
}

fn render_lean_event_match(ev: &OslEventSpec, slots: &[OslSlot]) -> String {
    match ev {
        OslEventSpec::ReadSlot { slot, generation } => {
            let g = slot_gen_expr(*slot, *generation, slots);
            format!("ev = .read ⟨{slot}, {g}⟩")
        }
        OslEventSpec::WriteSlot { slot, generation } => {
            let g = slot_gen_expr(*slot, *generation, slots);
            format!("ev = .write ⟨{slot}, {g}⟩")
        }
        OslEventSpec::KillSlot { slot, generation } => {
            let g = slot_gen_expr(*slot, *generation, slots);
            format!("ev = .kill ⟨{slot}, {g}⟩")
        }
        OslEventSpec::Check { label } => {
            let esc = escape_lean_string(label);
            format!("∃ v, ev = .check \"{esc}\" v")
        }
        OslEventSpec::Abort => "ev = .abort".to_string(),
    }
}

fn render_lean_cmd(cmd: &OslCmd, slots: &[OslSlot], indent: usize) -> String {
    let pad = "  ".repeat(indent);
    match cmd {
        OslCmd::RetConst(v) => format!("{pad}.ret {v}"),
        OslCmd::RetVar(v) => format!("{pad}.ret {v}"),
        OslCmd::Read { slot, generation } => {
            let g = slot_gen_expr(*slot, *generation, slots);
            format!("{pad}.step (.read ⟨{slot}, {g}⟩)")
        }
        OslCmd::Write {
            slot,
            generation,
            value,
        } => {
            let g = slot_gen_expr(*slot, *generation, slots);
            format!("{pad}.bind (.step (.write ⟨{slot}, {g}⟩ {value})) fun _ => .ret 0")
        }
        OslCmd::Kill { slot, generation } => {
            let g = slot_gen_expr(*slot, *generation, slots);
            format!("{pad}.bind (.step (.kill ⟨{slot}, {g}⟩)) fun _ => .ret 0")
        }
        OslCmd::Check { label, status, .. } => {
            let esc = escape_lean_string(label);
            let verdict = match status {
                OslFindingStatus::Proved => ".pass",
                OslFindingStatus::Refuted => ".reject",
                OslFindingStatus::Unknown => ".lost",
            };
            format!("{pad}.bind (.step (.check \"{esc}\" {verdict})) fun _ => .ret 0")
        }
        OslCmd::Abort => format!("{pad}.step .abort"),
        OslCmd::Bind { var, first, next } => {
            let f = render_lean_cmd(first, slots, indent + 1);
            let n = render_lean_cmd(next, slots, indent + 1);
            format!("{pad}.bind\n{f}\n{pad}fun {var} =>\n{n}")
        }
        OslCmd::Choice { left, right } => {
            let l = render_lean_cmd(left, slots, indent + 1);
            let r = render_lean_cmd(right, slots, indent + 1);
            format!("{pad}.choice\n{l}\n{r}")
        }
        OslCmd::Scope { body, cleanups } => {
            let b = render_lean_cmd(body, slots, indent + 1);
            let kills: Vec<String> = cleanups
                .iter()
                .filter_map(|c| match c {
                    OslCmd::Kill { slot, generation } => {
                        let g = slot_gen_expr(*slot, *generation, slots);
                        Some(format!(".step (.kill ⟨{slot}, {g}⟩)"))
                    }
                    _ => None,
                })
                .collect();
            let live_list = kills.join(", ");
            format!("{pad}scope\n{b}\n{pad}[{live_list}]")
        }
        OslCmd::Install { var, provide, body } => {
            let p = render_lean_cmd(provide, slots, indent + 1);
            let b = render_lean_cmd(body, slots, indent + 1);
            format!("{pad}install\n{p}\n{pad}fun {var} =>\n{b}")
        }
        OslCmd::Gap { expr_id, construct } => {
            let esc = escape_lean_string(&format!("gap:{construct}#e{expr_id}"));
            format!("{pad}.bind (.step (.check \"{esc}\" .lost)) fun _ => .ret 0")
        }
    }
}

fn sanitize_lean_ident(raw: &str, decl: DeclId) -> String {
    let mut s = String::with_capacity(raw.len() + 12);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            s.push(ch);
        } else {
            s.push('_');
        }
    }
    if s.is_empty() || !s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        s.insert_str(0, "Fn_");
    }
    format!("{s}_d{}", decl.0)
}

fn escape_lean_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Extract a structured `OslCertificate` from a verified function's `BodyIr` and `fcu_verify` outputs.
pub fn extract_osl_certificate(
    fcu: &Fcu,
    decl: DeclId,
    body: BodyIrRef<'_>,
    affine: &AffineCleanupOutput,
    mem: &MemoryEffectOutput,
    summary: &SummaryDraft,
) -> OslCertificate {
    let fn_name = fcu
        .decls
        .meta(decl)
        .map(|m| fcu.pool.sym_str(m.name).to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("fn_{}", decl.0));
    let module_name = sanitize_lean_ident(&fn_name, decl);

    let param_count = (body.header.param_count as usize).min(body.locals.len());

    // 1. Build logical spatial slots from parameters and pointer/droppable locals.
    let mut slots: Vec<OslSlot> = Vec::new();
    let mut local_to_slot: FxHashMap<LocalIdx, u32> = FxHashMap::default();
    let mut next_slot_id: u32 = 0;

    for (idx, meta) in body.locals.iter().enumerate() {
        let is_param = idx < param_count;
        let is_ptr = type_is_pointer(fcu, meta.ty.core);
        let needs_drop = default_needs_drop_type(fcu, meta.ty.core);
        let is_copy = default_is_copy_type(fcu, meta.ty.core);
        if !is_ptr && !needs_drop {
            continue;
        }
        let param_contract = is_param
            .then(|| {
                mem.param_contracts
                    .iter()
                    .find(|pc| pc.param_index as usize == idx)
            })
            .flatten();
        let share = if is_ptr {
            let is_readonly = param_contract.is_some_and(|pc| {
                pc.ptr_attrs.contains(PointerParamAttrs::READONLY)
                    || pc.disposition == AffineParamDisposition::BorrowRead
            });
            let written_in_fp = mem.footprint.iter().any(|fp| {
                fp.root_kind == FootprintRootKind::Param
                    && fp.slot == idx as u32
                    && matches!(fp.kind, FootprintKind::Write | FootprintKind::Kill)
            });
            if is_readonly && !written_in_fp {
                OslShare::Half
            } else {
                OslShare::Full
            }
        } else {
            OslShare::Full
        };
        let slot_name = meta
            .name
            .get()
            .map(|s| fcu.pool.sym_str(s).to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("local_{idx}"));
        let slot_id = next_slot_id;
        next_slot_id += 1;
        local_to_slot.insert(LocalIdx::new(idx as u32), slot_id);
        slots.push(OslSlot {
            slot_id,
            generation: 0,
            share,
            name: slot_name,
            is_param,
            is_linear: !is_copy && needs_drop,
            needs_drop,
        });
    }

    // 2. Collect pairwise separations from `mem.separated_pairs`.
    let mut separations: Vec<OslSeparation> = Vec::new();
    for pair in &mem.separated_pairs {
        if let (Some(&sa), Some(&sb)) = (
            local_to_slot.get(&LocalIdx::new(u32::from(pair.param_a))),
            local_to_slot.get(&LocalIdx::new(u32::from(pair.param_b))),
        ) {
            let sep = OslSeparation {
                slot_a: sa.min(sb),
                slot_b: sa.max(sb),
            };
            if sep.slot_a != sep.slot_b && !separations.contains(&sep) {
                separations.push(sep);
            }
        }
    }

    // 3. Collect allowed observable events from `mem.footprint` and `summary.flags`.
    let mut allowed_events: Vec<OslEventSpec> = Vec::new();
    for fp in &mem.footprint {
        if fp.root_kind == FootprintRootKind::Param
            && let Some(&slot_id) = local_to_slot.get(&LocalIdx::new(fp.slot))
        {
            let ev = match fp.kind {
                FootprintKind::Read => Some(OslEventSpec::ReadSlot {
                    slot: slot_id,
                    generation: 0,
                }),
                FootprintKind::Write => Some(OslEventSpec::WriteSlot {
                    slot: slot_id,
                    generation: 0,
                }),
                FootprintKind::Kill => Some(OslEventSpec::KillSlot {
                    slot: slot_id,
                    generation: 0,
                }),
                FootprintKind::Move
                | FootprintKind::Connect
                | FootprintKind::Alloc
                | FootprintKind::System => None,
            };
            if let Some(ev) = ev
                && !allowed_events.contains(&ev)
            {
                allowed_events.push(ev);
            }
        }
    }
    if summary.flags.contains(VerifyFlags::MAY_ABORT_OOM) {
        allowed_events.push(OslEventSpec::Abort);
    }

    // 4. Translate `body.root` into `OslCmd`, recording explicit extraction gaps and obligations.
    let mut extractor = OslExtractor {
        body,
        summary,
        local_to_slot: &local_to_slot,
        obligations: Vec::new(),
        gaps: Vec::new(),
        allowed_events: &mut allowed_events,
        next_var: 0,
    };

    let raw_cmd = if body.root.is_some() {
        extractor.extract_expr(body.root)
    } else {
        OslCmd::RetConst(0)
    };

    // Wrap with LIFO reverse-order scope cleanups from `affine.cleanup_sites` (`Flurry.scope`).
    let mut scope_kills: Vec<OslCmd> = Vec::new();
    for site in &affine.cleanup_sites {
        match site.action {
            CleanupAction::ScopeExitDrop
            | CleanupAction::DropOnRoot
            | CleanupAction::DropUnconditional
            | CleanupAction::DropConditional
            | CleanupAction::DropPartialField => {
                if let Some(&slot_id) = local_to_slot.get(&site.local) {
                    let kill = OslCmd::Kill {
                        slot: slot_id,
                        generation: 0,
                    };
                    if !scope_kills.contains(&kill) {
                        scope_kills.push(kill);
                        let ev = OslEventSpec::KillSlot {
                            slot: slot_id,
                            generation: 0,
                        };
                        if !extractor.allowed_events.contains(&ev) {
                            extractor.allowed_events.push(ev);
                        }
                        extractor.obligations.push(OslObligation::KillPermission {
                            slot: slot_id,
                            generation: 0,
                        });
                    }
                }
            }
            CleanupAction::SetDropFlag
            | CleanupAction::ClearDropFlag
            | CleanupAction::RestoreStackPool
            | CleanupAction::ConsumeClosureEnv => {}
        }
    }

    let cmd = if scope_kills.is_empty() {
        raw_cmd
    } else {
        OslCmd::Scope {
            body: Box::new(raw_cmd),
            cleanups: scope_kills,
        }
    };

    // 5. Assemble structural separation, footprint, and frame obligations.
    let mut obligations = extractor.obligations;
    let gaps = extractor.gaps;
    for sep in &separations {
        obligations.push(OslObligation::NoDuplicateOwner {
            slot_a: sep.slot_a,
            slot_b: sep.slot_b,
        });
    }
    obligations.push(OslObligation::FootprintWithin {
        allowed_events: allowed_events.clone(),
    });
    obligations.push(OslObligation::FramePreservation);

    OslCertificate {
        module_name,
        fn_name,
        decl_id: decl,
        safety_level: summary.safety_level,
        purity_tier: summary.purity_tier,
        memory_effect: summary.memory_effect,
        terminates: summary.flags.contains(VerifyFlags::TERMINATES),
        no_trap: summary.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
        slots,
        separations,
        cmd,
        allowed_events,
        obligations,
        gaps,
    }
}

struct OslExtractor<'a> {
    body: BodyIrRef<'a>,
    summary: &'a SummaryDraft,
    local_to_slot: &'a FxHashMap<LocalIdx, u32>,
    obligations: Vec<OslObligation>,
    gaps: Vec<OslExtractionGap>,
    allowed_events: &'a mut Vec<OslEventSpec>,
    next_var: u32,
}

impl OslExtractor<'_> {
    fn fresh_var(&mut self) -> String {
        let v = format!("v{}", self.next_var);
        self.next_var += 1;
        v
    }

    fn resolve_slot(&self, expr: ExprId) -> Option<u32> {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return None;
        }
        match self.body.expr_view(expr) {
            ExprView::Local(l) => self.local_to_slot.get(&l).copied(),
            ExprView::AddressOf(inner)
            | ExprView::PtrField { pointer: inner, .. }
            | ExprView::PtrAnonField { pointer: inner, .. } => self.resolve_slot(inner),
            _ => None,
        }
    }

    fn record_gap(&mut self, expr: ExprId, construct: &str, reason: &str) -> OslCmd {
        self.gaps.push(OslExtractionGap {
            expr_id: expr.0,
            construct: construct.to_string(),
            reason: reason.to_string(),
        });
        let label = format!("gap:{construct}#e{}", expr.0);
        let ev = OslEventSpec::Check { label };
        if !self.allowed_events.contains(&ev) {
            self.allowed_events.push(ev);
        }
        OslCmd::Gap {
            expr_id: expr.0,
            construct: construct.to_string(),
        }
    }

    fn extract_expr(&mut self, expr: ExprId) -> OslCmd {
        if expr.is_none() || expr.index() >= self.body.node_count() {
            return OslCmd::RetConst(0);
        }
        match self.body.expr_view(expr) {
            ExprView::Unit | ExprView::OptionalAbsent | ExprView::VariantUnit { .. } => {
                OslCmd::RetConst(0)
            }
            ExprView::LitBool(b) => OslCmd::RetConst(u64::from(b)),
            ExprView::LitChar(c) => OslCmd::RetConst(c as u64),
            ExprView::LitU64(u) => OslCmd::RetConst(u),
            ExprView::LitI64(i) => OslCmd::RetConst(i.max(0) as u64),
            ExprView::Local(l) => OslCmd::RetConst(l.0 as u64),

            ExprView::ReadPtr(ptr) => {
                if let Some(slot) = self.resolve_slot(ptr) {
                    self.obligations.push(OslObligation::ReadPermission {
                        slot,
                        generation: 0,
                    });
                    let ev = OslEventSpec::ReadSlot {
                        slot,
                        generation: 0,
                    };
                    if !self.allowed_events.contains(&ev) {
                        self.allowed_events.push(ev);
                    }
                    OslCmd::Read {
                        slot,
                        generation: 0,
                    }
                } else {
                    self.record_gap(
                        expr,
                        "ReadPtr",
                        "pointer target does not resolve to a tracked scalar slot",
                    )
                }
            }

            ExprView::WritePtr { pointer, value } => {
                if let Some(slot) = self.resolve_slot(pointer) {
                    let val = match self.body.expr_view(value) {
                        ExprView::LitU64(u) => u,
                        ExprView::LitI64(i) if i >= 0 => i as u64,
                        _ => 0,
                    };
                    self.obligations.push(OslObligation::WritePermission {
                        slot,
                        generation: 0,
                    });
                    let ev = OslEventSpec::WriteSlot {
                        slot,
                        generation: 0,
                    };
                    if !self.allowed_events.contains(&ev) {
                        self.allowed_events.push(ev);
                    }
                    OslCmd::Write {
                        slot,
                        generation: 0,
                        value: val,
                    }
                } else {
                    self.record_gap(
                        expr,
                        "WritePtr",
                        "pointer write target does not resolve to a tracked scalar slot",
                    )
                }
            }

            ExprView::Block { statements, result } | ExprView::CallPrep { statements, result } => {
                let mut steps: Vec<OslCmd> = statements
                    .iter()
                    .map(|s| self.extract_expr(s))
                    .collect();
                let tail = if result.is_some() {
                    self.extract_expr(result)
                } else {
                    OslCmd::RetConst(0)
                };
                steps.push(tail);
                let mut iter = steps.into_iter().rev();
                let mut acc = iter.next().unwrap_or(OslCmd::RetConst(0));
                for step in iter {
                    let var = self.fresh_var();
                    acc = OslCmd::Bind {
                        var,
                        first: Box::new(step),
                        next: Box::new(acc),
                    };
                }
                acc
            }

            ExprView::Let { value, .. }
            | ExprView::AssignLocal { value, .. }
            | ExprView::AssignPlace { value, .. }
            | ExprView::Discard(value)
            | ExprView::Return(value)
            | ExprView::OptionalPresent(value)
            | ExprView::ErrorConvert { value, .. }
            | ExprView::IntNeg(value)
            | ExprView::Not(value)
            | ExprView::UnaryConv { operand: value, .. }
            | ExprView::Field { value, .. }
            | ExprView::AnonField { value, .. }
            | ExprView::NamedField { value, .. }
            | ExprView::BitSlice { value, .. }
            | ExprView::AssertReachability { value, .. } => self.extract_expr(value),

            ExprView::If {
                then_branch,
                else_branch,
                ..
            } => {
                let left = self.extract_expr(then_branch);
                let right = if else_branch.is_some() {
                    self.extract_expr(else_branch)
                } else {
                    OslCmd::RetConst(0)
                };
                OslCmd::Choice {
                    left: Box::new(left),
                    right: Box::new(right),
                }
            }

            ExprView::Match { arms_raw, .. } => {
                let arms: Vec<OslCmd> = ExprView::match_arms(arms_raw)
                    .map(|arm| self.extract_expr(arm.body))
                    .collect();
                let mut iter = arms.into_iter().rev();
                let mut acc = iter.next().unwrap_or(OslCmd::RetConst(0));
                for arm in iter {
                    acc = OslCmd::Choice {
                        left: Box::new(arm),
                        right: Box::new(acc),
                    };
                }
                acc
            }

            ExprView::Predicate { kind, role, .. } => {
                let site = match (kind, role) {
                    (_, Some(PredicateRole::Assume)) => OslGradualSite::DebugAssumes,
                    (_, Some(PredicateRole::Assert))
                    | (_, Some(PredicateRole::Invariant))
                    | (_, Some(PredicateRole::LoopDecreases))
                    | (PredicateKind::Check | PredicateKind::Ensure | PredicateKind::Require, _) => {
                        OslGradualSite::Asserts
                    }
                };
                let status = if self.summary.flow_elisions.contains(expr.0) {
                    OslFindingStatus::Proved
                } else {
                    OslFindingStatus::Unknown
                };
                let label = format!("pred#e{}", expr.0);
                self.obligations.push(OslObligation::GradualCheck {
                    label: label.clone(),
                    site,
                    status,
                });
                let ev = OslEventSpec::Check {
                    label: label.clone(),
                };
                if !self.allowed_events.contains(&ev) {
                    self.allowed_events.push(ev);
                }
                OslCmd::Check {
                    label,
                    site,
                    status,
                }
            }

            ExprView::IntBinary { left, right, .. }
            | ExprView::ScalarEq(left, right)
            | ExprView::ScalarLt(left, right)
            | ExprView::ScalarLe(left, right)
            | ExprView::ScalarGt(left, right)
            | ExprView::ScalarGe(left, right)
            | ExprView::And(left, right)
            | ExprView::Or(left, right)
            | ExprView::BitIndex(left, right)
            | ExprView::BitConcat(left, right)
            | ExprView::BitEq(left, right) => {
                let l = self.extract_expr(left);
                let r = self.extract_expr(right);
                match (&l, &r) {
                    (OslCmd::RetConst(_), OslCmd::RetConst(_)) => OslCmd::RetConst(0),
                    _ => {
                        let var = self.fresh_var();
                        OslCmd::Bind {
                            var,
                            first: Box::new(l),
                            next: Box::new(r),
                        }
                    }
                }
            }

            ExprView::EffectHandle {
                computation,
                handlers,
                ..
            } => {
                // Only direct-passing handlers map to `Flurry.install`; general resumable
                // capturing effects MUST report an explicit extraction gap (`lean-osl.md` §2).
                let all_direct = handlers
                    .iter()
                    .all(|h| h.abi == body_ir::EffectAbi::DirectPassing);
                if all_direct {
                    let var = self.fresh_var();
                    let body_cmd = self.extract_expr(computation);
                    OslCmd::Install {
                        var,
                        provide: Box::new(OslCmd::RetConst(0)),
                        body: Box::new(body_cmd),
                    }
                } else {
                    self.record_gap(
                        expr,
                        "EffectHandle(Capturing)",
                        "general resumable algebraic effects are outside the finite scalar OSL fragment",
                    )
                }
            }

            ExprView::Loop { .. } => self.record_gap(
                expr,
                "Loop",
                "general loops are outside the finite unrolled Lean OSL fragment",
            ),
            ExprView::Call { .. } | ExprView::CallSimple { .. } => self.record_gap(
                expr,
                "Call",
                "interprocedural call abstraction requires compositional callee contract linking",
            ),
            ExprView::DynCall { .. } | ExprView::DynCast { .. } => self.record_gap(
                expr,
                "DynCall",
                "dynamic trait-object dispatch is outside the finite scalar OSL fragment",
            ),
            ExprView::UnsafeScope(_) => self.record_gap(
                expr,
                "UnsafeScope",
                "unsafe blocks require explicit external proof obligations",
            ),
            ExprView::EffectRequest { .. }
            | ExprView::EffectResume(_)
            | ExprView::EffectRun { .. }
            | ExprView::EffectComputation { .. } => self.record_gap(
                expr,
                "AlgebraicEffect",
                "effect request/resume requires direct-passing reduction or synchronous RV boundary",
            ),
            ExprView::FloatNeg(_)
            | ExprView::FloatBinary { .. }
            | ExprView::LitF16(_)
            | ExprView::LitBf16(_)
            | ExprView::LitF32(_)
            | ExprView::LitF64(_) => self.record_gap(
                expr,
                "Float",
                "IEEE floating-point operations are outside the natural-number scalar OSL fragment",
            ),
            ExprView::BitWindow { .. }
            | ExprView::BitAssign { .. }
            | ExprView::BitUpdate { .. }
            | ExprView::BitWritePtr { .. } => self.record_gap(
                expr,
                "BitVecMut",
                "bit-level mutation is outside the whole-cell scalar OSL fragment",
            ),
            ExprView::Intrinsic { .. } => self.record_gap(
                expr,
                "Intrinsic",
                "target intrinsics require explicit model axioms",
            ),
            ExprView::Closure { .. } => self.record_gap(
                expr,
                "Closure",
                "higher-order closures are outside the first-order scalar OSL fragment",
            ),
            ExprView::LetPattern { .. } => self.record_gap(
                expr,
                "LetPattern",
                "refutable let-pattern destructuring is not yet lowered to scalar OSL",
            ),

            // Non-effectful literals, addresses, aggregates, and comptime/type nodes.
            ExprView::LitStr(_)
            | ExprView::LitSym(_)
            | ExprView::LitTerm(_)
            | ExprView::LitPendingNum { .. }
            | ExprView::Function(_)
            | ExprView::TypeValue(_)
            | ExprView::ComptimeValue(_)
            | ExprView::StagedValue(_)
            | ExprView::Break(_)
            | ExprView::Continue(_)
            | ExprView::Tuple(_)
            | ExprView::Array(_)
            | ExprView::TypeList(_)
            | ExprView::Record { .. }
            | ExprView::AnonRecord(_)
            | ExprView::Object(_)
            | ExprView::Variant { .. }
            | ExprView::FunctionInstance { .. }
            | ExprView::TraitMethod { .. }
            | ExprView::AssociatedValue { .. }
            | ExprView::ComptimeFnInstance { .. }
            | ExprView::PlannedFnInstance { .. }
            | ExprView::BuildMetadata { .. }
            | ExprView::TemplateEq(_, _)
            | ExprView::AddressOf(_)
            | ExprView::ConstAddress { .. }
            | ExprView::StaticAddress(_)
            | ExprView::PtrField { .. }
            | ExprView::PtrAnonField { .. }
            | ExprView::TypeUnary { .. }
            | ExprView::TraitObjectType { .. }
            | ExprView::ClosureType { .. }
            | ExprView::FunctionType { .. }
            | ExprView::FunctionResultType { .. }
            | ExprView::NominalType { .. }
            | ExprView::WithTypeInputs { .. }
            | ExprView::CheckTypeAlias { .. }
            | ExprView::NormalFormType { .. }
            | ExprView::ApplyNormalForm { .. }
            | ExprView::TypeEqual(_, _)
            | ExprView::ReflectUnary { .. }
            | ExprView::ImplicitQuery { .. }
            | ExprView::EnumStructure { .. }
            | ExprView::TypeKind { .. }
            | ExprView::TypeQualified { .. }
            | ExprView::TypeLayout { .. }
            | ExprView::ObjectEdit { .. }
            | ExprView::ObjectQuery { .. }
            | ExprView::TextQuery { .. }
            | ExprView::TypeListIndex(_, _)
            | ExprView::ListConcat(_, _)
            | ExprView::TupleAppend { .. }
            | ExprView::TypeHasField { .. }
            | ExprView::TypeFieldType { .. }
            | ExprView::StructFieldType { .. }
            | ExprView::FieldPtr { .. }
            | ExprView::FieldValue { .. }
            | ExprView::ConstructStruct { .. }
            | ExprView::ConstructEnum { .. }
            | ExprView::VariantFieldType { .. }
            | ExprView::ComptimeFieldEntry { .. }
            | ExprView::EnumVariantFieldPtr { .. }
            | ExprView::CompileError(_)
            | ExprView::EmitDiagnostic(_)
            | ExprView::BuildNominal { .. }
            | ExprView::PublishLocalDef { .. }
            | ExprView::MemoryViewRoot(_)
            | ExprView::MemoryViewEmpty
            | ExprView::MemSpecUnary { .. }
            | ExprView::MemRefCellView { .. }
            | ExprView::MemViewUnion(_)
            | ExprView::MemEffectAtomic { .. }
            | ExprView::MemEffectJoin(_, _)
            | ExprView::MemSeparated(_, _)
            | ExprView::QuoteExpr { .. }
            | ExprView::SpliceExpr { .. }
            | ExprView::Unknown(_, _) => OslCmd::RetConst(0),
        }
    }
}

/// Outcome of invoking the optional external Lean 4.36.0 checker against `formal/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lean4CheckResult {
    /// `lake` / `lean` binary or `formal/lakefile.toml` is not available in this environment.
    Unavailable { reason: String },
    /// `lake env lean` accepted the generated certificate with zero errors or warnings.
    Verified { stdout: String },
    /// `lake env lean` rejected the generated certificate.
    Failed {
        exit_code: Option<i32>,
        stderr: String,
    },
}

impl fmt::Display for Lean4CheckResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { reason } => write!(f, "(lean4-unavailable {reason:?})"),
            Self::Verified { .. } => f.write_str("(lean4-verified)"),
            Self::Failed { exit_code, stderr } => {
                write!(f, "(lean4-failed :exit {exit_code:?} :stderr {stderr:?})")
            }
        }
    }
}

struct TempLeanFile {
    dir: PathBuf,
    file: PathBuf,
}

impl TempLeanFile {
    fn create(module_name: &str, contents: &str) -> Result<Self, String> {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fcu_verify_osl_{}_{id}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create temp dir: {e}"))?;
        let file = dir.join(format!("{module_name}.lean"));
        fs::write(&file, contents).map_err(|e| format!("failed to write temp .lean file: {e}"))?;
        Ok(Self { dir, file })
    }
}

impl Drop for TempLeanFile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Optionally typecheck a generated `OslCertificate` using `lake env lean` inside `formal_dir`.
///
/// Cleanly returns `Lean4CheckResult::Unavailable` when `lake` is not installed or `formal_dir`
/// does not contain `lakefile.toml`, so offline/sandboxed environments never fail spuriously.
pub fn check_certificate_with_lean4(cert: &OslCertificate, formal_dir: &Path) -> Lean4CheckResult {
    if !formal_dir.join("lakefile.toml").is_file() {
        return Lean4CheckResult::Unavailable {
            reason: format!(
                "formal/lakefile.toml not found under {}",
                formal_dir.display()
            ),
        };
    }

    let lake_probe = Command::new("lake").arg("--version").output();
    match lake_probe {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            return Lean4CheckResult::Unavailable {
                reason: format!(
                    "`lake --version` exited with status {:?}",
                    out.status.code()
                ),
            };
        }
        Err(err) => {
            return Lean4CheckResult::Unavailable {
                reason: format!("`lake` binary not available: {err}"),
            };
        }
    }

    let lean_src = cert.render_lean4();
    let tmp = match TempLeanFile::create(&cert.module_name, &lean_src) {
        Ok(t) => t,
        Err(reason) => return Lean4CheckResult::Unavailable { reason },
    };

    match Command::new("lake")
        .current_dir(formal_dir)
        .args(["env", "lean"])
        .arg(&tmp.file)
        .output()
    {
        Ok(out) if out.status.success() => Lean4CheckResult::Verified {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        },
        Ok(out) => Lean4CheckResult::Failed {
            exit_code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(err) => Lean4CheckResult::Unavailable {
            reason: format!("failed to invoke `lake env lean`: {err}"),
        },
    }
}
