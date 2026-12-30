import Flurry.Neo.Pipeline.Behavior

namespace Flurry.Neo.Machine
variable {S T : Type}

/-- A backwards diagram. A target instruction may implement many source
steps. A target-only step (e.g. a spill) must consume a well-founded budget
and emit no event. Source-only epilogues can drain before a final observation. -/
structure Diagram (src : Machine S) (dst : Machine T) where
  relates : S → T → Prop
  rank : T → Nat
  accepts : ∀ i, src.Starts i → dst.Starts i
  start : ∀ i t, dst.initial i t → ∃ s, src.initial i s ∧ relates s t
  simulate : ∀ s t a u, relates s t → dst.step t a u →
    (∃ r, src.Plus s a r ∧ relates r u) ∨
      (a = [] ∧ rank u < rank t ∧ relates s u)
  finish : ∀ s t x h, relates s t → dst.final t x h →
    ∃ r, src.Path s [] r ∧ src.final r x h
  block : ∀ s t, relates s t → dst.Stuck t →
    ∃ r, src.Path s [] r ∧ src.Stuck r

namespace Diagram
variable {m : Machine S} {n : Machine T} (d : Diagram m n)
variable {s : S} {t u : T} {a : Trace}

/-- In a nonempty target path, either some step makes progress in the
source, or all steps are silent and the rank decreases strictly. -/
theorem path_rank (h : n.Path t a u) (r : d.relates s t) :
    (∃ v, m.Plus s a v ∧ d.relates v u) ∨
    (a = [] ∧ d.rank u ≤ d.rank t ∧ d.relates s u) := by
  induction h generalizing s with
  | nil => exact .inr ⟨rfl, Nat.le_refl _, r⟩
  | next e _ ih =>
    rcases d.simulate _ _ _ _ r e with ⟨v, p, rv⟩ | ⟨rfl, lt, rv⟩
    · left
      rcases ih rv with ⟨w, q, rw⟩ | ⟨rfl, _, rw⟩
      · exact ⟨w, p.join q.path, rw⟩
      · exact ⟨v, p.join (.nil v), rw⟩
    · rcases ih rv with ok | ⟨rfl, le, rw⟩
      · exact .inl ok
      · exact .inr ⟨rfl, Nat.le_trans le (Nat.le_of_lt lt), rw⟩

theorem plus_rank (h : n.Plus t a u) (r : d.relates s t) :
    (∃ v, m.Plus s a v ∧ d.relates v u) ∨
    (a = [] ∧ d.rank u < d.rank t ∧ d.relates s u) := by
  cases h with
  | head e es =>
    rcases d.simulate _ _ _ _ r e with ⟨v, p, rv⟩ | ⟨rfl, lt, rv⟩
    · left
      rcases d.path_rank es rv with ⟨w, q, rw⟩ | ⟨rfl, _, rw⟩
      · exact ⟨w, p.join q.path, rw⟩
      · exact ⟨v, p.join (.nil v), rw⟩
    · rcases d.path_rank es rv with ok | ⟨rfl, le, rw⟩
      · exact .inl ok
      · exact .inr ⟨rfl, Nat.lt_of_le_of_lt le lt, rw⟩

theorem reaches {i : Input} (h : n.Reaches i a u) :
    ∃ v, m.Reaches i a v ∧ d.relates v u := by
  obtain ⟨t₀, st, p⟩ := h
  obtain ⟨s₀, ss, r⟩ := d.start i t₀ st
  rcases d.path_rank p r with ⟨v, q, rv⟩ | ⟨rfl, _, rv⟩
  · exact ⟨v, ⟨s₀, ss, q.path⟩, rv⟩
  · exact ⟨s₀, ⟨s₀, ss, .nil s₀⟩, rv⟩

def pull (R : T → Tape → Prop) (v : S) (z : Tape) : Prop :=
  ∃ w, d.relates v w ∧ R w z

theorem productive {R : T → Tape → Prop} (prod : n.Productive R) :
    m.Productive (d.pull R) := by
  rintro v z ⟨w, rv, live⟩
  suffices ∀ k, d.rank w < k →
      ∃ a v' tail, m.Plus v a v' ∧ z = Tape.push a tail ∧ d.pull R v' tail from
    this _ (Nat.lt_succ_self _)
  intro k
  induction k generalizing w z with
  | zero => exact fun h => False.elim (Nat.not_lt_zero _ h)
  | succ k ih =>
    intro bound
    obtain ⟨b, w', tail, run, shape, rest⟩ := prod w z live
    rcases d.plus_rank run rv with ⟨v', p, r⟩ | ⟨rfl, lt, r⟩
    · exact ⟨b, v', tail, p, shape, w', r, rest⟩
    · change z = tail at shape
      subst z
      exact ih tail w' r rest (Nat.lt_of_lt_of_le lt (Nat.le_of_lt_succ bound))

include d in
theorem sound : m.Refines n where
  accepts := d.accepts
  prefixes _ _ h := by
    obtain ⟨b, _, reach⟩ := h
    obtain ⟨v, p, _⟩ := d.reaches reach
    exact ⟨b, v, p⟩
  termination _ _ h := by
    obtain ⟨_, reach, done⟩ := h
    obtain ⟨_, ⟨s₀, start, p⟩, r⟩ := d.reaches reach
    obtain ⟨v, drain, fin⟩ := d.finish _ _ _ _ r done
    exact ⟨v, ⟨s₀, start, by simpa using p.join drain⟩, fin⟩
  divergence _ _ h := by
    obtain ⟨t₀, start, R, prod, live⟩ := h
    obtain ⟨s₀, init, r⟩ := d.start _ _ start
    exact ⟨s₀, init, d.pull R, d.productive prod, t₀, r, live⟩
  stuck _ _ h := by
    obtain ⟨_, reach, stuck⟩ := h
    obtain ⟨_, ⟨s₀, start, p⟩, r⟩ := d.reaches reach
    obtain ⟨v, drain, blocked⟩ := d.block _ _ r stuck
    exact ⟨v, ⟨s₀, start, by simpa using p.join drain⟩, blocked⟩

/-- The identity pass provides a concrete diagram for disabled stages. -/
def identity (m : Machine S) : Diagram m m where
  relates := Eq
  rank := fun _ => 0
  accepts _ h := h
  start _ s h := ⟨s, h, rfl⟩
  simulate _ _ _ u e p := .inl ⟨u, .single (e.symm ▸ p), rfl⟩
  finish s _ _ _ e p := ⟨s, .nil s, e.symm ▸ p⟩
  block s _ e p := ⟨s, .nil s, e.symm ▸ p⟩

end Diagram
end Flurry.Neo.Machine
