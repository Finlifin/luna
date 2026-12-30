import Flurry.Neo.Concurrency.Consistency

/-! A compiler may insert silent steps or compress their numbering. The
per-thread embedding need not respect the relative numeric order of ticks on
different threads. The proof transports the whole execution graph. -/

namespace Flurry.Neo.Concurrency

structure Clock where
  tick : Nat → Nat → Nat
  strict : ∀ tid a b, a < b → tick tid a < tick tid b

theorem Clock.lt_iff (c : Clock) {thread a b : Nat} :
    c.tick thread a < c.tick thread b ↔ a < b := by
  constructor
  · intro lt
    by_cases eq : a = b
    · subst b
      exact (Nat.lt_irrefl _ lt).elim
    · by_cases before : a < b
      · exact before
      · have rev : b < a := by omega
        exact (Nat.lt_irrefl _ (Nat.lt_trans lt (c.strict thread b a rev))).elim
  · exact c.strict thread a b

theorem Clock.injective (c : Clock) {thread a b : Nat}
    (eq : c.tick thread a = c.tick thread b) : a = b := by
  have no₁ : ¬ a < b := fun e => Nat.ne_of_lt (c.strict thread a b e) eq
  have no₂ : ¬ b < a := fun e => Nat.ne_of_lt (c.strict thread b a e) eq.symm
  omega

namespace History

variable {ι : Type} (h : History ι) (c : Clock)

def retime : History ι :=
  { h with event := fun i =>
      { h.event i with tick := c.tick (h.event i).thread (h.event i).tick } }

theorem retime_sb {i j : ι} : (h.retime c).SB i j ↔ h.SB i j := by
  change ((h.event i).thread = (h.event j).thread ∧
    c.tick (h.event i).thread (h.event i).tick <
    c.tick (h.event j).thread (h.event j).tick) ↔ _
  constructor
  · rintro ⟨tid, lt⟩
    rw [tid] at lt
    exact ⟨tid, c.lt_iff.mp lt⟩
  · rintro ⟨tid, lt⟩
    refine ⟨tid, ?_⟩
    rw [tid]
    exact c.lt_iff.mpr lt

theorem retime_hb {i j : ι} : (h.retime c).HB i j ↔ h.HB i j := by
  constructor
  · intro edge
    exact edge.least h.HB (fun _ _ a => HB.sb ((h.retime_sb c).mp a))
      (fun _ _ a => HB.sw a) (fun _ _ _ a b => HB.trans a b)
  · intro edge
    exact edge.least (h.retime c).HB (fun _ _ a => HB.sb ((h.retime_sb c).mpr a))
      (fun _ _ a => HB.sw a) (fun _ _ _ a b => HB.trans a b)

theorem retime_race {i j : ι} : (h.retime c).Race i j ↔ h.Race i j := by
  unfold Race
  simp only [h.retime_hb c] <;> rfl

theorem retime_last {p : ByteLoc} {w r : ι} :
    (h.retime c).Last p w r ↔ h.Last p w r := by
  constructor
  · rintro ⟨m, e, latest⟩
    exact ⟨m, (h.retime_hb c).mp e, fun x chg prior later =>
      latest x chg ((h.retime_hb c).mpr prior) ((h.retime_hb c).mpr later)⟩
  · rintro ⟨m, e, latest⟩
    exact ⟨m, (h.retime_hb c).mpr e, fun x chg prior later =>
      latest x chg ((h.retime_hb c).mp prior) ((h.retime_hb c).mp later)⟩

variable {h}

theorem Modification.retime (laws : h.Modification) : (h.retime c).Modification where
  unique := laws.unique
  initZero := laws.initZero
  initial := laws.initial
  source := laws.source
  immediate := laws.immediate
  ww := fun i j w x same e => laws.ww i j w x same ((h.retime_hb c).mp e)
  wr := fun i j w x same e => laws.wr i j w x same ((h.retime_hb c).mp e)
  rw := fun i j w x same e => laws.rw i j w x same ((h.retime_hb c).mp e)
  rr := fun i j w x same e => laws.rr i j w x same ((h.retime_hb c).mp e)

theorem Sequential.retime (laws : h.Sequential) : (h.retime c).Sequential where
  unique := laws.unique
  hb := fun i j a b e => laws.hb i j a b ((h.retime_hb c).mp e)
  mo := laws.mo
  earlier := laws.earlier
  latest := laws.latest

theorem Consistent.retime (laws : h.Consistent) : (h.retime c).Consistent where
  valid := laws.valid
  ticks := by
    intro i j tid eq
    change (h.event i).thread = (h.event j).thread at tid
    change c.tick (h.event i).thread (h.event i).tick =
      c.tick (h.event j).thread (h.event j).tick at eq
    rw [tid] at eq
    exact laws.ticks i j tid (c.injective eq)
  matched := laws.matched
  acyclic := fun i e => laws.acyclic i ((h.retime_hb c).mp e)
  noRace := fun i j r => laws.noRace i j ((h.retime_race c).mp r)
  mode := fun i j dif =>
    (laws.mode i j dif).imp (h.retime_hb c).mpr (h.retime_hb c).mpr
  plain := by
    intro r p v read
    obtain ⟨w, hw⟩ := laws.plain r p v read
    exact ⟨w, (h.retime_last c).mpr hw.1, hw.2⟩
  atomic := laws.atomic.retime c
  sequential := laws.sequential.retime c

/-- A widened ordinary write can invalidate a parallel partition, even if
all byte values outside the left partition would have been preserved. -/
theorem forbidden_widening {i j : ι} {id gen base left right a b : Nat}
    (nonempty : 0 < right)
    (different : (h.event i).thread ≠ (h.event j).thread)
    (wide : h.act i = .plain ⟨id, gen, base, left + right⟩ (.write a) false)
    (neighbor : h.act j = .plain ⟨id, gen, base + left, right⟩ (.write b) false)
    (parallel₁ : ¬ h.HB i j) (parallel₂ : ¬ h.HB j i) : h.Race i j := by
  refine ⟨different, ?_, parallel₁, parallel₂⟩
  rw [wide, neighbor]
  exact Action.ordinary_writes_hazard
    (Span.adjacent_widening id gen base left right nonempty).2

end History
end Flurry.Neo.Concurrency
