import Flurry.Neo.Concurrency.Atomic

namespace Flurry.Neo.Concurrency

/-- Tickets identify a particular handoff, including an incarnation of a
thread, task, message or mutex transfer. Reusing a channel is not a match. -/
inductive Ticket where
  | spawn (work : Nat)
  | join (thread : Nat)
  | result (child : Nat)
  | drained (child : Nat)
  | mutex (lock turn : Nat)
  | message (channel sequence : Nat)
  deriving DecidableEq, Repr

inductive Ordinary where
  | read (observed : Nat)
  | write (value : Nat)
  | moveOut (observed : Nat)
  | endLifetime
  deriving DecidableEq, Repr

def Ordinary.mutates : Ordinary → Bool
  | .read _ => false
  | _ => true

inductive Action where
  | plain (area : Span) (op : Ordinary) (isVolatile : Bool)
  | atomic (a : Atomic)
  | publish (ticket : Ticket)
  | receive (ticket : Ticket)
  | fence (ord : Order)
  | compilerFence (ord : Order)
  | system
  | cancelRequest (child : Nat)
  | suspendTask (child : Nat)
  | resumeTask (child : Nat)
  deriving DecidableEq, Repr

/-- Little-endian access to one byte of a scalar. The offset calculation is
used only on the covered interval. -/
def byteAt (s : Span) (value : Nat) (p : ByteLoc) :=
  value / 256 ^ (p.offset - s.start) % 256

namespace Action

def access : Action → Option Access
  | .plain s op _ => some ⟨s, op.mutates, none⟩
  | .atomic a => some ⟨a.object.area, a.cmd.writes, some a.object.epoch⟩
  | _ => none

def object : Action → Option Object
  | .atomic a => some a.object
  | _ => none

def reads : Action → Bool
  | .atomic a => a.cmd.reads
  | _ => false

def writes : Action → Bool
  | .atomic a => a.cmd.writes
  | _ => false

def initializes : Action → Bool
  | .atomic a => a.cmd.initializes
  | _ => false

def order : Action → Order
  | .atomic a => a.cmd.order
  | .fence o => o
  | _ => .relaxed

def observed : Action → Nat
  | .atomic a => a.old
  | _ => 0

def stored : Action → Nat
  | .atomic a => a.after
  | _ => 0

def Valid : Action → Prop
  | .atomic a => a.Valid
  | .fence o | .compilerFence o => o ≠ .relaxed
  | .plain s (.read v) _ | .plain s (.write v) _ | .plain s (.moveOut v) _ =>
      v < 256 ^ s.width
  | _ => True

def HandsOff (a b : Action) : Prop :=
  ∃ t, a = .publish t ∧ b = .receive t

def Hazard (a b : Action) : Prop :=
  ∃ x y, a.access = some x ∧ b.access = some y ∧ x.Hazard y

def Mutates (a : Action) (p : ByteLoc) : Prop :=
  ∃ x, a.access = some x ∧ x.mutates = true ∧ x.area.Covers p

/-- A move-out or lifetime end invalidates the previous write and supplies
no new value. Volatile changes observability, not synchronization. -/
def Supplies (p : ByteLoc) (v : Nat) (a : Action) : Prop := match a with
  | .plain s (.write n) _ => s.Covers p ∧ v = byteAt s n p
  | .atomic a => a.cmd.writes = true ∧ a.object.area.Covers p ∧
      v = byteAt a.object.area a.after p
  | _ => False

def Requires (p : ByteLoc) (v : Nat) (a : Action) : Prop := match a with
  | .plain s (.read n) _ | .plain s (.moveOut n) _ => s.Covers p ∧ v = byteAt s n p
  | _ => False

theorem Supplies.mutates {a : Action} {p : ByteLoc} {v : Nat} (h : a.Supplies p v) :
    a.Mutates p := by
  cases a with
  | plain s op vol =>
    cases op with
    | write n => exact ⟨⟨s, true, none⟩, rfl, rfl, h.1⟩
    | _ => cases h
  | atomic a =>
    exact ⟨⟨a.object.area, a.cmd.writes, some a.object.epoch⟩, rfl, h.1, h.2.1⟩
  | _ => cases h

theorem Supplies.unique {a : Action} {p : ByteLoc} {v w : Nat}
    (h : a.Supplies p v) (k : a.Supplies p w) : v = w := by
  cases a with
  | plain s op vol =>
    cases op with
    | write n => exact h.2.trans k.2.symm
    | _ => cases h
  | atomic a => exact h.2.2.trans k.2.2.symm
  | _ => cases h

theorem Hazard.symm {a b : Action} (h : a.Hazard b) : b.Hazard a := by
  obtain ⟨x, y, hx, hy, he⟩ := h
  exact ⟨y, x, hy, hx, he.symm⟩

theorem endLifetime_hazard {s : Span} {a : Action} {x : Access}
    (hx : a.access = some x) (overlap : s.Overlap x.area) :
    (plain s .endLifetime false).Hazard a :=
  ⟨⟨s, true, none⟩, x, rfl, hx, Access.Hazard.ordinary rfl ⟨overlap, Or.inl rfl⟩⟩

theorem ordinary_writes_hazard {s t : Span} {v w : Nat} {vol₁ vol₂ : Bool}
    (overlap : s.Overlap t) :
    (plain s (.write v) vol₁).Hazard (.plain t (.write w) vol₂) :=
  ⟨⟨s, true, none⟩, ⟨t, true, none⟩, rfl, rfl,
    Access.Hazard.ordinary rfl ⟨overlap, Or.inl rfl⟩⟩

end Action

structure Event where
  thread : Nat
  /-- Strict order within the executing thread, including across task switches. -/
  tick : Nat
  action : Action
  deriving DecidableEq, Repr

end Flurry.Neo.Concurrency
