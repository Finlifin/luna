import Flurry.Neo.Concurrency.Order

namespace Flurry.Neo.Concurrency.History

variable {ι : Type} (h : History ι)

/-- Ranks need not be dense. Injectivity on one object suffices for totality.
Initialization is a write at rank zero and is included on the write side
of coherence. The first operation in a fresh atomic epoch initializes it. -/
structure Modification : Prop where
  unique : ∀ w x, h.Writes w → h.Writes x → h.Same w x → h.mo w = h.mo x → w = x
  initZero : ∀ i, h.Init i → h.mo i = 0
  initial : ∀ i, h.Reads i ∨ h.Writes i → ∃ z, h.Init z ∧ h.Writes z ∧ h.Same z i
  source : ∀ r, h.Reads r → h.RF (h.source r) r
  immediate : ∀ r, h.RMW r → h.Predecessor (h.source r) r
  ww : ∀ w x, h.Writes w → h.Writes x → h.Same w x → h.HB w x → h.mo w < h.mo x
  wr : ∀ w r, h.Writes w → h.Reads r → h.Same w r → h.HB w r → h.mo w ≤ h.mo (h.source r)
  rw : ∀ r w, h.Reads r → h.Writes w → h.Same r w → h.HB r w → h.mo (h.source r) < h.mo w
  rr : ∀ r s, h.Reads r → h.Reads s → h.Same r s → h.HB r s →
    h.mo (h.source r) ≤ h.mo (h.source s)

/-- The stronger latest-write constraint is conditional on the all-SC
fragment. Initializes are implicit before that order. The proposal leaves
mixed ordering, fence pairing and out-of-thin-air cycles open. -/
def AllSC : Prop := ∀ i, h.Reads i ∨ h.Writes i → h.Init i ∨ h.SC i

structure Sequential : Prop where
  unique : ∀ i j, h.SC i → h.SC j → h.sc i = h.sc j → i = j
  hb : ∀ i j, h.SC i → h.SC j → h.HB i j → h.sc i < h.sc j
  mo : ∀ i j, h.SC i → h.SC j → h.Writes i → h.Writes j → h.Same i j →
    h.mo i < h.mo j → h.sc i < h.sc j
  earlier : h.AllSC → ∀ r, h.Reads r → h.Init (h.source r) ∨ h.sc (h.source r) < h.sc r
  latest : h.AllSC → ∀ r w, h.Reads r → h.Writes w → h.Same w r → h.SC w →
    h.sc w < h.sc r → ¬ h.Init (h.source r) ∧ h.sc w ≤ h.sc (h.source r)

/-- Require a unique publication for each observed ticket. A result may
have multiple waiters. Tickets are incarnation-specific. -/
def Matched : Prop :=
  ∀ r t, h.act r = .receive t → ∃ w, h.act w = .publish t ∧ ∀ i, h.act i = .publish t → i = w

/-- Serialization enforced when switching access mode. The caller still
owes exclusive control, liveness and representation evidence at the handoff.
Overlapping atomic objects of distinct widths cannot silently coexist. -/
def Switch (i j : ι) : Prop :=
  ∃ x y, (h.act i).access = some x ∧ (h.act j).access = some y ∧
    x.area.Overlap y.area ∧ (x.atomicEpoch ≠ none ∨ y.atomicEpoch ≠ none) ∧
    ¬ x.SameAtomic y

/-- This is an execution-graph predicate. The storage and control models
must additionally justify accesses, resource transfer, lifetime, actual
thread placement, external I/O and ticket creation. -/
structure Consistent : Prop where
  valid : ∀ i, (h.act i).Valid
  ticks : ∀ i j, (h.event i).thread = (h.event j).thread →
    (h.event i).tick = (h.event j).tick → i = j
  matched : h.Matched
  acyclic : ∀ i, ¬ h.HB i i
  noRace : h.RaceFree
  mode : ∀ i j, h.Switch i j → h.HB i j ∨ h.HB j i
  plain : h.PlainReads
  atomic : h.Modification
  sequential : h.Sequential

variable {h}

theorem Modification.total {w x : ι} (laws : h.Modification)
    (a : h.Writes w) (b : h.Writes x) (s : h.Same w x) (diff : w ≠ x) :
    h.mo w < h.mo x ∨ h.mo x < h.mo w := by
  have ne : h.mo w ≠ h.mo x := fun eq => diff (laws.unique _ _ a b s eq)
  omega

theorem Modification.initial_unique {u v : ι} (laws : h.Modification)
    (a : h.Init u) (b : h.Init v) (wa : h.Writes u) (wb : h.Writes v)
    (s : h.Same u v) : u = v :=
  laws.unique _ _ wa wb s ((laws.initZero _ a).trans (laws.initZero _ b).symm)

theorem Modification.source_not_future {r : ι} (laws : h.Modification)
    (load : h.Reads r) : ¬ h.HB r (h.source r) := by
  have rf := laws.source _ load
  intro future
  have same : h.Same (h.source r) r := rf.2.2.1
  exact Nat.lt_irrefl _ (laws.rw _ _ load rf.1 (Eq.symm same) future)

theorem Modification.read_monotone {r s : ι} (laws : h.Modification)
    (a : h.Reads r) (b : h.Reads s) (same : h.Same r s) (before : h.SB r s)
    (older : h.mo (h.source s) < h.mo (h.source r)) : False :=
  Nat.not_lt_of_le (laws.rr _ _ a b same (HB.sb before)) older

theorem Modification.rmw_excludes {r x : ι} (laws : h.Modification)
    (rmw : h.RMW r) (wr : h.Writes x) (same : h.Same x r)
    (prior : h.mo x < h.mo r) : h.mo x ≤ h.mo (h.source r) := by
  apply Nat.le_of_not_lt
  intro later
  exact (laws.immediate _ rmw).2 _ wr same later prior

/-- Extending the tail by an RMW that reads from it keeps the release
sequence. The proof uses immediacy in modification order. -/
theorem Modification.extend_release {head prev next : ι} (laws : h.Modification)
    (seq : h.ReleaseSeq head prev) (rmw : h.RMW next) (src : h.source next = prev) :
    h.ReleaseSeq head next := by
  obtain ⟨wr, rel, _, hp, earlier, chain⟩ := seq
  have sn := (laws.source next rmw.1).2.2.1
  rw [src] at sn
  have hn : h.Same head next := Eq.trans hp sn
  have pred := laws.immediate next rmw
  rw [src] at pred
  refine ⟨wr, rel, rmw.2, hn, Nat.le_trans earlier (Nat.le_of_lt pred.1), ?_⟩
  intro x wx same later le
  have xn : h.Same x next := Eq.trans same hn
  by_cases eq : h.mo x = h.mo next
  · have eqx := laws.unique x next wx rmw.2 xn eq
    exact eqx.symm ▸ rmw
  · have lt : h.mo x < h.mo next := by omega
    exact chain _ wx same later (Nat.le_of_not_lt (fun gt => pred.2 x wx xn gt lt))

theorem Consistent.asymmetric (laws : h.Consistent) {i j : ι}
    (fwd : h.HB i j) : ¬ h.HB j i :=
  fun back => laws.acyclic _ (HB.trans fwd back)

theorem Consistent.ordered (laws : h.Consistent) {i j : ι}
    (ne : i ≠ j) (conflict : (h.act i).Hazard (h.act j)) :
    h.HB i j ∨ h.HB j i := by
  by_cases eq : (h.event i).thread = (h.event j).thread
  · have diff : (h.event i).tick ≠ (h.event j).tick :=
      fun e => ne (laws.ticks i j eq e)
    by_cases lt : (h.event i).tick < (h.event j).tick
    · exact Or.inl (HB.sb ⟨eq, lt⟩)
    · exact Or.inr (HB.sb ⟨eq.symm, by omega⟩)
  · by_cases fwd : h.HB i j
    · exact Or.inl fwd
    · by_cases back : h.HB j i
      · exact Or.inr back
      · exact (laws.noRace i j ⟨eq, conflict, fwd, back⟩).elim

theorem Consistent.reclamation (laws : h.Consistent) {free use : ι} {s : Span}
    {x : Access} (ne : free ≠ use) (kill : h.act free = .plain s .endLifetime false)
    (access : (h.act use).access = some x) (intersection : s.Overlap x.area) :
    h.HB free use ∨ h.HB use free := by
  apply laws.ordered ne
  rw [kill]
  exact Action.endLifetime_hazard access intersection

theorem Visible.unique_of_ordered {i j r : ι} {p : ByteLoc} {v w : Nat}
    (a : h.Visible p i r v) (b : h.Visible p j r w)
    (ordered : i = j ∨ h.HB i j ∨ h.HB j i) : v = w := by
  rcases ordered with e | fwd | back
  · subst j
    exact a.2.unique b.2
  · exact (a.1.2.2 _ b.1.1 fwd b.1.2.1).elim
  · exact (b.1.2.2 _ a.1.1 back a.1.2.1).elim

/-- The only mutation that may supply this byte past publication is the
published write. The hypotheses allow arbitrarily many older writes. -/
theorem Consistent.read_published (laws : h.Consistent) {w r : ι}
    {p : ByteLoc} {value observed : Nat} (published : h.HB w r)
    (supply : (h.act w).Supplies p value) (read : (h.act r).Requires p observed)
    (unique : ∀ x, (h.act x).Mutates p → h.HB x r → x = w ∨ h.HB x w) :
    observed = value := by
  obtain ⟨x, hx⟩ := laws.plain _ _ _ read
  rcases unique _ hx.1.1 hx.1.2.1 with eq | earlier
  · subst x
    exact hx.2.unique supply
  · exact (hx.1.2.2 _ supply.mutates earlier published).elim

end Flurry.Neo.Concurrency.History
