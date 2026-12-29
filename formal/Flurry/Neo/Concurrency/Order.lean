import Flurry.Neo.Concurrency.Event

/-!
The index type represents exactly the dynamic events of one execution.
Use Fin n for a finite trace. An SC index never creates a synchronizes-with
edge by itself. The source function matters only for atomic reads.
-/
namespace Flurry.Neo.Concurrency

structure History (ι : Type) where
  event : ι → Event
  source : ι → ι
  mo : ι → Nat
  sc : ι → Nat

namespace History

variable {ι : Type} (h : History ι)

def act (i : ι) := (h.event i).action

def SB (i j : ι) : Prop :=
  (h.event i).thread = (h.event j).thread ∧ (h.event i).tick < (h.event j).tick

def Same (i j : ι) : Prop := (h.act i).object = (h.act j).object

def Reads (i : ι) : Prop := (h.act i).reads = true

def Writes (i : ι) : Prop := (h.act i).writes = true

def Init (i : ι) : Prop := (h.act i).initializes = true

def SC (i : ι) : Prop := (h.act i).order = .seqCst

def RMW (i : ι) : Prop := h.Reads i ∧ h.Writes i

def RF (w r : ι) : Prop :=
  h.Writes w ∧ h.Reads r ∧ h.Same w r ∧ h.source r = w ∧
  (h.act w).stored = (h.act r).observed

/-- A gap in the numbering has no semantic significance. -/
def Predecessor (w r : ι) : Prop :=
  h.mo w < h.mo r ∧
  ∀ x, h.Writes x → h.Same x r → h.mo w < h.mo x → h.mo x < h.mo r → False

/-- Includes the head. A later store ends the sequence even on the same
thread. A subsequent release may start its own sequence. -/
def ReleaseSeq (head last : ι) : Prop :=
  h.Writes head ∧ (h.act head).order.releases = true ∧
  h.Writes last ∧ h.Same head last ∧ h.mo head ≤ h.mo last ∧
  ∀ x, h.Writes x → h.Same x head → h.mo head < h.mo x →
    h.mo x ≤ h.mo last → h.RMW x

def AtomicSW (w r : ι) : Prop :=
  (h.act r).order.acquires = true ∧ h.RF (h.source r) r ∧ h.ReleaseSeq w (h.source r)

def SW (w r : ι) : Prop := (h.act w).HandsOff (h.act r) ∨ h.AtomicSW w r

/-- Least strict transitive closure. No edges for elapsed time, scheduler
choice, cancellation requests, compiler fences or system summaries. -/
inductive HB (g : History ι) : ι → ι → Prop where
  | sb {i j} : g.SB i j → HB g i j
  | sw {i j} : g.SW i j → HB g i j
  | trans {i j k} : HB g i j → HB g j k → HB g i k

def Race (i j : ι) : Prop :=
  (h.event i).thread ≠ (h.event j).thread ∧ (h.act i).Hazard (h.act j) ∧
  ¬ h.HB i j ∧ ¬ h.HB j i

def RaceFree : Prop := ∀ i j, ¬ h.Race i j

/-- Any intervening mutation matters, including a move or lifetime end.
A read spanning several bytes need not have a single source event. -/
def Last (p : ByteLoc) (w r : ι) : Prop :=
  (h.act w).Mutates p ∧ h.HB w r ∧
  ∀ x, (h.act x).Mutates p → h.HB w x → h.HB x r → False

def Visible (p : ByteLoc) (w r : ι) (v : Nat) : Prop :=
  h.Last p w r ∧ (h.act w).Supplies p v

def PlainReads : Prop :=
  ∀ r p v, (h.act r).Requires p v → ∃ w, h.Visible p w r v

variable {h}

theorem SB.trans {i j k : ι} (a : h.SB i j) (b : h.SB j k) : h.SB i k :=
  ⟨a.1.trans b.1, Nat.lt_trans a.2 b.2⟩

theorem HB.least {i j : ι} (e : h.HB i j) (R : ι → ι → Prop)
    (sb : ∀ a b, h.SB a b → R a b) (sw : ∀ a b, h.SW a b → R a b)
    (transitive : ∀ a b c, R a b → R b c → R a c) : R i j := by
  induction e with
  | sb a => exact sb _ _ a
  | sw a => exact sw _ _ a
  | trans _ _ left right => exact transitive _ _ _ left right

theorem HB.only_local {i j : ι} (e : h.HB i j) (none : ∀ a b, ¬ h.SW a b) :
    h.SB i j :=
  e.least h.SB (fun _ _ s => s) (fun a b s => (none a b s).elim)
    (fun _ _ _ x y => x.trans y)

theorem Race.symm {i j : ι} (e : h.Race i j) : h.Race j i :=
  ⟨Ne.symm e.1, e.2.1.symm, e.2.2.2, e.2.2.1⟩

theorem race_of_no_sync {i j : ι} (diff : (h.event i).thread ≠ (h.event j).thread)
    (hazard : (h.act i).Hazard (h.act j)) (none : ∀ a b, ¬ h.SW a b) : h.Race i j :=
  ⟨diff, hazard, fun e => diff (e.only_local none).1,
    fun e => diff (e.only_local none).1.symm⟩

theorem RF.unique {a b r : ι} (x : h.RF a r) (y : h.RF b r) : a = b :=
  x.2.2.2.1.symm.trans y.2.2.2.1

theorem ReleaseSeq.head {w : ι} (wr : h.Writes w)
    (rel : (h.act w).order.releases = true) : h.ReleaseSeq w w :=
  ⟨wr, rel, wr, rfl, Nat.le_refl _, fun _ _ _ lt le => (Nat.not_lt_of_le le lt).elim⟩

theorem ReleaseSeq.store_breaks {a b x : ι} (seq : h.ReleaseSeq a b)
    (wr : h.Writes x) (same : h.Same x a) (later : h.mo a < h.mo x)
    (store : ¬ h.Reads x) : h.mo b < h.mo x := by
  apply Nat.lt_of_not_ge
  intro le
  exact store (seq.2.2.2.2.2 x wr same later le).1

theorem ReleaseSeq.synchronizes {a w r : ι} (seq : h.ReleaseSeq a w)
    (rf : h.RF w r) (acq : (h.act r).order.acquires = true) : h.HB a r := by
  apply HB.sw
  apply Or.inr
  unfold AtomicSW
  rw [rf.2.2.2.1]
  exact ⟨acq, rf, seq⟩

theorem publication {write send receive read : ι} (before : h.SB write send)
    (rf : h.RF send receive) (rel : (h.act send).order.releases = true)
    (acq : (h.act receive).order.acquires = true) (after : h.SB receive read) :
    h.HB write read :=
  HB.trans (HB.sb before)
    (HB.trans ((ReleaseSeq.head rf.1 rel).synchronizes rf acq) (HB.sb after))

theorem handoff {write send receive read : ι} {ticket : Ticket}
    (before : h.SB write send) (sent : h.act send = .publish ticket)
    (got : h.act receive = .receive ticket) (after : h.SB receive read) :
    h.HB write read :=
  HB.trans (HB.sb before)
    (HB.trans (HB.sw (Or.inl ⟨ticket, sent, got⟩)) (HB.sb after))

theorem no_sw_from_relaxed {i j : ι} {a : Atomic} (atom : h.act i = .atomic a)
    (relaxed : a.cmd.order = .relaxed) : ¬ h.SW i j := by
  rintro (⟨_, sent, _⟩ | ⟨_, _, _, rel, _⟩)
  · rw [atom] at sent
    cases sent
  · rw [atom] at rel
    change a.cmd.order.releases = true at rel
    rw [relaxed] at rel
    cases rel

theorem no_sw_from_system {i j : ι} (sys : h.act i = .system) : ¬ h.SW i j := by
  rintro (⟨_, sent, _⟩ | ⟨_, _, wr, _⟩)
  · rw [sys] at sent
    cases sent
  · unfold Writes at wr
    rw [sys] at wr
    cases wr

theorem no_sw_from_volatile {i j : ι} {s : Span} {op : Ordinary}
    (v : h.act i = .plain s op true) : ¬ h.SW i j := by
  rintro (⟨_, sent, _⟩ | ⟨_, _, wr, _⟩)
  · rw [v] at sent
    cases sent
  · unfold Writes at wr
    rw [v] at wr
    cases wr

end History
end Flurry.Neo.Concurrency
