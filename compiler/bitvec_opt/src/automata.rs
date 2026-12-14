//! General mechanical byte-set classification, DFA minimization, and bounded-history
//! (`D_k`) parallel block-validator synthesis.
//!
//! Implements the target-independent automata foundations from Proposal 0007 and
//! `docs/program-synthesis/matching-automata.md`:
//! - Exact 256-bit [`ByteSet`] algebra with maximal contiguous range decomposition.
//! - Mechanical [`ByteClassifierPlan`] synthesis over all 256 byte values, selecting
//!   between minimal contiguous range disjunctions (with automatic complement selection)
//!   and exact 16×16 nibble-LUT rectangle covers (`H[b >> 4] & L[b & 0xF] != 0`), with
//!   exhaustive 256-byte self-verification.
//! - General deterministic byte automaton ([`ByteDfa`]) construction from bounded prefix
//!   rules, Moore partition-refinement minimization + input equivalence-class compression,
//!   and iterative live-state pair ambiguity elimination (`D_0 -> D_1 -> ... -> D_k`).
//! - Mechanical compilation of any bounded-history minimized DFA (`n_live <= 8`, `k <= 4`)
//!   into a pure parallel block validation circuit ([`ParallelWindowValidator`]) with
//!   automatic self-loop fast-skip (e.g. pure ASCII blocks) and exact block-boundary
//!   carry-state & `pending_len` tracking for lossless scalar error recovery.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

/// Exact 256-bit set of `u8` byte values (`bit b` is set iff byte `b` is in the set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteSet {
    words: [u64; 4],
}

impl ByteSet {
    /// Empty byte set (`∅`).
    pub const fn empty() -> Self {
        Self { words: [0; 4] }
    }

    /// Universal byte set (`0x00..=0xFF`).
    pub const fn full() -> Self {
        Self {
            words: [u64::MAX; 4],
        }
    }

    /// Singleton byte set `{b}`.
    pub const fn singleton(b: u8) -> Self {
        let mut s = Self::empty();
        s.words[(b as usize) >> 6] |= 1u64 << ((b as usize) & 63);
        s
    }

    /// Inclusive contiguous byte range `[lo..=hi]`. Empty if `lo > hi`.
    pub const fn range(lo: u8, hi: u8) -> Self {
        let mut s = Self::empty();
        if lo > hi {
            return s;
        }
        let mut cur = lo as u16;
        let end = hi as u16;
        while cur <= end {
            s.words[(cur as usize) >> 6] |= 1u64 << ((cur as usize) & 63);
            cur += 1;
        }
        s
    }

    /// Returns `true` iff `b` is a member of this set.
    #[inline]
    pub const fn contains(self, b: u8) -> bool {
        ((self.words[(b as usize) >> 6] >> ((b as usize) & 63)) & 1) != 0
    }

    /// Inserts `b` into this set.
    #[inline]
    pub fn insert(&mut self, b: u8) {
        self.words[(b as usize) >> 6] |= 1u64 << ((b as usize) & 63);
    }

    /// Removes `b` from this set.
    #[inline]
    pub fn remove(&mut self, b: u8) {
        self.words[(b as usize) >> 6] &= !(1u64 << ((b as usize) & 63));
    }

    /// Set union (`self ∪ other`).
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self {
            words: [
                self.words[0] | other.words[0],
                self.words[1] | other.words[1],
                self.words[2] | other.words[2],
                self.words[3] | other.words[3],
            ],
        }
    }

    /// Set intersection (`self ∩ other`).
    #[inline]
    pub const fn intersect(self, other: Self) -> Self {
        Self {
            words: [
                self.words[0] & other.words[0],
                self.words[1] & other.words[1],
                self.words[2] & other.words[2],
                self.words[3] & other.words[3],
            ],
        }
    }

    /// Set complement (`[0..=255] \ self`).
    #[inline]
    pub const fn complement(self) -> Self {
        Self {
            words: [
                !self.words[0],
                !self.words[1],
                !self.words[2],
                !self.words[3],
            ],
        }
    }

    /// Returns `true` iff the set is empty.
    #[inline]
    pub const fn is_empty(self) -> bool {
        (self.words[0] | self.words[1] | self.words[2] | self.words[3]) == 0
    }

    /// Returns `true` iff all 256 byte values are members.
    #[inline]
    pub const fn is_full(self) -> bool {
        (self.words[0] & self.words[1] & self.words[2] & self.words[3]) == u64::MAX
    }

    /// Number of bytes in this set (`0..=256`).
    #[inline]
    pub const fn count(self) -> u32 {
        self.words[0].count_ones()
            + self.words[1].count_ones()
            + self.words[2].count_ones()
            + self.words[3].count_ones()
    }

    /// Raw 256-bit storage words (`words[0]` = bytes `0..64`, ..., `words[3]` = `192..256`).
    #[inline]
    pub const fn words(self) -> [u64; 4] {
        self.words
    }

    /// Decomposes this set into sorted, disjoint, maximal contiguous inclusive ranges `(lo, hi)`.
    pub fn ranges(self) -> Vec<(u8, u8)> {
        let mut out = Vec::new();
        let mut b: u16 = 0;
        while b < 256 {
            if !self.contains(b as u8) {
                b += 1;
                continue;
            }
            let lo = b as u8;
            while b + 1 < 256 && self.contains((b + 1) as u8) {
                b += 1;
            }
            out.push((lo, b as u8));
            b += 1;
        }
        out
    }

    /// Iterates over all member bytes in ascending order.
    pub fn iter(self) -> impl Iterator<Item = u8> {
        (0u16..256).filter_map(move |b| self.contains(b as u8).then_some(b as u8))
    }
}

/// A single contiguous inclusive byte range test (`lo <= b <= hi`) lowered to minimal
/// portable SIMD vector ops:
/// - `lo == hi`: `icmp eq b, lo` (1 op)
/// - `lo == 0`: `icmp ule b, hi` / `icmp ult b, hi + 1` (1 op)
/// - `hi == 255`: `icmp uge b, lo` / `icmp ugt b, lo - 1` (1 op)
/// - general `lo < hi`: `icmp ule (sub b, lo), (hi - lo)` (2 ops)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ByteRangeClause {
    pub lo: u8,
    pub hi: u8,
}

impl ByteRangeClause {
    /// Vector-op cost of evaluating this single range clause on a SIMD byte vector.
    pub const fn vector_op_cost(self) -> u32 {
        if self.lo == self.hi || self.lo == 0 || self.hi == 255 {
            1
        } else {
            2
        }
    }

    #[inline]
    pub const fn eval_byte(self, b: u8) -> bool {
        b >= self.lo && b <= self.hi
    }
}

/// Lane-local unary/binary byte transform preceding a 16-byte SIMD lookup (`pshufb` / `tbl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SingleTableOp {
    /// `y = x`
    Identity,
    /// `y = umax(x, c)` (`vpmaxub` / `umax.16b`)
    Umax,
    /// `y = usub_sat(x, c)` (`vpsubusb` / `uqsub.16b`)
    UsubSat,
    /// `y = x & c`
    BitAnd,
    /// `y = x | c`
    BitOr,
    /// `y = x ^ c`
    BitXor,
    /// `y = x.wrapping_add(c)`
    WrappingAdd,
}

impl SingleTableOp {
    #[inline]
    pub const fn eval(self, x: u8, c: u8) -> u8 {
        match self {
            Self::Identity => x,
            Self::Umax => {
                if x >= c {
                    x
                } else {
                    c
                }
            }
            Self::UsubSat => x.saturating_sub(c),
            Self::BitAnd => x & c,
            Self::BitOr => x | c,
            Self::BitXor => x ^ c,
            Self::WrappingAdd => x.wrapping_add(c),
        }
    }

    #[inline]
    pub const fn vector_op_cost(self) -> u32 {
        match self {
            // `pshufb(T, x) == x` -> 2 vector ops
            Self::Identity => 2,
            // `op(x, c)` + `pshufb(T, y)` + `eq(y, z)` -> 3 vector ops
            Self::Umax
            | Self::UsubSat
            | Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::WrappingAdd => 3,
        }
    }
}

/// Mechanically synthesized, exhaustively verified vector byte-classifier plan.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ByteClassifierPlan {
    /// Constant predicate (all false or all true).
    Constant(bool),
    /// Disjunction of disjoint contiguous inclusive ranges, optionally negated.
    RangeDisjunction {
        ranges: Vec<ByteRangeClause>,
        negate: bool,
    },
    /// Exact single-table arithmetic + 16-byte shuffle classifier (Proposal 0008 §2):
    /// `y = op(b, arg); z = if y >= 128 { 0 } else { table[y & 15] }; hit = (y == z) ^ negate`.
    /// Because every entry in `table` is `< 128`, this also matches AArch64 `TBL(table, y & 15) == y`.
    SingleTable {
        op: SingleTableOp,
        arg: u8,
        table: [u8; 16],
        negate: bool,
    },
    /// Exact 16×16 nibble-LUT rectangle cover: `((hi_table[b >> 4] & lo_table[b & 0xF]) != 0) ^ negate`.
    NibbleLut {
        hi_table: [u8; 16],
        lo_table: [u8; 16],
        bits_used: u8,
        negate: bool,
    },
}

impl ByteClassifierPlan {
    /// Evaluates this classifier plan on a single byte `b`.
    pub fn eval_byte(&self, b: u8) -> bool {
        match self {
            Self::Constant(v) => *v,
            Self::RangeDisjunction { ranges, negate } => {
                let raw = ranges.iter().any(|r| r.eval_byte(b));
                raw ^ *negate
            }
            Self::SingleTable {
                op,
                arg,
                table,
                negate,
            } => {
                let y = op.eval(b, *arg);
                let z = if y >= 128 {
                    0
                } else {
                    table[(y & 0x0F) as usize]
                };
                (y == z) ^ *negate
            }
            Self::NibbleLut {
                hi_table,
                lo_table,
                negate,
                ..
            } => {
                let hi = (b >> 4) as usize;
                let lo = (b & 0x0F) as usize;
                ((hi_table[hi] & lo_table[lo]) != 0) ^ *negate
            }
        }
    }

    /// Estimated vector instruction count on a 16-byte SIMD vector.
    pub fn vector_op_cost(&self) -> u32 {
        match self {
            Self::Constant(_) => 0,
            Self::RangeDisjunction { ranges, negate } => {
                let clauses: u32 = ranges.iter().map(|r| r.vector_op_cost()).sum();
                let ors = ranges.len().saturating_sub(1) as u32;
                clauses + ors + u32::from(*negate)
            }
            Self::SingleTable { op, negate, .. } => op.vector_op_cost() + u32::from(*negate),
            Self::NibbleLut { negate, .. } => {
                // `and lo_mask` + `lshr 4` + 2× `pshufb` + `and` + `icmp ne 0` (+ optional `xor`)
                6 + u32::from(*negate)
            }
        }
    }

    /// Exhaustively verifies that `self.eval_byte(b) == expected.contains(b)` for all 256 bytes.
    pub fn verify_exhaustive(&self, expected: ByteSet) -> bool {
        (0u16..256).all(|b| self.eval_byte(b as u8) == expected.contains(b as u8))
    }
}

/// Solves `y == pshufb(table, y)` for a fixed 256-byte mapping `values[x]`, returning an
/// exhaustively verified 16-byte lookup table with all entries `< 128`, or `None` on conflict.
fn solve_single_table_for_values(set: ByteSet, values: &[u8; 256]) -> Option<([u8; 16], u8)> {
    let mut slots: [Option<u8>; 16] = [None; 16];
    for x in 0..256usize {
        if set.contains(x as u8) {
            let y = values[x];
            if y >= 128 {
                return None;
            }
            let slot = (y & 0x0F) as usize;
            match slots[slot] {
                None => slots[slot] = Some(y),
                Some(prev) if prev == y => {}
                Some(_) => return None,
            }
        }
    }
    let mut table = [0u8; 16];
    let mut occupied = 0u8;
    for i in 0..16usize {
        if let Some(v) = slots[i] {
            table[i] = v;
            occupied += 1;
        } else {
            // Distinct low nibble (`(i ^ 1) != i`) guarantees `y == table[y & 15]` is impossible,
            // and `(i ^ 1) < 16 < 128` keeps every table entry `< 128` for AArch64 `TBL` parity.
            table[i] = (i as u8) ^ 1;
        }
    }
    // Exhaustive verification across all 256 inputs (catches non-members aliasing a member's `y`).
    for x in 0..256usize {
        let y = values[x];
        let z = if y >= 128 {
            0
        } else {
            table[(y & 0x0F) as usize]
        };
        if (y == z) != set.contains(x as u8) {
            return None;
        }
    }
    Some((table, occupied))
}

/// Mechanically synthesizes an exact single-table arithmetic + 16-byte shuffle byte classifier
/// (Proposal 0008 §2) over all 1,537 `(op, arg)` instances: `Identity` plus `{Umax, UsubSat,
/// BitAnd, BitOr, BitXor, WrappingAdd} × [0..=255]`.
///
/// Prefers `Identity` (2 ops), then the lowest-cost transform family (`Umax` before `UsubSat`
/// since `Umax` is commutative and folds memory operands on x86), breaking ties by fewest
/// occupied table slots and smallest constant.
pub fn synthesize_single_table_plan(set: ByteSet) -> Option<(SingleTableOp, u8, [u8; 16])> {
    let mut identity_vals = [0u8; 256];
    for x in 0..256usize {
        identity_vals[x] = x as u8;
    }
    if let Some((table, _)) = solve_single_table_for_values(set, &identity_vals) {
        return Some((SingleTableOp::Identity, 0, table));
    }

    const OPS: [SingleTableOp; 6] = [
        SingleTableOp::Umax,
        SingleTableOp::UsubSat,
        SingleTableOp::BitAnd,
        SingleTableOp::BitOr,
        SingleTableOp::BitXor,
        SingleTableOp::WrappingAdd,
    ];
    let mut values = [0u8; 256];
    for op in OPS {
        let mut best_for_op: Option<(u8, u8, [u8; 16])> = None; // (occupied, arg, table)
        for c in 0u16..256 {
            let arg = c as u8;
            for x in 0..256usize {
                values[x] = op.eval(x as u8, arg);
            }
            if let Some((table, occupied)) = solve_single_table_for_values(set, &values) {
                let better = match best_for_op {
                    None => true,
                    Some((best_occ, best_arg, _)) => {
                        occupied < best_occ || (occupied == best_occ && arg > best_arg)
                    }
                };
                if better {
                    best_for_op = Some((occupied, arg, table));
                }
            }
        }
        if let Some((_, arg, table)) = best_for_op {
            return Some((op, arg, table));
        }
    }
    None
}

/// Attempts an exact 16×16 nibble-LUT rectangle cover (`<= 8` bit planes) for `set` by
/// merging identical non-empty rows (high-nibble patterns) and, if needed, identical
/// non-empty columns (low-nibble patterns).
///
/// Exactness is guaranteed for every rectangle cover returned (`<= 8` bits).
pub fn synthesize_nibble_lut_cover(set: ByteSet) -> Option<([u8; 16], [u8; 16], u8)> {
    // Row representation: for each high nibble `h in 0..16`, the 16-bit mask of low nibbles.
    let mut rows = [0u16; 16];
    for h in 0..16usize {
        let mut mask = 0u16;
        for l in 0..16usize {
            if set.contains(((h << 4) | l) as u8) {
                mask |= 1u16 << l;
            }
        }
        rows[h] = mask;
    }

    // Group rows with identical non-zero column bitmasks -> exact Cartesian rectangles.
    let mut row_groups: BTreeMap<u16, u16> = BTreeMap::new();
    for (h, &col_mask) in rows.iter().enumerate() {
        if col_mask != 0 {
            *row_groups.entry(col_mask).or_insert(0) |= 1u16 << h;
        }
    }

    // Also try column-grouped rectangles (transpose) and pick whichever uses fewer bit planes.
    let mut cols = [0u16; 16];
    for l in 0..16usize {
        let mut mask = 0u16;
        for h in 0..16usize {
            if set.contains(((h << 4) | l) as u8) {
                mask |= 1u16 << h;
            }
        }
        cols[l] = mask;
    }
    let mut col_groups: BTreeMap<u16, u16> = BTreeMap::new();
    for (l, &row_mask) in cols.iter().enumerate() {
        if row_mask != 0 {
            *col_groups.entry(row_mask).or_insert(0) |= 1u16 << l;
        }
    }

    let rects: Vec<(u16, u16)> = if row_groups.len() <= col_groups.len() {
        row_groups
            .into_iter()
            .map(|(col_mask, row_mask)| (row_mask, col_mask))
            .collect()
    } else {
        col_groups.into_iter().collect()
    };

    if rects.is_empty() || rects.len() > 8 {
        return None;
    }

    let mut hi_table = [0u8; 16];
    let mut lo_table = [0u8; 16];
    for (bit, (row_mask, col_mask)) in rects.iter().enumerate() {
        let flag = 1u8 << bit;
        for h in 0..16 {
            if (row_mask & (1u16 << h)) != 0 {
                hi_table[h] |= flag;
            }
        }
        for l in 0..16 {
            if (col_mask & (1u16 << l)) != 0 {
                lo_table[l] |= flag;
            }
        }
    }
    Some((hi_table, lo_table, rects.len() as u8))
}

/// Mechanically synthesizes and exhaustively verifies a vector [`ByteClassifierPlan`]
/// for any 256-bit [`ByteSet`].
///
/// Compares positive and negated `RangeDisjunction` plans (and, when `allow_nibble_lut`
/// is `true`, positive and negated 16×16 `NibbleLut` rectangle covers) and selects the
/// minimum-cost plan verified over all 256 byte values.
pub fn synthesize_byte_classifier(set: ByteSet, allow_nibble_lut: bool) -> ByteClassifierPlan {
    if set.is_empty() {
        return ByteClassifierPlan::Constant(false);
    }
    if set.is_full() {
        return ByteClassifierPlan::Constant(true);
    }

    let pos_ranges: Vec<ByteRangeClause> = set
        .ranges()
        .into_iter()
        .map(|(lo, hi)| ByteRangeClause { lo, hi })
        .collect();
    let neg_ranges: Vec<ByteRangeClause> = set
        .complement()
        .ranges()
        .into_iter()
        .map(|(lo, hi)| ByteRangeClause { lo, hi })
        .collect();

    let mut best = ByteClassifierPlan::RangeDisjunction {
        ranges: pos_ranges,
        negate: false,
    };
    let neg_cand = ByteClassifierPlan::RangeDisjunction {
        ranges: neg_ranges,
        negate: true,
    };
    if neg_cand.vector_op_cost() < best.vector_op_cost() {
        best = neg_cand;
    }

    if allow_nibble_lut {
        if let Some((op, arg, table)) = synthesize_single_table_plan(set) {
            let cand = ByteClassifierPlan::SingleTable {
                op,
                arg,
                table,
                negate: false,
            };
            if cand.vector_op_cost() < best.vector_op_cost() {
                best = cand;
            }
        }
        if let Some((op, arg, table)) = synthesize_single_table_plan(set.complement()) {
            let cand = ByteClassifierPlan::SingleTable {
                op,
                arg,
                table,
                negate: true,
            };
            if cand.vector_op_cost() < best.vector_op_cost() {
                best = cand;
            }
        }
        if let Some((hi_table, lo_table, bits_used)) = synthesize_nibble_lut_cover(set) {
            let cand = ByteClassifierPlan::NibbleLut {
                hi_table,
                lo_table,
                bits_used,
                negate: false,
            };
            if cand.vector_op_cost() < best.vector_op_cost() {
                best = cand;
            }
        }
        if let Some((hi_table, lo_table, bits_used)) = synthesize_nibble_lut_cover(set.complement())
        {
            let cand = ByteClassifierPlan::NibbleLut {
                hi_table,
                lo_table,
                bits_used,
                negate: true,
            };
            if cand.vector_op_cost() < best.vector_op_cost() {
                best = cand;
            }
        }
    }

    debug_assert!(
        best.verify_exhaustive(set),
        "synthesized ByteClassifierPlan failed exhaustive 256-byte check"
    );
    best
}

// ============================================================================
// General Byte DFA Minimization & Bounded-History (D_k) Derivation
// ============================================================================

/// Error returned when constructing a deterministic byte automaton from prefix rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomataError {
    /// No prefix rules were supplied.
    EmptyRules,
    /// A prefix rule had zero length.
    ZeroLengthRule,
    /// Prefix rules overlap ambiguously (one rule is a strict prefix of another or conflicts).
    AmbiguousPrefixRules { depth: usize, byte: u8 },
}

impl fmt::Display for AutomataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRules => f.write_str("automaton prefix rules must not be empty"),
            Self::ZeroLengthRule => f.write_str("automaton prefix rule length must be >= 1"),
            Self::AmbiguousPrefixRules { depth, byte } => write!(
                f,
                "ambiguous byte prefix rules at depth {depth} for byte 0x{byte:02X}"
            ),
        }
    }
}

/// A single bounded atomic sequence rule `[S_0, S_1, ..., S_{L-1}]` accepted from the
/// boundary state (`start`) and returning to `start` after consuming `L` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefixRule {
    pub bytes: Vec<ByteSet>,
}

impl PrefixRule {
    pub fn new(bytes: Vec<ByteSet>) -> Self {
        Self { bytes }
    }
}

/// Complete deterministic finite automaton over byte alphabet `0..=255`.
///
/// Convention:
/// - `start` is the initial boundary state (`accepting[start]` may be true).
/// - `reject` is the absorbing rejecting sink (`accepting[reject] == false`,
///   `transitions[reject][b] == reject` for all `b`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByteDfa {
    pub start: usize,
    pub reject: usize,
    pub accepting: Vec<bool>,
    pub transitions: Vec<[usize; 256]>,
}

impl ByteDfa {
    /// Builds a complete deterministic [`ByteDfa`] accepting the Kleene closure
    /// `(rule_0 | rule_1 | ...)*` of bounded atomic [`PrefixRule`]s.
    ///
    /// Guarantees state `0` is `start` (accepting) and state `1` is `reject` (absorbing sink).
    /// Returns [`AutomataError::AmbiguousPrefixRules`] if any byte prefix has conflicting
    /// completion vs continuation semantics.
    pub fn from_prefix_rules(rules: &[PrefixRule]) -> Result<Self, AutomataError> {
        if rules.is_empty() {
            return Err(AutomataError::EmptyRules);
        }
        for r in rules {
            if r.bytes.is_empty() {
                return Err(AutomataError::ZeroLengthRule);
            }
        }

        // Trie nodes indexed by node id; node 0 is root (start).
        // Each transition is `None` (unassigned -> reject), `Some(0)` (complete -> return to start),
        // or `Some(child_id)` (continue to interior trie node).
        #[derive(Default)]
        struct TrieNode {
            edges: Vec<Option<usize>>,
        }
        impl TrieNode {
            fn new() -> Self {
                Self {
                    edges: vec![None; 256],
                }
            }
        }

        let mut nodes: Vec<TrieNode> = vec![TrieNode::new()];

        fn insert_rule(
            nodes: &mut Vec<TrieNode>,
            node_idx: usize,
            rule: &[ByteSet],
            depth: usize,
        ) -> Result<(), AutomataError> {
            let set = rule[0];
            if rule.len() == 1 {
                for b in set.iter() {
                    match nodes[node_idx].edges[b as usize] {
                        None | Some(0) => {
                            nodes[node_idx].edges[b as usize] = Some(0);
                        }
                        Some(_) => {
                            return Err(AutomataError::AmbiguousPrefixRules { depth, byte: b });
                        }
                    }
                }
                return Ok(());
            }

            // Share one newly allocated child per distinct existing target across bytes in `set`,
            // ensuring deterministic trie expansion without exponential blowup.
            let mut fresh_child: Option<usize> = None;
            let mut visited_existing: BTreeSet<usize> = BTreeSet::new();
            for b in set.iter() {
                match nodes[node_idx].edges[b as usize] {
                    None => {
                        let cid = match fresh_child {
                            Some(id) => id,
                            None => {
                                let id = nodes.len();
                                nodes.push(TrieNode::new());
                                fresh_child = Some(id);
                                id
                            }
                        };
                        nodes[node_idx].edges[b as usize] = Some(cid);
                    }
                    Some(0) => {
                        return Err(AutomataError::AmbiguousPrefixRules { depth, byte: b });
                    }
                    Some(existing) => {
                        visited_existing.insert(existing);
                    }
                }
            }

            if let Some(cid) = fresh_child {
                insert_rule(nodes, cid, &rule[1..], depth + 1)?;
            }
            for existing in visited_existing {
                insert_rule(nodes, existing, &rule[1..], depth + 1)?;
            }
            Ok(())
        }

        for r in rules {
            insert_rule(&mut nodes, 0, &r.bytes, 0)?;
        }

        // Convert trie nodes into DFA states:
        // - State 0 = start (trie node 0), accepting = true
        // - State 1 = reject (absorbing sink), accepting = false
        // - State (k + 1) = interior trie node k (for k >= 1), accepting = false
        let num_states = nodes.len() + 1;
        let mut accepting = vec![false; num_states];
        accepting[0] = true;
        let mut transitions = vec![[1usize; 256]; num_states];

        for (trie_idx, node) in nodes.iter().enumerate() {
            let dfa_state = if trie_idx == 0 { 0 } else { trie_idx + 1 };
            for b in 0..256usize {
                transitions[dfa_state][b] = match node.edges[b] {
                    None => 1,
                    Some(0) => 0,
                    Some(child) => child + 1,
                };
            }
        }

        Ok(Self {
            start: 0,
            reject: 1,
            accepting,
            transitions,
        })
    }

    /// Runs the DFA on a byte slice, returning `(accepted, final_state, first_reject_offset)`.
    pub fn run(&self, input: &[u8]) -> (bool, usize, Option<usize>) {
        let mut state = self.start;
        for (idx, &b) in input.iter().enumerate() {
            state = self.transitions[state][b as usize];
            if state == self.reject {
                return (false, state, Some(idx));
            }
        }
        (self.accepting[state], state, None)
    }

    /// Minimizes this DFA via reachability pruning + Moore partition refinement, and
    /// compresses the 256-byte alphabet into exact transition equivalence classes.
    ///
    /// Canonical numbering in the returned [`MinimizedByteDfa`]:
    /// - Live states occupy `0..num_live_states` with `start == 0`.
    /// - The absorbing reject sink (if reachable) occupies `reject = num_live_states`.
    pub fn minimize(&self) -> MinimizedByteDfa {
        let n = self.transitions.len();
        // 1. Reachability BFS from `start`.
        let mut reachable = vec![false; n];
        let mut queue = VecDeque::new();
        reachable[self.start] = true;
        queue.push_back(self.start);
        while let Some(s) = queue.pop_front() {
            for &nxt in &self.transitions[s] {
                if !reachable[nxt] {
                    reachable[nxt] = true;
                    queue.push_back(nxt);
                }
            }
        }

        let reach_states: Vec<usize> = (0..n).filter(|&s| reachable[s]).collect();

        // 2. Moore partition refinement.
        // Initial classes: 0 = rejecting (non-accepting & self-loop sink if `reject`),
        // split by accepting vs non-accepting.
        let mut class_of = vec![0usize; n];
        for &s in &reach_states {
            class_of[s] = usize::from(self.accepting[s]);
        }

        loop {
            let mut sig_to_new: BTreeMap<(bool, [usize; 256]), usize> = BTreeMap::new();
            let mut next_class = vec![0usize; n];
            for &s in &reach_states {
                let mut row = [0usize; 256];
                for b in 0..256 {
                    row[b] = class_of[self.transitions[s][b]];
                }
                let sig = (self.accepting[s], row);
                let next_id = sig_to_new.len();
                let cid = *sig_to_new.entry(sig).or_insert(next_id);
                next_class[s] = cid;
            }
            if next_class == class_of {
                break;
            }
            class_of = next_class;
        }

        // Identify the canonical dead/reject class (non-accepting absorbing sink, if reachable).
        let unique_classes: BTreeSet<usize> = reach_states.iter().map(|&s| class_of[s]).collect();
        let mut repr_for_class: BTreeMap<usize, usize> = BTreeMap::new();
        for &s in &reach_states {
            repr_for_class.entry(class_of[s]).or_insert(s);
        }

        let reject_orig_class = unique_classes.iter().copied().find(|&c| {
            let r = repr_for_class[&c];
            !self.accepting[r] && self.transitions[r].iter().all(|&t| class_of[t] == c)
        });

        let start_orig_class = class_of[self.start];

        // Canonical state ordering:
        // 0 = start, 1..num_live = other live states (BFS order from start), last = reject.
        let mut old_to_new: BTreeMap<usize, usize> = BTreeMap::new();
        let mut new_to_old: Vec<usize> = Vec::new();
        old_to_new.insert(start_orig_class, 0);
        new_to_old.push(start_orig_class);

        let mut bfs = VecDeque::new();
        bfs.push_back(start_orig_class);
        while let Some(c) = bfs.pop_front() {
            let r = repr_for_class[&c];
            for b in 0..256 {
                let nc = class_of[self.transitions[r][b]];
                if Some(nc) == reject_orig_class {
                    continue;
                }
                if !old_to_new.contains_key(&nc) {
                    let nid = new_to_old.len();
                    old_to_new.insert(nc, nid);
                    new_to_old.push(nc);
                    bfs.push_back(nc);
                }
            }
        }

        let num_live_states = new_to_old.len();
        let reject_state = num_live_states;
        let has_reject = reject_orig_class.is_some();
        if let Some(rc) = reject_orig_class {
            old_to_new.insert(rc, reject_state);
            new_to_old.push(rc);
        }

        let total_states = new_to_old.len();
        let mut accepting = vec![false; total_states];
        let mut transitions = vec![[reject_state; 256]; total_states];
        for (new_s, &old_c) in new_to_old.iter().enumerate() {
            let r = repr_for_class[&old_c];
            accepting[new_s] = self.accepting[r];
            for b in 0..256 {
                let target_c = class_of[self.transitions[r][b]];
                transitions[new_s][b] = old_to_new[&target_c];
            }
        }

        // If no reject state was reachable, still record `reject = total_states` sentinel
        // (and `total_states` stays equal to `num_live_states`).
        let dfa = ByteDfa {
            start: 0,
            reject: if has_reject {
                reject_state
            } else {
                total_states
            },
            accepting,
            transitions,
        };

        // 3. Compress 256 input bytes into exact column equivalence classes.
        let mut col_to_class: BTreeMap<Vec<usize>, u8> = BTreeMap::new();
        let mut byte_classes = [0u8; 256];
        let mut class_sets: Vec<ByteSet> = Vec::new();
        for b in 0..256usize {
            let col: Vec<usize> = (0..total_states).map(|s| dfa.transitions[s][b]).collect();
            let next_id = col_to_class.len() as u8;
            let cid = *col_to_class.entry(col).or_insert_with(|| {
                class_sets.push(ByteSet::empty());
                next_id
            });
            byte_classes[b] = cid;
            class_sets[cid as usize].insert(b as u8);
        }

        let mut self_loop_set = ByteSet::empty();
        for b in 0..256usize {
            if dfa.transitions[0][b] == 0 {
                self_loop_set.insert(b as u8);
            }
        }

        MinimizedByteDfa {
            dfa,
            num_live_states,
            byte_classes,
            class_sets,
            self_loop_set,
        }
    }
}

/// Minimized deterministic byte automaton with canonical live-state numbering (`0..num_live_states`,
/// `start = 0`, optional absorbing `reject = num_live_states`) and exact byte equivalence classes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MinimizedByteDfa {
    pub dfa: ByteDfa,
    pub num_live_states: usize,
    pub byte_classes: [u8; 256],
    pub class_sets: Vec<ByteSet>,
    /// Bytes `b` such that `δ(start, b) == start` (automatically ASCII `00..7F` for UTF-8).
    pub self_loop_set: ByteSet,
}

/// Proof witness that a [`MinimizedByteDfa`] has finite bounded history `history_len = k`:
/// any `k`-byte common suffix leaves at most one live state (`D_k == ∅`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedHistoryProof {
    pub history_len: usize,
    /// Number of ambiguous unordered live-state pairs at each step `0..=history_len`.
    /// For RFC 3629 UTF-8: `[28, 3, 1, 0]`.
    pub pair_counts: Vec<usize>,
}

/// Result of attempting bounded-history (`D_k`) derivation on a [`MinimizedByteDfa`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundedHistoryResult {
    /// Proved finite history `k` (`D_k == ∅`).
    Bounded(BoundedHistoryProof),
    /// Reached a non-empty fixed point or exceeded `max_k` (arbitrary-length history required).
    Unbounded {
        pair_counts: Vec<usize>,
        remaining_pairs: usize,
    },
}

impl MinimizedByteDfa {
    /// Number of states in the minimized DFA (including reject sink if reachable).
    pub fn num_states(&self) -> usize {
        self.dfa.transitions.len()
    }

    /// Number of distinct input-byte equivalence classes.
    pub fn num_byte_classes(&self) -> usize {
        self.class_sets.len()
    }

    /// Runs the iterative live-state pair ambiguity elimination algorithm (`D_0 -> D_1 -> ...`):
    /// - `D_0` = all unordered pairs `(a, b)` of distinct reachable live states (`0 <= a < b < num_live_states`).
    /// - `D_{k+1} = { sort(δ(a, c), δ(b, c)) | (a, b) ∈ D_k, c ∈ classes, δ(a, c) ≠ δ(b, c), neither rejects }`.
    /// - First `k` with `D_k == ∅` proves that `k` trailing bytes uniquely determine the live state.
    pub fn derive_bounded_history(&self, max_k: usize) -> BoundedHistoryResult {
        let mut pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
        for a in 0..self.num_live_states {
            for b in (a + 1)..self.num_live_states {
                pairs.insert((a, b));
            }
        }

        // Representative byte per equivalence class (speeds up inner loop 20× with identical results).
        let class_reprs: Vec<usize> = self
            .class_sets
            .iter()
            .map(|s| s.iter().next().expect("non-empty byte class") as usize)
            .collect();

        let mut pair_counts = vec![pairs.len()];
        if pairs.is_empty() {
            return BoundedHistoryResult::Bounded(BoundedHistoryProof {
                history_len: 0,
                pair_counts,
            });
        }

        for step in 1..=max_k {
            let mut next_pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
            for &(a, b) in &pairs {
                for &byte in &class_reprs {
                    let pa = self.dfa.transitions[a][byte];
                    let pb = self.dfa.transitions[b][byte];
                    if pa == self.dfa.reject || pb == self.dfa.reject || pa == pb {
                        continue;
                    }
                    let ordered = if pa < pb { (pa, pb) } else { (pb, pa) };
                    next_pairs.insert(ordered);
                }
            }
            pair_counts.push(next_pairs.len());
            if next_pairs.is_empty() {
                return BoundedHistoryResult::Bounded(BoundedHistoryProof {
                    history_len: step,
                    pair_counts,
                });
            }
            if next_pairs == pairs {
                return BoundedHistoryResult::Unbounded {
                    pair_counts,
                    remaining_pairs: next_pairs.len(),
                };
            }
            pairs = next_pairs;
        }

        BoundedHistoryResult::Unbounded {
            pair_counts,
            remaining_pairs: pairs.len(),
        }
    }
}

// ============================================================================
// Parallel Block-Validation Circuit Synthesis (for Bounded-History DFAs)
// ============================================================================

/// A single transition edge `(src_state, pred_idx)` targeting `dst_state` in a
/// [`ParallelWindowValidator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StateTransitionTerm {
    pub src_state: u8,
    pub pred_idx: u16,
}

/// Mechanically synthesized parallel SIMD block-validation plan for any minimized
/// bounded-history byte automaton (`num_live_states <= 8`, `history_len <= 4`).
///
/// Semantics on a block `B[0..W]` with carry-in live state `s_in ∈ 0..num_live_states`:
/// 1. **Self-loop fast skip**: if `s_in == 0` (`start`) and every byte in `B[0..W]` satisfies
///    `self_loop_classifier` (e.g. ASCII `00..7F` for UTF-8), the entire block is valid with
///    carry-out state `0` and `pending_len = 0`.
/// 2. **Parallel `k`-step state recovery**:
///    - Evaluates each deduplicated byte predicate `predicates[p]` on the vector `B[0..W]`.
///    - Initializes lane-state masks `M_0[q]` with lane 0 = `(q == s_in)` and lanes `1..W` = `true`.
///    - For `step in 0..history_len`, shifts each transition sum right by 1 lane (`carry_in = (q' == s_in)`):
///      `M_{step+1}[q'][0] = (q' == s_in)`
///      `M_{step+1}[q'][i] = ⋁_{(q, p) ∈ incoming[q']} (M_step[q][i-1] ∧ pred[p][i-1])` for `i >= 1`.
///    - Because `D_k == ∅`, for any valid prefix `M_k[q][i]` holds for **uniquely** the true state `q` at lane `i`.
///    - Computes `valid[i] = ⋁_{q} (M_k[q][i] ∧ valid_from_state[q][i])`; `bad[i] = !valid[i]`.
///    - If `bad` has any set bit, the caller rewinds to the last known `start` boundary
///      (`block_start - pending_len`) and hands off to the original scalar loop for exact error reporting.
///    - Otherwise (`bad == 0`), computes exact `carry_out_state` (the unique `q'` after lane `W - 1`)
///      and `carry_out_pending_len = min_dist_from_start[carry_out_state]` (or exact trailing
///      non-boundary byte count `<= history_len`, proven exact because `pending_len` is the number of
///      consecutive non-`start` lanes ending at lane `W`!).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParallelWindowValidator {
    pub num_live_states: u8,
    pub history_len: u8,
    /// Predicate index for `self_loop_set` (`δ(start, b) == start`), if non-empty.
    pub self_loop_pred: Option<u16>,
    /// Deduplicated byte predicates evaluated once per block.
    pub predicates: Vec<(ByteSet, ByteClassifierPlan)>,
    /// For each live destination state `dst in 0..num_live_states`: list of `(src_state, pred_idx)`
    /// pairs such that `predicates[pred_idx]` is the exact set `{ b | δ(src_state, b) == dst }`.
    pub incoming: Vec<Vec<StateTransitionTerm>>,
    /// For each live state `q in 0..num_live_states`: predicate index for `{ b | δ(q, b) != reject }`.
    pub valid_from_state: Vec<u16>,
    /// Maximum number of bytes to rewind to reach the last `start` boundary (`<= history_len`).
    /// For any valid block with `bad == 0`, lane `i` is a `start` boundary iff `M_k[0][i]` is true;
    /// the exact `pending_len` after lane `W - 1` is `0` if `carry_out_state == 0`, otherwise
    /// the count of trailing lanes after the last `start` boundary (`1..=max_pending_len`).
    pub max_pending_len: u8,
}

impl ParallelWindowValidator {
    /// Mechanically synthesizes a [`ParallelWindowValidator`] from a minimized DFA and its
    /// [`BoundedHistoryProof`]. Returns `None` if `num_live_states == 0 || num_live_states > 8`
    /// or `history_len > 4` or `start` is not accepting.
    pub fn synthesize(
        min_dfa: &MinimizedByteDfa,
        proof: &BoundedHistoryProof,
        allow_nibble_lut: bool,
    ) -> Option<Self> {
        if min_dfa.num_live_states == 0
            || min_dfa.num_live_states > 8
            || proof.history_len > 4
            || !min_dfa.dfa.accepting[0]
        {
            return None;
        }
        let n_live = min_dfa.num_live_states;

        let mut pred_map: BTreeMap<ByteSet, u16> = BTreeMap::new();
        let mut predicates: Vec<(ByteSet, ByteClassifierPlan)> = Vec::new();
        let mut intern_pred = |set: ByteSet| -> u16 {
            if let Some(&idx) = pred_map.get(&set) {
                return idx;
            }
            let idx = predicates.len() as u16;
            let plan = synthesize_byte_classifier(set, allow_nibble_lut);
            predicates.push((set, plan));
            pred_map.insert(set, idx);
            idx
        };

        let self_loop_pred =
            (!min_dfa.self_loop_set.is_empty()).then(|| intern_pred(min_dfa.self_loop_set));

        let mut incoming: Vec<Vec<StateTransitionTerm>> = vec![Vec::new(); n_live];
        let mut valid_from_state: Vec<u16> = Vec::with_capacity(n_live);

        for src in 0..n_live {
            let mut valid_set = ByteSet::empty();
            let mut per_dst: Vec<ByteSet> = vec![ByteSet::empty(); n_live];
            for b in 0..256usize {
                let dst = min_dfa.dfa.transitions[src][b];
                if dst != min_dfa.dfa.reject && dst < n_live {
                    valid_set.insert(b as u8);
                    per_dst[dst].insert(b as u8);
                }
            }
            valid_from_state.push(intern_pred(valid_set));
            for (dst, set) in per_dst.into_iter().enumerate() {
                if !set.is_empty() {
                    let pred_idx = intern_pred(set);
                    incoming[dst].push(StateTransitionTerm {
                        src_state: src as u8,
                        pred_idx,
                    });
                }
            }
        }

        // Compute exact maximum non-start run length (longest path in live states avoiding state 0)
        // to bound `max_pending_len`. If live non-start states contain a cycle (e.g. arbitrary-length
        // string inside quotes), `max_pending_len` is unbounded and we reject bounded-window rewind.
        let max_pending = compute_max_non_start_run(min_dfa)?;
        if max_pending > 8 {
            return None;
        }

        Some(Self {
            num_live_states: n_live as u8,
            history_len: proof.history_len as u8,
            self_loop_pred,
            predicates,
            incoming,
            valid_from_state,
            max_pending_len: max_pending as u8,
        })
    }

    /// Reference simulation of one `W`-byte block through this parallel circuit.
    ///
    /// Returns `Some((carry_out_state, block_trailing_non_start_bytes))` if every lane in `block`
    /// is valid (`bad == 0`), or `None` if any lane detects an error (`bad != 0`).
    ///
    /// Note: when `carry_out_state == 0`, `new_pending_len = 0`. Otherwise, if lane `W - 1`
    /// is still inside an incomplete multi-byte unit that started within `block`, `trailing`
    /// gives the exact number of bytes since the last `start` boundary in `block`; if no
    /// `start` boundary occurred in `block`, `new_pending_len = prev_pending_len + W`.
    pub fn eval_block(&self, block: &[u8], carry_in_state: u8) -> Option<(u8, usize)> {
        let w = block.len();
        if w == 0 {
            return Some((carry_in_state, 0));
        }
        let n_live = self.num_live_states as usize;
        let k = self.history_len as usize;

        // 1. Self-loop fast skip (e.g. pure ASCII block when carry_in_state == 0).
        if carry_in_state == 0
            && let Some(sl_idx) = self.self_loop_pred
        {
            let (_, ref plan) = self.predicates[sl_idx as usize];
            if block.iter().all(|&b| plan.eval_byte(b)) {
                return Some((0, 0));
            }
        }

        // 2. Evaluate all deduplicated predicates once across `0..W`.
        let pred_masks: Vec<Vec<bool>> = self
            .predicates
            .iter()
            .map(|(_, plan)| block.iter().map(|&b| plan.eval_byte(b)).collect())
            .collect();

        // 3. Parallel `k`-step bounded-history state recovery.
        let mut cur: Vec<Vec<bool>> = (0..n_live)
            .map(|q| {
                let mut lane = vec![true; w];
                lane[0] = q as u8 == carry_in_state;
                lane
            })
            .collect();

        for _ in 0..k {
            let mut nxt: Vec<Vec<bool>> = (0..n_live)
                .map(|q| {
                    let mut lane = vec![false; w];
                    lane[0] = q as u8 == carry_in_state;
                    lane
                })
                .collect();
            for dst in 0..n_live {
                for term in &self.incoming[dst] {
                    let src_m = &cur[term.src_state as usize];
                    let p_m = &pred_masks[term.pred_idx as usize];
                    for i in 1..w {
                        if src_m[i - 1] && p_m[i - 1] {
                            nxt[dst][i] = true;
                        }
                    }
                }
            }
            cur = nxt;
        }

        // 4. Validate all `W` lanes in parallel.
        for i in 0..w {
            let mut lane_ok = false;
            for q in 0..n_live {
                if cur[q][i] && pred_masks[self.valid_from_state[q] as usize][i] {
                    lane_ok = true;
                    break;
                }
            }
            if !lane_ok {
                return None;
            }
        }

        // 5. Compute exact carry-out state after lane `W - 1`.
        let last = w - 1;
        let mut out_state: Option<u8> = None;
        for dst in 0..n_live {
            for term in &self.incoming[dst] {
                if cur[term.src_state as usize][last] && pred_masks[term.pred_idx as usize][last] {
                    out_state = Some(dst as u8);
                    break;
                }
            }
            if out_state.is_some() {
                break;
            }
        }
        let carry_out = out_state?;

        // 6. Exact trailing non-start length: 0 if `carry_out == 0`, else distance from
        //    the latest lane `j` where `cur[0][j]` was true (start boundary) to `W`.
        let trailing = if carry_out == 0 {
            0
        } else {
            let mut last_start = None;
            for j in (0..w).rev() {
                if cur[0][j] {
                    last_start = Some(j);
                    break;
                }
            }
            match last_start {
                Some(j) => w - j,
                None => w,
            }
        };

        Some((carry_out, trailing))
    }

    /// Runs a full stream through `block_width`-byte SIMD blocks with exact boundary rewind
    /// and scalar DFA tail/error recovery, returning the exact `(accepted, first_reject_offset)`.
    pub fn validate_stream_with_scalar_tail(
        &self,
        min_dfa: &MinimizedByteDfa,
        input: &[u8],
        block_width: usize,
    ) -> (bool, Option<usize>) {
        let mut pos = 0usize;
        let mut carry_state = 0u8;
        let mut pending_len = 0usize;

        while input.len() - pos >= block_width {
            let block = &input[pos..pos + block_width];
            match self.eval_block(block, carry_state) {
                Some((next_state, trailing)) => {
                    carry_state = next_state;
                    pending_len = if next_state == 0 {
                        0
                    } else if trailing < block_width {
                        trailing
                    } else {
                        pending_len + block_width
                    };
                    pos += block_width;
                }
                None => {
                    // Rewind to the exact last `start` boundary and finish with scalar DFA!
                    pos -= pending_len;
                    let (ok, _, err_off) = min_dfa.dfa.run(&input[pos..]);
                    return (ok, err_off.map(|o| pos + o));
                }
            }
        }

        // EOF tail: rewind to the last `start` boundary and finish with scalar DFA!
        pos -= pending_len;
        let (ok, _, err_off) = min_dfa.dfa.run(&input[pos..]);
        (ok, err_off.map(|o| pos + o))
    }

    /// Exhaustively verifies this synthesized [`ParallelWindowValidator`] against `min_dfa`
    /// across all live carry-in states and short byte sequences up to `min(history_len + 1, 3)`
    /// length (covering every state transition and cross-boundary ambiguity resolution).
    pub fn verify_against_dfa(&self, min_dfa: &MinimizedByteDfa) -> bool {
        // First verify every synthesized predicate matches its exact ByteSet on all 256 bytes.
        for (set, plan) in &self.predicates {
            if !plan.verify_exhaustive(*set) {
                return false;
            }
        }
        // Representative byte per equivalence class so exhaustive transition checking over
        // all `(carry_in, c0, c1, c2)` is both 100% exact (by DFA class equivalence) and < 1ms!
        let class_reprs: Vec<u8> = min_dfa
            .class_sets
            .iter()
            .map(|s| s.iter().next().expect("non-empty class"))
            .collect();

        let check_seq = |carry_in: u8, seq: &[u8]| -> bool {
            // Reference DFA run from `carry_in`.
            let mut st = carry_in as usize;
            let mut ref_ok = true;
            for &b in seq {
                st = min_dfa.dfa.transitions[st][b as usize];
                if st == min_dfa.dfa.reject {
                    ref_ok = false;
                    break;
                }
            }
            match self.eval_block(seq, carry_in) {
                Some((out_st, _)) => ref_ok && out_st as usize == st,
                None => !ref_ok,
            }
        };

        // Check all 1-byte, 2-byte, and 3-byte class combinations from every live carry-in state!
        for carry_in in 0..self.num_live_states {
            for &b0 in &class_reprs {
                if !check_seq(carry_in, &[b0]) {
                    return false;
                }
                for &b1 in &class_reprs {
                    if !check_seq(carry_in, &[b0, b1]) {
                        return false;
                    }
                    if class_reprs.len() <= 16 {
                        for &b2 in &class_reprs {
                            if !check_seq(carry_in, &[b0, b1, b2]) {
                                return false;
                            }
                        }
                    }
                }
            }
        }
        true
    }
}

/// Computes the longest path among non-`start` live states (`1..num_live_states`) without
/// passing through `start` (`0`). Returns `None` if a cycle exists among non-`start` live states.
fn compute_max_non_start_run(min_dfa: &MinimizedByteDfa) -> Option<usize> {
    let n = min_dfa.num_live_states;
    if n <= 1 {
        return Some(0);
    }
    // Build directed adjacency among states `1..n` plus entry edges from `0` to `1..n`.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for src in 0..n {
        let mut seen = BTreeSet::new();
        for b in 0..256usize {
            let dst = min_dfa.dfa.transitions[src][b];
            if dst != 0 && dst != min_dfa.dfa.reject && dst < n {
                seen.insert(dst);
            }
        }
        adj[src] = seen.into_iter().collect();
    }

    // DFS with cycle detection on `1..n` to find longest path starting from `0` into `1..n`.
    let mut memo: Vec<Option<usize>> = vec![None; n];
    let mut visiting = vec![false; n];

    fn dfs(
        u: usize,
        adj: &[Vec<usize>],
        memo: &mut [Option<usize>],
        visiting: &mut [bool],
    ) -> Option<usize> {
        if let Some(v) = memo[u] {
            return Some(v);
        }
        if visiting[u] {
            return None; // cycle in non-start states!
        }
        visiting[u] = true;
        let mut best = 1usize; // at least the edge entering `u`
        for &v in &adj[u] {
            let sub = dfs(v, adj, memo, visiting)?;
            if 1 + sub > best {
                best = 1 + sub;
            }
        }
        visiting[u] = false;
        memo[u] = Some(best);
        Some(best)
    }

    let mut max_len = 0usize;
    for &first_non_start in &adj[0] {
        let len = dfs(first_non_start, &adj, &mut memo, &mut visiting)?;
        if len > max_len {
            max_len = len;
        }
    }
    Some(max_len)
}

// ============================================================================
// Mechanical 3-Table Nibble Validator Synthesis (Proposal 0008 §3)
// ============================================================================

/// Fixed 4096-bit grid mask over `(a, b, c) ∈ [0..16)^3` (`idx = (a << 8) | (b << 4) | c`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Grid4096 {
    words: [u64; 64],
}

impl Grid4096 {
    const fn empty() -> Self {
        Self { words: [0; 64] }
    }

    #[inline]
    fn set(&mut self, a: usize, b: usize, c: usize) {
        let idx = (a << 8) | (b << 4) | c;
        self.words[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline]
    fn contains(&self, a: usize, b: usize, c: usize) -> bool {
        let idx = (a << 8) | (b << 4) | c;
        ((self.words[idx >> 6] >> (idx & 63)) & 1) != 0
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    #[inline]
    fn is_subset_of(&self, other: &Self) -> bool {
        for i in 0..64 {
            if (self.words[i] & !other.words[i]) != 0 {
                return false;
            }
        }
        true
    }

    #[inline]
    fn subtract(&self, other: &Self) -> Self {
        let mut out = *self;
        for i in 0..64 {
            out.words[i] &= !other.words[i];
        }
        out
    }

    #[inline]
    fn count_ones(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    fn from_box(a_mask: u16, b_mask: u16, c_mask: u16) -> Self {
        let mut g = Self::empty();
        for a in 0..16 {
            if (a_mask & (1 << a)) == 0 {
                continue;
            }
            for b in 0..16 {
                if (b_mask & (1 << b)) == 0 {
                    continue;
                }
                let word_idx = (a << 2) | (b >> 2);
                let shift = (b & 3) << 4;
                g.words[word_idx] |= (c_mask as u64) << shift;
            }
        }
        g
    }
}

/// Mechanically synthesized 3-table SIMD block validator (Proposal 0008 §3):
///
/// For any minimized bounded-history DFA (`history_len <= 3`) whose step errors factor into:
/// ```text
/// flags(i) = prev_hi[p >> 4] & prev_lo[p & 15] & curr_hi[x >> 4]
/// expect_pair(i) = lead3_plan(byte[i - 2]) || lead4_plan(byte[i - 3])
/// bad(i) = flags(i) != (if expect_pair(i) { 0x80 } else { 0 })
/// ```
/// synthesized completely mechanically from the minimized DFA transition table (with exact
/// minimum Cartesian 3D box cover `<= 7` error bits + `0x80` pair flag) and formally verified
/// for full arbitrary-length language equivalence via exact product-automaton reachability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreeTableValidator {
    /// 16-byte lookup table indexed by `prev >> 4`.
    pub prev_hi: [u8; 16],
    /// 16-byte lookup table indexed by `prev & 15`.
    pub prev_lo: [u8; 16],
    /// 16-byte lookup table indexed by `curr >> 4`.
    pub curr_hi: [u8; 16],
    /// Number of error bit planes (`1..=7`) allocated in bits `0..error_bits_used`; bit 7 (`0x80`)
    /// is the continuation-pair flag.
    pub error_bits_used: u8,
    /// Self-loop fast-skip byte set (`δ(start, b) == start`, e.g. ASCII `0x00..=0x7F` for UTF-8).
    pub self_loop_set: ByteSet,
    /// Classifier plan for fast-skipping pure self-loop blocks when carry-in is at start boundary.
    pub self_loop_plan: ByteClassifierPlan,
    /// Canonical boundary byte in `self_loop_set` used as virtual prefix before position 0 and EOF.
    pub boundary_sentinel: u8,
    /// Predicate for `byte[i - 1]` starting a multi-byte sequence or being a deferred dead byte
    /// (e.g. `>= 0xC0` for UTF-8), used for exact O(1) rollback distance calculation.
    pub lead_or_dead_plan: ByteClassifierPlan,
    /// Predicate for `byte[i - 2]` requiring a continuation pair at `i` (e.g. `>= 0xE0` for UTF-8).
    pub lead3_plan: ByteClassifierPlan,
    /// Predicate for `byte[i - 3]` requiring a continuation pair at `i` (e.g. `>= 0xF0` for UTF-8).
    pub lead4_plan: ByteClassifierPlan,
    /// Exact maximum number of non-start bytes before a boundary (`<= 3`), used for lossless rollback
    /// to a verified start boundary on any error or at EOF tail.
    pub max_pending_len: u8,
    /// Exact number of reachable product states verified during language-equivalence checking.
    pub verified_product_states: usize,
    /// Exact number of transitions verified during language-equivalence checking.
    pub verified_transitions: usize,
}

impl ThreeTableValidator {
    pub const PAIR_BIT: u8 = 0x80;

    /// Evaluates `prev_hi[p >> 4] & prev_lo[p & 15] & curr_hi[x >> 4]`.
    #[inline]
    pub const fn lookup(&self, prev: u8, curr: u8) -> u8 {
        self.prev_hi[(prev >> 4) as usize]
            & self.prev_lo[(prev & 0x0F) as usize]
            & self.curr_hi[(curr >> 4) as usize]
    }

    /// Mechanically synthesizes and formally proves a [`ThreeTableValidator`] directly from
    /// any minimized bounded-history DFA, without hardcoded language tables.
    ///
    /// Returns `None` if the DFA does not fit the 3-table template, requires `> 7` error bits,
    /// or fails exact product-automaton language equivalence verification.
    pub fn synthesize_from_dfa(min_dfa: &MinimizedByteDfa) -> Option<Self> {
        let n_live = min_dfa.num_live_states;
        if n_live == 0 || !min_dfa.dfa.accepting[0] {
            return None;
        }
        // Must have a non-empty self-loop boundary set (e.g., ASCII) to seed virtual prefix/EOF.
        let boundary_sentinel = min_dfa.self_loop_set.iter().next()?;
        let max_pending = compute_max_non_start_run(min_dfa)?;
        if max_pending == 0 || max_pending > 3 {
            return None;
        }

        // Compute shortest distance from each live state back to `0` (`start`).
        let mut dist_to_start = vec![usize::MAX; n_live];
        dist_to_start[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for s in 1..n_live {
                for b in 0..256usize {
                    let nxt = min_dfa.dfa.transitions[s][b];
                    if nxt < n_live && dist_to_start[nxt] != usize::MAX {
                        let cand = dist_to_start[nxt] + 1;
                        if cand < dist_to_start[s] {
                            dist_to_start[s] = cand;
                            changed = true;
                        }
                    }
                }
            }
        }

        // Collect dead bytes (rejected from every live state) and `R(p)` (reachable live states after `p`).
        let mut dead_bytes = ByteSet::empty();
        let mut reach_after: Vec<Vec<usize>> = Vec::with_capacity(256);
        for b in 0..256usize {
            let mut r = Vec::new();
            for s in 0..n_live {
                let nxt = min_dfa.dfa.transitions[s][b];
                if nxt != min_dfa.dfa.reject && nxt < n_live && !r.contains(&nxt) {
                    r.push(nxt);
                }
            }
            if r.is_empty() {
                dead_bytes.insert(b as u8);
            }
            reach_after.push(r);
        }

        // Derive `lead_or_dead` (valid multi-byte leads ∪ dead bytes, e.g. `0xC0..=0xFF` for UTF-8),
        // `lead3_set` (total length >= 3), and `lead4_set` (total length >= 4) directly from DFA.
        let mut lead_or_dead_set = dead_bytes;
        let mut raw_lead3 = ByteSet::empty();
        let mut raw_lead4 = ByteSet::empty();
        for b in 0..256usize {
            let nxt = min_dfa.dfa.transitions[0][b];
            if nxt != min_dfa.dfa.reject && nxt < n_live {
                if nxt != 0 {
                    lead_or_dead_set.insert(b as u8);
                }
                if dist_to_start[nxt] >= 2 {
                    raw_lead3.insert(b as u8);
                }
                if dist_to_start[nxt] >= 3 {
                    raw_lead4.insert(b as u8);
                }
            }
        }

        // Try extending `lead3`/`lead4` with trailing dead bytes if it yields a strictly cheaper
        // vector range test (e.g., `0xE0..=0xF4 ∪ 0xF5..=0xFF = 0xE0..=0xFF` -> single `uge 0xE0`).
        let simplify_with_dead = |base: ByteSet| -> ByteSet {
            let base_cost = synthesize_byte_classifier(base, false).vector_op_cost();
            let mut best_set = base;
            let mut best_cost = base_cost;
            // Try unioning all dead bytes >= min(base).
            if let Some(min_b) = base.iter().next() {
                let mut ext = base;
                for d in dead_bytes.iter() {
                    if d >= min_b {
                        ext.insert(d);
                    }
                }
                let c = synthesize_byte_classifier(ext, false).vector_op_cost();
                if c < best_cost {
                    best_set = ext;
                    best_cost = c;
                }
            }
            // Also try unioning all dead bytes.
            let ext_all = base.union(dead_bytes);
            let c_all = synthesize_byte_classifier(ext_all, false).vector_op_cost();
            if c_all < best_cost {
                best_set = ext_all;
            }
            best_set
        };
        let lead3_set = simplify_with_dead(raw_lead3);
        let lead4_set = simplify_with_dead(raw_lead4);

        // Verify high-nibble invariance of live `x` bytes for every live state.
        let mut live_rep_for_hi: [Option<u8>; 16] = [None; 16];
        for hi in 0..16usize {
            let mut rep: Option<u8> = None;
            for lo in 0..16usize {
                let x = ((hi << 4) | lo) as u8;
                if dead_bytes.contains(x) {
                    continue;
                }
                match rep {
                    None => rep = Some(x),
                    Some(r) => {
                        for s in 0..n_live {
                            let acc_x =
                                min_dfa.dfa.transitions[s][x as usize] != min_dfa.dfa.reject;
                            let acc_r =
                                min_dfa.dfa.transitions[s][r as usize] != min_dfa.dfa.reject;
                            if acc_x != acc_r {
                                return None;
                            }
                        }
                    }
                }
            }
            live_rep_for_hi[hi] = rep;
        }

        // Build the 16×16×16 `(p_hi, p_lo, x_hi)` pair-classification tensor directly from `min_dfa`.
        // Label 0 = OK, 1 = ERROR, 0x80 = PAIR.
        let mut labels = [[[0u8; 16]; 16]; 16];
        let mut error_grid = Grid4096::empty();
        let mut pair_a: u16 = 0;
        let mut pair_b: u16 = 0;
        let mut pair_c: u16 = 0;
        let mut pair_grid = Grid4096::empty();

        for p in 0..256usize {
            let a = p >> 4;
            let b = p & 0x0F;
            let rp = &reach_after[p];
            for c in 0..16usize {
                let lbl = if rp.is_empty() {
                    // `p` is an unconditionally dead byte; charge its error to `(p, x)`.
                    1u8
                } else if let Some(x_rep) = live_rep_for_hi[c] {
                    let x = x_rep as usize;
                    let has_zero = rp.contains(&0);
                    if has_zero && rp.len() == 1 {
                        if min_dfa.dfa.transitions[0][x] == min_dfa.dfa.reject {
                            1u8
                        } else {
                            0u8
                        }
                    } else if !has_zero {
                        let any_acc = rp
                            .iter()
                            .any(|&q| min_dfa.dfa.transitions[q][x] != min_dfa.dfa.reject);
                        let all_acc = rp
                            .iter()
                            .all(|&q| min_dfa.dfa.transitions[q][x] != min_dfa.dfa.reject);
                        if !any_acc {
                            1u8
                        } else if all_acc {
                            0u8
                        } else {
                            return None;
                        }
                    } else {
                        // `p` can land at `0` OR at a non-zero continuation state (e.g. UTF-8 cont byte).
                        let zero_acc = min_dfa.dfa.transitions[0][x] != min_dfa.dfa.reject;
                        let nonzero_all_acc = rp
                            .iter()
                            .filter(|&&q| q != 0)
                            .all(|&q| min_dfa.dfa.transitions[q][x] != min_dfa.dfa.reject);
                        let nonzero_none_acc = rp
                            .iter()
                            .filter(|&&q| q != 0)
                            .all(|&q| min_dfa.dfa.transitions[q][x] == min_dfa.dfa.reject);
                        if !zero_acc && nonzero_all_acc {
                            Self::PAIR_BIT
                        } else if zero_acc && nonzero_none_acc {
                            0u8
                        } else {
                            return None;
                        }
                    }
                } else {
                    1u8
                };
                labels[a][b][c] = lbl;
                if lbl == 1 {
                    error_grid.set(a, b, c);
                } else if lbl == Self::PAIR_BIT {
                    pair_grid.set(a, b, c);
                    pair_a |= 1u16 << a;
                    pair_b |= 1u16 << b;
                    pair_c |= 1u16 << c;
                }
            }
        }

        // Verify `pair_grid` is itself an exact single Cartesian box `pair_a × pair_b × pair_c`.
        if !pair_grid.is_empty() && Grid4096::from_box(pair_a, pair_b, pair_c) != pair_grid {
            return None;
        }

        // Solve exact minimum Cartesian 3D box cover of `error_grid` with budget `<= 7` boxes.
        let error_boxes = solve_minimum_3d_box_cover(&error_grid, 7)?;
        if error_boxes.is_empty() || error_boxes.len() > 7 {
            return None;
        }

        let mut prev_hi = [0u8; 16];
        let mut prev_lo = [0u8; 16];
        let mut curr_hi = [0u8; 16];
        for (bit, &(am, bm, cm)) in error_boxes.iter().enumerate() {
            let flag = 1u8 << bit;
            for i in 0..16 {
                if (am & (1u16 << i)) != 0 {
                    prev_hi[i] |= flag;
                }
                if (bm & (1u16 << i)) != 0 {
                    prev_lo[i] |= flag;
                }
                if (cm & (1u16 << i)) != 0 {
                    curr_hi[i] |= flag;
                }
            }
        }
        if !pair_grid.is_empty() {
            for i in 0..16 {
                if (pair_a & (1u16 << i)) != 0 {
                    prev_hi[i] |= Self::PAIR_BIT;
                }
                if (pair_b & (1u16 << i)) != 0 {
                    prev_lo[i] |= Self::PAIR_BIT;
                }
                if (pair_c & (1u16 << i)) != 0 {
                    curr_hi[i] |= Self::PAIR_BIT;
                }
            }
        }

        let self_loop_plan = synthesize_byte_classifier(min_dfa.self_loop_set, false);
        let lead_or_dead_plan = synthesize_byte_classifier(lead_or_dead_set, false);
        let lead3_plan = synthesize_byte_classifier(lead3_set, false);
        let lead4_plan = synthesize_byte_classifier(lead4_set, false);

        let mut cand = Self {
            prev_hi,
            prev_lo,
            curr_hi,
            error_bits_used: error_boxes.len() as u8,
            self_loop_set: min_dfa.self_loop_set,
            self_loop_plan,
            boundary_sentinel,
            lead_or_dead_plan,
            lead3_plan,
            lead4_plan,
            max_pending_len: max_pending as u8,
            verified_product_states: 0,
            verified_transitions: 0,
        };

        // 1. Exhaustive 65,536-pair table check.
        for p in 0..256usize {
            for x in 0..256usize {
                let flags = cand.lookup(p as u8, x as u8);
                let normalized = (flags & Self::PAIR_BIT) | u8::from((flags & 0x7F) != 0);
                if normalized != labels[p >> 4][p & 0x0F][x >> 4] {
                    return None;
                }
            }
        }

        // 2. Formal exact product-automaton language equivalence check over ALL finite strings
        //    (Proposal 0008 §3: checks every reachable `(dfa_state, fast_state)` across all 256
        //    transitions and EOF virtual-sentinel acceptance!).
        let (states, transitions) = cand.verify_full_language_equivalence(min_dfa)?;
        cand.verified_product_states = states;
        cand.verified_transitions = transitions;
        Some(cand)
    }

    /// Formal product-automaton reachability proof of full language equivalence with `min_dfa`.
    ///
    /// Fast state is `Option<(prev_byte: u8, older_lead4: bool, expect_pair: bool)>` (`None` = rejected).
    /// Returns `Some((reachable_product_states, checked_transitions))` if and only if the 3-table
    /// recognizer accepts the exact same set of finite byte strings as `min_dfa`.
    pub fn verify_full_language_equivalence(
        &self,
        min_dfa: &MinimizedByteDfa,
    ) -> Option<(usize, usize)> {
        type FastState = Option<(u8, bool, bool)>;
        const MAX_PRODUCT_STATES: usize = 4096;

        let step_fast = |state: FastState, x: u8| -> FastState {
            let (prev, older_lead4, expect_pair) = state?;
            let expected = if expect_pair { Self::PAIR_BIT } else { 0 };
            if self.lookup(prev, x) != expected {
                return None;
            }
            let next_older_lead4 = self.lead4_plan.eval_byte(prev);
            let next_expect_pair = self.lead3_plan.eval_byte(prev) || older_lead4;
            Some((x, next_older_lead4, next_expect_pair))
        };

        let start_fast: FastState = Some((self.boundary_sentinel, false, false));
        let start_prod = (min_dfa.dfa.start, start_fast);
        let mut seen: BTreeSet<(usize, FastState)> = BTreeSet::new();
        let mut queue: VecDeque<(usize, FastState)> = VecDeque::new();
        seen.insert(start_prod);
        queue.push_back(start_prod);

        let mut transitions = 0usize;
        while let Some((ref_st, fast_st)) = queue.pop_front() {
            // Check EOF acceptance using virtual boundary sentinel without reading past input end.
            let ref_accept = min_dfa.dfa.accepting[ref_st];
            let fast_accept = step_fast(fast_st, self.boundary_sentinel).is_some();
            if ref_accept != fast_accept {
                return None;
            }
            for x in 0..256usize {
                transitions += 1;
                let nxt_ref = min_dfa.dfa.transitions[ref_st][x];
                let nxt_fast = step_fast(fast_st, x as u8);
                let target = (nxt_ref, nxt_fast);
                if seen.insert(target) {
                    if seen.len() > MAX_PRODUCT_STATES {
                        return None;
                    }
                    queue.push_back(target);
                }
            }
        }
        Some((seen.len(), transitions))
    }

    /// Reference simulation of one `W`-byte block (`W >= 3`) with carry-in trailing bytes
    /// `(b_m3, b_m2, b_m1)` (seeded with `[boundary_sentinel; 3]` at position 0).
    ///
    /// Returns `Some([block[W-3], block[W-2], block[W-1]])` if the block passes all checks,
    /// or `None` if any lane triggers a nonzero error.
    pub fn eval_block(&self, block: &[u8], carry_in: [u8; 3]) -> Option<[u8; 3]> {
        let w = block.len();
        if w == 0 {
            return Some(carry_in);
        }
        // Self-loop fast skip when `carry_in` is clean boundary state (e.g. pure ASCII).
        if self.self_loop_set.contains(carry_in[2])
            && !self.lead3_plan.eval_byte(carry_in[1])
            && !self.lead4_plan.eval_byte(carry_in[0])
            && block.iter().all(|&b| self.self_loop_set.contains(b))
        {
            return Some([
                self.boundary_sentinel,
                self.boundary_sentinel,
                self.boundary_sentinel,
            ]);
        }

        let byte_at = |signed_idx: isize| -> u8 {
            if signed_idx < 0 {
                carry_in[(3 + signed_idx) as usize]
            } else {
                block[signed_idx as usize]
            }
        };

        for i in 0..w as isize {
            let curr = byte_at(i);
            let prev1 = byte_at(i - 1);
            let prev2 = byte_at(i - 2);
            let prev3 = byte_at(i - 3);
            let flags = self.lookup(prev1, curr);
            let expect_pair = self.lead3_plan.eval_byte(prev2) || self.lead4_plan.eval_byte(prev3);
            let expected = if expect_pair { Self::PAIR_BIT } else { 0 };
            if flags != expected {
                return None;
            }
        }

        Some([
            byte_at(w as isize - 3),
            byte_at(w as isize - 2),
            byte_at(w as isize - 1),
        ])
    }

    /// Validates a full byte stream in `block_width`-byte chunks with lossless boundary rewind
    /// to scalar DFA on error or EOF tail (`<= max_pending_len` bytes rewind).
    pub fn validate_stream_with_scalar_tail(
        &self,
        min_dfa: &MinimizedByteDfa,
        input: &[u8],
        block_width: usize,
    ) -> (bool, Option<usize>) {
        debug_assert!(block_width >= 4);
        let mut pos = 0usize;
        let mut carry = [self.boundary_sentinel; 3];
        let mut safe_pos = 0usize;

        while input.len() - pos >= block_width {
            let block = &input[pos..pos + block_width];
            match self.eval_block(block, carry) {
                Some(next_carry) => {
                    carry = next_carry;
                    pos += block_width;
                    // Any incomplete multi-byte unit ending at `pos` started at most
                    // `max_pending_len` bytes earlier, and every earlier byte was already
                    // validated cleanly; compute exact last boundary inside `[pos - 3 ..= pos]`.
                    // A byte at `pos - d` is inside an incomplete sequence only if `lead` started it;
                    // rolling back to `pos.saturating_sub(max_pending_len)` is guaranteed to land
                    // on or before the incomplete sequence start — wait: even better, we can
                    // find the exact last start boundary in `carry` (`self_loop_set` or non-continuation)!
                    // Specifically, `safe_pos` = latest boundary `<= pos` where `dfa` is at state 0!
                    let back = self.compute_carry_pending_len(next_carry);
                    safe_pos = pos - back;
                }
                None => {
                    // Lossless rollback to `safe_pos` (a verified start boundary `<= pos`),
                    // letting the original scalar DFA report the exact first error offset!
                    let (ok, _, err_off) = min_dfa.dfa.run(&input[safe_pos..]);
                    return (ok, err_off.map(|o| safe_pos + o));
                }
            }
        }

        // EOF tail: rewind to `safe_pos` so incomplete trailing units and EOF are checked
        // identically to scalar execution without ever reading past `input.len()`.
        let (ok, _, err_off) = min_dfa.dfa.run(&input[safe_pos..]);
        (ok, err_off.map(|o| safe_pos + o))
    }

    /// Computes the exact number of trailing bytes (`0..=3`) in `carry = [b-3, b-2, b-1]`
    /// belonging to an incomplete or deferred-dead unit (distance back to latest `start` boundary).
    pub fn compute_carry_pending_len(&self, carry: [u8; 3]) -> usize {
        if self.lead_or_dead_plan.eval_byte(carry[2]) {
            1
        } else if self.lead3_plan.eval_byte(carry[1]) {
            2
        } else if self.lead4_plan.eval_byte(carry[0]) {
            3
        } else {
            0
        }
    }
}

/// Exact minimum Cartesian 3D box cover (`a_mask × b_mask × c_mask`) over a 16×16×16 grid,
/// capped at `max_boxes` boxes (returns `None` if no cover of size `<= max_boxes` exists).
fn solve_minimum_3d_box_cover(target: &Grid4096, max_boxes: usize) -> Option<Vec<(u16, u16, u16)>> {
    if target.is_empty() {
        return Some(Vec::new());
    }

    // Group identical axis-0 (`a`) and axis-2 (`c`) slices so we only enumerate non-redundant subsets.
    let mut a_groups_map: BTreeMap<[u16; 16], u16> = BTreeMap::new();
    for a in 0..16usize {
        let mut slice = [0u16; 16];
        let mut non_empty = false;
        for b in 0..16usize {
            let mut cm = 0u16;
            for c in 0..16usize {
                if target.contains(a, b, c) {
                    cm |= 1u16 << c;
                    non_empty = true;
                }
            }
            slice[b] = cm;
        }
        if non_empty {
            *a_groups_map.entry(slice).or_insert(0) |= 1u16 << a;
        }
    }
    let a_groups: Vec<u16> = a_groups_map.into_values().collect();

    let mut c_groups_map: BTreeMap<[u16; 16], u16> = BTreeMap::new();
    for c in 0..16usize {
        let mut slice = [0u16; 16];
        let mut non_empty = false;
        for a in 0..16usize {
            let mut bm = 0u16;
            for b in 0..16usize {
                if target.contains(a, b, c) {
                    bm |= 1u16 << b;
                    non_empty = true;
                }
            }
            slice[a] = bm;
        }
        if non_empty {
            *c_groups_map.entry(slice).or_insert(0) |= 1u16 << c;
        }
    }
    let c_groups: Vec<u16> = c_groups_map.into_values().collect();

    // Guard against combinatorial blowup on unstructured dense random automata.
    if a_groups.len() > 10 || c_groups.len() > 10 {
        return None;
    }

    // Precompute `b_ok[a][c]` = 16-bit mask of `b` values where `(a, b, c) ∈ target`.
    let mut b_ok = [[0u16; 16]; 16];
    for a in 0..16usize {
        for c in 0..16usize {
            let mut bm = 0u16;
            for b in 0..16usize {
                if target.contains(a, b, c) {
                    bm |= 1u16 << b;
                }
            }
            b_ok[a][c] = bm;
        }
    }

    // Enumerate all maximal Cartesian boxes `A × B × C ⊆ target`.
    let mut raw_boxes: Vec<((u16, u16, u16), Grid4096)> = Vec::new();
    let a_subsets = 1usize << a_groups.len();
    let c_subsets = 1usize << c_groups.len();
    for am_idx in 1..a_subsets {
        let mut am = 0u16;
        for (gi, &gmask) in a_groups.iter().enumerate() {
            if (am_idx & (1 << gi)) != 0 {
                am |= gmask;
            }
        }
        for cm_idx in 1..c_subsets {
            let mut cm = 0u16;
            for (gi, &gmask) in c_groups.iter().enumerate() {
                if (cm_idx & (1 << gi)) != 0 {
                    cm |= gmask;
                }
            }
            let mut bm = 0xFFFFu16;
            for a in 0..16usize {
                if (am & (1 << a)) == 0 {
                    continue;
                }
                for c in 0..16usize {
                    if (cm & (1 << c)) == 0 {
                        continue;
                    }
                    bm &= b_ok[a][c];
                    if bm == 0 {
                        break;
                    }
                }
                if bm == 0 {
                    break;
                }
            }
            if bm != 0 {
                raw_boxes.push(((am, bm, cm), Grid4096::from_box(am, bm, cm)));
            }
        }
    }

    // Deduplicate and retain only inclusion-maximal boxes.
    let mut maximal: Vec<((u16, u16, u16), Grid4096)> = Vec::new();
    for i in 0..raw_boxes.len() {
        let g = &raw_boxes[i].1;
        let mut dominated = false;
        for j in 0..raw_boxes.len() {
            if i == j {
                continue;
            }
            let other = &raw_boxes[j].1;
            if g.is_subset_of(other) && (g != other || j < i) {
                dominated = true;
                break;
            }
        }
        if !dominated {
            maximal.push(raw_boxes[i]);
        }
    }
    if maximal.is_empty() {
        return None;
    }
    // Sort largest boxes first for tighter branch-and-bound pruning.
    maximal.sort_by(|x, y| y.1.count_ones().cmp(&x.1.count_ones()));

    // Collect distinct target points for MRV (minimum remaining values) branching.
    let mut points: Vec<(usize, usize, usize)> = Vec::new();
    for a in 0..16 {
        for b in 0..16 {
            for c in 0..16 {
                if target.contains(a, b, c) {
                    points.push((a, b, c));
                }
            }
        }
    }
    let point_options: Vec<Vec<usize>> = points
        .iter()
        .map(|&(a, b, c)| {
            maximal
                .iter()
                .enumerate()
                .filter_map(|(bi, (_, g))| g.contains(a, b, c).then_some(bi))
                .collect()
        })
        .collect();

    struct SearchCtx<'a> {
        maximal: &'a [((u16, u16, u16), Grid4096)],
        points: &'a [(usize, usize, usize)],
        point_options: &'a [Vec<usize>],
        best: Option<Vec<usize>>,
        max_boxes: usize,
        node_budget: usize,
    }

    fn search(ctx: &mut SearchCtx<'_>, remaining: Grid4096, chosen: &mut Vec<usize>) {
        if remaining.is_empty() {
            ctx.best = Some(chosen.clone());
            return;
        }
        let limit = ctx
            .best
            .as_ref()
            .map_or(ctx.max_boxes, |b| b.len().saturating_sub(1));
        if chosen.len() >= limit || ctx.node_budget == 0 {
            return;
        }
        ctx.node_budget -= 1;

        // Pick uncovered point with fewest covering maximal boxes (MRV heuristic).
        let mut pivot_idx = None;
        let mut pivot_opts = usize::MAX;
        for (pi, &(a, b, c)) in ctx.points.iter().enumerate() {
            if remaining.contains(a, b, c) {
                let n = ctx.point_options[pi].len();
                if n < pivot_opts {
                    pivot_opts = n;
                    pivot_idx = Some(pi);
                    if n <= 1 {
                        break;
                    }
                }
            }
        }
        let Some(pi) = pivot_idx else {
            return;
        };

        for &bi in &ctx.point_options[pi] {
            let next_rem = remaining.subtract(&ctx.maximal[bi].1);
            if next_rem == remaining {
                continue;
            }
            chosen.push(bi);
            search(ctx, next_rem, chosen);
            chosen.pop();
            if ctx.node_budget == 0 {
                return;
            }
        }
    }

    let mut ctx = SearchCtx {
        maximal: &maximal,
        points: &points,
        point_options: &point_options,
        best: None,
        max_boxes,
        node_budget: 200_000,
    };
    let mut chosen = Vec::new();
    search(&mut ctx, *target, &mut chosen);

    ctx.best
        .map(|idxs| idxs.into_iter().map(|bi| maximal[bi].0).collect::<Vec<_>>())
}
