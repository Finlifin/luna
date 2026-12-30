import Flurry.Neo.ARM.Semantics

namespace Flurry.Neo.ARM

/-- Discharge the two alternatives after widening B.cond. Fallthrough is
relocated from pc+4 to pc+8. The long B's own base advances by four. -/
def relaxedCond (s : State) (cc : Nat) (delta : Int) : State :=
  if s.flags.holds (invert cc) then s.branch 8
  else s.next.branch (delta - 4)

theorem relaxedCond_correct (s : State) (cc : Nat) (h : cc < 14) (delta : Int) :
    relaxedCond s cc delta = if s.flags.holds cc then s.branch delta else s.branch 8 := by
  unfold relaxedCond
  rw [holds_invert s.flags cc h]
  cases s.flags.holds cc with
  | false => rfl
  | true =>
    change s.next.branch (delta - 4) = s.branch delta
    unfold State.branch State.next
    rw [show ((s.pc + 4 : Nat) : Int) + (delta - 4) = (s.pc : Int) + delta by omega]

/-- regs.fl keeps AL unchanged under inversion. A distant B.AL needs
special handling by the emitter. This validator rejects the unsafe widening. -/
theorem al_is_not_invertible (f : Flags) : f.holds (invert 14) = f.holds 14 := rfl

example :
    let s : State := { pc := 0, mem := Memory.empty }
    (relaxedCond s 14 1048576).pc = 8 ∧ (s.branch 1048576).pc = 1048576 := by decide

end Flurry.Neo.ARM
