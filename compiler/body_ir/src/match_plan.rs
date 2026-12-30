//! Per-function flat [`CompactMatchPlan`] encoding compiled Maranget decision DAGs.
//!
//! Replaces package-wide `BTreeMap<MatchPlanKey, MatchPlan>` and recursive heap-allocated
//! `pattern_automata::DecisionDag` trees with flat, Pod-serializable arrays directly owned
//! by [`crate::BodyIr`].

use crate::handles::{
    DeclId, ExtraIdx, LocalIdx, OptDeclId, OptTermId, SENTINEL_U32, SymId, TermId, TypeRef,
};
use bitflags::bitflags;
use pattern_automata::{
    BitInterval, BitValue, CharInterval, DagNode, DecisionDag, FiniteInt, IntInterval, LenInterval,
    LowerPoint, Place, PlaceStep, SwitchKind, UpperPoint, VariantTag,
};
use std::fmt;

bitflags! {
    /// Compact flags for [`CompactMatchPlan`].
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct MatchPlanFlags: u8 {
        const EXHAUSTIVE       = 1 << 0;
        const EXACT            = 1 << 1;
        const STRUCTURAL_EXACT = 1 << 2;
    }
}

/// Reason a list pattern view is authorized for single-observation DAG lowering.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ListObservationMode {
    #[default]
    Comptime = 0,
    PureMethods = 1,
    StableProtocol = 2,
}

impl ListObservationMode {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Comptime),
            1 => Some(Self::PureMethods),
            2 => Some(Self::StableProtocol),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Comptime => "comptime",
            Self::PureMethods => "pure-methods",
            Self::StableProtocol => "stable-protocol",
        }
    }
}

impl fmt::Display for ListObservationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ============================================================================
// Pod DAG node & switch tags (all raw u8 — zero mmap enum UB)
// ============================================================================

/// Tag byte for [`CompactDagNode`].
pub mod dag_tag {
    pub const FAIL: u8 = 0;

    pub const LEAF: u8 = 1;

    pub const BIND: u8 = 2;

    pub const GUARD_CHECK: u8 = 3;

    pub const SWITCH: u8 = 4;
}

/// Switch kind tag stored in `CompactDagNode.flags` when `tag == dag_tag::SWITCH`.
pub mod switch_tag {
    pub const BOOL: u8 = 0;

    pub const OPTIONAL: u8 = 1;

    pub const ERROR: u8 = 2;

    pub const ENUM: u8 = 3;

    pub const INT: u8 = 4;

    pub const CHAR: u8 = 5;

    pub const LIST_LEN: u8 = 6;

    pub const BIT_SLICE: u8 = 7;

    pub const CASE: u8 = 8;

    pub const FLOAT: u8 = 9;

    pub const STR: u8 = 10;

    pub const SYMBOL: u8 = 11;
}

/// Place projection step tag stored in `dag_extra`.
pub mod place_step_tag {
    pub const TUPLE_FIELD: u32 = 0;

    pub const RECORD_FIELD: u32 = 1;

    pub const OPTIONAL_INNER: u32 = 2;

    pub const ERROR_OK_INNER: u32 = 3;

    pub const ERROR_ERR_INNER: u32 = 4;

    pub const VARIANT_TUPLE_NAMED: u32 = 5;

    pub const VARIANT_TUPLE_DISCRETE: u32 = 6;

    pub const VARIANT_RECORD_NAMED: u32 = 7;

    pub const VARIANT_RECORD_DISCRETE: u32 = 8;

    pub const LIST_ELEM: u32 = 9;

    pub const LIST_REST: u32 = 10;

    pub const BIT_SLICE: u32 = 11;

    pub const CASE_PAYLOAD: u32 = 12;
}

/// Fixed-size 16-byte Pod decision DAG node.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactDagNode {
    pub tag: u8,
    pub flags: u8,
    pub _pad: u16,
    pub a: u32,
    pub b: u32,
    pub c: u32,
}

impl CompactDagNode {
    #[inline]
    pub const fn fail() -> Self {
        Self {
            tag: dag_tag::FAIL,
            flags: 0,
            _pad: 0,
            a: 0,
            b: 0,
            c: 0,
        }
    }

    #[inline]
    pub const fn leaf(arm_index: u32, bindings_extra: ExtraIdx, bindings_len: u32) -> Self {
        Self {
            tag: dag_tag::LEAF,
            flags: 0,
            _pad: 0,
            a: arm_index,
            b: bindings_extra.0,
            c: bindings_len,
        }
    }

    #[inline]
    pub const fn bind(arm_index: u32, next_node: u32, bindings_extra: ExtraIdx) -> Self {
        Self {
            tag: dag_tag::BIND,
            flags: 0,
            _pad: 0,
            a: arm_index,
            b: next_node,
            c: bindings_extra.0,
        }
    }

    #[inline]
    pub const fn guard_check(guard_id: u32, extra_idx: ExtraIdx) -> Self {
        Self {
            tag: dag_tag::GUARD_CHECK,
            flags: 0,
            _pad: 0,
            a: guard_id,
            b: extra_idx.0,
            c: 0,
        }
    }

    #[inline]
    pub const fn switch(
        switch_kind_tag: u8,
        place_extra: ExtraIdx,
        cases_extra: ExtraIdx,
        default_node_or_max: u32,
    ) -> Self {
        Self {
            tag: dag_tag::SWITCH,
            flags: switch_kind_tag,
            _pad: 0,
            a: place_extra.0,
            b: cases_extra.0,
            c: default_node_or_max,
        }
    }
}

/// Flat Pod list-view resolution metadata attached to a match place (`36 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactListViewOps {
    /// Offset into `CompactMatchPlan.dag_extra` holding the encoded `Place`.
    pub place_extra: ExtraIdx,
    pub protocol: DeclId,
    pub mode_raw: u8,
    /// bit 0 = endless, bit 1 = by_value.
    pub flags: u8,
    pub _pad: u16,
    pub size_type: TermId,
    pub element_type: TermId,
    pub rest_type: OptTermId,
    pub length_method: OptDeclId,
    pub element_method: OptDeclId,
    pub rest_method: OptDeclId,
}

impl CompactListViewOps {
    pub const FLAG_ENDLESS: u8 = 1 << 0;

    pub const FLAG_BY_VALUE: u8 = 1 << 1;

    #[inline]
    pub const fn mode(self) -> Option<ListObservationMode> {
        ListObservationMode::from_u8(self.mode_raw)
    }

    #[inline]
    pub const fn endless(self) -> bool {
        (self.flags & Self::FLAG_ENDLESS) != 0
    }

    #[inline]
    pub const fn by_value(self) -> bool {
        (self.flags & Self::FLAG_BY_VALUE) != 0
    }
}

/// Flat Pod `case` pattern-view invocation metadata (`24 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactCaseViewOps {
    pub id: u32,
    /// Offset into `CompactMatchPlan.dag_extra` holding the encoded `Place`.
    pub place_extra: ExtraIdx,
    pub declaration: DeclId,
    /// Offset into `CompactMatchPlan.dag_extra` holding `[len, local_0..]`.
    pub bindings_extra: ExtraIdx,
    pub payload_type: TermId,
    pub is_predicate: u8,
    pub _pad: [u8; 3],
}

impl CompactCaseViewOps {
    #[inline]
    pub const fn is_predicate(self) -> bool {
        self.is_predicate != 0
    }

    #[inline]
    pub fn bindings<'a>(
        &self,
        dag_extra: &'a [u32],
    ) -> impl ExactSizeIterator<Item = LocalIdx> + 'a {
        let base = self.bindings_extra.index();
        let len = dag_extra[base] as usize;
        dag_extra[base + 1..base + 1 + len]
            .iter()
            .copied()
            .map(LocalIdx)
    }
}

/// Kind of pre-elaborated custom-view invocation attached to a [`CompactMatchPlan`].
pub mod view_call_kind {
    /// `ListPatternView::list_pattern_view_get_len(*self) -> usize` (`key = 0`).
    pub const LIST_LEN: u8 = 0;

    /// `ListPatternView::list_pattern_view_get_element(*self, comptime index)` (`key = index`).
    pub const LIST_ELEM: u8 = 1;

    /// `ListPatternView::list_pattern_view_rest(*self, comptime start)` (`key = start`).
    pub const LIST_REST: u8 = 2;

    /// `case` / `RangePatternView` / `ConcatPatternView` call (`key = case_id`).
    pub const CASE: u8 = 3;

    /// `StructPatternView::struct_pattern_view_get(*self, comptime field)` (`key = field_sym.0`).
    pub const STRUCT_FIELD: u8 = 4;

    /// `MapPatternView::map_pattern_view_get(*self, comptime field)` returning `?V` (`key = field_sym.0`).
    pub const MAP_FIELD: u8 = 5;

    /// `VariantPatternView::variant_pattern_view_tag(*self) -> Tag` (`key = 0`).
    pub const VARIANT_TAG: u8 = 6;

    /// `VariantPatternView::variant_pattern_view_payload(*self, comptime tag) -> View(tag)` (`key = tag_sym.0`).
    pub const VARIANT_PAYLOAD: u8 = 7;
}

/// Pre-elaborated custom-view invocation entry (`20 B`, Pod) linking a Decision DAG view
/// operation `(place_extra, kind, key)` to its lowered `(observe_local, call_expr)`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactViewCall {
    /// Offset into `CompactMatchPlan.dag_extra` holding the encoded receiver `Place`.
    pub place_extra: ExtraIdx,
    /// `view_call_kind::*`
    pub kind: u8,
    /// bit 0 (`FLAG_RETURNS_OPTIONAL`): `1` iff the call returns `?T` (vs direct `T`/`bool`).
    pub flags: u8,
    pub _pad: u16,
    /// Operation key (`0` for `LIST_LEN`, index for `LIST_ELEM`/`LIST_REST`, `case_id` for `CASE`,
    /// `SymId.0` for `STRUCT_FIELD`/`MAP_FIELD`).
    pub key: u32,
    /// Synthetic observe local whose slot receives the scrutinee value prior to invoking `call_expr_raw`.
    pub observe_local: LocalIdx,
    /// Raw `body_ir::ExprId` (in `BodyIr`) lowered in-place to `fcu_iir::IirId` (in `IirUnit`).
    pub call_expr_raw: u32,
}

impl CompactViewCall {
    pub const FLAG_RETURNS_OPTIONAL: u8 = 1 << 0;

    #[inline]
    pub const fn returns_optional(self) -> bool {
        (self.flags & Self::FLAG_RETURNS_OPTIONAL) != 0
    }
}

// ============================================================================
// Decoded zero-allocation DAG views
// ============================================================================

/// Decoded variant tag inside a compact place step or enum switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompactVariantTag {
    Named(SymId),
    Discrete(i128),
}

/// Decoded projection step from `CompactMatchPlan.dag_extra`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompactPlaceStep {
    TupleField(u32),
    RecordField(SymId),
    OptionalInner,
    ErrorOkInner,
    ErrorErrInner,
    VariantTupleField {
        tag: CompactVariantTag,
        index: u32,
    },
    VariantRecordField {
        tag: CompactVariantTag,
        field: SymId,
    },
    ListElem(u32),
    ListRest(u32),
    BitSlice {
        lo: u32,
        hi: u32,
    },
    CasePayload(u32),
}

/// Decoded binding `(name_sym, place_extra_idx)` from a DAG Leaf/Bind/GuardCheck.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactBinding {
    pub name: SymId,
    pub place_extra: ExtraIdx,
}

/// Decoded integer switch case `(lo, hi, target_node)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactIntCase {
    pub lo: LowerPoint,
    pub hi: UpperPoint,
    pub target: u32,
}

/// Decoded char switch case `(lo, hi, target_node)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactCharCase {
    pub lo: char,
    pub hi: char,
    pub target: u32,
}

/// Decoded list-length switch case `(min, max_inclusive, target_node)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CompactLenCase {
    pub min: u32,
    pub max_inclusive: Option<u32>,
    pub target: u32,
}

/// Decoded bit-slice switch case (`lo` & `hi` are 32-bit word slices in LSB-first order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactBitCase<'a> {
    pub width: u32,
    pub lo_words_u32: &'a [u32],
    pub hi_words_u32: &'a [u32],
    pub target: u32,
}

/// Decoded switch payload for [`CompactDagNodeView::Switch`].
#[derive(Clone, Copy, Debug)]
pub enum CompactSwitchView<'a> {
    Bool {
        on_false: u32,
        on_true: u32,
    },
    Optional {
        on_null: u32,
        on_present: u32,
    },
    Error {
        on_ok: u32,
        /// Pairs of `(error_tag_sym, target_node)`.
        cases_raw: &'a [u32],
        default_err: Option<u32>,
    },
    Enum {
        /// Variable-width entries decoded by [`CompactEnumCasesIter`].
        cases_raw: &'a [u32],
        case_count: usize,
        default: Option<u32>,
    },
    Int {
        /// Fixed 15-word entries: `[lo_kind, lo_hi_lo, lo_hi_hi, lo_w0..lo_w3, hi_kind, hi_hi_lo, hi_hi_hi, hi_w0..hi_w3, target]`.
        cases_raw: &'a [u32],
        default: Option<u32>,
    },
    Char {
        /// Triples of `(lo_u32, hi_u32, target)`.
        cases_raw: &'a [u32],
        default: Option<u32>,
    },
    ListLen {
        /// Triples of `(min, max_or_MAX, target)`.
        cases_raw: &'a [u32],
        default: Option<u32>,
    },
    BitSlice {
        lo: u32,
        hi: u32,
        width: u32,
        words_per_bound: usize,
        cases_raw: &'a [u32],
        default: Option<u32>,
    },
    Case {
        id: u32,
        is_predicate: bool,
        on_miss: u32,
        on_hit: u32,
    },
    Unknown(u8),
}

/// Zero-allocation decoded view of a [`CompactDagNode`].
#[derive(Clone, Copy, Debug)]
pub enum CompactDagNodeView<'a> {
    Fail,
    Leaf {
        arm_index: u32,
        bindings_raw: &'a [u32],
    },
    Bind {
        arm_index: u32,
        next: u32,
        bindings_raw: &'a [u32],
    },
    GuardCheck {
        guard_id: u32,
        on_pass: u32,
        on_fail: u32,
        bindings_raw: &'a [u32],
    },
    Switch {
        place_extra: ExtraIdx,
        kind: CompactSwitchView<'a>,
    },
    Unknown(u8),
}

/// Zero-allocation iterator over [`CompactPlaceStep`]s at `place_extra`.
#[derive(Clone, Debug)]
pub struct PlaceStepsIter<'a> {
    extra: &'a [u32],
    cursor: usize,
    remaining: usize,
}

impl Iterator for PlaceStepsIter<'_> {
    type Item = CompactPlaceStep;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 || self.cursor >= self.extra.len() {
            return None;
        }
        self.remaining -= 1;
        let tag = self.extra[self.cursor];
        self.cursor += 1;
        match tag {
            place_step_tag::TUPLE_FIELD => {
                let idx = self.extra[self.cursor];
                self.cursor += 1;
                Some(CompactPlaceStep::TupleField(idx))
            }
            place_step_tag::RECORD_FIELD => {
                let sym = SymId(self.extra[self.cursor]);
                self.cursor += 1;
                Some(CompactPlaceStep::RecordField(sym))
            }
            place_step_tag::OPTIONAL_INNER => Some(CompactPlaceStep::OptionalInner),
            place_step_tag::ERROR_OK_INNER => Some(CompactPlaceStep::ErrorOkInner),
            place_step_tag::ERROR_ERR_INNER => Some(CompactPlaceStep::ErrorErrInner),
            place_step_tag::VARIANT_TUPLE_NAMED => {
                let sym = SymId(self.extra[self.cursor]);
                let index = self.extra[self.cursor + 1];
                self.cursor += 2;
                Some(CompactPlaceStep::VariantTupleField {
                    tag: CompactVariantTag::Named(sym),
                    index,
                })
            }
            place_step_tag::VARIANT_TUPLE_DISCRETE => {
                let code = decode_i128(&self.extra[self.cursor..self.cursor + 4]);
                let index = self.extra[self.cursor + 4];
                self.cursor += 5;
                Some(CompactPlaceStep::VariantTupleField {
                    tag: CompactVariantTag::Discrete(code),
                    index,
                })
            }
            place_step_tag::VARIANT_RECORD_NAMED => {
                let sym = SymId(self.extra[self.cursor]);
                let field = SymId(self.extra[self.cursor + 1]);
                self.cursor += 2;
                Some(CompactPlaceStep::VariantRecordField {
                    tag: CompactVariantTag::Named(sym),
                    field,
                })
            }
            place_step_tag::VARIANT_RECORD_DISCRETE => {
                let code = decode_i128(&self.extra[self.cursor..self.cursor + 4]);
                let field = SymId(self.extra[self.cursor + 4]);
                self.cursor += 5;
                Some(CompactPlaceStep::VariantRecordField {
                    tag: CompactVariantTag::Discrete(code),
                    field,
                })
            }
            place_step_tag::LIST_ELEM => {
                let idx = self.extra[self.cursor];
                self.cursor += 1;
                Some(CompactPlaceStep::ListElem(idx))
            }
            place_step_tag::LIST_REST => {
                let from = self.extra[self.cursor];
                self.cursor += 1;
                Some(CompactPlaceStep::ListRest(from))
            }
            place_step_tag::BIT_SLICE => {
                let lo = self.extra[self.cursor];
                let hi = self.extra[self.cursor + 1];
                self.cursor += 2;
                Some(CompactPlaceStep::BitSlice { lo, hi })
            }
            place_step_tag::CASE_PAYLOAD => {
                let id = self.extra[self.cursor];
                self.cursor += 1;
                Some(CompactPlaceStep::CasePayload(id))
            }
            _ => {
                self.remaining = 0;
                None
            }
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for PlaceStepsIter<'_> {}

/// Iterator over `(CompactVariantTag, target_node)` for `CompactSwitchView::Enum`.
#[derive(Clone, Debug)]
pub struct CompactEnumCasesIter<'a> {
    raw: &'a [u32],
    cursor: usize,
    remaining: usize,
}

impl Iterator for CompactEnumCasesIter<'_> {
    type Item = (CompactVariantTag, u32);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 || self.cursor >= self.raw.len() {
            return None;
        }
        self.remaining -= 1;
        let kind = self.raw[self.cursor];
        self.cursor += 1;
        match kind {
            0 => {
                let sym = SymId(self.raw[self.cursor]);
                let target = self.raw[self.cursor + 1];
                self.cursor += 2;
                Some((CompactVariantTag::Named(sym), target))
            }
            1 => {
                let code = decode_i128(&self.raw[self.cursor..self.cursor + 4]);
                let target = self.raw[self.cursor + 4];
                self.cursor += 5;
                Some((CompactVariantTag::Discrete(code), target))
            }
            _ => {
                self.remaining = 0;
                None
            }
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for CompactEnumCasesIter<'_> {}

impl<'a> CompactSwitchView<'a> {
    /// Iterate error cases `(error_tag_sym, target)` when `self` is `Error`.
    pub fn error_cases(&self) -> Option<impl ExactSizeIterator<Item = (SymId, u32)> + 'a> {
        match *self {
            Self::Error { cases_raw, .. } => {
                Some(cases_raw.chunks_exact(2).map(|w| (SymId(w[0]), w[1])))
            }
            _ => None,
        }
    }

    /// Iterate enum cases when `self` is `Enum`.
    pub fn enum_cases(&self) -> Option<CompactEnumCasesIter<'a>> {
        match *self {
            Self::Enum {
                cases_raw,
                case_count,
                ..
            } => Some(CompactEnumCasesIter {
                raw: cases_raw,
                cursor: 0,
                remaining: case_count,
            }),
            _ => None,
        }
    }

    /// Iterate int interval cases when `self` is `Int`.
    pub fn int_cases(&self) -> Option<impl ExactSizeIterator<Item = CompactIntCase> + 'a> {
        match *self {
            Self::Int { cases_raw, .. } => {
                Some(cases_raw.chunks_exact(15).map(|w| CompactIntCase {
                    lo: if w[0] == 0 {
                        LowerPoint::NegInf
                    } else {
                        LowerPoint::Finite(decode_finite_int(&w[1..7]))
                    },
                    hi: if w[7] == 0 {
                        UpperPoint::PosInf
                    } else {
                        UpperPoint::Finite(decode_finite_int(&w[8..14]))
                    },
                    target: w[14],
                }))
            }
            _ => None,
        }
    }

    /// Iterate char interval cases when `self` is `Char`.
    pub fn char_cases(&self) -> Option<impl ExactSizeIterator<Item = CompactCharCase> + 'a> {
        match *self {
            Self::Char { cases_raw, .. } => {
                Some(cases_raw.chunks_exact(3).map(|w| CompactCharCase {
                    lo: char::from_u32(w[0]).unwrap_or('\0'),
                    hi: char::from_u32(w[1]).unwrap_or('\0'),
                    target: w[2],
                }))
            }
            _ => None,
        }
    }

    /// Iterate list-length interval cases when `self` is `ListLen`.
    pub fn list_len_cases(&self) -> Option<impl ExactSizeIterator<Item = CompactLenCase> + 'a> {
        match *self {
            Self::ListLen { cases_raw, .. } => {
                Some(cases_raw.chunks_exact(3).map(|w| CompactLenCase {
                    min: w[0],
                    max_inclusive: (w[1] != SENTINEL_U32).then_some(w[1]),
                    target: w[2],
                }))
            }
            _ => None,
        }
    }

    /// Iterate bit-slice interval cases when `self` is `BitSlice`.
    pub fn bit_slice_cases(
        &self,
    ) -> Option<impl ExactSizeIterator<Item = CompactBitCase<'a>> + 'a> {
        match *self {
            Self::BitSlice {
                width,
                words_per_bound,
                cases_raw,
                ..
            } => {
                let stride = words_per_bound * 2 + 1;
                Some(cases_raw.chunks_exact(stride).map(move |w| CompactBitCase {
                    width,
                    lo_words_u32: &w[0..words_per_bound],
                    hi_words_u32: &w[words_per_bound..words_per_bound * 2],
                    target: w[words_per_bound * 2],
                }))
            }
            _ => None,
        }
    }
}

/// Decode a `CompactBinding` slice from `bindings_raw` (pairs of `(name_sym, place_extra)`).
#[inline]
pub fn decode_bindings<'a>(
    bindings_raw: &'a [u32],
) -> impl ExactSizeIterator<Item = CompactBinding> + 'a {
    bindings_raw.chunks_exact(2).map(|w| CompactBinding {
        name: SymId(w[0]),
        place_extra: ExtraIdx(w[1]),
    })
}

/// Decode a `Place` encoded at `place_extra` inside `dag_extra`.
#[inline]
pub fn decode_place_steps<'a>(dag_extra: &'a [u32], place_extra: ExtraIdx) -> PlaceStepsIter<'a> {
    let base = place_extra.index();
    let count = dag_extra[base] as usize;
    PlaceStepsIter {
        extra: dag_extra,
        cursor: base + 1,
        remaining: count,
    }
}

/// Decode a [`CompactDagNode`] against `dag_extra`.
pub fn decode_dag_node<'a>(node: CompactDagNode, dag_extra: &'a [u32]) -> CompactDagNodeView<'a> {
    match node.tag {
        dag_tag::FAIL => CompactDagNodeView::Fail,
        dag_tag::LEAF => {
            let start = node.b as usize;
            let len = node.c as usize;
            CompactDagNodeView::Leaf {
                arm_index: node.a,
                bindings_raw: if len == 0 {
                    &[]
                } else {
                    &dag_extra[start..start + len * 2]
                },
            }
        }
        dag_tag::BIND => {
            let base = node.c as usize;
            let len = dag_extra[base] as usize;
            CompactDagNodeView::Bind {
                arm_index: node.a,
                next: node.b,
                bindings_raw: &dag_extra[base + 1..base + 1 + len * 2],
            }
        }
        dag_tag::GUARD_CHECK => {
            let base = node.b as usize;
            let on_pass = dag_extra[base];
            let on_fail = dag_extra[base + 1];
            let len = dag_extra[base + 2] as usize;
            CompactDagNodeView::GuardCheck {
                guard_id: node.a,
                on_pass,
                on_fail,
                bindings_raw: &dag_extra[base + 3..base + 3 + len * 2],
            }
        }
        dag_tag::SWITCH => {
            let place_extra = ExtraIdx(node.a);
            let base = node.b as usize;
            let default = (node.c != SENTINEL_U32).then_some(node.c);
            let kind = match node.flags {
                switch_tag::BOOL => CompactSwitchView::Bool {
                    on_false: dag_extra[base],
                    on_true: dag_extra[base + 1],
                },
                switch_tag::OPTIONAL => CompactSwitchView::Optional {
                    on_null: dag_extra[base],
                    on_present: dag_extra[base + 1],
                },
                switch_tag::ERROR => {
                    let on_ok = dag_extra[base];
                    let len = dag_extra[base + 1] as usize;
                    CompactSwitchView::Error {
                        on_ok,
                        cases_raw: &dag_extra[base + 2..base + 2 + len * 2],
                        default_err: default,
                    }
                }
                switch_tag::ENUM => {
                    let count = dag_extra[base] as usize;
                    let words = dag_extra[base + 1] as usize;
                    CompactSwitchView::Enum {
                        cases_raw: &dag_extra[base + 2..base + 2 + words],
                        case_count: count,
                        default,
                    }
                }
                switch_tag::INT => {
                    let count = dag_extra[base] as usize;
                    CompactSwitchView::Int {
                        cases_raw: &dag_extra[base + 1..base + 1 + count * 15],
                        default,
                    }
                }
                switch_tag::CHAR => {
                    let count = dag_extra[base] as usize;
                    CompactSwitchView::Char {
                        cases_raw: &dag_extra[base + 1..base + 1 + count * 3],
                        default,
                    }
                }
                switch_tag::LIST_LEN => {
                    let count = dag_extra[base] as usize;
                    CompactSwitchView::ListLen {
                        cases_raw: &dag_extra[base + 1..base + 1 + count * 3],
                        default,
                    }
                }
                switch_tag::BIT_SLICE => {
                    let lo = dag_extra[base];
                    let hi = dag_extra[base + 1];
                    let width = dag_extra[base + 2];
                    let words_per_bound = dag_extra[base + 3] as usize;
                    let count = dag_extra[base + 4] as usize;
                    let stride = words_per_bound * 2 + 1;
                    CompactSwitchView::BitSlice {
                        lo,
                        hi,
                        width,
                        words_per_bound,
                        cases_raw: &dag_extra[base + 5..base + 5 + count * stride],
                        default,
                    }
                }
                switch_tag::CASE => CompactSwitchView::Case {
                    id: dag_extra[base],
                    is_predicate: dag_extra[base + 1] != 0,
                    on_miss: dag_extra[base + 2],
                    on_hit: dag_extra[base + 3],
                },
                other => CompactSwitchView::Unknown(other),
            };
            CompactDagNodeView::Switch { place_extra, kind }
        }
        other => CompactDagNodeView::Unknown(other),
    }
}

// ============================================================================
// Owned `CompactMatchPlan` & zero-copy `CompactMatchPlanRef<'a>`
// ============================================================================

/// Function-local compiled Maranget decision DAG (`BodyIr.match_plans[idx]`).
/// Completely flat with zero `BTreeMap` or recursive heap trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactMatchPlan {
    pub scrutinee_ty: TypeRef,
    pub flags: MatchPlanFlags,
    pub dag_root: u32,
    pub dag_nodes: Vec<CompactDagNode>,
    pub dag_extra: Vec<u32>,
    pub list_views: Vec<CompactListViewOps>,
    pub case_views: Vec<CompactCaseViewOps>,
    pub view_calls: Vec<CompactViewCall>,
    pub unreachable_arms: Vec<u16>,
}

/// Zero-copy borrowed view of a [`CompactMatchPlan`] (either owned or `.flimg` `mmap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactMatchPlanRef<'a> {
    pub scrutinee_ty: TypeRef,
    pub flags: MatchPlanFlags,
    pub dag_root: u32,
    pub dag_nodes: &'a [CompactDagNode],
    pub dag_extra: &'a [u32],
    pub list_views: &'a [CompactListViewOps],
    pub case_views: &'a [CompactCaseViewOps],
    pub view_calls: &'a [CompactViewCall],
    pub unreachable_arms: &'a [u16],
}

impl<'a> CompactMatchPlanRef<'a> {
    #[inline]
    pub fn node_view(&self, node_idx: u32) -> CompactDagNodeView<'a> {
        decode_dag_node(self.dag_nodes[node_idx as usize], self.dag_extra)
    }

    #[inline]
    pub fn place_steps(&self, place_extra: ExtraIdx) -> PlaceStepsIter<'a> {
        decode_place_steps(self.dag_extra, place_extra)
    }

    pub fn to_owned(&self) -> CompactMatchPlan {
        CompactMatchPlan {
            scrutinee_ty: self.scrutinee_ty,
            flags: self.flags,
            dag_root: self.dag_root,
            dag_nodes: self.dag_nodes.to_vec(),
            dag_extra: self.dag_extra.to_vec(),
            list_views: self.list_views.to_vec(),
            case_views: self.case_views.to_vec(),
            view_calls: self.view_calls.to_vec(),
            unreachable_arms: self.unreachable_arms.to_vec(),
        }
    }
}

impl CompactMatchPlan {
    #[inline]
    pub fn as_ref(&self) -> CompactMatchPlanRef<'_> {
        CompactMatchPlanRef {
            scrutinee_ty: self.scrutinee_ty,
            flags: self.flags,
            dag_root: self.dag_root,
            dag_nodes: &self.dag_nodes,
            dag_extra: &self.dag_extra,
            list_views: &self.list_views,
            case_views: &self.case_views,
            view_calls: &self.view_calls,
            unreachable_arms: &self.unreachable_arms,
        }
    }

    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.dag_nodes.len() * std::mem::size_of::<CompactDagNode>()
            + self.dag_extra.len() * std::mem::size_of::<u32>()
            + self.list_views.len() * std::mem::size_of::<CompactListViewOps>()
            + self.case_views.len() * std::mem::size_of::<CompactCaseViewOps>()
            + self.view_calls.len() * std::mem::size_of::<CompactViewCall>()
            + self.unreachable_arms.len() * std::mem::size_of::<u16>()
    }

    /// Encode a [`Place`] into `self.dag_extra` using `intern_sym` to intern string names.
    pub fn encode_place(
        &mut self,
        place: &Place,
        intern_sym: &mut impl FnMut(&str) -> SymId,
    ) -> ExtraIdx {
        encode_place_into(&mut self.dag_extra, place, intern_sym)
    }

    /// Losslessly flatten a `pattern_automata::DecisionDag` into a flat [`CompactMatchPlan`].
    pub fn from_decision_dag(
        scrutinee_ty: TypeRef,
        flags: MatchPlanFlags,
        dag: &DecisionDag,
        unreachable_arms: &[usize],
        mut intern_sym: impl FnMut(&str) -> SymId,
    ) -> Self {
        let mut dag_nodes = Vec::with_capacity(dag.nodes.len());
        let mut dag_extra = Vec::new();

        for node in &dag.nodes {
            let compact = match node {
                DagNode::Fail => CompactDagNode::fail(),
                DagNode::Leaf {
                    arm_index,
                    bindings,
                } => {
                    let b_idx = encode_bindings_inline(&mut dag_extra, bindings, &mut intern_sym);
                    CompactDagNode::leaf(*arm_index as u32, b_idx, bindings.len() as u32)
                }
                DagNode::Bind {
                    arm_index,
                    bindings,
                    next,
                } => {
                    let b_idx = encode_bindings_with_len(&mut dag_extra, bindings, &mut intern_sym);
                    CompactDagNode::bind(*arm_index as u32, next.0 as u32, b_idx)
                }
                DagNode::GuardCheck {
                    guard_id,
                    bindings,
                    on_pass,
                    on_fail,
                } => {
                    let mut pairs = Vec::with_capacity(bindings.len());
                    for b in bindings {
                        let sym = intern_sym(&b.name);
                        let p = encode_place_into(&mut dag_extra, &b.place, &mut intern_sym);
                        pairs.push((sym, p));
                    }
                    let idx = ExtraIdx::from_usize(dag_extra.len());
                    dag_extra.push(on_pass.0 as u32);
                    dag_extra.push(on_fail.0 as u32);
                    dag_extra.push(pairs.len() as u32);
                    for (sym, p) in pairs {
                        dag_extra.push(sym.0);
                        dag_extra.push(p.0);
                    }
                    CompactDagNode::guard_check(*guard_id as u32, idx)
                }
                DagNode::Switch { place, kind } => {
                    let place_extra = encode_place_into(&mut dag_extra, place, &mut intern_sym);
                    let (sw_tag, cases_extra, default_raw) =
                        encode_switch_kind(&mut dag_extra, kind, &mut intern_sym);
                    CompactDagNode::switch(sw_tag, place_extra, cases_extra, default_raw)
                }
            };
            dag_nodes.push(compact);
        }

        Self {
            scrutinee_ty,
            flags,
            dag_root: dag.root.0 as u32,
            dag_nodes,
            dag_extra,
            list_views: Vec::new(),
            case_views: Vec::new(),
            view_calls: Vec::new(),
            unreachable_arms: unreachable_arms
                .iter()
                .map(|&a| u16::try_from(a).expect("match arm index exceeds u16::MAX"))
                .collect(),
        }
    }
}

// ============================================================================
// Internal encoding helpers for `CompactMatchPlan`
// ============================================================================

fn encode_i128(extra: &mut Vec<u32>, value: i128) {
    let bits = value as u128;
    extra.push(bits as u32);
    extra.push((bits >> 32) as u32);
    extra.push((bits >> 64) as u32);
    extra.push((bits >> 96) as u32);
}

fn decode_i128(words: &[u32]) -> i128 {
    let bits = (words[0] as u128)
        | ((words[1] as u128) << 32)
        | ((words[2] as u128) << 64)
        | ((words[3] as u128) << 96);
    bits as i128
}

fn encode_finite_int(extra: &mut Vec<u32>, v: FiniteInt) {
    let hi = v.high as u64;
    extra.push(hi as u32);
    extra.push((hi >> 32) as u32);
    extra.push(v.low as u32);
    extra.push((v.low >> 32) as u32);
    extra.push((v.low >> 64) as u32);
    extra.push((v.low >> 96) as u32);
}

fn decode_finite_int(w: &[u32]) -> FiniteInt {
    let high = ((w[0] as u64) | ((w[1] as u64) << 32)) as i64;
    let low =
        (w[2] as u128) | ((w[3] as u128) << 32) | ((w[4] as u128) << 64) | ((w[5] as u128) << 96);
    FiniteInt { high, low }
}

fn encode_place_into(
    extra: &mut Vec<u32>,
    place: &Place,
    intern_sym: &mut impl FnMut(&str) -> SymId,
) -> ExtraIdx {
    let idx = ExtraIdx::from_usize(extra.len());
    extra.push(place.steps.len() as u32);
    for step in &place.steps {
        match step {
            PlaceStep::TupleField(i) => {
                extra.push(place_step_tag::TUPLE_FIELD);
                extra.push(*i as u32);
            }
            PlaceStep::RecordField(name) => {
                let sym = intern_sym(name);
                extra.push(place_step_tag::RECORD_FIELD);
                extra.push(sym.0);
            }
            PlaceStep::OptionalInner => extra.push(place_step_tag::OPTIONAL_INNER),
            PlaceStep::ErrorOkInner => extra.push(place_step_tag::ERROR_OK_INNER),
            PlaceStep::ErrorErrInner => extra.push(place_step_tag::ERROR_ERR_INNER),
            PlaceStep::VariantTupleField { tag, index } => match tag {
                VariantTag::Named(name) => {
                    let sym = intern_sym(name);
                    extra.push(place_step_tag::VARIANT_TUPLE_NAMED);
                    extra.push(sym.0);
                    extra.push(*index as u32);
                }
                VariantTag::Discrete(code) => {
                    extra.push(place_step_tag::VARIANT_TUPLE_DISCRETE);
                    encode_i128(extra, *code);
                    extra.push(*index as u32);
                }
            },
            PlaceStep::VariantRecordField { tag, field } => {
                let field_sym = intern_sym(field);
                match tag {
                    VariantTag::Named(name) => {
                        let tag_sym = intern_sym(name);
                        extra.push(place_step_tag::VARIANT_RECORD_NAMED);
                        extra.push(tag_sym.0);
                        extra.push(field_sym.0);
                    }
                    VariantTag::Discrete(code) => {
                        extra.push(place_step_tag::VARIANT_RECORD_DISCRETE);
                        encode_i128(extra, *code);
                        extra.push(field_sym.0);
                    }
                }
            }
            PlaceStep::ListElem(i) => {
                extra.push(place_step_tag::LIST_ELEM);
                extra.push(*i as u32);
            }
            PlaceStep::ListRest(from) => {
                extra.push(place_step_tag::LIST_REST);
                extra.push(*from as u32);
            }
            PlaceStep::BitSlice { lo, hi, .. } => {
                extra.push(place_step_tag::BIT_SLICE);
                extra.push(*lo);
                extra.push(*hi);
            }
            PlaceStep::CasePayload(id) => {
                extra.push(place_step_tag::CASE_PAYLOAD);
                extra.push(*id);
            }
        }
    }
    idx
}

fn encode_bindings_inline(
    extra: &mut Vec<u32>,
    bindings: &[pattern_automata::Binding],
    intern_sym: &mut impl FnMut(&str) -> SymId,
) -> ExtraIdx {
    if bindings.is_empty() {
        return ExtraIdx(0);
    }
    let mut pairs = Vec::with_capacity(bindings.len());
    for b in bindings {
        let sym = intern_sym(&b.name);
        let p = encode_place_into(extra, &b.place, intern_sym);
        pairs.push((sym, p));
    }
    let idx = ExtraIdx::from_usize(extra.len());
    for (sym, p) in pairs {
        extra.push(sym.0);
        extra.push(p.0);
    }
    idx
}

fn encode_bindings_with_len(
    extra: &mut Vec<u32>,
    bindings: &[pattern_automata::Binding],
    intern_sym: &mut impl FnMut(&str) -> SymId,
) -> ExtraIdx {
    let mut pairs = Vec::with_capacity(bindings.len());
    for b in bindings {
        let sym = intern_sym(&b.name);
        let p = encode_place_into(extra, &b.place, intern_sym);
        pairs.push((sym, p));
    }
    let idx = ExtraIdx::from_usize(extra.len());
    extra.push(pairs.len() as u32);
    for (sym, p) in pairs {
        extra.push(sym.0);
        extra.push(p.0);
    }
    idx
}

fn encode_bit_value_words(extra: &mut Vec<u32>, value: &BitValue, words_u32: usize) {
    let words64 = value.words();
    for i in 0..words_u32 {
        let w64 = words64.get(i / 2).copied().unwrap_or(0);
        let word = if i % 2 == 0 {
            w64 as u32
        } else {
            (w64 >> 32) as u32
        };
        extra.push(word);
    }
}

fn encode_switch_kind(
    extra: &mut Vec<u32>,
    kind: &SwitchKind,
    intern_sym: &mut impl FnMut(&str) -> SymId,
) -> (u8, ExtraIdx, u32) {
    match kind {
        SwitchKind::Bool { on_false, on_true } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(on_false.0 as u32);
            extra.push(on_true.0 as u32);
            (switch_tag::BOOL, idx, SENTINEL_U32)
        }
        SwitchKind::Optional {
            on_null,
            on_present,
        } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(on_null.0 as u32);
            extra.push(on_present.0 as u32);
            (switch_tag::OPTIONAL, idx, SENTINEL_U32)
        }
        SwitchKind::Error {
            on_ok,
            cases,
            default_err,
        } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(on_ok.0 as u32);
            extra.push(cases.len() as u32);
            for (tag, target) in cases {
                let sym = intern_sym(tag.name());
                extra.push(sym.0);
                extra.push(target.0 as u32);
            }
            (
                switch_tag::ERROR,
                idx,
                default_err.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::Enum { cases, default } => {
            let mut body = Vec::new();
            for (tag, target) in cases {
                match tag {
                    VariantTag::Named(name) => {
                        let sym = intern_sym(name);
                        body.push(0);
                        body.push(sym.0);
                        body.push(target.0 as u32);
                    }
                    VariantTag::Discrete(code) => {
                        body.push(1);
                        encode_i128(&mut body, *code);
                        body.push(target.0 as u32);
                    }
                }
            }
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(cases.len() as u32);
            extra.push(body.len() as u32);
            extra.extend_from_slice(&body);
            (
                switch_tag::ENUM,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::Int { cases, default } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(cases.len() as u32);
            for &(IntInterval { lo, hi }, target) in cases {
                match lo {
                    LowerPoint::NegInf => extra.extend_from_slice(&[0; 7]),
                    LowerPoint::Finite(v) => {
                        extra.push(1);
                        encode_finite_int(extra, v);
                    }
                }
                match hi {
                    UpperPoint::PosInf => extra.extend_from_slice(&[0; 7]),
                    UpperPoint::Finite(v) => {
                        extra.push(1);
                        encode_finite_int(extra, v);
                    }
                }
                extra.push(target.0 as u32);
            }
            (
                switch_tag::INT,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::Char { cases, default } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(cases.len() as u32);
            for &(CharInterval { lo, hi }, target) in cases {
                extra.push(lo as u32);
                extra.push(hi as u32);
                extra.push(target.0 as u32);
            }
            (
                switch_tag::CHAR,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::Float { cases, default } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(cases.len() as u32);
            for (interval, target) in cases {
                match interval.lo {
                    None => extra.extend_from_slice(&[0, 0, 0]),
                    Some(b) => {
                        let bits = b.value.to_bits();
                        extra.push(if b.inclusive { 2 } else { 1 });
                        extra.push(bits as u32);
                        extra.push((bits >> 32) as u32);
                    }
                }
                match interval.hi {
                    None => extra.extend_from_slice(&[0, 0, 0]),
                    Some(b) => {
                        let bits = b.value.to_bits();
                        extra.push(if b.inclusive { 2 } else { 1 });
                        extra.push(bits as u32);
                        extra.push((bits >> 32) as u32);
                    }
                }
                extra.push(target.0 as u32);
            }
            (
                switch_tag::FLOAT,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::Str { cases, default } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(cases.len() as u32);
            for (s, target) in cases {
                let sym = intern_sym(s);
                extra.push(sym.0);
                extra.push(target.0 as u32);
            }
            (
                switch_tag::STR,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::Symbol { cases, default } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(cases.len() as u32);
            for (s, target) in cases {
                let sym = intern_sym(s);
                extra.push(sym.0);
                extra.push(target.0 as u32);
            }
            (
                switch_tag::SYMBOL,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::ListLen { cases, default } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(cases.len() as u32);
            for &(LenInterval { min, max_inclusive }, target) in cases {
                extra.push(min as u32);
                extra.push(max_inclusive.map_or(SENTINEL_U32, |m| m as u32));
                extra.push(target.0 as u32);
            }
            (
                switch_tag::LIST_LEN,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::BitSlice {
            lo,
            hi,
            cases,
            default,
        } => {
            let width = hi.saturating_sub(*lo);
            let words_per_bound = (width as usize).div_ceil(32);
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(*lo);
            extra.push(*hi);
            extra.push(width);
            extra.push(words_per_bound as u32);
            extra.push(cases.len() as u32);
            for (BitInterval { lo: blo, hi: bhi }, target) in cases {
                encode_bit_value_words(extra, blo, words_per_bound);
                encode_bit_value_words(extra, bhi, words_per_bound);
                extra.push(target.0 as u32);
            }
            (
                switch_tag::BIT_SLICE,
                idx,
                default.map_or(SENTINEL_U32, |d| d.0 as u32),
            )
        }
        SwitchKind::Case {
            id,
            is_predicate,
            on_miss,
            on_hit,
        } => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(*id);
            extra.push(*is_predicate as u32);
            extra.push(on_miss.0 as u32);
            extra.push(on_hit.0 as u32);
            (switch_tag::CASE, idx, SENTINEL_U32)
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<CompactDagNode>() == 16);
    assert!(std::mem::size_of::<CompactListViewOps>() == 36);
    assert!(std::mem::size_of::<CompactCaseViewOps>() == 24);
    assert!(std::mem::size_of::<CompactViewCall>() == 20);
};
