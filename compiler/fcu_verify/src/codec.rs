//! Compact Pod `[u32]` codecs for all 7 `FnVerificationSummary` `summary_extra` payload
//! slices, monotone lattice `SummaryDraft` for Tarjan SCC Kleene fixed-point iteration,
//! deterministic 128-bit `summary_hash` (`flurry_hash::Sha256`), and Lisp-style S-expression
//! formatting (`04-downstream-no-package.md` §2.2).

use std::fmt;

use bitflags::bitflags;
use body_ir::LocalIdx;
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    ContractBoundary, Fcu, FnSummaryId, FnVerificationSummary, MemoryEffect, PurityTier,
    SafetyLevel, StackBoundKind, SummaryInput, TermId, VerifyFlags,
};
use flurry_hash::Sha256;

// ── Diagnostic Error Code Registry ──────────────────────────────────────────

/// Stable diagnostic error codes emitted by `fcu_verify`.
pub mod diag_code {
    // Two-graph memory effects & reachability (`program_verification::memory_effects` E7301..=E7309)
    pub const OUTCOME_FOOTPRINT_EXCEEDED: u32 = 7301;

    pub const USE_AFTER_KILL: u32 = 7302;

    pub const LAYOUT_INVALIDATED: u32 = 7303;

    pub const UNDECLARED_RETURN_REACHABILITY: u32 = 7304;

    pub const LOCAL_REACHABILITY_VIOLATION: u32 = 7305;

    pub const LOCAL_ADDRESS_ESCAPE: u32 = 7306;

    pub const SEPARATED_UNPROVEN: u32 = 7307;

    pub const TRAIT_CONTRACT_VIOLATION: u32 = 7308;

    pub const BUDGET_EXCEEDED: u32 = 7309;

    // Affine `Once`, moves, borrows & cleanup (E7401..=E7408)
    pub const USE_AFTER_MOVE: u32 = 7401;

    pub const DOUBLE_MOVE: u32 = 7402;

    pub const MOVE_WHILE_BORROWED: u32 = 7403;

    pub const USE_BEFORE_INIT: u32 = 7404;

    pub const MUTABLE_BORROW_CONFLICT: u32 = 7405;

    pub const LOOP_MOVE_VIOLATION: u32 = 7406;

    pub const MISSING_CLEANUP: u32 = 7407;

    pub const PARTIAL_MOVE_USE: u32 = 7408;

    pub const LINEAR_NOT_CONSUMED: u32 = 7409;

    // Purity, safety, flow arithmetic & text provenance (E7501..=E7505)
    pub const PURE_VIOLATION: u32 = 7501;

    pub const UNSAFE_OP_IN_SAFE_CONTEXT: u32 = 7502;

    pub const UNPROVEN_DIV_BY_ZERO: u32 = 7503;

    pub const UNPROVEN_PREDICATE: u32 = 7504;

    pub const TEXT_REGION_ESCAPE: u32 = 7505;
}

// ── 1. Two-Graph Memory Effect Footprint (`footprint`) ──────────────────────

/// Kind of memory effect recorded in a function's two-graph footprint.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FootprintKind {
    Read = 0,
    Write = 1,
    Kill = 2,
    Move = 3,
    Connect = 4,
    Alloc = 5,
    System = 6,
}

impl FootprintKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Read),
            1 => Some(Self::Write),
            2 => Some(Self::Kill),
            3 => Some(Self::Move),
            4 => Some(Self::Connect),
            5 => Some(Self::Alloc),
            6 => Some(Self::System),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Kill => "kill",
            Self::Move => "move",
            Self::Connect => "connect",
            Self::Alloc => "alloc",
            Self::System => "system",
        }
    }
}

/// Abstract memory root category for a `FootprintEntry`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FootprintRootKind {
    Param = 0,
    EnvParam = 1,
    RootRegion = 2,
    GlobalStatic = 3,
    ReturnSlot = 4,
}

impl FootprintRootKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Param),
            1 => Some(Self::EnvParam),
            2 => Some(Self::RootRegion),
            3 => Some(Self::GlobalStatic),
            4 => Some(Self::ReturnSlot),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Param => "param",
            Self::EnvParam => "env-param",
            Self::RootRegion => "root-region",
            Self::GlobalStatic => "global-static",
            Self::ReturnSlot => "return-slot",
        }
    }
}

/// A rooted structural projection, or a non-field meaning of the old field word.
/// No identifiers allocated by a verification worker escape into a summary.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Projection {
    #[default]
    Whole,
    Field(u32),
    Path(std::sync::Arc<[u32]>),
    Interior,
    InteriorPath(std::sync::Arc<[u32]>),
    DerefValue,
    DerefPath(std::sync::Arc<[u32]>),
    ParametricElement,
    ParametricValue,
    ConnectTarget(u32),
    /// Destination slot and source path for a loaded field value.
    ConnectDeref(u32, std::sync::Arc<[u32]>),
}

impl Projection {
    pub fn fields(indices: &[u32]) -> Self {
        match indices {
            [] => Self::Whole,
            [i] => Self::Field(*i),
            path => Self::Path(path.into()),
        }
    }

    pub fn deref_fields(indices: &[u32]) -> Self {
        match indices {
            [] => Self::DerefValue,
            path => Self::DerefPath(path.into()),
        }
    }

    pub fn interior_fields(indices: &[u32]) -> Self {
        match indices {
            [] => Self::Interior,
            path => Self::InteriorPath(path.into()),
        }
    }

    pub fn is_interior(&self) -> bool {
        matches!(self, Self::Interior | Self::InteriorPath(_))
    }

    /// Structural inline field prefix targeted by an interior kill (`Interior` -> `Whole`,
    /// `InteriorPath([1])` -> `Field(1)`).
    pub fn interior_prefix(&self) -> Self {
        match self {
            Self::InteriorPath(path) => Self::fields(path),
            _ => Self::Whole,
        }
    }

    /// Promote a direct inline projection into an interior kill of that field path.
    /// Dereferenced/loaded paths conservatively collapse to whole-node `Interior`.
    pub fn with_interior(&self) -> Self {
        match self {
            Self::Whole => Self::Interior,
            Self::Field(i) => Self::InteriorPath(std::sync::Arc::from([*i])),
            Self::Path(path) => Self::InteriorPath(path.clone()),
            Self::Interior | Self::InteriorPath(_) => self.clone(),
            _ => Self::Interior,
        }
    }

    pub fn is_deref_value(&self) -> bool {
        matches!(self, Self::DerefValue | Self::DerefPath(_))
    }

    pub fn indices(&self) -> Option<&[u32]> {
        match self {
            Self::Whole => Some(&[]),
            Self::Field(i) => Some(std::slice::from_ref(i)),
            Self::Path(path) | Self::DerefPath(path) => Some(path),
            _ => None,
        }
    }

    /// Substitute a callee's formal projection under the caller's actual view.
    pub fn project(&self, suffix: &Self) -> Self {
        if *suffix == Self::Whole {
            return self.clone();
        }
        if *self == Self::Whole {
            return suffix.clone();
        }
        if *suffix == Self::Interior {
            return self.with_interior();
        }
        if let Self::InteriorPath(b) = suffix {
            return match self {
                Self::Field(i) => {
                    let combined: std::sync::Arc<[u32]> =
                        std::iter::once(*i).chain(b.iter().copied()).collect();
                    Self::InteriorPath(combined)
                }
                Self::Path(a) => {
                    let combined: std::sync::Arc<[u32]> =
                        a.iter().chain(b.iter()).copied().collect();
                    Self::InteriorPath(combined)
                }
                _ => Self::Interior,
            };
        }
        match (self.indices(), suffix.indices()) {
            (Some(a), Some(b)) => {
                let combined: std::sync::Arc<[u32]> = a.iter().chain(b).copied().collect();
                if matches!(self, Self::DerefPath(_)) || matches!(suffix, Self::DerefPath(_)) {
                    Self::DerefPath(combined)
                } else {
                    Self::Path(combined)
                }
            }
            (_, None) => suffix.clone(),
            _ => self.clone(),
        }
    }

    pub fn covers(&self, actual: &Self) -> bool {
        if *self == Self::Whole {
            return true;
        }
        match (self, actual) {
            (Self::ConnectTarget(a), Self::ConnectDeref(b, _)) => a == b,
            (Self::ConnectDeref(a, x), Self::ConnectDeref(b, y)) => {
                (*a == u32::MAX || a == b) && x == y
            }
            (Self::Interior, Self::Interior | Self::InteriorPath(_)) => true,
            (Self::InteriorPath(a), Self::InteriorPath(b)) => b.starts_with(a),
            (Self::Field(i), Self::InteriorPath(b)) => b.first() == Some(i),
            (Self::Path(a), Self::InteriorPath(b)) => b.starts_with(a),
            _ => match (self.indices(), actual.indices()) {
                (Some(a), Some(b)) => b.starts_with(a),
                _ => self == actual,
            },
        }
    }

    pub fn disjoint(&self, other: &Self) -> bool {
        matches!((self.indices(), other.indices()), (Some(a), Some(b))
            if !a.starts_with(b) && !b.starts_with(a))
    }

    // Preserve the compact three-word representation for whole views and a single field.
    // For nested views the high bits on the tag mark a length-prefixed vector of indices.
    const PATH: u32 = 1 << 31;

    const DEREF_PATH: u32 = 1 << 30;

    const INTERIOR_PATH: u32 = 1 << 29;
    const CONNECT_DEREF: u32 = 1 << 28;

    fn encode(&self, tag: u32, slot: u32, out: &mut Vec<u32>) {
        let field = match self {
            Self::Whole => u32::MAX,
            Self::Interior | Self::DerefValue => u32::MAX - 1,
            Self::ParametricElement => u32::MAX - 2,
            Self::ParametricValue => u32::MAX - 3,
            Self::ConnectTarget(slot) => *slot,
            Self::ConnectDeref(dst, path) => {
                out.extend([tag | Self::CONNECT_DEREF, slot, path.len() as u32, *dst]);
                out.extend_from_slice(path);
                return;
            }
            Self::Field(i) if *i < u32::MAX - 3 => *i,
            Self::InteriorPath(path) => {
                out.extend([tag | Self::INTERIOR_PATH, slot, path.len() as u32]);
                out.extend_from_slice(path);
                return;
            }
            Self::DerefPath(path) => {
                out.extend([tag | Self::DEREF_PATH, slot, path.len() as u32]);
                out.extend_from_slice(path);
                return;
            }
            Self::Field(_) | Self::Path(_) => {
                if let Some(path) = self.indices() {
                    out.extend([tag | Self::PATH, slot, path.len() as u32]);
                    out.extend_from_slice(path);
                } else {
                    out.extend([tag, slot, u32::MAX]);
                }
                return;
            }
        };
        out.extend([tag, slot, field]);
    }

    fn decode(words: &mut &[u32], reach: bool) -> Option<(u32, u32, Self)> {
        let (&[tag, slot, field], rest) = words.split_first_chunk::<3>()?;
        *words = rest;
        let projection = if tag & Self::CONNECT_DEREF != 0 {
            if reach || tag as u8 != FootprintKind::Connect as u8 {
                return None;
            }
            let (&dst, rest) = rest.split_first()?;
            let (path, rest) = rest.split_at_checked(field as usize)?;
            *words = rest;
            Self::ConnectDeref(dst, path.into())
        } else if tag & Self::INTERIOR_PATH != 0 {
            let (path, rest) = rest.split_at_checked(field as usize)?;
            *words = rest;
            Self::interior_fields(path)
        } else if tag & Self::DEREF_PATH != 0 {
            let (path, rest) = rest.split_at_checked(field as usize)?;
            *words = rest;
            Self::deref_fields(path)
        } else if tag & Self::PATH != 0 {
            let (path, rest) = rest.split_at_checked(field as usize)?;
            *words = rest;
            Self::fields(path)
        } else if field == u32::MAX {
            Self::Whole
        } else if !reach && tag as u8 == FootprintKind::Connect as u8 {
            Self::ConnectTarget(field)
        } else if field == u32::MAX - 1 {
            if reach {
                Self::DerefValue
            } else {
                Self::Interior
            }
        } else if reach && field == u32::MAX - 2 {
            Self::ParametricElement
        } else if reach && field == u32::MAX - 3 {
            Self::ParametricValue
        } else {
            Self::Field(field)
        };
        Some((
            tag & !(Self::PATH | Self::DEREF_PATH | Self::INTERIOR_PATH | Self::CONNECT_DEREF),
            slot,
            projection,
        ))
    }
}

impl fmt::Display for Projection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Whole => f.write_str("whole"),
            Self::Field(i) => write!(f, "{i}"),
            Self::Path(path) => {
                f.write_str("(path")?;
                for i in path.iter() {
                    write!(f, " {i}")?;
                }
                f.write_str(")")
            }
            Self::Interior => f.write_str("interior"),
            Self::InteriorPath(path) => {
                f.write_str("(interior-path")?;
                for i in path.iter() {
                    write!(f, " {i}")?;
                }
                f.write_str(")")
            }
            Self::DerefValue => f.write_str("deref-value"),
            Self::DerefPath(path) => {
                f.write_str("(deref-path")?;
                for i in path.iter() {
                    write!(f, " {i}")?;
                }
                f.write_str(")")
            }
            Self::ParametricElement => f.write_str("element"),
            Self::ParametricValue => f.write_str("value"),
            Self::ConnectTarget(i) => write!(f, "(connect-target {i})"),
            Self::ConnectDeref(dst, path) => {
                write!(f, "(connect-target {dst} (deref-path")?;
                for i in path.iter() {
                    write!(f, " {i}")?;
                }
                f.write_str("))")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FootprintEntry {
    pub kind: FootprintKind,
    pub root_kind: FootprintRootKind,
    pub slot: u32,
    pub field_or_target: Projection,
}

impl FootprintEntry {
    pub(crate) fn from_guarantee(g: SignatureGuarantee<'_>) -> Option<Self> {
        if let SignatureGuarantee::ReadEnv(slot) | SignatureGuarantee::WriteEnv(slot) = g {
            return Some(Self {
                kind: if matches!(g, SignatureGuarantee::ReadEnv(_)) {
                    FootprintKind::Read
                } else {
                    FootprintKind::Write
                },
                slot,
                root_kind: FootprintRootKind::EnvParam,
                field_or_target: Projection::Whole,
            });
        }
        let region = match g {
            SignatureGuarantee::ReadRegion(root) => Some((FootprintKind::Read, root)),
            SignatureGuarantee::WriteRegion(root) => Some((FootprintKind::Write, root)),
            SignatureGuarantee::KillRegion(root) => Some((FootprintKind::Kill, root)),
            _ => None,
        };
        if let Some((kind, slot)) = region {
            return Some(Self {
                kind,
                slot,
                root_kind: FootprintRootKind::RootRegion,
                field_or_target: Projection::Whole,
            });
        }
        let (kind, slot, field_or_target) = match g {
            SignatureGuarantee::ReadView(slot, _) => (FootprintKind::Read, slot, Projection::Whole),
            SignatureGuarantee::WriteView(slot, _) => {
                (FootprintKind::Write, slot, Projection::Whole)
            }
            SignatureGuarantee::Read(slot, path) => {
                (FootprintKind::Read, slot, Projection::fields(path))
            }
            SignatureGuarantee::Write(slot, path) => {
                (FootprintKind::Write, slot, Projection::fields(path))
            }
            SignatureGuarantee::Kill(slot) => (FootprintKind::Kill, slot, Projection::Whole),
            SignatureGuarantee::KillInterior(slot) | SignatureGuarantee::KillAllocation(slot) => {
                (FootprintKind::Kill, slot, Projection::Interior)
            }
            SignatureGuarantee::KillInteriorPath(slot, path)
            | SignatureGuarantee::KillAllocationPath(slot, path) => {
                (FootprintKind::Kill, slot, Projection::interior_fields(path))
            }
            SignatureGuarantee::ConnectDeref(src, dst, path) => (
                FootprintKind::Connect,
                src,
                Projection::ConnectDeref(dst, path.into()),
            ),
            SignatureGuarantee::Connect(src, dst) => (
                FootprintKind::Connect,
                src,
                if dst == u32::MAX {
                    Projection::Whole
                } else {
                    Projection::ConnectTarget(dst)
                },
            ),
            _ => return None,
        };
        Some(Self {
            kind,
            slot,
            root_kind: FootprintRootKind::Param,
            field_or_target,
        })
    }

    pub const WHOLE_SLOT: Projection = Projection::Whole;
}

impl fmt::Display for FootprintEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.field_or_target == Self::WHOLE_SLOT {
            write!(
                f,
                "({} ({} {}))",
                self.kind.sexpr_name(),
                self.root_kind.sexpr_name(),
                self.slot
            )
        } else {
            write!(
                f,
                "({} ({} {} :field {}))",
                self.kind.sexpr_name(),
                self.root_kind.sexpr_name(),
                self.slot,
                self.field_or_target
            )
        }
    }
}

pub fn encode_footprint(entries: &[FootprintEntry]) -> Vec<u32> {
    let mut out = Vec::with_capacity(entries.len() * 3);
    for e in entries {
        let tag = (e.kind as u32) | ((e.root_kind as u32) << 8);
        e.field_or_target.encode(tag, e.slot, &mut out);
    }
    out
}

pub fn decode_footprint(mut words: &[u32]) -> Vec<FootprintEntry> {
    let mut out = Vec::with_capacity(words.len() / 3);
    while let Some((tag, slot, field_or_target)) = Projection::decode(&mut words, false) {
        if let (Some(kind), Some(root_kind)) = (
            FootprintKind::from_u8(tag as u8),
            FootprintRootKind::from_u8((tag >> 8) as u8),
        ) {
            out.push(FootprintEntry {
                kind,
                root_kind,
                slot,
                field_or_target,
            });
        }
    }
    out
}

// ── 2. Return Reachability `&r T` (`reachability`) ──────────────────────────

/// Strength of a dependency edge in the two-graph dependency graph $G_D$.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DepStrength {
    /// Target allocation / slot must remain alive (ordinary scalar write preserves `Alive`).
    Alive = 0,
    /// Enclosing enum / structural layout must not be overwritten (`write(v'cell)` invalidates).
    LayoutStable = 1,
}

impl DepStrength {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Alive),
            1 => Some(Self::LayoutStable),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Alive => "alive",
            Self::LayoutStable => "layout-stable",
        }
    }
}

/// Source kind of a return reachability edge (`&r T`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReachSourceKind {
    Param = 0,
    EnvParam = 1,
    Constant = 2,
    Global = 3,
    Heap = 4,
    /// A suspended stack owned by the caller's currently installed pool.
    StackPool = 5,
    /// Handler frames enclosing a capture boundary created in this function.
    HandlerFrames = 6,
    /// Address of a field contained directly in a pointer parameter's slot.
    ParamSlot = 7,
    /// A callee without a capture summary may return a suspension of the
    /// caller's current computation. Its owner is resolved at the call site.
    PendingFrames = 8,
}

impl ReachSourceKind {
    pub const fn is_param(self) -> bool {
        matches!(self, Self::Param | Self::ParamSlot)
    }

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Param),
            1 => Some(Self::EnvParam),
            2 => Some(Self::Constant),
            3 => Some(Self::Global),
            4 => Some(Self::Heap),
            5 => Some(Self::StackPool),
            6 => Some(Self::HandlerFrames),
            7 => Some(Self::ParamSlot),
            8 => Some(Self::PendingFrames),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Param => "param",
            Self::EnvParam => "env-param",
            Self::Constant => "constant",
            Self::Global => "global",
            Self::Heap => "heap",
            Self::StackPool => "stack-pool",
            Self::HandlerFrames => "handler-frames",
            Self::ParamSlot => "param-slot",
            Self::PendingFrames => "pending-frames",
        }
    }
}

/// Return-view projection relative to the specified formal source.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReachabilityEdge {
    pub source_kind: ReachSourceKind,
    pub strength: DepStrength,
    pub param_slot: u32,
    pub field_index: Projection,
}

impl ReachabilityEdge {
    pub(crate) fn from_guarantee(g: SignatureGuarantee<'_>) -> Option<Self> {
        let (source_kind, param_slot, field_index) = match g {
            SignatureGuarantee::Reach(slot, path) => {
                (ReachSourceKind::Param, slot, Projection::fields(path))
            }
            SignatureGuarantee::ReachDeref(slot, path) => {
                (ReachSourceKind::Param, slot, Projection::deref_fields(path))
            }
            SignatureGuarantee::ReachEnv(slot) => {
                (ReachSourceKind::EnvParam, slot, Projection::Whole)
            }
            _ => return None,
        };
        Some(Self {
            param_slot,
            field_index,
            source_kind,
            strength: DepStrength::Alive,
        })
    }

    pub const WHOLE_SLOT: Projection = Projection::Whole;
}

impl fmt::Display for ReachabilityEdge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.field_index == Self::WHOLE_SLOT {
            write!(
                f,
                "(reach {} {} :strength {})",
                self.source_kind.sexpr_name(),
                self.param_slot,
                self.strength.sexpr_name()
            )
        } else {
            write!(
                f,
                "(reach {} {} :field {} :strength {})",
                self.source_kind.sexpr_name(),
                self.param_slot,
                self.field_index,
                self.strength.sexpr_name()
            )
        }
    }
}

pub fn encode_reachability(edges: &[ReachabilityEdge]) -> Vec<u32> {
    let mut out = Vec::with_capacity(edges.len() * 3);
    for e in edges {
        let tag = (e.source_kind as u32) | ((e.strength as u32) << 8);
        e.field_index.encode(tag, e.param_slot, &mut out);
    }
    out
}

pub fn decode_reachability(mut words: &[u32]) -> Vec<ReachabilityEdge> {
    let mut out = Vec::with_capacity(words.len() / 3);
    while let Some((tag, param_slot, field_index)) = Projection::decode(&mut words, true) {
        if let (Some(source_kind), Some(strength)) = (
            ReachSourceKind::from_u8(tag as u8),
            DepStrength::from_u8((tag >> 8) as u8),
        ) {
            out.push(ReachabilityEdge {
                source_kind,
                strength,
                param_slot,
                field_index,
            });
        }
    }
    out
}

// ── 3. Per-Param Contracts & `separated(param_i, param_j)` (`param_contracts`) ─

/// Affine ownership disposition of a function parameter.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AffineParamDisposition {
    #[default]
    Copy = 0,
    Move = 1,
    BorrowRead = 2,
    BorrowMut = 3,
}

impl AffineParamDisposition {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Copy),
            1 => Some(Self::Move),
            2 => Some(Self::BorrowRead),
            3 => Some(Self::BorrowMut),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
            Self::BorrowRead => "borrow-read",
            Self::BorrowMut => "borrow-mut",
        }
    }

    /// Monotone join for Kleene iteration.
    #[inline]
    pub const fn join(self, other: Self) -> Self {
        use AffineParamDisposition::*;
        match (self, other) {
            (Copy, x) | (x, Copy) => x,
            (BorrowRead, BorrowRead) => BorrowRead,
            (BorrowRead, BorrowMut) | (BorrowMut, BorrowRead) | (BorrowMut, BorrowMut) => BorrowMut,
            (Move, _) | (_, Move) => Move,
        }
    }
}

bitflags! {
    /// Certified LLVM-compatible pointer parameter attributes.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct PointerParamAttrs: u16 {
        const NOALIAS         = 1 << 0;
        const READONLY        = 1 << 1;
        const WRITEONLY       = 1 << 2;
        const NOCAPTURE       = 1 << 3;
        const NONNULL         = 1 << 4;
        const DEREFERENCEABLE = 1 << 5;
        /// Callable parameter (`%c fn(...)` / `fn(...)`) that may be invoked more than once
        /// or escaped by the callee (rejects passing a one-shot closure consuming an affine capture).
        const CALLABLE_MULTI  = 1 << 6;
        // May-effects through pointers loaded from this parameter's storage.
        // These facts are for verifier substitution only, never LLVM guarantees.
        const INDIRECT_READ = 1 << 7;
        const INDIRECT_WRITE = 1 << 8;
        const INDIRECT_KILL = 1 << 9;
        const INDIRECT = Self::INDIRECT_READ.bits() | Self::INDIRECT_WRITE.bits()
            | Self::INDIRECT_KILL.bits();
        /// Callable parameter (`%c fn(...)` / `fn(...)`) whose arguments must not escape (`requires nonescaping_args(f)`).
        const CALLABLE_NONESCAPING_ARGS = 1 << 10;
        /// Parameter participates as `carried_view(param)` in a `requires separated(...)` clause
        /// so a provably non-carrying scalar actual satisfies disjointness (Issue #0413).
        const CARRIED_SEPARATED = 1 << 11;
    }
}

/// Per-parameter ownership & pointer attribute contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ParamContractEntry {
    pub param_index: u16,
    pub disposition: AffineParamDisposition,
    pub ptr_attrs: PointerParamAttrs,
}

impl ParamContractEntry {
    #[inline]
    pub const fn encode(self) -> [u32; 2] {
        let w0 = (self.param_index as u32) | ((self.disposition as u32) << 16);
        let w1 = self.ptr_attrs.bits() as u32;
        [w0, w1]
    }

    #[inline]
    pub const fn decode(words: [u32; 2]) -> Option<Self> {
        let param_index = (words[0] & 0xFFFF) as u16;
        let Some(disposition) = AffineParamDisposition::from_u8(((words[0] >> 16) & 0xFF) as u8)
        else {
            return None;
        };
        let ptr_attrs = PointerParamAttrs::from_bits_truncate((words[1] & 0xFFFF) as u16);
        Some(Self {
            param_index,
            disposition,
            ptr_attrs,
        })
    }
}

/// Canonical alias-disjointness pair `separated(param_a, param_b)` with `param_a < param_b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeparatedPair {
    pub param_a: u16,
    pub param_b: u16,
}

impl SeparatedPair {
    #[inline]
    pub const fn canonical(a: u16, b: u16) -> Option<Self> {
        if a == b {
            None
        } else if a < b {
            Some(Self {
                param_a: a,
                param_b: b,
            })
        } else {
            Some(Self {
                param_a: b,
                param_b: a,
            })
        }
    }

    #[inline]
    pub const fn encode(self) -> u32 {
        ((self.param_a as u32) << 16) | (self.param_b as u32)
    }

    #[inline]
    pub const fn decode(word: u32) -> Self {
        Self {
            param_a: (word >> 16) as u16,
            param_b: (word & 0xFFFF) as u16,
        }
    }
}

/// Decoded contents of `FnVerificationSummary::param_contracts`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecodedParamContracts {
    pub params: Vec<ParamContractEntry>,
    pub separated: Vec<SeparatedPair>,
}

pub fn encode_param_contracts(
    params: &[ParamContractEntry],
    separated: &[SeparatedPair],
) -> Vec<u32> {
    if params.is_empty() && separated.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(2 + params.len() * 2 + separated.len());
    out.push(params.len() as u32);
    out.push(separated.len() as u32);
    for p in params {
        out.extend_from_slice(&p.encode());
    }
    for s in separated {
        out.push(s.encode());
    }
    out
}

pub fn decode_param_contracts(words: &[u32]) -> DecodedParamContracts {
    if words.len() < 2 {
        return DecodedParamContracts::default();
    }
    let param_count = words[0] as usize;
    let sep_count = words[1] as usize;
    let mut cursor = 2usize;
    let mut params = Vec::with_capacity(param_count);
    for _ in 0..param_count {
        if cursor + 2 > words.len() {
            break;
        }
        if let Some(p) = ParamContractEntry::decode([words[cursor], words[cursor + 1]]) {
            params.push(p);
        }
        cursor += 2;
    }
    let mut separated = Vec::with_capacity(sep_count);
    for _ in 0..sep_count {
        if cursor >= words.len() {
            break;
        }
        separated.push(SeparatedPair::decode(words[cursor]));
        cursor += 1;
    }
    DecodedParamContracts { params, separated }
}

// ── 4. Compact Cleanup Plan & Required `DropGlue(TermId)` Roots (`cleanup_sites`) ─

/// Action to execute at a verified cleanup site during IIR lowering.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CleanupAction {
    /// Unconditionally invoke `Drop` on a live local (e.g., before overwrite).
    DropUnconditional = 0,
    /// Conditionally invoke `Drop` guarded by a dynamic drop flag (after conditional move).
    DropConditional = 1,
    /// Initialize/set dynamic drop flag for a local to `true` (live).
    SetDropFlag = 2,
    /// Clear dynamic drop flag for a local to `false` (moved out).
    ClearDropFlag = 3,
    /// Drop remaining live fields of a partially moved aggregate.
    DropPartialField = 4,
    /// Unconditional reverse-order drop at scope / block / function exit.
    ScopeExitDrop = 5,
    /// Restore the prior stack pool before destroying the installed pool.
    RestoreStackPool = 9,
    /// Synchronous scope cleanup serviced by the root dispatcher.
    DropOnRoot = 10,
    /// Marker on a closure expression indicating that invoking it consumes its captures.
    ConsumeClosureEnv = 11,
}

impl CleanupAction {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::DropUnconditional),
            1 => Some(Self::DropConditional),
            2 => Some(Self::SetDropFlag),
            3 => Some(Self::ClearDropFlag),
            4 => Some(Self::DropPartialField),
            5 => Some(Self::ScopeExitDrop),
            9 => Some(Self::RestoreStackPool),
            10 => Some(Self::DropOnRoot),
            11 => Some(Self::ConsumeClosureEnv),
            _ => None,
        }
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::DropUnconditional => "drop-unconditional",
            Self::DropConditional => "drop-conditional",
            Self::SetDropFlag => "set-drop-flag",
            Self::ClearDropFlag => "clear-drop-flag",
            Self::DropPartialField => "drop-partial-field",
            Self::ScopeExitDrop => "scope-exit-drop",
            Self::RestoreStackPool => "restore-stack-pool",
            Self::DropOnRoot => "drop-on-root",
            Self::ConsumeClosureEnv => "consume-closure-env",
        }
    }
}

/// Compact verified cleanup instruction indexed directly by `BodyIr` `ExprId` (`04` §2.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CleanupSite {
    pub expr_id: u32,
    pub action: CleanupAction,
    /// Require a live aggregate in addition to the field's own condition.
    /// Bit 7 of the action word, below the 24-bit field index.
    pub guard_root: bool,
    /// Optional struct field index for `CleanupAction::DropPartialField` (encoded in upper 24 bits of word 1).
    pub field_index: Option<u32>,
    pub local: LocalIdx,
    pub drop_ty: TermId,
}

impl CleanupSite {
    #[inline]
    pub const fn action_word(self) -> u32 {
        let f = match self.field_index {
            Some(idx) => (idx + 1) << 8,
            None => 0,
        };
        (self.action as u32) | ((self.guard_root as u32) << 7) | f
    }

    #[inline]
    pub const fn encode(self) -> [u32; 4] {
        [
            self.expr_id,
            self.action_word(),
            self.local.0,
            self.drop_ty.0,
        ]
    }

    #[inline]
    pub const fn decode(words: [u32; 4]) -> Option<Self> {
        let Some(action) = CleanupAction::from_u8((words[1] & 0x7F) as u8) else {
            return None;
        };
        let raw_f = words[1] >> 8;
        let field_index = if raw_f > 0 { Some(raw_f - 1) } else { None };
        Some(Self {
            expr_id: words[0],
            action,
            guard_root: words[1] & 0x80 != 0,
            field_index,
            local: LocalIdx(words[2]),
            drop_ty: TermId(words[3]),
        })
    }
}

impl fmt::Display for CleanupSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(cleanup e{} {} %{} ty:{}{})",
            self.expr_id,
            self.action.sexpr_name(),
            self.local.0,
            self.drop_ty.0,
            if self.guard_root { " (guard-root)" } else { "" }
        )
    }
}

/// Decoded contents of `FnVerificationSummary::cleanup_sites`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecodedCleanupPlan {
    pub sites: Vec<CleanupSite>,
    pub drop_glue_roots: Vec<TermId>,
}

pub fn encode_cleanup_plan(sites: &[CleanupSite], drop_glue_roots: &[TermId]) -> Vec<u32> {
    if sites.is_empty() && drop_glue_roots.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(2 + sites.len() * 4 + drop_glue_roots.len());
    out.push(sites.len() as u32);
    out.push(drop_glue_roots.len() as u32);
    for site in sites {
        out.extend_from_slice(&site.encode());
    }
    for &ty in drop_glue_roots {
        out.push(ty.0);
    }
    out
}

/// Borrow the two contiguous regions of a cleanup plan. Cycle discovery
/// needs only the root types and can skip arbitrarily many cleanup sites.
fn cleanup_sections(words: &[u32]) -> (&[u32], &[u32]) {
    let [sites, roots, payload @ ..] = words else {
        return (&[], &[]);
    };
    let site_count = (*sites as usize).min(payload.len() / 4);
    let (sites, tail) = payload.split_at(site_count * 4);
    (sites, &tail[..(*roots as usize).min(tail.len())])
}

pub(crate) fn cleanup_roots(words: &[u32]) -> impl Iterator<Item = TermId> + '_ {
    cleanup_sections(words).1.iter().copied().map(TermId)
}

pub fn decode_cleanup_plan(words: &[u32]) -> DecodedCleanupPlan {
    let (sites, roots) = cleanup_sections(words);
    let mut decoded = Vec::with_capacity(sites.len() / 4);
    for site in sites.chunks_exact(4) {
        if let Some(site) = CleanupSite::decode([site[0], site[1], site[2], site[3]]) {
            decoded.push(site);
        }
    }
    DecodedCleanupPlan {
        sites: decoded,
        drop_glue_roots: roots.iter().copied().map(TermId).collect(),
    }
}

// ── 5. Proven Check-Elision Bitset (`flow_elisions`) ────────────────────────

/// Packed bitset of `BodyIr` `ExprId`s whose runtime predicate / overflow / div-zero checks
/// have been statically proven and can be elided zero-copy during IIR lowering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlowElisionBitset {
    words: Vec<u32>,
}

impl FlowElisionBitset {
    #[inline]
    pub fn new() -> Self {
        Self { words: Vec::new() }
    }

    #[inline]
    pub fn set(&mut self, expr_id: u32) {
        let word_idx = (expr_id / 32) as usize;
        let bit = expr_id % 32;
        if word_idx >= self.words.len() {
            self.words.resize(word_idx + 1, 0);
        }
        self.words[word_idx] |= 1u32 << bit;
    }

    #[inline]
    pub fn contains(&self, expr_id: u32) -> bool {
        let word_idx = (expr_id / 32) as usize;
        let bit = expr_id % 32;
        self.words
            .get(word_idx)
            .is_some_and(|&w| ((w >> bit) & 1) != 0)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    pub fn count_ones(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    /// Monotone intersection (for branch/SCC join: an elision holds only if proven on all paths)
    /// or union when merging disjoint sub-passes over the same body.
    pub fn union_with(&mut self, other: &Self) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (dst, &src) in self.words.iter_mut().zip(other.words.iter()) {
            *dst |= src;
        }
        self.trim();
    }

    pub fn trim(&mut self) {
        while self.words.last() == Some(&0) {
            self.words.pop();
        }
    }

    #[inline]
    pub fn as_words(&self) -> &[u32] {
        &self.words
    }

    pub fn from_words(words: &[u32]) -> Self {
        let mut s = Self {
            words: words.to_vec(),
        };
        s.trim();
        s
    }

    /// Check if `expr_id` is marked elided in an encoded `summary_extra` slice.
    #[inline]
    pub fn slice_contains(words: &[u32], expr_id: u32) -> bool {
        let word_idx = (expr_id / 32) as usize;
        let bit = expr_id % 32;
        words.get(word_idx).is_some_and(|&w| ((w >> bit) & 1) != 0)
    }
}

// ── 6. Text Region Provenance (`text_regions`) ──────────────────────────────

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TextRegionKind {
    ConstantStr = 0,
    ParamStr = 1,
    DerivedFromParam = 2,
    OwnedBuffer = 3,
}

impl TextRegionKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::ConstantStr),
            1 => Some(Self::ParamStr),
            2 => Some(Self::DerivedFromParam),
            3 => Some(Self::OwnedBuffer),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextRegionEntry {
    pub kind: TextRegionKind,
    pub source_slot: u32,
    pub flags: u32,
}

impl TextRegionEntry {
    #[inline]
    pub const fn encode(self) -> [u32; 3] {
        [self.kind as u32, self.source_slot, self.flags]
    }

    #[inline]
    pub const fn decode(words: [u32; 3]) -> Option<Self> {
        let Some(kind) = TextRegionKind::from_u8((words[0] & 0xFF) as u8) else {
            return None;
        };
        Some(Self {
            kind,
            source_slot: words[1],
            flags: words[2],
        })
    }
}

pub fn encode_text_regions(entries: &[TextRegionEntry]) -> Vec<u32> {
    let mut out = Vec::with_capacity(entries.len() * 3);
    for e in entries {
        out.extend_from_slice(&e.encode());
    }
    out
}

pub fn decode_text_regions(words: &[u32]) -> Vec<TextRegionEntry> {
    let mut out = Vec::with_capacity(words.len() / 3);
    for chunk in words.chunks_exact(3) {
        if let Some(e) = TextRegionEntry::decode([chunk[0], chunk[1], chunk[2]]) {
            out.push(e);
        }
    }
    out
}

// ── 7. Callsite Behavior Overrides (`callsite_behaviors`) ───────────────────

bitflags! {
    /// Per-callsite certified LLVM / effect behavior bits.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct CallsiteBehaviorFlags: u32 {
        const NO_UNWIND        = 1 << 0;
        const WILL_RETURN      = 1 << 1;
        const READ_ONLY        = 1 << 2;
        const NO_FREE          = 1 << 3;
        const NO_SYNC          = 1 << 4;
        const DIRECT_EFFECT    = 1 << 5;
        const NON_DIRECT_EFFECT = 1 << 6;
        const INDIRECT_OR_DYN  = 1 << 7;
        const PROVEN_SELF_DECREASE = fcu::summary::CALLSITE_PROVEN_SELF_DECREASE;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallsiteBehaviorEntry {
    pub expr_id: u32,
    pub flags: CallsiteBehaviorFlags,
    pub target_id: u32,
}

impl CallsiteBehaviorEntry {
    #[inline]
    pub const fn encode(self) -> [u32; 3] {
        [self.expr_id, self.flags.bits(), self.target_id]
    }

    #[inline]
    pub const fn decode(words: [u32; 3]) -> Self {
        Self {
            expr_id: words[0],
            flags: CallsiteBehaviorFlags::from_bits_truncate(words[1]),
            target_id: words[2],
        }
    }
}

pub fn encode_callsite_behaviors(entries: &[CallsiteBehaviorEntry]) -> Vec<u32> {
    let mut out = Vec::with_capacity(entries.len() * 3);
    for e in entries {
        out.extend_from_slice(&e.encode());
    }
    out
}

pub(crate) fn callsite_behaviors(
    words: &[u32],
) -> impl Iterator<Item = CallsiteBehaviorEntry> + '_ {
    words
        .chunks_exact(3)
        .map(|c| CallsiteBehaviorEntry::decode([c[0], c[1], c[2]]))
}

pub fn decode_callsite_behaviors(words: &[u32]) -> Vec<CallsiteBehaviorEntry> {
    callsite_behaviors(words).collect()
}

// ── Lattice Operations & Mutable `SummaryDraft` ─────────────────────────────

/// Monotone lattice join over `MemoryEffect` (finite height 3).
#[inline]
pub const fn join_memory_effect(a: MemoryEffect, b: MemoryEffect) -> MemoryEffect {
    use MemoryEffect::*;
    match (a, b) {
        (None, x) | (x, None) => x,
        (Unknown, _) | (_, Unknown) => Unknown,
        (ArgMemRead, ArgMemRead) => ArgMemRead,
        (ArgMemReadWrite, ArgMemReadWrite)
        | (ArgMemRead, ArgMemReadWrite)
        | (ArgMemReadWrite, ArgMemRead) => ArgMemReadWrite,
        (ReadOnly, ReadOnly) | (ArgMemRead, ReadOnly) | (ReadOnly, ArgMemRead) => ReadOnly,
        (ArgMemReadWrite, ReadOnly) | (ReadOnly, ArgMemReadWrite) => Unknown,
    }
}

/// Monotone join over `PurityTier` (higher tier = purer; joining two effects takes the lower tier).
#[inline]
pub const fn join_purity_tier(a: PurityTier, b: PurityTier) -> PurityTier {
    if (a as u8) <= (b as u8) { a } else { b }
}

/// Monotone join over `StackBoundKind` (ExactBounded < UpperBounded < Unbounded).
#[inline]
pub const fn join_stack_bound_kind(a: StackBoundKind, b: StackBoundKind) -> StackBoundKind {
    use StackBoundKind::*;
    match (a, b) {
        (Unbounded, _) | (_, Unbounded) => Unbounded,
        (UpperBounded, _) | (_, UpperBounded) => UpperBounded,
        (ExactBounded, ExactBounded) => ExactBounded,
    }
}

/// In-memory mutable verification summary built during single-unit verification or Tarjan SCC
/// Kleene fixed-point iteration, then canonically published into `Fcu::summaries`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryDraft {
    pub flags: VerifyFlags,
    pub safety_level: SafetyLevel,
    pub purity_tier: PurityTier,
    pub memory_effect: MemoryEffect,
    pub boundary: ContractBoundary,
    pub stack_bytes: u32,
    pub stack_bound_kind: StackBoundKind,
    pub error_row: TermId,
    pub effect_row: TermId,
    pub footprint: Vec<FootprintEntry>,
    pub reachability: Vec<ReachabilityEdge>,
    pub param_contracts: Vec<ParamContractEntry>,
    pub separated_pairs: Vec<SeparatedPair>,
    pub cleanup_sites: Vec<CleanupSite>,
    pub drop_glue_roots: Vec<TermId>,
    pub flow_elisions: FlowElisionBitset,
    pub text_regions: Vec<TextRegionEntry>,
    pub callsite_behaviors: Vec<CallsiteBehaviorEntry>,
}

// Repeated SCC joins often compare the same large set of deep projections.
// Index references only for large joins and keep the serialized order independent
// of hash iteration. A no-op must leave the receiving draft untouched.
fn join_summary_set<T: Clone + Ord + std::hash::Hash>(dst: &mut Vec<T>, src: &[T]) -> bool {
    if src.is_empty() || dst == src {
        return false;
    }
    let old_len = dst.len();
    if src.len() <= 4 || old_len.saturating_add(src.len()) <= 32 {
        for entry in src {
            if !dst.contains(entry) {
                dst.push(entry.clone());
            }
        }
    } else {
        let mut seen: std::collections::HashSet<_> = dst.iter().collect();
        let added: Vec<_> = src.iter().filter(|e| seen.insert(*e)).cloned().collect();
        dst.extend(added);
    }
    if dst.len() == old_len {
        return false;
    }
    dst.sort_unstable();
    true
}

impl SummaryDraft {
    /// Lattice bottom `⊥` for cyclic Tarjan SCC Kleene iteration (`04-downstream-no-package.md` §2.3).
    ///
    /// Soundness invariant: `TERMINATES` is NEVER set for a cyclic SCC, `stack_bound_kind` is
    /// `Unbounded`, and `purity_tier` is capped at `P4` unless a structural termination measure
    /// is proven.
    pub fn scc_bottom(boundary: ContractBoundary, safety_level: SafetyLevel) -> Self {
        Self::scc_bottom_for_scc(boundary, safety_level, true)
    }

    /// Lattice bottom `⊥` for SCC Kleene fixed-point iteration.
    ///
    /// Mutually recursive SCCs (`is_mutual = true`) start without `TERMINATES` and capped at `P4`.
    /// Single-function self-recursive SCCs (`is_mutual = false`) start at `P5` + `TERMINATES` so
    /// direct self-recursion with a proven well-founded `decreases` measure can converge to
    /// `TERMINATES` / `P5` without being artificially capped by its own bottom seed, while
    /// unproven self-recursion immediately drops to non-terminating `P4` on round 0.
    pub fn scc_bottom_for_scc(
        boundary: ContractBoundary,
        safety_level: SafetyLevel,
        is_mutual: bool,
    ) -> Self {
        let mut flags = VerifyFlags::EMPTY
            .with(VerifyFlags::NO_TRAP_OR_UNWIND)
            .with(VerifyFlags::NO_FREE)
            .with(VerifyFlags::NO_SYNC);
        if !is_mutual {
            flags = flags.with(VerifyFlags::TERMINATES);
        }
        if safety_level == SafetyLevel::Unsafe {
            flags = flags.with(VerifyFlags::IS_UNSAFE);
        }
        Self {
            flags,
            safety_level,
            purity_tier: if is_mutual {
                PurityTier::P4
            } else {
                PurityTier::P5
            },
            memory_effect: MemoryEffect::None,
            boundary,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::Unbounded,
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            footprint: Vec::new(),
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: FlowElisionBitset::new(),
            text_regions: Vec::new(),
            callsite_behaviors: Vec::new(),
        }
    }

    /// Conservative lattice top `⊤` used when SCC Kleene iteration exhausts `MAX_SCC_ROUNDS`.
    pub fn conservative_top(boundary: ContractBoundary, safety_level: SafetyLevel) -> Self {
        let mut flags = VerifyFlags::EMPTY.with(VerifyFlags::CONSERVATIVE_FALLBACK);
        if safety_level == SafetyLevel::Unsafe {
            flags = flags.with(VerifyFlags::IS_UNSAFE);
        }
        Self {
            flags,
            safety_level,
            purity_tier: PurityTier::P0,
            memory_effect: MemoryEffect::Unknown,
            boundary,
            stack_bytes: 0,
            stack_bound_kind: StackBoundKind::Unbounded,
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            footprint: vec![FootprintEntry {
                kind: FootprintKind::System,
                root_kind: FootprintRootKind::RootRegion,
                slot: body_ir::MemoryRootKind::External as u32,
                field_or_target: FootprintEntry::WHOLE_SLOT,
            }],
            reachability: Vec::new(),
            param_contracts: Vec::new(),
            separated_pairs: Vec::new(),
            cleanup_sites: Vec::new(),
            drop_glue_roots: Vec::new(),
            flow_elisions: FlowElisionBitset::new(),
            text_regions: Vec::new(),
            callsite_behaviors: Vec::new(),
        }
    }

    /// Reconstruct a `SummaryDraft` from an already-published `FnVerificationSummary`.
    pub fn from_published(fcu: &Fcu, s: &FnVerificationSummary) -> Self {
        let pc = decode_param_contracts(fcu.summaries.extra_slice(s.param_contracts));
        let cp = decode_cleanup_plan(fcu.summaries.extra_slice(s.cleanup_sites));
        Self {
            flags: s.flags,
            safety_level: s.safety_level_enum(),
            purity_tier: s.purity_tier_enum(),
            memory_effect: s.memory_effect_enum(),
            boundary: s.boundary_enum(),
            stack_bytes: s.stack_bytes,
            stack_bound_kind: s.stack_bound_kind_enum(),
            error_row: s.error_row,
            effect_row: s.effect_row,
            footprint: decode_footprint(fcu.summaries.extra_slice(s.footprint)),
            reachability: decode_reachability(fcu.summaries.extra_slice(s.reachability)),
            param_contracts: pc.params,
            separated_pairs: pc.separated,
            cleanup_sites: cp.sites,
            drop_glue_roots: cp.drop_glue_roots,
            flow_elisions: FlowElisionBitset::from_words(
                fcu.summaries.extra_slice(s.flow_elisions),
            ),
            text_regions: decode_text_regions(fcu.summaries.extra_slice(s.text_regions)),
            callsite_behaviors: decode_callsite_behaviors(
                fcu.summaries.extra_slice(s.callsite_behaviors),
            ),
        }
    }

    /// Sort and deduplicate all payload slices so serialization and `summary_hash` are
    /// 100% deterministic across any thread count and scheduling order.
    pub fn canonicalize(&mut self) {
        self.footprint.sort_unstable();
        self.footprint.dedup();

        self.reachability.sort_unstable();
        self.reachability.dedup();

        self.param_contracts.sort_unstable_by_key(|p| p.param_index);
        self.param_contracts.dedup_by_key(|p| p.param_index);

        self.separated_pairs.sort_unstable();
        self.separated_pairs.dedup();

        self.cleanup_sites.sort_unstable();
        self.cleanup_sites.dedup();

        self.drop_glue_roots.sort_unstable();
        self.drop_glue_roots.dedup();

        self.flow_elisions.trim();

        self.text_regions.sort_unstable();
        self.text_regions.dedup();

        self.callsite_behaviors.sort_unstable();
        self.callsite_behaviors.dedup();

        if !self.cleanup_sites.is_empty() || !self.drop_glue_roots.is_empty() {
            self.flags = self.flags.with(VerifyFlags::NEEDS_DROP_GLUE);
        }
    }

    /// Monotone Kleene lattice join `self := self ⊔ other`. Returns `true` iff any lattice
    /// component changed (used to detect fixed-point convergence in `scc.rs`).
    pub fn join_monotone(&mut self, other: &Self) -> bool {
        let mut changed = false;

        // Positive capability flags (intersect: must hold across all iterations).
        const MUST_BITS: u32 = VerifyFlags::TERMINATES
            | VerifyFlags::NO_TRAP_OR_UNWIND
            | VerifyFlags::NO_FREE
            | VerifyFlags::NO_SYNC;
        // May-occur hazard flags (union: once observed, stays set).
        const MAY_BITS: u32 = VerifyFlags::IS_UNSAFE
            | VerifyFlags::IS_SPEC
            | VerifyFlags::HAS_TEXT_PROVENANCE
            | VerifyFlags::MAY_ABORT_OOM
            | VerifyFlags::HAS_NON_DIRECT_EFFECT
            | VerifyFlags::HAS_DYNAMIC_CALL
            | VerifyFlags::CONSERVATIVE_FALLBACK
            | VerifyFlags::NEEDS_DROP_GLUE
            | VerifyFlags::HAS_DROP_ACROSS_UNWIND;

        let new_must = (self.flags.0 & MUST_BITS) & (other.flags.0 & MUST_BITS);
        let new_may = (self.flags.0 & MAY_BITS) | (other.flags.0 & MAY_BITS);
        let preserve = self.flags.0 & !(MUST_BITS | MAY_BITS);
        let joined_flags = VerifyFlags(new_must | new_may | preserve);
        if joined_flags != self.flags {
            self.flags = joined_flags;
            changed = true;
        }

        let new_mem = join_memory_effect(self.memory_effect, other.memory_effect);
        if new_mem != self.memory_effect {
            self.memory_effect = new_mem;
            changed = true;
        }

        let new_purity = join_purity_tier(self.purity_tier, other.purity_tier);
        if new_purity != self.purity_tier {
            self.purity_tier = new_purity;
            changed = true;
        }

        let new_stack_kind = join_stack_bound_kind(self.stack_bound_kind, other.stack_bound_kind);
        if new_stack_kind != self.stack_bound_kind {
            self.stack_bound_kind = new_stack_kind;
            changed = true;
        }
        if new_stack_kind == StackBoundKind::Unbounded {
            if self.stack_bytes != 0 {
                self.stack_bytes = 0;
                changed = true;
            }
        } else if other.stack_bytes > self.stack_bytes {
            self.stack_bytes = other.stack_bytes;
            changed = true;
        }

        if other.error_row != TermId::EMPTY_ROW && self.error_row == TermId::EMPTY_ROW {
            self.error_row = other.error_row;
            changed = true;
        }
        if other.effect_row != TermId::EMPTY_ROW && self.effect_row == TermId::EMPTY_ROW {
            self.effect_row = other.effect_row;
            changed = true;
        }

        changed |= join_summary_set(&mut self.footprint, &other.footprint);
        changed |= join_summary_set(&mut self.reachability, &other.reachability);
        changed |= join_summary_set(&mut self.text_regions, &other.text_regions);

        // Join param contracts monotonically.
        for other_p in &other.param_contracts {
            if let Some(existing) = self
                .param_contracts
                .iter_mut()
                .find(|p| p.param_index == other_p.param_index)
            {
                let next_disp = existing.disposition.join(other_p.disposition);
                let next_attrs = (existing.ptr_attrs & other_p.ptr_attrs)
                    | ((existing.ptr_attrs | other_p.ptr_attrs) & PointerParamAttrs::INDIRECT);
                if next_disp != existing.disposition || next_attrs != existing.ptr_attrs {
                    existing.disposition = next_disp;
                    existing.ptr_attrs = next_attrs;
                    changed = true;
                }
            } else {
                self.param_contracts.push(*other_p);
                changed = true;
            }
        }

        changed |= join_summary_set(&mut self.drop_glue_roots, &other.drop_glue_roots);

        changed
    }

    /// Compute the deterministic 128-bit `summary_hash` via `flurry_hash::Sha256`
    /// (bit-for-bit identical to `FnVerificationSummary::compute_hash_with_extra`).
    pub fn compute_summary_hash(&self) -> [u8; 16] {
        let mut copy = self.clone();
        copy.canonicalize();
        let fp = encode_footprint(&copy.footprint);
        let reach = encode_reachability(&copy.reachability);
        let pc = encode_param_contracts(&copy.param_contracts, &copy.separated_pairs);
        let cs = encode_cleanup_plan(&copy.cleanup_sites, &copy.drop_glue_roots);
        let fe = copy.flow_elisions.as_words();
        let tr = encode_text_regions(&copy.text_regions);
        let cb = encode_callsite_behaviors(&copy.callsite_behaviors);

        compute_summary_hash_sha256(
            copy.flags,
            copy.safety_level,
            copy.purity_tier,
            copy.memory_effect,
            copy.boundary,
            copy.stack_bytes,
            copy.stack_bound_kind,
            copy.error_row,
            copy.effect_row,
            &fp,
            &reach,
            &pc,
            &cs,
            fe,
            &tr,
            &cb,
        )
    }

    /// Canonicalize and publish this draft into `fcu.summaries`, returning its `FnSummaryId`.
    pub fn publish_to(&mut self, fcu: &Fcu) -> FnSummaryId {
        self.canonicalize();
        let fp = encode_footprint(&self.footprint);
        let reach = encode_reachability(&self.reachability);
        let pc = encode_param_contracts(&self.param_contracts, &self.separated_pairs);
        let cs = encode_cleanup_plan(&self.cleanup_sites, &self.drop_glue_roots);
        let fe = self.flow_elisions.as_words();
        let tr = encode_text_regions(&self.text_regions);
        let cb = encode_callsite_behaviors(&self.callsite_behaviors);

        let input = SummaryInput {
            flags: self.flags,
            safety_level: self.safety_level,
            purity_tier: self.purity_tier,
            memory_effect: self.memory_effect,
            boundary: self.boundary,
            stack_bytes: self.stack_bytes,
            stack_bound_kind: self.stack_bound_kind,
            error_row: self.error_row,
            effect_row: self.effect_row,
            footprint: &fp,
            reachability: &reach,
            param_contracts: &pc,
            cleanup_sites: &cs,
            flow_elisions: fe,
            text_regions: &tr,
            callsite_behaviors: &cb,
        };
        fcu.summaries.publish(&input)
    }
}

/// Deterministic 128-bit SHA-256 summary hash matching `fcu::FnVerificationSummary::compute_hash_with_extra`.
#[allow(clippy::too_many_arguments)]
pub fn compute_summary_hash_sha256(
    flags: VerifyFlags,
    safety_level: SafetyLevel,
    purity_tier: PurityTier,
    memory_effect: MemoryEffect,
    boundary: ContractBoundary,
    stack_bytes: u32,
    stack_bound_kind: StackBoundKind,
    error_row: TermId,
    effect_row: TermId,
    footprint: &[u32],
    reachability: &[u32],
    param_contracts: &[u32],
    cleanup_sites: &[u32],
    flow_elisions: &[u32],
    text_regions: &[u32],
    callsite_behaviors: &[u32],
) -> [u8; 16] {
    let mut h = Sha256::new();
    h.update_u32(flags.0);
    h.update_u8(safety_level as u8);
    h.update_u8(purity_tier as u8);
    h.update_u8(memory_effect as u8);
    h.update_u8(boundary as u8);
    h.update_u32(stack_bytes);
    h.update_u8(stack_bound_kind as u8);
    h.update_u32(error_row.0);
    h.update_u32(effect_row.0);
    for slice in [
        footprint,
        reachability,
        param_contracts,
        cleanup_sites,
        flow_elisions,
        text_regions,
        callsite_behaviors,
    ] {
        h.update_u32(slice.len() as u32);
        for &w in slice {
            h.update_u32(w);
        }
    }
    let digest = h.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[0..16]);
    out
}

/// Convert `body_ir::ContractBoundary` into `fcu::ContractBoundary`.
#[inline]
pub const fn convert_boundary(b: body_ir::ContractBoundary) -> ContractBoundary {
    match b {
        body_ir::ContractBoundary::Private => ContractBoundary::Private,
        body_ir::ContractBoundary::Public => ContractBoundary::Public,
        body_ir::ContractBoundary::CaseDef => ContractBoundary::CaseDef,
        body_ir::ContractBoundary::TraitMethod => ContractBoundary::TraitMethod,
    }
}

/// Convert `body_ir::SafetyLevel` into `(fcu::SafetyLevel, is_spec)`.
#[inline]
pub const fn convert_safety(s: body_ir::SafetyLevel) -> (SafetyLevel, bool) {
    match s {
        body_ir::SafetyLevel::Safe => (SafetyLevel::Safe, false),
        body_ir::SafetyLevel::Spec => (SafetyLevel::Safe, true),
        body_ir::SafetyLevel::Verified => (SafetyLevel::Verified, false),
        body_ir::SafetyLevel::Unsafe => (SafetyLevel::Unsafe, false),
    }
}

impl fmt::Display for FootprintKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.sexpr_name())
    }
}

impl fmt::Display for FootprintRootKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Param => "param",
            Self::EnvParam => "env-param",
            Self::RootRegion => "root-region",
            Self::GlobalStatic => "global-static",
            Self::ReturnSlot => "return-slot",
        })
    }
}

impl fmt::Display for DepStrength {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Alive => "alive",
            Self::LayoutStable => "layout-stable",
        })
    }
}

impl fmt::Display for ReachSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.sexpr_name())
    }
}

impl fmt::Display for AffineParamDisposition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Copy => "copy",
            Self::Move => "move",
            Self::BorrowRead => "borrow-read",
            Self::BorrowMut => "borrow-mut",
        })
    }
}

impl fmt::Display for ParamContractEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(param-contract :slot {} :disp {} :attrs 0x{:x})",
            self.param_index,
            self.disposition,
            self.ptr_attrs.bits()
        )
    }
}

impl fmt::Display for SeparatedPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(separated {} {})", self.param_a, self.param_b)
    }
}

impl fmt::Display for DecodedParamContracts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(param-contracts :params {} :separated {})",
            self.params.len(),
            self.separated.len()
        )
    }
}

impl fmt::Display for CleanupAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.sexpr_name())
    }
}

impl fmt::Display for DecodedCleanupPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(cleanup-plan :sites {} :drop-roots {})",
            self.sites.len(),
            self.drop_glue_roots.len()
        )
    }
}

impl fmt::Display for FlowElisionBitset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(flow-elisions :words {})", self.as_words().len())
    }
}

impl fmt::Display for TextRegionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ConstantStr => "constant-str",
            Self::ParamStr => "param-str",
            Self::DerivedFromParam => "derived-from-param",
            Self::OwnedBuffer => "owned-buffer",
        })
    }
}

impl fmt::Display for TextRegionEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(text-region :kind {} :slot {} :flags {})",
            self.kind, self.source_slot, self.flags
        )
    }
}

impl fmt::Display for CallsiteBehaviorEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(callsite :expr {} :target {} :flags 0x{:x})",
            self.expr_id,
            self.target_id,
            self.flags.bits()
        )
    }
}

impl fmt::Display for SummaryDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(summary-draft :safety {:?} :purity {:?} :mem {:?} :flags 0x{:x} :fp {} :reach {} :cleanup {})",
            self.safety_level,
            self.purity_tier,
            self.memory_effect,
            self.flags.0,
            self.footprint.len(),
            self.reachability.len(),
            self.cleanup_sites.len()
        )
    }
}

#[cfg(test)]
mod borrowed_sections_tests {
    use super::*;

    #[test]
    fn cleanup_roots_follow_complete_sites_including_unrecognized_actions() {
        let words = [2, 2, 7, 0, 3, 8, 9, 127, 5, 2, 17, 23, 29];
        let decoded = decode_cleanup_plan(&words);
        assert_eq!(decoded.sites.len(), 1);
        assert_eq!(decoded.drop_glue_roots, [TermId(17), TermId(23)]);
        assert_eq!(
            cleanup_roots(&words).collect::<Vec<_>>(),
            decoded.drop_glue_roots
        );
        assert_eq!(
            cleanup_roots(&words[..11]).collect::<Vec<_>>(),
            [TermId(17)]
        );
        assert_eq!(cleanup_roots(&words[..1]).count(), 0);
    }
}
