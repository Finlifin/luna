import Std

/-!
Proposal 0015, draft 2026-12-28, §§2, 4. The granularity is a physical
byte interval after layout. Two source-level bit fields can denote the same
interval. Atomic identity additionally names an object within its lifetime.
-/

namespace Flurry.Neo.Concurrency

structure ByteLoc where
  storage : Nat
  generation : Nat
  offset : Nat
  deriving DecidableEq, Repr

structure Span where
  storage : Nat
  generation : Nat
  start : Nat
  width : Nat
  deriving DecidableEq, Repr

namespace Span

def stop (s : Span) := s.start + s.width

def Covers (s : Span) (p : ByteLoc) : Prop :=
  s.storage = p.storage ∧ s.generation = p.generation ∧
  s.start ≤ p.offset ∧ p.offset < s.stop

def Within (s t : Span) : Prop :=
  s.storage = t.storage ∧ s.generation = t.generation ∧
  t.start ≤ s.start ∧ s.stop ≤ t.stop

def Overlap (s t : Span) : Prop := ∃ p, s.Covers p ∧ t.Covers p

theorem within_refl (s : Span) : s.Within s := ⟨rfl, rfl, Nat.le_refl _, Nat.le_refl _⟩

theorem Within.trans {s t u : Span} (a : s.Within t) (b : t.Within u) :
    s.Within u :=
  ⟨a.1.trans b.1, a.2.1.trans b.2.1, Nat.le_trans b.2.2.1 a.2.2.1,
    Nat.le_trans a.2.2.2 b.2.2.2⟩

theorem Within.cover {s t : Span} {p : ByteLoc} (a : s.Within t) (b : s.Covers p) :
    t.Covers p :=
  ⟨a.1.symm.trans b.1, a.2.1.symm.trans b.2.1,
    Nat.le_trans a.2.2.1 b.2.2.1, Nat.lt_of_lt_of_le b.2.2.2 a.2.2.2⟩

theorem Overlap.symm {s t : Span} (h : s.Overlap t) : t.Overlap s := by
  obtain ⟨p, hp, hq⟩ := h
  exact ⟨p, hq, hp⟩

theorem Overlap.mono {s t u v : Span} (h : s.Overlap t) (a : s.Within u)
    (b : t.Within v) : u.Overlap v := by
  obtain ⟨p, hp, hq⟩ := h
  exact ⟨p, a.cover hp, b.cover hq⟩

theorem Overlap.generation_eq {s t : Span} (h : s.Overlap t) :
    s.generation = t.generation := by
  obtain ⟨_, hp, hq⟩ := h
  exact hp.2.1.trans hq.2.1.symm

theorem disjoint_of_end_le {s t : Span} (h : s.stop ≤ t.start) : ¬ s.Overlap t := by
  rintro ⟨_, hp, hq⟩
  exact Nat.not_lt_of_le (Nat.le_trans h hq.2.2.1) hp.2.2.2

theorem self_overlap {s : Span} (h : 0 < s.width) : s.Overlap s := by
  let p : ByteLoc := ⟨s.storage, s.generation, s.start⟩
  have a : s.Covers p := ⟨rfl, rfl, Nat.le_refl _, by dsimp [p, stop]; omega⟩
  exact ⟨p, a, a⟩

/-- A widened access can intersect a neighbor even when its source did not. -/
theorem adjacent_widening (id gen base left right : Nat) (positive : 0 < right) :
    let a : Span := ⟨id, gen, base, left⟩
    let b : Span := ⟨id, gen, base + left, right⟩
    let w : Span := ⟨id, gen, base, left + right⟩
    ¬ a.Overlap b ∧ w.Overlap b := by
  dsimp
  refine ⟨disjoint_of_end_le (Nat.le_refl _), ?_⟩
  refine ⟨⟨id, gen, base + left⟩, ?_, ?_⟩ <;> dsimp [Covers, stop] <;> omega

end Span

structure Object where
  area : Span
  /-- Changes on a new atomic lifetime even in the same allocation. -/
  epoch : Nat
  deriving DecidableEq, Repr

structure Access where
  area : Span
  mutates : Bool
  atomicEpoch : Option Nat
  deriving DecidableEq, Repr

namespace Access

def Conflict (a b : Access) : Prop :=
  a.area.Overlap b.area ∧ (a.mutates = true ∨ b.mutates = true)

def SameAtomic (a b : Access) : Prop :=
  a.area = b.area ∧ ∃ epoch, a.atomicEpoch = some epoch ∧ b.atomicEpoch = some epoch

def Hazard (a b : Access) : Prop := a.Conflict b ∧ ¬ a.SameAtomic b

theorem SameAtomic.symm {a b : Access} (h : a.SameAtomic b) : b.SameAtomic a := by
  obtain ⟨e, k, x, y⟩ := h
  exact ⟨e.symm, k, y, x⟩

theorem Hazard.symm {a b : Access} (h : a.Hazard b) : b.Hazard a :=
  ⟨⟨h.1.1.symm, h.1.2.elim Or.inr Or.inl⟩, fun e => h.2 e.symm⟩

theorem Hazard.ordinary {a b : Access} (ha : a.atomicEpoch = none)
    (h : a.Conflict b) : a.Hazard b := by
  refine ⟨h, ?_⟩
  rintro ⟨_, k, e, _⟩
  rw [ha] at e
  cases e

theorem Hazard.different_widths {a b : Access} (h : a.Conflict b)
    (ne : a.area.width ≠ b.area.width) : a.Hazard b :=
  ⟨h, fun eq => ne (congrArg Span.width eq.1)⟩

/-- Narrowing an ordinary access without upgrading it to a write cannot
introduce a conflict with an arbitrary third party. The converse is false. -/
theorem narrow {a b other : Access} (m : b.atomicEpoch = none)
    (sub : a.area.Within b.area) (writes : a.mutates = true → b.mutates = true)
    (h : a.Hazard other) : b.Hazard other :=
  Hazard.ordinary m ⟨h.1.1.mono sub (Span.within_refl _), h.1.2.imp writes id⟩

end Access

/-- Evidence is supplied by the source transfer contract. A layout proof
alone cannot confer thread-transfer or shared-access permission. -/
structure Capture where
  transferred : Bool
  shared : Bool
  canSend : Bool
  canSync : Bool
  dropThread : Option Nat
  deriving DecidableEq, Repr

def Capture.Dispatch (c : Capture) (origin target : Nat) : Prop :=
  (origin ≠ target → c.transferred = true → c.canSend = true) ∧
  (origin ≠ target → c.shared = true → c.canSync = true) ∧
  (c.transferred = true → ∀ owner, c.dropThread = some owner → target = owner)

/-- Include handler environments, dependency environments and return
payloads in their respective directions. -/
structure Transfer where
  origin : Nat
  target : Nat
  inputs : List Capture
  results : List Capture

def Transfer.Valid (t : Transfer) : Prop :=
  (∀ c ∈ t.inputs, c.Dispatch t.origin t.target) ∧
  (∀ c ∈ t.results, c.Dispatch t.target t.origin)

theorem Transfer.no_remote_raw_pointer {t : Transfer} (good : t.Valid)
    (remote : t.origin ≠ t.target) (c : Capture) (arg : c ∈ t.inputs)
    (sent : c.transferred = true) (raw : c.canSend = false) : False := by
  have h := (good.1 c arg).1 remote sent
  rw [raw] at h
  cases h

end Flurry.Neo.Concurrency
