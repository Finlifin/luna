import Flurry.Neo.Select.Scalar
import Flurry.Neo.Mach.Arithmetic

/-!
Precise arithmetic traps. x86 and ARM use different operand encodings for
the very same condition. ARM's width field distinguishes only 32 and 64.
A narrow check may not use this rule without an additional range check.
-/
namespace Flurry.Neo.Select.Checked

inductive Width where
  | w32 | w64
  deriving Repr, DecidableEq

def Width.bits : Width → Nat
  | .w32 => 32
  | .w64 => 64

inductive Op where
  | add | sub
  deriving Repr, DecidableEq

def Op.flow : Op → Flow.IntBinOp
  | .add => .int_add
  | .sub => .int_sub

def Op.mach : Op → Mach.CheckOp
  | .add => .add
  | .sub => .sub

def Op.opcode : Op → Arch → Mach.Opcode
  | .add, .x86_64 => .x86 .add_checked
  | .sub, .x86_64 => .x86 .sub_checked
  | .add, .aarch64 => .arm .adds_checked
  | .sub, .aarch64 => .arm .subs_checked

def aux (a : Arch) (w : Width) (signed : Bool) : List Nat :=
  match a with
  | .x86_64 => [w.bits, if signed then 1 else 0]
  | .aarch64 => [(if signed then 2 else 0) + (if w.bits ≤ 32 then 0 else 1)]

def emitCheck (arch : Arch) (op : Op) (w : Width) (signed : Bool) (id d l r : Nat) :
    Mach.Inst :=
  { id, op := op.opcode arch
    operands := [wr d, rd l, rd r] ++ (aux arch w signed).map imm
    flags := { hasSideEffect := true, defsFlags := true } }

theorem marks_possible_trap (arch : Arch) (op : Op) (w : Width)
    (signed : Bool) (id d l r : Nat) :
    (emitCheck arch op w signed id d l r).flags.hasSideEffect = true := rfl

theorem check_operands (arch : Arch) (op : Op) (w : Width) (signed : Bool)
    (id d l r : Nat) :
    let i := emitCheck arch op w signed id d l r
    i.defs = [d] ∧ i.inputs = [rd l, rd r] ++ (aux arch w signed).map imm := by
  cases arch <;> exact ⟨rfl, rfl⟩

theorem aux_correct (arch : Arch) (op : Op) (w : Width) (signed : Bool) (a b : Nat) :
    Mach.exceptionalALU (op.opcode arch) ([a,b] ++ aux arch w signed) =
      some (Mach.checkedResult op.mach w.bits a b signed) := by
  cases arch <;> cases op <;> cases w <;> cases signed <;> rfl

def report : Option Nat → Except Fault Nat
  | some v => .ok v
  | none => .error .overflow

private theorem closed_open (lo hi z : Int) (v : Nat) :
    report (if lo ≤ z ∧ z ≤ hi - 1 then some v else none) =
      (if lo ≤ z ∧ z < hi then .ok v else .error .overflow) := by
  split <;> split <;> first | rfl | omega

private theorem signed_result (w : Width) (op : Op) (a b : Nat) :
    report (Flow.evalInt op.flow .checked_trap w.bits true a b) =
      Mach.checkedResult op.mach w.bits a b true := by
  let lhs := Mach.signed w.bits a
  let rhs := Mach.signed w.bits b
  let z := op.mach.compute lhs rhs
  have le := closed_open (-(2^(w.bits-1) : Int)) (2^(w.bits-1))
    z (Mach.word w.bits z)
  have norm (x : Nat) :
      Flow.asSigned w.bits (x % 2^w.bits) = Mach.signed w.bits x := by
    simp only [Flow.asSigned, Mach.signed, Nat.mod_mod]
    cases w <;> rfl
  have eq : Flow.evalInt op.flow .checked_trap w.bits true a b =
      Flow.intResult .checked_trap w.bits true z := by
    dsimp only [z, lhs, rhs]
    rw [← norm a, ← norm b]
    cases w <;> cases op <;> rfl
  rw [eq]
  cases w <;> exact le

private theorem unsigned_add (w : Width) (a b : Nat) :
    report (Flow.evalInt .int_add .checked_trap w.bits false a b) =
      Mach.checkedResult .add w.bits a b false := by
  let x := a % 2^w.bits
  let y := b % 2^w.bits
  have eq : Mach.checkedResult .add w.bits a b false =
      (if 0 ≤ (x : Int) + (y : Int) ∧
          (x : Int) + (y : Int) < ((2^w.bits : Nat) : Int) then
        .ok (Mach.word w.bits ((x : Int) + (y : Int)))
       else .error .overflow) := by
    have ok : (w.bits == 8 || w.bits == 16 || w.bits == 32 || w.bits == 64) = true := by cases w <;> rfl
    simp [Mach.checkedResult, ok, Mach.CheckOp.compute, x, y]
  have src : Flow.evalInt .int_add .checked_trap w.bits false a b =
      (if x + y < 2^w.bits then some (x+y) else none) := by cases w <;> rfl
  rw [src, eq]
  split
  · rename_i fits
    rw [ite_eq_left (by omega)]
    change report (some (x+y)) = .ok (Mach.word w.bits (((x+y : Nat) : Int)))
    have lt : ((x+y : Nat) : Int) < ((2^w.bits : Nat) : Int) := by omega
    change report (some (x+y)) = .ok ((((x+y : Nat) : Int) % ((2^w.bits : Nat) : Int)).toNat)
    rw [Int.emod_eq_of_lt (by omega) lt] <;> rfl
  · rw [ite_eq_right (by omega)] <;> rfl

private theorem unsigned_sub (w : Width) (a b : Nat) :
    report (Flow.evalInt .int_sub .checked_trap w.bits false a b) =
      Mach.checkedResult .sub w.bits a b false := by
  let x := a % 2^w.bits
  let y := b % 2^w.bits
  have lt : x < 2^w.bits := Nat.mod_lt _ (by cases w <;> decide)
  have eq : Mach.checkedResult .sub w.bits a b false =
      (if 0 ≤ (x : Int) - (y : Int) ∧
          (x : Int) - (y : Int) < ((2^w.bits : Nat) : Int) then
        .ok (Mach.word w.bits ((x : Int) - (y : Int)))
       else .error .overflow) := by
    cases w <;> rfl
  have src : Flow.evalInt .int_sub .checked_trap w.bits false a b =
      (if y ≤ x then some (x-y) else none) := by cases w <;> rfl
  rw [src, eq]
  split
  · rw [ite_eq_left (by omega)]
    have lo : 0 ≤ (x : Int) - (y : Int) := by omega
    have hi : (x : Int) - (y : Int) < ((2^w.bits : Nat) : Int) := by omega
    change report (some (x-y)) = .ok ((((x : Int) - (y : Int)) % ((2^w.bits : Nat) : Int)).toNat)
    rw [Int.emod_eq_of_lt lo hi]
    have equal : ((x : Int) - (y : Int)).toNat = x-y := by omega
    rw [equal] <;> rfl
  · rw [ite_eq_right (by omega)] <;> rfl

/-- Both successful values and overflow errors, including the signed
minimum and unsigned borrow boundaries. -/
theorem check_correct (arch : Arch) (op : Op) (w : Width) (signed : Bool) (a b : Nat) :
    Mach.exceptionalALU (op.opcode arch) ([a,b] ++ aux arch w signed) =
    some (report (Flow.evalInt op.flow .checked_trap w.bits signed a b)) := by
  rw [aux_correct]
  apply congrArg some
  symm
  cases signed with
  | false =>
    cases op with
    | add => exact unsigned_add w a b
    | sub => exact unsigned_sub w a b
  | true => exact signed_result w op a b

theorem narrow_width_is_distinct :
    Flow.evalInt .int_add .checked_trap 8 false 255 1 = none ∧
    Mach.exceptionalALU (.arm .adds_checked) [255,1,0] = some (.ok 256) := by
  exact ⟨rfl, rfl⟩

end Flurry.Neo.Select.Checked
