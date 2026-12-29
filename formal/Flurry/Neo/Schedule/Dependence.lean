import Flurry.Neo.Schedule.Replay

namespace Flurry.Neo.Schedule

variable {κ ι σ α : Type}

/-- Each key denotes one independent component. Memory keys may be
coarse regions. A key for implicit flags is distinct from a virtual
register holding a materialized condition. -/
structure Footprint (κ : Type) where
  reads : List κ := []
  writes : List κ := []
  pinned : Bool := false
  deriving Repr, DecidableEq

def Agree (view : σ → κ → α) (ks : List κ) (s t : σ) : Prop :=
  ∀ k, k ∈ ks → view s k = view t k

/-- A write's new value depends only on the read footprint. For a
partial-register definition its old value must therefore be included
in the read footprint unless the hardware clears the other bits. -/
structure Local (view : σ → κ → α) (step : σ → σ) (f : Footprint κ) : Prop where
  frame : ∀ s k, k ∉ f.writes → view (step s) k = view s k
  stable : ∀ s t, Agree view f.reads s t →
    Agree view f.writes (step s) (step t)

/-- A whole-machine state may include hidden components, provided that
observational equality on every key implies equality of states. -/
def Separates (view : σ → κ → α) : Prop :=
  ∀ s t, (∀ k, view s k = view t k) → s = t

section Hazards
variable [DecidableEq κ]

def apart (xs ys : List κ) : Bool :=
  xs.all fun x => decide (x ∉ ys)

theorem apart_iff (xs ys : List κ) :
    apart xs ys = true ↔ ∀ k, k ∈ xs → k ∉ ys := by
  simp [apart, List.all_eq_true]

theorem apart_flip {xs ys : List κ} (h : apart xs ys = true) : apart ys xs = true := by
  rw [apart_iff] at *
  exact fun k hy hx => h k hx hy

/-- RAW, WAR and WAW. Read/read pairs may overlap. -/
def independent (a b : Footprint κ) : Bool :=
  (!a.pinned && !b.pinned) &&
    ((apart a.writes b.reads && apart a.reads b.writes) && apart a.writes b.writes)

theorem independent_spec {a b : Footprint κ} (h : independent a b = true) :
    (a.pinned = false ∧ b.pinned = false) ∧
    ((apart a.writes b.reads = true ∧ apart a.reads b.writes = true) ∧
      apart a.writes b.writes = true) := by
  simpa [independent] using h

theorem independent_symm {a b : Footprint κ} (h : independent a b = true) :
    independent b a = true := by
  obtain ⟨⟨ha, hb⟩, ⟨raw, war⟩, waw⟩ := independent_spec h
  simp [independent, ha, hb, apart_flip raw, apart_flip war, apart_flip waw]

theorem independent_commute {view : σ → κ → α} (sep : Separates view)
    {sa sb : σ → σ} {a b : Footprint κ}
    (la : Local view sa a) (lb : Local view sb b)
    (h : independent a b = true) (s : σ) : sb (sa s) = sa (sb s) := by
  obtain ⟨_, ⟨raw, war⟩, waw⟩ := independent_spec h
  have ra : Agree view a.reads (sb s) s :=
    fun k hk => lb.frame s k ((apart_iff _ _).mp war k hk)
  have rb : Agree view b.reads (sa s) s :=
    fun k hk => la.frame s k ((apart_iff _ _).mp (apart_flip raw) k hk)
  apply sep
  intro k
  by_cases ha : k ∈ a.writes
  · rw [lb.frame _ k ((apart_iff _ _).mp waw k ha)]
    exact (la.stable _ _ ra k ha).symm
  · rw [la.frame _ k ha]
    by_cases hb : k ∈ b.writes
    · exact lb.stable _ _ rb k hb
    · rw [lb.frame _ k hb, lb.frame s k hb, la.frame s k ha]

def mayPass (fp : ι → Footprint κ) (a b : ι) : Bool :=
  independent (fp a) (fp b)

/-- Opaque instructions (including calls, explicit traps and volatile
events) can run arbitrary code. They are never commuted on this path. -/
theorem local_commutes {fp : ι → Footprint κ} {view : σ → κ → α}
    {step : ι → σ → σ} (sep : Separates view)
    (law : ∀ i, (fp i).pinned = false → Local view (step i) (fp i)) :
    Commutes (mayPass fp) step := by
  intro a b h
  have pair := (independent_spec (a := fp a) (b := fp b) h).1
  exact independent_commute sep (law a pair.1) (law b pair.2) h

theorem local_replay [DecidableEq ι] {fp : ι → Footprint κ}
    {view : σ → κ → α} {step : ι → σ → σ} (sep : Separates view)
    (law : ∀ i, (fp i).pinned = false → Local view (step i) (fp i))
    {src dst : List ι} (h : check (mayPass fp) src dst = true) :
    src.Perm dst ∧ ∀ s, run step src s = run step dst s :=
  check_spec (local_commutes sep law) h

theorem pinned_order [DecidableEq ι] {fp : ι → Footprint κ}
    {src dst : List ι} (h : check (mayPass fp) src dst = true) :
    src.filter (fun i => (fp i).pinned) = dst.filter (fun i => (fp i).pinned) :=
  check_filter _ (fun a b e => Or.inl
    (independent_spec (a := fp a) (b := fp b) e).1.1) h

/-!
A concrete dataflow semantics, parameterized by the value domain and
evaluation of opcodes. The evaluator receives exactly the captured
operands. Definitions commit simultaneously and all read the old state,
including tied sources. The `barrier` callback handles opaque operations.
-/
end Hazards

section Transfer


abbrev Bank (κ α : Type) := κ → α

def inspect (s : Bank κ α) (k : κ) := s k

theorem bank_separates : Separates (inspect (κ := κ) (α := α)) :=
  fun _ _ h => funext h

theorem capture_eq {ks : List κ} {s t : Bank κ α} (h : Agree inspect ks s t) :
    ks.map s = ks.map t := by
  induction ks with
  | nil => rfl
  | cons k ks ih =>
    have he : s k = t k := h k (by simp)
    have rest : Agree inspect ks s t := fun x hx => h x (List.mem_cons.mpr (Or.inr hx))
    rw [List.map_cons, List.map_cons, he, ih rest]

variable [DecidableEq κ]

def writeMany (f : Footprint κ) (eval : List α → κ → α) (s : Bank κ α) :
    Bank κ α :=
  fun k => if k ∈ f.writes then eval (f.reads.map s) k else s k

theorem writeMany_local (f : Footprint κ) (eval : List α → κ → α) :
    Local inspect (writeMany f eval) f := by
  constructor
  · intro s k hk
    simp [inspect, writeMany, hk]
  · intro s t h k hk
    simp [inspect, writeMany, hk, capture_eq h]

def dispatch (fp : ι → Footprint κ) (eval : ι → List α → κ → α)
    (barrier : ι → Bank κ α → Bank κ α) (i : ι) : Bank κ α → Bank κ α :=
  if (fp i).pinned then barrier i else writeMany (fp i) (eval i)

theorem dispatch_commutes (fp : ι → Footprint κ) (eval : ι → List α → κ → α)
    (barrier : ι → Bank κ α → Bank κ α) :
    Commutes (mayPass fp) (dispatch fp eval barrier) := by
  apply local_commutes bank_separates
  intro i hi
  simpa [dispatch, hi] using writeMany_local (fp i) (eval i)

end Transfer

end Flurry.Neo.Schedule
