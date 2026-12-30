import Flurry.Neo.Concurrency.Consistency

namespace Flurry.Neo.Concurrency

open History

namespace Litmus

variable {ι : Type} {h : History ι}

/-- The read sees the byte 42. The prior-write condition applies per
byte and allows initialization plus arbitrary earlier writes. -/
theorem publication42 {write send receive read : ι}
    (laws : h.Consistent) (p : ByteLoc) (v : Nat)
    (x : (h.act write).Supplies p 42) (y : (h.act read).Requires p v)
    (before : h.SB write send) (rf : h.RF send receive)
    (rel : (h.act send).order.releases = true)
    (acq : (h.act receive).order.acquires = true) (after : h.SB receive read)
    (prior : ∀ i, (h.act i).Mutates p → h.HB i read → i = write ∨ h.HB i write) :
    v = 42 :=
  laws.read_published (publication before rf rel acq after) x y prior

/-- A failed synchronization obligation rules out the execution regardless
of which value the racy read proposes. -/
theorem missing_publication {w r : ι} {s : Span} {v : Nat}
    (different : (h.event w).thread ≠ (h.event r).thread)
    (write : h.act w = .plain s (.write 42) false)
    (read : h.act r = .plain s (.read v) false)
    (nonempty : 0 < s.width) (noEdges : ∀ i j, ¬ h.SW i j) : ¬ h.Consistent := by
  intro laws
  apply laws.noRace w r
  refine race_of_no_sync different ?_ noEdges
  rw [write, read]
  exact ⟨⟨s, true, none⟩, ⟨s, false, none⟩, rfl, rfl,
    Access.Hazard.ordinary rfl ⟨Span.self_overlap nonempty, Or.inl rfl⟩⟩

/-- A sequentially consistent pointer load cannot substitute for a guard
on the pointee. No hypothesis here depends on the pointer's order. -/
theorem reclamation {free deref : ι} {s : Span} {x : Access}
    (diff : free ≠ deref) (kill : h.act free = .plain s .endLifetime false)
    (access : (h.act deref).access = some x) (overlap : s.Overlap x.area)
    (unprotected : ¬ h.HB deref free) (notFreedFirst : ¬ h.HB free deref) :
    ¬ h.Consistent := by
  intro laws
  exact (laws.reclamation diff kill access overlap).elim notFreedFirst unprotected

theorem sc_load_initial {w r : ι} (laws : h.Consistent) (all : h.AllSC)
    (wr : h.Writes w) (rd : h.Reads r) (a : h.SC w) (b : h.SC r)
    (same : h.Same w r) (init : h.Init (h.source r)) (distinct : w ≠ r) :
    h.sc r < h.sc w := by
  have ne : h.sc w ≠ h.sc r := fun eq => distinct (laws.sequential.unique _ _ a b eq)
  have nlt : ¬ h.sc w < h.sc r := fun lt =>
    (laws.sequential.latest all _ _ rd wr same a lt).1 init
  omega

/-- A: store x, load y. B: store y, load x. "Both zero" means both
read from initialization, independent of any equality on scalar values. -/
theorem no_sc_store_buffering {wx wy rx ry : ι}
    (all : h.AllSC) (aa : h.SB wx ry) (bb : h.SB wy rx)
    (sx : h.SC wx) (sy : h.SC wy) (lx : h.SC rx) (ly : h.SC ry)
    (xw : h.Writes wx) (yw : h.Writes wy) (xr : h.Reads rx) (yr : h.Reads ry)
    (sameX : h.Same wx rx) (sameY : h.Same wy ry)
    (diffX : wx ≠ rx) (diffY : wy ≠ ry)
    (zeroX : h.Init (h.source rx)) (zeroY : h.Init (h.source ry)) :
    ¬ h.Consistent := by
  intro laws
  have h₁ := laws.sequential.hb _ _ sx ly (HB.sb aa)
  have h₂ := sc_load_initial laws all yw yr sy ly sameY zeroY diffY
  have h₃ := laws.sequential.hb _ _ sy lx (HB.sb bb)
  have h₄ := sc_load_initial laws all xw xr sx lx sameX zeroX diffX
  exact Nat.lt_irrefl _ (Nat.lt_trans h₁ (Nat.lt_trans h₂ (Nat.lt_trans h₃ h₄)))

namespace StoreBuffer

inductive Id where
  | initX | initY | spawn | start | wx | ry | wy | rx
  deriving DecidableEq, Repr

open Flurry.Neo.Concurrency.Litmus.StoreBuffer.Id

def x : Object := ⟨⟨1, 1, 0, 1⟩, 0⟩
def y : Object := ⟨⟨1, 1, 1, 1⟩, 0⟩

def event (ord : Order) : Id → Event
  | .initX => ⟨0, 0, .atomic ⟨x, .init 0, 0⟩⟩
  | .initY => ⟨0, 1, .atomic ⟨y, .init 0, 0⟩⟩
  | .spawn => ⟨0, 2, .publish (.spawn 1)⟩
  | .start => ⟨1, 3, .receive (.spawn 1)⟩
  | .wx => ⟨0, 4, .atomic ⟨x, .store ord 1, 0⟩⟩
  | .ry => ⟨0, 5, .atomic ⟨y, .load ord, 0⟩⟩
  | .wy => ⟨1, 4, .atomic ⟨y, .store ord 1, 0⟩⟩
  | .rx => ⟨1, 5, .atomic ⟨x, .load ord, 0⟩⟩

def trace (ord : Order) (rank : Id → Nat) : History Id where
  event := event ord
  source := fun i => match i with
    | .rx => initX
    | .ry => initY
    | _ => i
  mo := fun i => match i with
    | .wx | .wy => 1
    | _ => 0
  sc := rank

/-- The forbidden outcome is independent of the candidate SC order. -/
theorem both_sc_forbidden (rank : Id → Nat) : ¬ (trace .seqCst rank).Consistent := by
  apply no_sc_store_buffering (wx := wx) (ry := ry) (wy := wy) (rx := rx)
  · intro i op
    cases i <;> simp [Reads, Writes, Init, SC, act, trace, event,
      Action.reads, Action.writes, Action.initializes, Action.order,
      Command.reads, Command.writes, Command.initializes, Command.order] at op ⊢
  · exact ⟨rfl, Nat.lt_succ_self 4⟩
  · exact ⟨rfl, Nat.lt_succ_self 4⟩
  all_goals first | rfl | decide

def relaxed : History Id := trace .relaxed (fun _ => 0)

/-- Bound HB using a cut after spawn. The worker's start lies after
publication, while the two post-spawn segments remain incomparable. -/
def Bound (i j : Id) : Prop :=
  (relaxed.event i).tick < (relaxed.event j).tick ∧
  ((relaxed.event i).thread = (relaxed.event j).thread ∨
    ((relaxed.event i).tick ≤ 2 ∧ (relaxed.event j).thread = 1 ∧
      (relaxed.event j).tick ≥ 3))

theorem bound_trans {i j k : Id} (a : Bound i j) (b : Bound j k) : Bound i k := by
  unfold Bound at *
  omega

theorem sw_only {i j : Id} (sw : relaxed.SW i j) : i = spawn ∧ j = start := by
  rcases sw with ⟨t, sent, got⟩ | ⟨acq, _⟩
  · cases i <;> simp [act, relaxed, trace, event] at sent
    subst t
    cases j <;> simp [act, relaxed, trace, event] at got ⊢
  · cases j <;> cases acq

theorem bound {i j : Id} (a : relaxed.HB i j) : Bound i j := by
  apply a.least Bound
  · exact fun _ _ sb => ⟨sb.2, Or.inl sb.1⟩
  · intro u v sw
    obtain ⟨rfl, rfl⟩ := sw_only sw
    exact ⟨by decide, Or.inr ⟨by decide, rfl, by decide⟩⟩
  · exact fun _ _ _ p q => bound_trans p q

theorem writer {i : Id} (h : relaxed.Writes i) :
    i = initX ∨ i = initY ∨ i = wx ∨ i = wy := by
  cases i <;> first | decide | cases h

theorem reader {i : Id} (h : relaxed.Reads i) : i = rx ∨ i = ry := by
  cases i <;> first | decide | cases h

theorem no_sc (i : Id) : ¬ relaxed.SC i := by
  intro e
  cases i <;> cases e

theorem modification : relaxed.Modification := by
  constructor
  · intro i j a b same eq
    rcases writer a with rfl | rfl | rfl | rfl <;>
      rcases writer b with rfl | rfl | rfl | rfl <;>
      simp [Same, act, relaxed, trace, event, Action.object, x, y] at same eq ⊢
  · intro i init
    cases i <;> first | rfl | cases init
  · intro i used
    rcases used with r | w
    · rcases reader r with rfl | rfl
      · exact ⟨initX, rfl, rfl, rfl⟩
      · exact ⟨initY, rfl, rfl, rfl⟩
    · rcases writer w with rfl | rfl | rfl | rfl
      · exact ⟨initX, rfl, rfl, rfl⟩
      · exact ⟨initY, rfl, rfl, rfl⟩
      · exact ⟨initX, rfl, rfl, rfl⟩
      · exact ⟨initY, rfl, rfl, rfl⟩
  · intro i a
    rcases reader a with rfl | rfl <;> exact ⟨rfl, rfl, rfl, rfl, rfl⟩
  · intro i a
    have w := a.2
    rcases reader a.1 with rfl | rfl <;> cases w
  · intro i j a b same edge
    have lt := (bound edge).1
    rcases writer a with rfl | rfl | rfl | rfl <;>
      rcases writer b with rfl | rfl | rfl | rfl <;>
      simp [Same, act, relaxed, trace, event, Action.object, x, y] at same lt ⊢
  · intro i j a b same edge
    have cut := bound edge
    rcases writer a with rfl | rfl | rfl | rfl <;>
      rcases reader b with rfl | rfl <;>
      simp [Bound, Same, act, relaxed, trace, event, Action.object, x, y] at same cut ⊢
  · intro i j a b _ edge
    have lt := (bound edge).1
    rcases reader a with rfl | rfl <;>
      rcases writer b with rfl | rfl | rfl | rfl <;>
      simp [relaxed, trace, event] at lt
  · intro i j a b _ _
    rcases reader a with rfl | rfl <;> rcases reader b with rfl | rfl <;> exact Nat.le_refl _

def ObjAccess (a : Access) : Prop :=
  (a.area = x.area ∨ a.area = y.area) ∧ a.atomicEpoch = some 0

theorem access {i : Id} {a : Access} (e : (relaxed.act i).access = some a) : ObjAccess a := by
  cases i <;> simp [act, relaxed, trace, event, Action.access] at e <;>
    subst a <;> simp [ObjAccess, x, y]

theorem no_mixed {i j : Id} {a b : Access} (ha : (relaxed.act i).access = some a)
    (hb : (relaxed.act j).access = some b) (overlap : a.area.Overlap b.area) :
    a.SameAtomic b := by
  obtain ⟨xa, ea⟩ := access ha
  obtain ⟨xb, eb⟩ := access hb
  refine ⟨?_, 0, ea, eb⟩
  have apart : ¬ x.area.Overlap y.area := Span.disjoint_of_end_le (Nat.le_refl _)
  rcases xa with ax | ay <;> rcases xb with bx | by'
  · exact ax.trans bx.symm
  · rw [ax, by'] at overlap
    exact (apart overlap).elim
  · rw [ay, bx] at overlap
    exact (apart overlap.symm).elim
  · exact ay.trans by'.symm

theorem seq_order : relaxed.Sequential := by
  constructor
  · intro i j h
    exact (no_sc i h).elim
  · intro i j h
    exact (no_sc i h).elim
  · intro i j h
    exact (no_sc i h).elim
  · intro _ r load
    rcases reader load with rfl | rfl <;> exact Or.inl rfl
  · intro _ r w _ _ _ h
    exact (no_sc w h).elim

theorem both_relaxed_allowed : relaxed.Consistent := by
  constructor
  · intro i
    cases i <;> simp [act, relaxed, trace, event, Action.Valid, Atomic.Valid,
      Atomic.modulus, Atomic.after, Command.update, Command.legal, Command.reads,
      Command.writes, Order.loadOK, Order.storeOK, x, y]
  · intro i j thread tick
    cases i <;> cases j <;> simp [relaxed, trace, event] at thread tick ⊢
  · intro r t got
    cases r <;> simp [act, relaxed, trace, event] at got
    subst t
    refine ⟨spawn, rfl, ?_⟩
    intro i sent
    cases i <;> first | rfl | cases sent
  · intro i edge
    exact Nat.lt_irrefl _ (bound edge).1
  · rintro i j ⟨_, ⟨a, b, ha, hb, hazard⟩, _⟩
    exact hazard.2 (no_mixed ha hb hazard.1.1)
  · rintro i j ⟨a, b, ha, hb, overlaps, _, mixed⟩
    exact (mixed (no_mixed ha hb overlaps)).elim
  · intro i p v read
    cases i <;> cases read
  · exact modification
  · exact seq_order

theorem both_zero : relaxed.Consistent ∧ (relaxed.act rx).observed = 0 ∧
    (relaxed.act ry).observed = 0 ∧ relaxed.RF initX rx ∧ relaxed.RF initY ry :=
  ⟨both_relaxed_allowed, rfl, rfl, ⟨rfl, rfl, rfl, rfl, rfl⟩, ⟨rfl, rfl, rfl, rfl, rfl⟩⟩

end StoreBuffer
end Litmus
end Flurry.Neo.Concurrency
