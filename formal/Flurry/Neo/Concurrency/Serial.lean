import Flurry.Neo.Concurrency.Linear

namespace Flurry.Neo.Concurrency

theorem Action.Requires.ordinary {a : Action} {p : ByteLoc} {v : Nat}
    (req : a.Requires p v) : ∃ x, a.access = some x ∧ x.atomicEpoch = none ∧ x.area.Covers p := by
  cases a with
  | plain s op vol =>
    cases op with
    | read n => exact ⟨⟨s, false, none⟩, rfl, rfl, req.1⟩
    | moveOut n => exact ⟨⟨s, true, none⟩, rfl, rfl, req.1⟩
    | _ => cases req
  | _ => cases req

theorem Action.Mutates.conflict {a b : Action} {p : ByteLoc}
    (writer : a.Mutates p) (other : ∃ x, b.access = some x ∧ x.atomicEpoch = none ∧ x.area.Covers p) :
    b.Hazard a := by
  obtain ⟨x, hx, wr, xp⟩ := writer
  obtain ⟨y, hy, ordinary, yp⟩ := other
  exact ⟨y, x, hy, hx, Access.Hazard.ordinary ordinary ⟨⟨p, yp, xp⟩, Or.inr wr⟩⟩

namespace History

variable {ι : Type} (h : History ι)

/-- Explicit fragment hypotheses. Ordinary reads have ordinary sources.
Initialization of an atomic epoch is complete before use. The latter
comes from the lifetime and transfer proof at the operating boundary. -/
structure SerialFragment : Prop where
  all : h.AllSC
  ordinary : ∀ r p v w, (h.act r).Requires p v → h.Visible p w r v →
    ∃ x, (h.act w).access = some x ∧ x.atomicEpoch = none ∧ x.area.Covers p
  initialized : ∀ z i, h.Init z → (h.Reads i ∨ h.Writes i) →
    h.Same z i → ¬ h.Init i → h.HB z i

variable {h}

theorem Reads.not_init {r : ι} (a : h.Reads r) : ¬ h.Init r := by
  unfold Reads at a
  unfold Init
  cases e : h.act r with
  | atomic action =>
    rw [e] at a
    change action.cmd.reads = true at a
    change ¬ action.cmd.initializes = true
    cases f : action.cmd <;> rw [f] at a <;> simp [Command.reads, Command.initializes] at a ⊢
  | _ => rw [e] at a; cases a

theorem Init.not_sc {i : ι} (a : h.Init i) : ¬ h.SC i := by
  intro sc
  unfold Init at a
  unfold SC at sc
  cases e : h.act i with
  | atomic op =>
    rw [e] at a sc
    change op.cmd.initializes = true at a
    change op.cmd.order = .seqCst at sc
    cases f : op.cmd <;> rw [f] at a sc <;> simp [Command.initializes, Command.order] at a sc
  | _ => rw [e] at a; cases a

/-- No mutation that was hidden by a schedule can slide between the
ordinary source and read when serializing a race-free execution. -/
theorem Linear.ordinary_latest (s : h.Linear) (laws : h.Consistent)
    (fragment : h.SerialFragment) {r : ι} {p : ByteLoc} {v : Nat}
    (read : (h.act r).Requires p v) :
    ∃ w, (h.act w).Supplies p v ∧ s.rank w < s.rank r ∧
      ∀ x, (h.act x).Mutates p → s.rank w < s.rank x → s.rank x < s.rank r → False := by
  obtain ⟨w, visible⟩ := laws.plain _ _ _ read
  have ordinary := fragment.ordinary _ _ _ _ read visible
  refine ⟨w, visible.2, s.hb _ _ visible.1.2.1, ?_⟩
  intro x mutation left right
  have wx := s.of_conflict laws left (mutation.conflict ordinary)
  have xr := s.of_conflict laws right (mutation.conflict read.ordinary).symm
  exact visible.1.2.2 x mutation wx xr

theorem Linear.atomic_latest (s : h.Linear) (laws : h.Consistent)
    (fragment : h.SerialFragment) {r : ι} (read : h.Reads r) :
    h.RF (h.source r) r ∧ s.rank (h.source r) < s.rank r ∧
      ∀ x, h.Writes x → h.Same x r → s.rank (h.source r) < s.rank x →
        s.rank x < s.rank r → False := by
  have rf := laws.atomic.source r read
  have sr := (fragment.all r (Or.inl read)).resolve_left read.not_init
  refine ⟨rf, ?_, ?_⟩
  · rcases fragment.all _ (Or.inr rf.1) with init | sc
    · exact s.hb _ _ (fragment.initialized _ _ init (Or.inl read) rf.2.2.1 read.not_init)
    · rcases laws.sequential.earlier fragment.all r read with initial | lt
      · exact (initial.not_sc sc).elim
      · exact s.sc _ _ sc sr lt
  · intro x write same left right
    have sameSrc : h.Same x (h.source r) := Eq.trans same (Eq.symm rf.2.2.1)
    rcases fragment.all x (Or.inr write) with init | sc
    · by_cases initSrc : h.Init (h.source r)
      · have eq := laws.atomic.initial_unique init initSrc write rf.1 sameSrc
        exact Nat.ne_of_lt left (congrArg s.rank eq.symm)
      · have prior := fragment.initialized x _ init (Or.inr rf.1) sameSrc initSrc
        exact Nat.lt_irrefl _ (Nat.lt_trans left (s.hb _ _ prior))
    · have before := s.sc_back laws sc sr right
      obtain ⟨notInit, le⟩ := laws.sequential.latest fragment.all r x read write same sc before
      have scSrc := (fragment.all _ (Or.inr rf.1)).resolve_left notInit
      exact Nat.not_lt_of_le le (s.sc_back laws scSrc sc left)

/-- A single global order witnesses all ordinary byte observations and
atomic reads. This is an execution-graph result and does not address the
independent question of whether a backend preserves this graph. -/
structure Serial (g : History ι) (s : g.Linear) : Prop where
  ordinary : ∀ r p v, (g.act r).Requires p v →
    ∃ w, (g.act w).Supplies p v ∧ s.rank w < s.rank r ∧
      ∀ x, (g.act x).Mutates p → s.rank w < s.rank x → s.rank x < s.rank r → False
  atomic : ∀ r, g.Reads r → g.RF (g.source r) r ∧ s.rank (g.source r) < s.rank r ∧
    ∀ x, g.Writes x → g.Same x r → s.rank (g.source r) < s.rank x →
      s.rank x < s.rank r → False

theorem Consistent.serial_interleaving {n : Nat} {g : History (Fin n)}
    (laws : g.Consistent) (fragment : g.SerialFragment) : ∃ s, g.Serial s := by
  obtain ⟨s⟩ := laws.linearize
  exact ⟨s, fun _ _ _ read => s.ordinary_latest laws fragment read,
    fun _ read => s.atomic_latest laws fragment read⟩

end History
end Flurry.Neo.Concurrency
