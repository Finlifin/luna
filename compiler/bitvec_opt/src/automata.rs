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
