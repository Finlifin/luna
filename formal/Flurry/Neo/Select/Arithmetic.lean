import Flurry.Neo.Select.Checked
import Flurry.Neo.Lower.Arithmetic

/-! Join the IIR and Flow scalar proofs to the two dedicated trap-bearing
Mach instructions. The check is evaluated before either result or error is
passed across an ABI boundary. -/
namespace Flurry.Neo.Select.Checked

def Width.lower : Width → Lower.Width
  | .w32 => .w32
  | .w64 => .w64

def Op.lower : Op → Lower.Arith
  | .add => .add
  | .sub => .sub

theorem iir_to_mach (arch : Arch) (op : Op) (w : Width) (signed : Bool)
    (a b : Nat) :
    Mach.exceptionalALU (op.opcode arch) ([a,b] ++ aux arch w signed) =
      some (report (IIR.Scalar.binary op.lower.code w.lower.bits signed a b)) := by
  rw [check_correct, Lower.arithmetic]
  cases op <;> cases w <;> rfl

def asValue (width : Nat) : Except Fault Nat → Except Fault Value
  | .ok v => .ok (.bits width v)
  | .error f => .error f

theorem packet_to_mach (arch : Arch) (op : Op) (w : Width) (signed : Bool)
    (a b region : Nat) (origin : Option Nat) (x y : Flow.Val) :
    (Mach.exceptionalALU (op.opcode arch) ([a,b] ++ aux arch w signed)).map
        (asValue w.lower.bits) =
      some (Flow.evalPure
        (Lower.binaryNode region origin op.lower.flow .checked_trap (w.lower.ty signed) x y)
        [.bits w.lower.bits a, .bits w.lower.bits b]) := by
  rw [iir_to_mach, Lower.packet_simulation w.lower op.lower signed a b region origin x y]
  cases IIR.Scalar.binary op.lower.code w.lower.bits signed a b <;> rfl

end Flurry.Neo.Select.Checked
