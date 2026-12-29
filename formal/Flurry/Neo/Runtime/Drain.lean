import Flurry.Neo.Runtime.Bridge
import Flurry.Neo.Runtime.Switch

/-!
The cancellation planner emits a list of drop and retirement instructions.
This model distinguishes obtaining the plan from having performed it.
Cooperative suspension does not dequeue the next resource or re-enter the
destructor. Thread-affine resumptions must return to their origin.
-/
namespace Flurry.Neo.Runtime.Drain

structure Cursor where
  thread : Nat
  completedRev : List CancelAction
  active : Option Invocation
  parked : Option Nat
  todo : List CancelAction
  deriving DecidableEq, Repr

def init (thread : Nat) (c : Cancellation) : Cursor :=
  ⟨thread, [], none, none, c.actions⟩

def Cursor.current : Option Invocation → List CancelAction
  | none => []
  | some i => [.drop i]

def Cursor.remaining (x : Cursor) := Cursor.current x.active ++ x.todo

def Cursor.sequence (x : Cursor) := x.completedRev.reverse ++ x.remaining

def Cursor.finished (x : Cursor) : Bool :=
  x.active.isNone && x.parked.isNone && x.todo.isEmpty

/-- A transport record exists outside the continuation's stack. No operation
in this machine reads a frame after it has been returned to its pool. -/
structure Handle where
  frame : Nat
  generation : Nat
  round : Nat
  deriving DecidableEq, Repr

structure PinSet where
  handle : Handle
  refs : List Nat := []
  closed : Bool := false
  returned : Bool := false
  deriving DecidableEq, Repr

def PinSet.pin (s : PinSet) (key : Handle) (id : Nat) : Option PinSet :=
  if key = s.handle ∧ s.closed = false ∧ s.returned = false ∧ id ∉ s.refs then
    some {s with refs := id :: s.refs}
  else none

def PinSet.unpin (s : PinSet) (key : Handle) (id : Nat) : Option PinSet :=
  if key = s.handle ∧ s.returned = false ∧ id ∈ s.refs then
    some {s with refs := s.refs.erase id}
  else none

def PinSet.seal (s : PinSet) : PinSet := {s with closed := true}

def PinSet.retire (s : PinSet) (k : Nat) : Option PinSet :=
  if k = s.handle.frame ∧ s.closed = true ∧ s.refs = [] ∧ s.returned = false then
    some {s with returned := true}
  else none

theorem late_ticket_rejected (s : PinSet) (id : Nat) (k : Handle) (old : k ≠ s.handle) :
    s.pin k id = none ∧ s.unpin k id = none := by
  simp [PinSet.pin, PinSet.unpin, old]

theorem seal_closes_registration (s : PinSet) (k : Handle) (id : Nat) :
    s.seal.pin k id = none := by
  simp [PinSet.seal, PinSet.pin]

theorem one_release {s t : PinSet} {frame : Nat} (ok : s.retire frame = some t)
    (k : Handle) (id next : Nat) :
    s.refs = [] ∧ t.retire next = none ∧ t.pin k id = none ∧ t.unpin k id = none := by
  unfold PinSet.retire at ok
  split at ok
  · rename_i h
    cases ok
    exact ⟨h.2.2.1, by simp [PinSet.retire, PinSet.pin, PinSet.unpin]⟩
  · contradiction

abbrev Ledger := Nat → PinSet

def Ledger.put (p : Ledger) (k : Nat) (s : PinSet) : Ledger :=
  fun j => if j = k then s else p j

/-- The body relation checks the corresponding typed memory transition.
The release relation must validate the pool instance and release receipt.
A blocked callback leaves the frame and its obligations live. -/
structure Environment where
  callback : Invocation → Memory → Trace → Memory → Prop
  release : Nat → Lease → Memory → Memory → Prop

structure State where
  cursor : Cursor
  pins : Ledger
  mem : Memory

inductive Step (e : Environment) : State → Trace → State → Prop where
  | beginDrop {tid done i todo pins m} :
      Step e ⟨⟨tid, done, none, none, .drop i :: todo⟩, pins, m⟩ [.cleanup i.node]
        ⟨⟨tid, done, some i, none, todo⟩, pins, m⟩
  | park {tid done i token todo pins m} :
      Step e ⟨⟨tid, done, some i, none, todo⟩, pins, m⟩ []
        ⟨⟨tid, done, some i, some token, todo⟩, pins, m⟩
  | resume {tid done i token todo pins m caller} (owner : caller = tid) (v : Value) :
      Step e ⟨⟨tid, done, some i, some token, todo⟩, pins, m⟩ [.resume token v]
        ⟨⟨tid, done, some i, none, todo⟩, pins, m⟩
  | finishDrop {tid done i todo pins m m' trace} (run : e.callback i m trace m') :
      Step e ⟨⟨tid, done, some i, none, todo⟩, pins, m⟩ trace
        ⟨⟨tid, .drop i :: done, none, none, todo⟩, pins, m'⟩
  | retire {tid done k lease todo m m' status} {pins : Ledger}
      (safe : (pins k).retire k = some status)
      (free : e.release k lease m m') :
      Step e ⟨⟨tid, done, none, none, .retire k lease :: todo⟩, pins, m⟩ []
        ⟨⟨tid, .retire k lease :: done, none, none, todo⟩, Ledger.put pins k status, m'⟩
  | acknowledge {cursor k key id status m} {pins : Ledger}
      (safe : (pins k).unpin key id = some status) :
      Step e ⟨cursor, pins, m⟩ [] ⟨cursor, Ledger.put pins k status, m⟩

theorem step_order {e : Environment} {s t : State} {a : Trace} (h : Step e s a t) :
    s.cursor.sequence = t.cursor.sequence := by
  cases h <;> simp [Cursor.sequence, Cursor.remaining, Cursor.current, List.append_assoc]

inductive Run (e : Environment) : State → Trace → State → Prop where
  | nil (s) : Run e s [] s
  | next {s t u x y} : Step e s x t → Run e t y u → Run e s (x ++ y) u

theorem run_order {e : Environment} {s t : State} {a : Trace} (h : Run e s a t) :
    s.cursor.sequence = t.cursor.sequence := by
  induction h with
  | nil => rfl
  | next step _ ih => exact (step_order step).trans ih

theorem finished_no_remaining {x : Cursor} (h : x.finished = true) :
    x.remaining = [] := by
  obtain ⟨⟨ha, _⟩, ht⟩ := (show (x.active.isNone = true ∧ x.parked.isNone = true) ∧
      x.todo.isEmpty = true by simpa only [Cursor.finished, Bool.and_eq_true] using h)
  cases he : x.active with
  | none => simpa [Cursor.remaining, Cursor.current, he] using ht
  | some i => simp [he] at ha

theorem drained_actions {e : Environment} {s : State} {a : Trace}
    {tid : Nat} {m : Memory} {pins : Ledger} {c : Cancellation}
    (h : Run e ⟨init tid c, pins, m⟩ a s) (done : s.cursor.finished = true) :
    s.cursor.completedRev.reverse = c.actions := by
  have eq : c.actions = s.cursor.sequence := run_order h
  simpa [Cursor.sequence, finished_no_remaining done] using eq.symm

theorem children_before_parent {e : Environment} {s : State} {a : Trace}
    {tid : Nat} {m : Memory} {pins : Ledger} {ss : List OwnedStack}
    (safe : (cancel ss).trapped = false)
    (h : Run e ⟨init tid (cancel ss), pins, m⟩ a s) (done : s.cursor.finished = true) :
    s.cursor.completedRev.reverse.flatMap CancelAction.retired =
      ss.reverse.map OwnedStack.token := by
  rw [drained_actions h done, success_order ss safe]

end Flurry.Neo.Runtime.Drain
