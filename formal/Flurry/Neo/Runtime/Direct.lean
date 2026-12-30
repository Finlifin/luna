import Flurry.Neo.Runtime.Evidence

/-!
Direct handlers implement synchronous lexical exits with a bit in the task
and a marker in the selected activation's capture frame. Neither is an error
tag or a suspension. Lowering restores dynamic scopes before setting the bit.
-/
namespace Flurry.Neo.Runtime.Direct

inductive Marker where
  | idle
  | functionReturn
  | breakLoop (index : Nat)
  | continueLoop (index : Nat)
  deriving DecidableEq, Repr

def Marker.code : Marker → Nat
  | .idle => 0
  | .functionReturn => 1
  | .breakLoop i => (i + 1) * 2
  | .continueLoop i => (i + 1) * 2 + 1

def Marker.decode (c : Nat) : Marker :=
  if c = 0 then .idle
  else if c = 1 then .functionReturn
  else if c % 2 = 0 then .breakLoop (c / 2 - 1) else .continueLoop (c / 2 - 1)

theorem marker_roundtrip (m : Marker) : Marker.decode m.code = m := by
  cases m with
  | idle => rfl
  | functionReturn => rfl
  | breakLoop i =>
    have even : (i + 1) * 2 % 2 = 0 := by omega
    have idx : (i + 1) * 2 / 2 - 1 = i := by omega
    unfold Marker.decode
    have nz : (i + 1) * 2 ≠ 0 := by omega
    have nr : (i + 1) * 2 ≠ 1 := by omega
    rw [Marker.code, ite_eq_right nz, ite_eq_right nr, ite_eq_left even, idx]
  | continueLoop i =>
    have odd : ((i + 1) * 2 + 1) % 2 ≠ 0 := by omega
    have idx : ((i + 1) * 2 + 1) / 2 - 1 = i := by omega
    unfold Marker.decode
    have nz : (i + 1) * 2 + 1 ≠ 0 := by omega
    have nr : (i + 1) * 2 + 1 ≠ 1 := by omega
    rw [Marker.code, ite_eq_right nz, ite_eq_right nr, ite_eq_right odd, idx]

theorem marker_unique {a b : Marker} (h : a.code = b.code) : a = b :=
  (marker_roundtrip a).symm.trans ((congrArg Marker.decode h).trans (marker_roundtrip b))

def pending (flags : Nat) := flags / 65536 % 2
def cancelBit (flags : Nat) := flags / 2 % 2
def abortBit (flags : Nat) := flags / 4 % 2

/-- Addition and subtraction match the generated relaxed fetch operations.
The compiler's single pending transfer invariant is a precondition. -/
def publish (flags : Nat) := (flags + 65536) % 4294967296
def consume (flags : Nat) := (flags + 4294967296 - 65536) % 4294967296

theorem publish_law (flags : Nat) (h : flags < 4294967296) (free : pending flags = 0) :
    pending (publish flags) = 1 ∧ consume (publish flags) = flags ∧
      cancelBit (publish flags) = cancelBit flags ∧ abortBit (publish flags) = abortBit flags := by
  unfold pending at free
  unfold pending consume cancelBit abortBit publish
  omega

theorem consume_law (flags : Nat) (h : flags < 4294967296) (set : pending flags = 1) :
    pending (consume flags) = 0 ∧ publish (consume flags) = flags := by
  unfold pending at set
  unfold pending publish consume
  omega

def clearCancel (flags : Nat) := flags - 2 * cancelBit flags
/-- emit_restore_effect_scope ORs saved_busy into the current word, so a
newly observed cancellation is retained as well. The relaxed load/store
pair requires exclusive access for this particular sequential equation. -/
def restoreCancel (saved flags : Nat) :=
  clearCancel flags + 2 * max (cancelBit saved) (cancelBit flags)

theorem scopes_preserve_control (saved flags : Nat) :
    cancelBit (restoreCancel saved flags) = max (cancelBit saved) (cancelBit flags) ∧
      pending (restoreCancel saved flags) = pending flags ∧
      abortBit (restoreCancel saved flags) = abortBit flags := by
  unfold restoreCancel clearCancel pending abortBit cancelBit
  rw [Nat.max_def]
  split <;> omega

structure Activation where
  frame : Nat
  loops : List Nat
  ownsReturn : Bool
  deriving DecidableEq, Repr

inductive Landing where
  | normal
  | relay
  | exitHere (marker : Marker) (flags : Nat)
  deriving DecidableEq, Repr

def land (a : Activation) (flags : Nat) (read : Nat → Nat) : Landing :=
  if pending flags = 0 then .normal
  else
    let m := Marker.decode (read a.frame)
    let mine := match m with
      | .idle => false
      | .functionReturn => a.ownsReturn
      | .breakLoop i | .continueLoop i => a.loops.contains i
    if mine then .exitHere m (consume flags) else .relay

def markerAt (owner : Nat) (m : Marker) (frame : Nat) : Nat :=
  if frame = owner then m.code else 0

theorem recursive_relay {a : Activation} {owner flags : Nat} (m : Marker)
    (other : a.frame ≠ owner) (set : pending flags = 1) :
    land a flags (markerAt owner m) = .relay := by
  simp [land, set, markerAt, other, Marker.decode]

theorem continue_at_owner (a : Activation) (i flags : Nat)
    (valid : flags < 4294967296) (clear : pending flags = 0) (inside : i ∈ a.loops) :
    land a (publish flags) (markerAt a.frame (.continueLoop i)) =
      .exitHere (.continueLoop i) flags := by
  obtain ⟨set, undo, _⟩ := publish_law flags valid clear
  simp [land, markerAt, marker_roundtrip, set, undo, inside]

end Flurry.Neo.Runtime.Direct
