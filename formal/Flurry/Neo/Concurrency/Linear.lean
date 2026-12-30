import Flurry.Neo.Concurrency.Consistency

/-!
Finite order extension for the serial-interleaving goal in Proposal 0015 §3.
The construction counts predecessors, then breaks ties by event identity.
It does not require a preselected execution order.
-/
namespace Flurry.Neo.Concurrency

namespace Extension

variable {ι : Type} (R : ι → ι → Prop) [DecidableRel R]

def count (i : ι) : List ι → Nat
  | [] => 0
  | x :: xs => count i xs + (if R x i then 1 else 0)

theorem monotone {i j : ι} (incl : ∀ x, R x i → R x j) (xs : List ι) :
    count R i xs ≤ count R j xs := by
  induction xs with
  | nil => exact Nat.le_refl _
  | cons x xs ih =>
    rw [count, count]
    by_cases hx : R x i
    · rw [ite_eq_left hx, ite_eq_left (incl x hx)]
      omega
    · rw [ite_eq_right hx]
      split <;> omega

theorem increases {i j : ι} (incl : ∀ x, R x i → R x j) (irr : ¬ R i i)
    (edge : R i j) (xs : List ι) (member : i ∈ xs) :
    count R i xs < count R j xs := by
  induction xs with
  | nil => cases member
  | cons x xs ih =>
    rw [count, count]
    rcases List.mem_cons.mp member with eq | inside
    · subst x
      rw [ite_eq_right irr, ite_eq_left edge]
      have le := monotone R incl xs
      omega
    · have lt := ih inside
      by_cases hx : R x i
      · rw [ite_eq_left hx, ite_eq_left (incl x hx)]
        omega
      · rw [ite_eq_right hx]
        split <;> omega

theorem blocks {n a b : Nat} {i j : Fin n} (lt : a < b) :
    a * n + i.val < b * n + j.val := by
  have le := Nat.mul_le_mul_right n (show a + 1 ≤ b from lt)
  rw [Nat.succ_mul] at le
  have bound := i.isLt
  omega

theorem finite {n : Nat} (rel : Fin n → Fin n → Prop)
    (irr : ∀ i, ¬ rel i i) (trans : ∀ i j k, rel i j → rel j k → rel i k) :
    ∃ f : Fin n → Nat, (∀ i j, f i = f j → i = j) ∧
      ∀ i j, rel i j → f i < f j := by
  classical
  let size := fun i => count rel i (List.finRange n)
  let f := fun i : Fin n => size i * n + i.val
  have less : ∀ i j, size i < size j → f i < f j := by
    intro i j e
    exact blocks (i := i) (j := j) e
  refine ⟨f, ?_, ?_⟩
  · intro i j eq
    have nlt : ¬ size i < size j := fun e => Nat.ne_of_lt (less i j e) eq
    have ngt : ¬ size j < size i := fun e => Nat.ne_of_lt (less j i e) eq.symm
    have same : size i = size j := by omega
    change size i * n + i.val = size j * n + j.val at eq
    rw [same] at eq
    exact Fin.ext (Nat.add_left_cancel eq)
  · intro i j e
    apply less
    exact increases rel (fun x p => trans x i j p e) (irr i) e (List.finRange n)
      (by simp)

end Extension

namespace History
variable {ι : Type} (h : History ι)

def BeforeEq (i j : ι) : Prop := i = j ∨ h.HB i j

/-- A path of HB edges and SC-order edges compresses to a path containing
at most one SC edge because HB on SC events already respects SC order. -/
def Joint (i j : ι) : Prop :=
  h.HB i j ∨ ∃ x y, h.BeforeEq i x ∧ h.SC x ∧ h.sc x < h.sc y ∧ h.SC y ∧ h.BeforeEq y j

variable {h}

theorem BeforeEq.trans {i j k : ι} (x : h.BeforeEq i j) (y : h.BeforeEq j k) :
    h.BeforeEq i k := by
  rcases x with rfl | a
  · exact y
  rcases y with rfl | b
  · exact Or.inr a
  exact Or.inr (HB.trans a b)

theorem Sequential.before {i j : ι} (seq : h.Sequential) (x : h.SC i) (y : h.SC j)
    (e : h.BeforeEq i j) : h.sc i ≤ h.sc j := by
  rcases e with rfl | prior
  · exact Nat.le_refl _
  · exact Nat.le_of_lt (seq.hb i j x y prior)

theorem Consistent.joint_irrefl (laws : h.Consistent) (i : ι) : ¬ h.Joint i i := by
  rintro (cyc | ⟨x, y, a, sx, lt, sy, b⟩)
  · exact laws.acyclic i cyc
  · exact Nat.not_lt_of_le (laws.sequential.before sy sx (b.trans a)) lt

theorem Sequential.joint_trans (seq : h.Sequential) (i j k : ι)
    (u : h.Joint i j) (v : h.Joint j k) : h.Joint i k := by
  rcases u with p | ⟨a, b, ia, sa, ab, sb, bj⟩
  · rcases v with q | ⟨c, d, jc, sc, cd, sd, dk⟩
    · exact Or.inl (HB.trans p q)
    · exact Or.inr ⟨c, d, BeforeEq.trans (Or.inr p) jc, sc, cd, sd, dk⟩
  · rcases v with q | ⟨c, d, jc, sc, cd, sd, dk⟩
    · exact Or.inr ⟨a, b, ia, sa, ab, sb, bj.trans (Or.inr q)⟩
    · have bc := seq.before sb sc (bj.trans jc)
      exact Or.inr ⟨a, d, ia, sa, Nat.lt_trans (Nat.lt_of_lt_of_le ab bc) cd, sd, dk⟩

structure Linear (g : History ι) where
  rank : ι → Nat
  unique : ∀ i j, rank i = rank j → i = j
  hb : ∀ i j, g.HB i j → rank i < rank j
  sc : ∀ i j, g.SC i → g.SC j → g.sc i < g.sc j → rank i < rank j

theorem Consistent.linearize {n : Nat} {g : History (Fin n)} (laws : g.Consistent) :
    Nonempty g.Linear := by
  obtain ⟨rank, inj, ordered⟩ :=
    Extension.finite g.Joint laws.joint_irrefl laws.sequential.joint_trans
  exact ⟨⟨rank, inj, fun i j hb => ordered i j (Or.inl hb),
    fun i j si sj lt => ordered i j (Or.inr ⟨i, j, Or.inl rfl, si, lt, sj, Or.inl rfl⟩)⟩⟩

theorem Linear.of_conflict (s : h.Linear) (laws : h.Consistent) {i j : ι}
    (lt : s.rank i < s.rank j) (hazard : (h.act i).Hazard (h.act j)) : h.HB i j := by
  have ne : i ≠ j := fun eq => Nat.ne_of_lt lt (congrArg s.rank eq)
  rcases laws.ordered ne hazard with p | q
  · exact p
  · exact (Nat.lt_irrefl _ (Nat.lt_trans lt (s.hb _ _ q))).elim

theorem Linear.sc_back (s : h.Linear) (laws : h.Consistent) {i j : ι}
    (si : h.SC i) (sj : h.SC j) (lt : s.rank i < s.rank j) : h.sc i < h.sc j := by
  have ne : h.sc i ≠ h.sc j := fun eq =>
    Nat.ne_of_lt lt (congrArg s.rank (laws.sequential.unique i j si sj eq))
  have nlt : ¬ h.sc j < h.sc i :=
    fun rev => Nat.lt_irrefl _ (Nat.lt_trans lt (s.sc j i sj si rev))
  omega

end History
end Flurry.Neo.Concurrency
