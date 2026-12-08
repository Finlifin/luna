//! Compact `u32`-literal CDCL(T) solver combining Tseitin CNF, unit propagation (BCP),
//! 1-UIP conflict clause learning & non-chronological backjumping, and Nelson-Oppen
//! theory fixpoint propagation across `congruence`, `integer`, `rows`, `classification`,
//! and `subtype` / `traits`.

use rustc_hash::FxHashMap;
use semantic_pool::{TermId, TypeRef};
use smallvec::{SmallVec, smallvec};

use crate::classification::{
    ClassificationConstraints, ClassificationStatus, check_classification,
};
use crate::congruence::EGraph;
use crate::context::{LocalPtcStack, PtcQueryWorld};
use crate::formula::{Atom, Budget, CmpOp, Formula, QueryOutcome};
use crate::integer::{IntegerConstraints, IntegerStatus, check_integer_and_bitvec};
use crate::rows::{RowConstraints, RowStatus, check_rows};
use crate::subtype::{RelationConstraints, RelationStatus, check_relations};

// ── Compact 32-Bit Literal Encoding ──────────────────────────────────────────

/// Compact 32-bit propositional literal: `(var_id << 1) | polarity_bit` (`0` = pos, `1` = neg).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lit(pub u32);

impl Lit {
    #[inline(always)]
    pub const fn pos(var: u32) -> Self {
        Self(var << 1)
    }

    #[inline(always)]
    pub const fn neg(var: u32) -> Self {
        Self((var << 1) | 1)
    }

    #[inline(always)]
    pub const fn var(self) -> u32 {
        self.0 >> 1
    }

    #[inline(always)]
    pub const fn is_pos(self) -> bool {
        (self.0 & 1) == 0
    }

    #[inline(always)]
    pub const fn negate(self) -> Self {
        Self(self.0 ^ 1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Decision,
    Clause(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SatOutcome {
    Sat,
    Unsat,
    Unknown,
    BudgetExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TheoryOutcome {
    Consistent,
    Conflict,
    Unknown,
}

// ── Public Solver Entrypoints ────────────────────────────────────────────────

/// Decide entailment `stack.assumptions ⊨ goal` in `world` within `budget`.
pub fn entails<W: PtcQueryWorld + ?Sized>(
    stack: &LocalPtcStack,
    world: &mut W,
    goal: &Formula,
    mut budget: Budget,
) -> QueryOutcome {
    // 1. Check whether `assumptions ∧ ¬goal` is unsatisfiable (proves `Valid`).
    let negated_goal = goal.clone().negate();
    match solve_sat(stack, world, Some(&negated_goal), &mut budget) {
        SatOutcome::Unsat => return QueryOutcome::Valid,
        SatOutcome::BudgetExhausted => return QueryOutcome::BudgetExhausted,
        SatOutcome::Unknown => return QueryOutcome::Unknown,
        SatOutcome::Sat => {}
    }

    // 2. Check whether `assumptions ∧ goal` is unsatisfiable (proves `Refuted`).
    match solve_sat(stack, world, Some(goal), &mut budget) {
        SatOutcome::Unsat => QueryOutcome::Refuted,
        SatOutcome::BudgetExhausted => QueryOutcome::BudgetExhausted,
        SatOutcome::Sat | SatOutcome::Unknown => QueryOutcome::Unknown,
    }
}

/// Decide satisfiability of `stack.assumptions ∧ formula` in `world` within `budget`.
pub fn is_satisfiable<W: PtcQueryWorld + ?Sized>(
    stack: &LocalPtcStack,
    world: &mut W,
    formula: &Formula,
    mut budget: Budget,
) -> QueryOutcome {
    match solve_sat(stack, world, Some(formula), &mut budget) {
        SatOutcome::Sat => QueryOutcome::Valid,
        SatOutcome::Unsat => QueryOutcome::Refuted,
        SatOutcome::Unknown => QueryOutcome::Unknown,
        SatOutcome::BudgetExhausted => QueryOutcome::BudgetExhausted,
    }
}

// ── CDCL(T) Engine ───────────────────────────────────────────────────────────

struct CdclSolver {
    atom_to_var: FxHashMap<Atom, u32>,
    /// `Some(atom)` for theory variables, `None` for Tseitin structural auxiliaries.
    var_atoms: Vec<Option<Atom>>,
    clauses: Vec<SmallVec<[Lit; 4]>>,
    /// Assignment per variable (`None` = unassigned).
    assign: Vec<Option<bool>>,
    /// Decision level at which variable was assigned.
    level: Vec<u32>,
    /// Implication reason per assigned variable.
    reason: Vec<Option<Reason>>,
    /// Assignment trail in chronological order.
    trail: Vec<Lit>,
    /// Start index in `trail` of each decision level `1..=current_level`.
    trail_lim: Vec<usize>,
    /// Current propagation head index in `trail`.
    qhead: usize,
    /// Immediate level-0 contradiction discovered during clausification.
    trivially_unsat: bool,
}

impl CdclSolver {
    fn new() -> Self {
        Self {
            atom_to_var: FxHashMap::default(),
            var_atoms: Vec::new(),
            clauses: Vec::new(),
            assign: Vec::new(),
            level: Vec::new(),
            reason: Vec::new(),
            trail: Vec::new(),
            trail_lim: Vec::new(),
            qhead: 0,
            trivially_unsat: false,
        }
    }

    #[inline]
    fn decision_level(&self) -> u32 {
        self.trail_lim.len() as u32
    }

    fn alloc_var(&mut self, atom: Option<Atom>) -> u32 {
        let id = self.var_atoms.len() as u32;
        self.var_atoms.push(atom);
        self.assign.push(None);
        self.level.push(0);
        self.reason.push(None);
        id
    }

    fn intern_atom(&mut self, atom: Atom) -> Lit {
        match atom {
            Atom::TypeNeq(a, b) => self.intern_atom(Atom::TypeEq(a, b)).negate(),
            Atom::IntCmp(CmpOp::Gt, a, b) => {
                self.intern_atom(Atom::IntCmp(CmpOp::Le, a, b)).negate()
            }
            Atom::IntCmp(CmpOp::Ge, a, b) => self.intern_atom(Atom::IntCmp(CmpOp::Le, b, a)),
            Atom::IntCmp(CmpOp::Lt, a, b) => {
                self.intern_atom(Atom::IntCmp(CmpOp::Le, b, a)).negate()
            }
            other => {
                if let Some(&v) = self.atom_to_var.get(&other) {
                    return Lit::pos(v);
                }
                let v = self.alloc_var(Some(other.clone()));
                self.atom_to_var.insert(other, v);
                Lit::pos(v)
            }
        }
    }

    fn add_clause(&mut self, mut clause: SmallVec<[Lit; 4]>) -> Option<usize> {
        // Deduplicate & check tautology (`L ∨ ¬L`).
        clause.sort_unstable();
        clause.dedup();
        for i in 0..clause.len() {
            if i + 1 < clause.len() && clause[i] == clause[i + 1].negate() {
                return None;
            }
        }
        if clause.is_empty() {
            self.trivially_unsat = true;
            return None;
        }
        let cid = self.clauses.len();
        self.clauses.push(clause);
        Some(cid)
    }

    /// Assert a top-level formula directly into the CNF clause database.
    fn assert_formula(
        &mut self,
        formula: &Formula,
        budget: &mut Budget,
    ) -> Result<(), QueryOutcome> {
        budget.tick()?;
        if self.trivially_unsat {
            return Ok(());
        }
        match formula {
            Formula::True => Ok(()),
            Formula::False => {
                self.trivially_unsat = true;
                Ok(())
            }
            Formula::And(items) => {
                for item in items {
                    self.assert_formula(item, budget)?;
                }
                Ok(())
            }
            Formula::Not(inner) => self.assert_negated(inner, budget),
            Formula::Atom(Atom::IntCmp(CmpOp::Eq, a, b)) => {
                // `a == b` <=> `a <= b ∧ b <= a`
                let l1 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *a, *b));
                let l2 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *b, *a));
                self.add_clause(smallvec![l1]);
                self.add_clause(smallvec![l2]);
                Ok(())
            }
            Formula::Atom(Atom::IntCmp(CmpOp::Ne, a, b)) => {
                // `a != b` <=> `a < b ∨ b < a` <=> `¬(b <= a) ∨ ¬(a <= b)`
                let l1 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *b, *a)).negate();
                let l2 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *a, *b)).negate();
                self.add_clause(smallvec![l1, l2]);
                Ok(())
            }
            Formula::Or(items) => {
                let mut clause: SmallVec<[Lit; 4]> = SmallVec::with_capacity(items.len());
                for item in items {
                    match self.encode_formula(item, budget)? {
                        Encoded::Const(true) => return Ok(()),
                        Encoded::Const(false) => {}
                        Encoded::Lit(l) => clause.push(l),
                    }
                }
                self.add_clause(clause);
                Ok(())
            }
            Formula::Implies(lhs, rhs) => {
                let mut clause: SmallVec<[Lit; 4]> = SmallVec::new();
                match self.encode_formula(lhs, budget)? {
                    Encoded::Const(false) => return Ok(()),
                    Encoded::Const(true) => {}
                    Encoded::Lit(l) => clause.push(l.negate()),
                }
                match self.encode_formula(rhs, budget)? {
                    Encoded::Const(true) => return Ok(()),
                    Encoded::Const(false) => {}
                    Encoded::Lit(l) => clause.push(l),
                }
                self.add_clause(clause);
                Ok(())
            }
            other => match self.encode_formula(other, budget)? {
                Encoded::Const(true) => Ok(()),
                Encoded::Const(false) => {
                    self.trivially_unsat = true;
                    Ok(())
                }
                Encoded::Lit(l) => {
                    self.add_clause(smallvec![l]);
                    Ok(())
                }
            },
        }
    }

    fn assert_negated(
        &mut self,
        formula: &Formula,
        budget: &mut Budget,
    ) -> Result<(), QueryOutcome> {
        budget.tick()?;
        match formula {
            Formula::True => {
                self.trivially_unsat = true;
                Ok(())
            }
            Formula::False => Ok(()),
            Formula::Not(inner) => self.assert_formula(inner, budget),
            Formula::Or(items) => {
                for item in items {
                    self.assert_negated(item, budget)?;
                }
                Ok(())
            }
            Formula::Implies(lhs, rhs) => {
                self.assert_formula(lhs, budget)?;
                self.assert_negated(rhs, budget)
            }
            Formula::Atom(Atom::IntCmp(CmpOp::Eq, a, b)) => {
                let l1 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *b, *a)).negate();
                let l2 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *a, *b)).negate();
                self.add_clause(smallvec![l1, l2]);
                Ok(())
            }
            Formula::Atom(Atom::IntCmp(CmpOp::Ne, a, b)) => {
                let l1 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *a, *b));
                let l2 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *b, *a));
                self.add_clause(smallvec![l1]);
                self.add_clause(smallvec![l2]);
                Ok(())
            }
            other => match self.encode_formula(other, budget)? {
                Encoded::Const(true) => {
                    self.trivially_unsat = true;
                    Ok(())
                }
                Encoded::Const(false) => Ok(()),
                Encoded::Lit(l) => {
                    self.add_clause(smallvec![l.negate()]);
                    Ok(())
                }
            },
        }
    }

    fn encode_formula(
        &mut self,
        formula: &Formula,
        budget: &mut Budget,
    ) -> Result<Encoded, QueryOutcome> {
        budget.tick()?;
        match formula {
            Formula::True => Ok(Encoded::Const(true)),
            Formula::False => Ok(Encoded::Const(false)),
            Formula::Atom(Atom::IntCmp(CmpOp::Eq, a, b)) => {
                let l1 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *a, *b));
                let l2 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *b, *a));
                Ok(Encoded::Lit(self.tseitin_and(&[l1, l2])))
            }
            Formula::Atom(Atom::IntCmp(CmpOp::Ne, a, b)) => {
                let l1 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *a, *b));
                let l2 = self.intern_atom(Atom::IntCmp(CmpOp::Le, *b, *a));
                Ok(Encoded::Lit(self.tseitin_and(&[l1, l2]).negate()))
            }
            Formula::Atom(atom) => Ok(Encoded::Lit(self.intern_atom(atom.clone()))),
            Formula::Not(inner) => match self.encode_formula(inner, budget)? {
                Encoded::Const(b) => Ok(Encoded::Const(!b)),
                Encoded::Lit(l) => Ok(Encoded::Lit(l.negate())),
            },
            Formula::And(items) => {
                let mut lits: SmallVec<[Lit; 4]> = SmallVec::with_capacity(items.len());
                for item in items {
                    match self.encode_formula(item, budget)? {
                        Encoded::Const(false) => return Ok(Encoded::Const(false)),
                        Encoded::Const(true) => {}
                        Encoded::Lit(l) => lits.push(l),
                    }
                }
                match lits.len() {
                    0 => Ok(Encoded::Const(true)),
                    1 => Ok(Encoded::Lit(lits[0])),
                    _ => Ok(Encoded::Lit(self.tseitin_and(&lits))),
                }
            }
            Formula::Or(items) => {
                let mut lits: SmallVec<[Lit; 4]> = SmallVec::with_capacity(items.len());
                for item in items {
                    match self.encode_formula(item, budget)? {
                        Encoded::Const(true) => return Ok(Encoded::Const(true)),
                        Encoded::Const(false) => {}
                        Encoded::Lit(l) => lits.push(l),
                    }
                }
                match lits.len() {
                    0 => Ok(Encoded::Const(false)),
                    1 => Ok(Encoded::Lit(lits[0])),
                    _ => Ok(Encoded::Lit(self.tseitin_or(&lits))),
                }
            }
            Formula::Implies(lhs, rhs) => {
                let mut lits: SmallVec<[Lit; 2]> = SmallVec::new();
                match self.encode_formula(lhs, budget)? {
                    Encoded::Const(false) => return Ok(Encoded::Const(true)),
                    Encoded::Const(true) => {}
                    Encoded::Lit(l) => lits.push(l.negate()),
                }
                match self.encode_formula(rhs, budget)? {
                    Encoded::Const(true) => return Ok(Encoded::Const(true)),
                    Encoded::Const(false) => {}
                    Encoded::Lit(l) => lits.push(l),
                }
                match lits.len() {
                    0 => Ok(Encoded::Const(false)),
                    1 => Ok(Encoded::Lit(lits[0])),
                    _ => Ok(Encoded::Lit(self.tseitin_or(&lits))),
                }
            }
        }
    }

    /// Encode `aux <=> (l_1 ∧ ... ∧ l_k)`.
    fn tseitin_and(&mut self, lits: &[Lit]) -> Lit {
        let aux = Lit::pos(self.alloc_var(None));
        // aux => l_i  <=>  (¬aux ∨ l_i)
        let mut back: SmallVec<[Lit; 4]> = SmallVec::with_capacity(lits.len() + 1);
        back.push(aux);
        for &l in lits {
            self.add_clause(smallvec![aux.negate(), l]);
            back.push(l.negate());
        }
        // (l_1 ∧ ... ∧ l_k) => aux  <=>  (aux ∨ ¬l_1 ∨ ... ∨ ¬l_k)
        self.add_clause(back);
        aux
    }

    /// Encode `aux <=> (l_1 ∨ ... ∨ l_k)`.
    fn tseitin_or(&mut self, lits: &[Lit]) -> Lit {
        let aux = Lit::pos(self.alloc_var(None));
        let mut fwd: SmallVec<[Lit; 4]> = SmallVec::with_capacity(lits.len() + 1);
        fwd.push(aux.negate());
        for &l in lits {
            // l_i => aux  <=>  (aux ∨ ¬l_i)
            self.add_clause(smallvec![aux, l.negate()]);
            fwd.push(l);
        }
        // aux => (l_1 ∨ ... ∨ l_k)  <=>  (¬aux ∨ l_1 ∨ ... ∨ l_k)
        self.add_clause(fwd);
        aux
    }

    #[inline]
    fn lit_val(&self, lit: Lit) -> Option<bool> {
        self.assign[lit.var() as usize].map(|v| if lit.is_pos() { v } else { !v })
    }

    fn enqueue(&mut self, lit: Lit, reason: Reason) -> bool {
        if let Some(cur) = self.lit_val(lit) {
            return cur;
        }
        let v = lit.var() as usize;
        self.assign[v] = Some(lit.is_pos());
        self.level[v] = self.decision_level();
        self.reason[v] = Some(reason);
        self.trail.push(lit);
        true
    }

    fn backtrack(&mut self, target_level: u32) {
        if self.decision_level() <= target_level {
            return;
        }
        let cut = self.trail_lim[target_level as usize];
        while self.trail.len() > cut {
            let lit = self.trail.pop().unwrap();
            let v = lit.var() as usize;
            self.assign[v] = None;
            self.level[v] = 0;
            self.reason[v] = None;
        }
        self.trail_lim.truncate(target_level as usize);
        self.qhead = self.trail.len();
    }

    /// Boolean Constraint Propagation (BCP). Returns `Some(conflict_clause_id)` on falsified clause.
    fn propagate_bcp(&mut self, budget: &mut Budget) -> Result<Option<usize>, QueryOutcome> {
        loop {
            let mut propagated = false;
            for cid in 0..self.clauses.len() {
                budget.tick()?;
                let mut satisfied = false;
                let mut unassigned_lit: Option<Lit> = None;
                let mut unassigned_count = 0usize;
                for &lit in &self.clauses[cid] {
                    match self.lit_val(lit) {
                        Some(true) => {
                            satisfied = true;
                            break;
                        }
                        Some(false) => {}
                        None => {
                            unassigned_lit = Some(lit);
                            unassigned_count += 1;
                            if unassigned_count > 1 {
                                break;
                            }
                        }
                    }
                }
                if satisfied {
                    continue;
                }
                if unassigned_count == 0 {
                    return Ok(Some(cid));
                }
                if unassigned_count == 1 {
                    let unit = unassigned_lit.unwrap();
                    if !self.enqueue(unit, Reason::Clause(cid)) {
                        return Ok(Some(cid));
                    }
                    propagated = true;
                }
            }
            self.qhead = self.trail.len();
            if !propagated {
                return Ok(None);
            }
        }
    }

    /// 1-UIP conflict analysis returning `(learnt_clause, backjump_level)` or `None` if UNSAT at level 0.
    fn analyze_conflict(
        &self,
        conflict_lits: &[Lit],
        budget: &mut Budget,
    ) -> Result<Option<(SmallVec<[Lit; 4]>, u32)>, QueryOutcome> {
        let cur_level = self.decision_level();
        if cur_level == 0 {
            return Ok(None);
        }

        let mut seen = vec![false; self.var_atoms.len()];
        let mut learnt: SmallVec<[Lit; 4]> = SmallVec::new();
        let mut counter = 0usize; // literals at `cur_level` still to resolve

        for &lit in conflict_lits {
            let v = lit.var() as usize;
            if !seen[v] {
                seen[v] = true;
                if self.level[v] == cur_level {
                    counter += 1;
                } else if self.level[v] > 0 {
                    learnt.push(lit);
                }
            }
        }

        let mut trail_idx = self.trail.len();
        let mut uip_lit: Option<Lit> = None;

        while counter > 0 {
            budget.tick()?;
            // Find the latest trail literal marked in `seen` at `cur_level`.
            let p = loop {
                if trail_idx == 0 {
                    return Ok(None);
                }
                trail_idx -= 1;
                let candidate = self.trail[trail_idx];
                if seen[candidate.var() as usize] {
                    break candidate;
                }
            };
            counter -= 1;
            if counter == 0 {
                uip_lit = Some(p.negate());
                break;
            }
            if let Some(Reason::Clause(cid)) = self.reason[p.var() as usize] {
                for &lit in &self.clauses[cid] {
                    if lit.var() == p.var() {
                        continue;
                    }
                    let v = lit.var() as usize;
                    if !seen[v] {
                        seen[v] = true;
                        if self.level[v] == cur_level {
                            counter += 1;
                        } else if self.level[v] > 0 {
                            learnt.push(lit);
                        }
                    }
                }
            } else {
                // Reached decision literal early.
                uip_lit = Some(p.negate());
                break;
            }
        }

        let Some(asserting) = uip_lit else {
            return Ok(None);
        };

        let mut result: SmallVec<[Lit; 4]> = SmallVec::with_capacity(learnt.len() + 1);
        result.push(asserting);
        let mut backjump = 0u32;
        for lit in learnt {
            let lv = self.level[lit.var() as usize];
            if lv > backjump {
                backjump = lv;
            }
            result.push(lit);
        }
        Ok(Some((result, backjump)))
    }

    /// Build a conflict clause negating all currently assigned theory literals on the trail.
    fn theory_conflict_clause(&self) -> (SmallVec<[Lit; 4]>, u32) {
        let mut clause: SmallVec<[Lit; 4]> = SmallVec::new();
        let mut max_lv = 0u32;
        for &lit in &self.trail {
            let v = lit.var() as usize;
            if self.var_atoms[v].is_some() {
                let lv = self.level[v];
                if lv > max_lv {
                    max_lv = lv;
                }
                clause.push(lit.negate());
            }
        }
        (clause, max_lv)
    }

    /// Pick the next unassigned variable deterministically (theory variables first).
    fn pick_branch_var(&self) -> Option<u32> {
        for (v, atom) in self.var_atoms.iter().enumerate() {
            if atom.is_some() && self.assign[v].is_none() {
                return Some(v as u32);
            }
        }
        for (v, val) in self.assign.iter().enumerate() {
            if val.is_none() {
                return Some(v as u32);
            }
        }
        None
    }

    /// Check Nelson-Oppen theory consistency of all currently assigned theory literals on the trail.
    fn check_theory<W: PtcQueryWorld + ?Sized>(
        &self,
        stack: &LocalPtcStack,
        world: &mut W,
        budget: &mut Budget,
    ) -> Result<TheoryOutcome, QueryOutcome> {
        let mut egraph = EGraph::new();
        let mut int_c = IntegerConstraints::default();
        let mut row_c = RowConstraints::default();
        let mut cls_c = ClassificationConstraints::default();
        let mut rel_c = RelationConstraints::default();

        // Populate E-graph and theory constraints from assigned theory literals.
        for &lit in &self.trail {
            budget.tick()?;
            let Some(atom) = &self.var_atoms[lit.var() as usize] else {
                continue;
            };
            let truth = lit.is_pos();
            match atom {
                Atom::TypeEq(a, b) => {
                    let na = egraph.intern_type_ref(world, stack, *a, budget)?;
                    let nb = egraph.intern_type_ref(world, stack, *b, budget)?;
                    if truth {
                        egraph.union(na, nb);
                    } else {
                        egraph.add_diseq(na, nb);
                    }
                }
                Atom::TypeNeq(a, b) => {
                    let na = egraph.intern_type_ref(world, stack, *a, budget)?;
                    let nb = egraph.intern_type_ref(world, stack, *b, budget)?;
                    if truth {
                        egraph.add_diseq(na, nb);
                    } else {
                        egraph.union(na, nb);
                    }
                }
                Atom::Subtype(sub, sup) => {
                    let nsub = egraph.intern_type_ref(world, stack, *sub, budget)?;
                    let nsup = egraph.intern_type_ref(world, stack, *sup, budget)?;
                    rel_c.subtypes.push((nsub, nsup, truth));
                }
                Atom::Compatible {
                    domain,
                    left,
                    right,
                } => {
                    let nl = egraph.intern_type_ref(world, stack, *left, budget)?;
                    let nr = egraph.intern_type_ref(world, stack, *right, budget)?;
                    rel_c.compatibles.push((*domain, nl, nr, truth));
                }
                Atom::HasTrait {
                    subject,
                    interface,
                    args,
                } => {
                    let nsubj = egraph.intern_term(world, stack, *subject, budget)?;
                    let raw_args: SmallVec<[TermId; 4]> =
                        world.pool().term_slice(*args).into_iter().collect();
                    let mut arg_nodes = SmallVec::with_capacity(raw_args.len());
                    for &arg in &raw_args {
                        arg_nodes.push(egraph.intern_term(world, stack, arg, budget)?);
                    }
                    rel_c
                        .traits
                        .push((nsubj, *interface, arg_nodes, raw_args, truth));
                }
                Atom::HasKind(subject, kind) => {
                    let nsubj = egraph.intern_term(world, stack, *subject, budget)?;
                    cls_c.kinds.push((nsubj, *kind, truth));
                }
                Atom::HasField {
                    subject,
                    field,
                    field_ty,
                } => {
                    let nsubj = egraph.intern_term(world, stack, *subject, budget)?;
                    let nty = match field_ty.get() {
                        Some(ty) => Some(egraph.intern_term(world, stack, ty, budget)?),
                        None => None,
                    };
                    cls_c.fields.push((nsubj, *field, nty, truth));
                }
                Atom::IntCmp(op, lhs, rhs) => {
                    let nl = egraph.intern_term(world, stack, *lhs, budget)?;
                    let nr = egraph.intern_term(world, stack, *rhs, budget)?;
                    let eff_op = if truth { *op } else { op.negate() };
                    int_c.cmps.push((eff_op, nl, nr));
                    if eff_op == CmpOp::Eq {
                        egraph.union(nl, nr);
                    }
                }
                Atom::IntCongruent {
                    term,
                    remainder,
                    modulus,
                } => {
                    let nt = egraph.intern_term(world, stack, *term, budget)?;
                    int_c.congruences.push((nt, *remainder, *modulus, truth));
                }
                Atom::BitVecWidthEq(lhs, rhs) => {
                    let nl = egraph.intern_term(world, stack, *lhs, budget)?;
                    let nr = egraph.intern_term(world, stack, *rhs, budget)?;
                    int_c.bv_width_eqs.push((nl, nr, truth));
                }
                Atom::BvUnsignedLe { left, right, width } => {
                    let nl = egraph.intern_term(world, stack, *left, budget)?;
                    let nr = egraph.intern_term(world, stack, *right, budget)?;
                    int_c.bv_les.push((*width, false, nl, nr, truth));
                }
                Atom::BvSignedLe { left, right, width } => {
                    let nl = egraph.intern_term(world, stack, *left, budget)?;
                    let nr = egraph.intern_term(world, stack, *right, budget)?;
                    int_c.bv_les.push((*width, true, nl, nr, truth));
                }
                Atom::ErrorRowSubset(lhs, rhs) => {
                    let nl = egraph.intern_term(world, stack, *lhs, budget)?;
                    let nr = egraph.intern_term(world, stack, *rhs, budget)?;
                    row_c.error_subsets.push((nl, nr, truth));
                }
                Atom::ErrorRowDisjoint(lhs, rhs) => {
                    let nl = egraph.intern_term(world, stack, *lhs, budget)?;
                    let nr = egraph.intern_term(world, stack, *rhs, budget)?;
                    row_c.error_disjoints.push((nl, nr, truth));
                }
                Atom::ErrorRowContains { row, label } => {
                    let nrow = egraph.intern_term(world, stack, *row, budget)?;
                    let nlab = egraph.intern_term(world, stack, *label, budget)?;
                    row_c.error_contains.push((nrow, nlab, truth));
                }
                Atom::EffectRowSubset(lhs, rhs) => {
                    let nl = egraph.intern_term(world, stack, *lhs, budget)?;
                    let nr = egraph.intern_term(world, stack, *rhs, budget)?;
                    row_c.effect_subsets.push((nl, nr, truth));
                }
                Atom::EffectRowDisjoint(lhs, rhs) => {
                    let nl = egraph.intern_term(world, stack, *lhs, budget)?;
                    let nr = egraph.intern_term(world, stack, *rhs, budget)?;
                    row_c.effect_disjoints.push((nl, nr, truth));
                }
                Atom::EffectRowContains { row, op, args } => {
                    let nrow = egraph.intern_term(world, stack, *row, budget)?;
                    let raw_args = world.pool().term_slice(*args);
                    let mut arg_nodes = SmallVec::with_capacity(raw_args.len());
                    for arg in raw_args {
                        arg_nodes.push(egraph.intern_term(world, stack, arg, budget)?);
                    }
                    row_c.effect_contains.push((nrow, *op, arg_nodes, truth));
                }
                Atom::NotSized(subject) => {
                    let nsubj = egraph.intern_term(world, stack, *subject, budget)?;
                    cls_c.not_sized.push((nsubj, truth));
                }
                Atom::Matches {
                    domain,
                    subject,
                    pattern,
                } => {
                    let nsubj = egraph.intern_term(world, stack, *subject, budget)?;
                    cls_c.matches.push((*domain, nsubj, pattern.clone(), truth));
                }
            }
        }

        // Nelson-Oppen theory combination fixpoint (bounded to 16 rounds).
        for _ in 0..16 {
            budget.tick()?;
            // 1. Congruence closure + injectivity + constructor clash + occurs check.
            if egraph.propagate(budget)?.is_err() {
                return Ok(TheoryOutcome::Conflict);
            }

            let mut new_unions = false;

            // 2. Integer difference logic + CRT + BitVecWidthEq + fixed-width BitVec orders.
            match check_integer_and_bitvec(world.pool(), &egraph, &int_c, budget)? {
                IntegerStatus::Conflict => return Ok(TheoryOutcome::Conflict),
                IntegerStatus::Unknown => return Ok(TheoryOutcome::Unknown),
                IntegerStatus::Consistent { implied_unions } => {
                    for (a, b) in implied_unions {
                        if !egraph.same_class(a, b) {
                            egraph.union(a, b);
                            new_unions = true;
                        }
                    }
                }
            }

            // 3. Strictly separated Error Row & Effect Row decision procedures.
            let error_subset_adj = match check_rows(world, stack, &mut egraph, &row_c, budget)? {
                RowStatus::Conflict => return Ok(TheoryOutcome::Conflict),
                RowStatus::Consistent {
                    error_subset_adj,
                    implied_unions,
                } => {
                    for (a, b) in implied_unions {
                        if !egraph.same_class(a, b) {
                            egraph.union(a, b);
                            new_unions = true;
                        }
                    }
                    error_subset_adj
                }
            };

            // 4. Classification (`TypeKind`), `HasField`, `NotSized`, `Matches`.
            match check_classification(world, stack, &mut egraph, &cls_c, budget)? {
                ClassificationStatus::Conflict => return Ok(TheoryOutcome::Conflict),
                ClassificationStatus::Unknown => return Ok(TheoryOutcome::Unknown),
                ClassificationStatus::Consistent { implied_unions } => {
                    for (a, b) in implied_unions {
                        if !egraph.same_class(a, b) {
                            egraph.union(a, b);
                            new_unions = true;
                        }
                    }
                }
            }

            if new_unions {
                continue;
            }

            // 5. Directional `Subtype`, non-transitive `Compatible`, and `HasTrait`.
            match check_relations(world, stack, &egraph, &error_subset_adj, &rel_c, budget)? {
                RelationStatus::Conflict => return Ok(TheoryOutcome::Conflict),
                RelationStatus::Consistent => return Ok(TheoryOutcome::Consistent),
            }
        }

        Ok(TheoryOutcome::Unknown)
    }

    /// Run CDCL(T) main search loop.
    fn solve<W: PtcQueryWorld + ?Sized>(
        &mut self,
        stack: &LocalPtcStack,
        world: &mut W,
        budget: &mut Budget,
    ) -> SatOutcome {
        if self.trivially_unsat {
            return SatOutcome::Unsat;
        }

        loop {
            // 1. Boolean unit propagation (BCP).
            let bcp_conflict = match self.propagate_bcp(budget) {
                Ok(c) => c,
                Err(_) => return SatOutcome::BudgetExhausted,
            };

            if let Some(cid) = bcp_conflict {
                let conflict_lits = self.clauses[cid].clone();
                let analysed = match self.analyze_conflict(&conflict_lits, budget) {
                    Ok(a) => a,
                    Err(_) => return SatOutcome::BudgetExhausted,
                };
                let Some((learnt, backjump)) = analysed else {
                    return SatOutcome::Unsat;
                };
                self.backtrack(backjump);
                let asserting = learnt[0];
                let new_cid = self.clauses.len();
                self.clauses.push(learnt);
                self.enqueue(asserting, Reason::Clause(new_cid));
                continue;
            }

            // 2. Theory consistency check on the current partial assignment.
            let theory_res = match self.check_theory(stack, world, budget) {
                Ok(r) => r,
                Err(_) => return SatOutcome::BudgetExhausted,
            };

            match theory_res {
                TheoryOutcome::Unknown => return SatOutcome::Unknown,
                TheoryOutcome::Conflict => {
                    let (t_clause, max_lv) = self.theory_conflict_clause();
                    if max_lv == 0 || t_clause.is_empty() {
                        return SatOutcome::Unsat;
                    }
                    self.backtrack(max_lv);
                    let analysed = match self.analyze_conflict(&t_clause, budget) {
                        Ok(a) => a,
                        Err(_) => return SatOutcome::BudgetExhausted,
                    };
                    let Some((learnt, backjump)) = analysed else {
                        return SatOutcome::Unsat;
                    };
                    self.backtrack(backjump);
                    let asserting = learnt[0];
                    let new_cid = self.clauses.len();
                    self.clauses.push(learnt);
                    self.enqueue(asserting, Reason::Clause(new_cid));
                    continue;
                }
                TheoryOutcome::Consistent => {}
            }

            // 3. Pick next decision variable, or finish (`Sat`) if all variables are assigned!
            let Some(next_var) = self.pick_branch_var() else {
                return SatOutcome::Sat;
            };
            if (self.decision_level() as usize) >= budget.max_depth {
                return SatOutcome::BudgetExhausted;
            }
            self.trail_lim.push(self.trail.len());
            self.enqueue(Lit::pos(next_var), Reason::Decision);
        }
    }
}

enum Encoded {
    Const(bool),
    Lit(Lit),
}

fn solve_sat<W: PtcQueryWorld + ?Sized>(
    stack: &LocalPtcStack,
    world: &mut W,
    extra: Option<&Formula>,
    budget: &mut Budget,
) -> SatOutcome {
    let mut solver = CdclSolver::new();
    for assumption in stack.assumptions() {
        if solver.assert_formula(assumption, budget).is_err() {
            return SatOutcome::BudgetExhausted;
        }
    }
    if let Some(f) = extra {
        if solver.assert_formula(f, budget).is_err() {
            return SatOutcome::BudgetExhausted;
        }
    }
    solver.solve(stack, world, budget)
}

#[allow(dead_code)]
fn _type_ref_check(_tr: TypeRef) {}
