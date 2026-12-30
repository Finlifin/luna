import Flurry.Neo.Lower.Translate
import Flurry.Neo.IIR.Scalar
import Flurry.Neo.Flow.Pure

/-!
Inputs are arbitrary register contents. The comparison is at the scalar
result width, before host extension. None denotes an overflow for add/sub/mul.
-/
namespace Flurry.Neo.Lower

inductive Width where
  | w8 | w16 | w32 | w64
  deriving DecidableEq, Repr

def Width.bits : Width → Nat
  | .w8 => 8
  | .w16 => 16
  | .w32 => 32
  | .w64 => 64

def Width.ty : Width → Bool → Nat
  | .w8, true => 14
  | .w16, true => 15
  | .w32, true => 16
  | .w64, true => 17
  | .w8, false => 19
  | .w16, false => 20
  | .w32, false => 21
  | .w64, false => 22

theorem Width.layout (w : Width) (s : Bool) :
    Flow.widthOf (w.ty s) = w.bits ∧ Flow.isSigned (w.ty s) = s ∧
    IIR.primitive? (w.ty s) = some (.integer s w.bits) := by
  cases w <;> cases s <;> exact ⟨rfl,rfl,rfl⟩

inductive Arith where
  | add | sub | mul
  deriving DecidableEq, Repr

def Arith.code : Arith → Nat
  | .add => 64
  | .sub => 65
  | .mul => 66

def Arith.flow : Arith → Flow.IntBinOp
  | .add => .int_add
  | .sub => .int_sub
  | .mul => .int_mul

def Arith.eval : Arith → Int → Int → Int
  | .add => (· + ·)
  | .sub => (· - ·)
  | .mul => (· * ·)

theorem Arith.lowered (op : Arith) (s : Bool) :
    intOp op.code s = some op.flow := by cases op <;> rfl

theorem signed_operand (w : Width) (x : Nat) :
    IIR.Scalar.interpret w.bits true x = Flow.asSigned w.bits (x % 2^w.bits) := by
  simp only [Flow.asSigned, Nat.mod_mod, IIR.Scalar.interpret,
    Bool.true_and, decide_eq_true_eq]
  by_cases hi : 2 * (x % 2^w.bits) ≥ 2^w.bits
  · have h : ¬ x % 2^w.bits < 2^w.bits / 2 := by cases w <;> simp only [Width.bits] at * <;> omega
    rw [ite_eq_left hi, ite_eq_right h] <;> rfl
  · have h : x % 2^w.bits < 2^w.bits / 2 := by cases w <;> simp only [Width.bits] at * <;> omega
    rw [ite_eq_right hi, ite_eq_left h] <;> rfl

private theorem closed_open (lo hi z : Int) (v : Nat) :
    (if lo ≤ z ∧ z < hi then some v else none) =
      (if lo ≤ z ∧ z ≤ hi - 1 then some v else none) := by
  split <;> split <;> first | rfl | omega

theorem encoding (w : Width) (s : Bool) (x : Int) :
    IIR.Scalar.encode w.bits s x = Flow.intResult .checked_trap w.bits s x := by
  let bound := (2^w.bits : Int)
  let lo := if s then -(bound / 2) else 0
  let hi := if s then bound / 2 else bound
  have pos : 0 < w.bits := by cases w <;> decide
  simp only [IIR.Scalar.encode, pos, true_and]
  have h := closed_open lo hi x (Flow.residue w.bits x)
  cases w <;> cases s <;> exact h

private theorem signed_arithmetic (w : Width) (op : Arith) (a b : Nat) :
    IIR.Scalar.binary op.code w.bits true a b =
      Flow.evalInt op.flow .checked_trap w.bits true a b := by
  have source : IIR.Scalar.binary op.code w.bits true a b =
      IIR.Scalar.encode w.bits true (op.eval (IIR.Scalar.interpret w.bits true a)
        (IIR.Scalar.interpret w.bits true b)) := by cases op <;> rfl
  rw [source, encoding, signed_operand, signed_operand]
  cases w <;> cases op <;> rfl

private theorem unsigned_add (w : Width) (a b : Nat) :
    IIR.Scalar.binary 64 w.bits false a b =
      Flow.evalInt .int_add .checked_trap w.bits false a b := by
  let x := a % 2^w.bits
  let y := b % 2^w.bits
  let m := 2^w.bits
  have src : IIR.Scalar.binary 64 w.bits false a b =
      (if 0 ≤ ((x+y : Nat) : Int) ∧ ((x+y : Nat) : Int) < (m : Int)
       then some ((((x+y : Nat) : Int) % (m : Int)).toNat) else none) := by
    change IIR.Scalar.encode w.bits false (((x+y : Nat) : Int)) = _
    simp only [IIR.Scalar.encode, show 0 < w.bits by cases w <;> decide, true_and] <;>
      cases w <;> rfl
  have dst : Flow.evalInt .int_add .checked_trap w.bits false a b =
      (if x+y < m then some (x+y) else none) := by cases w <;> rfl
  rw [src, dst]
  by_cases small : x+y < m
  · have lt : ((x+y : Nat) : Int) < (m : Int) := by omega
    have lo : 0 ≤ ((x+y : Nat) : Int) := by omega
    rw [ite_eq_left ⟨lo,lt⟩, ite_eq_left small, Int.emod_eq_of_lt lo lt] <;> rfl
  · rw [ite_eq_right small, ite_eq_right (by omega)]

private theorem unsigned_sub (w : Width) (a b : Nat) :
    IIR.Scalar.binary 65 w.bits false a b =
      Flow.evalInt .int_sub .checked_trap w.bits false a b := by
  let x := a % 2^w.bits
  let y := b % 2^w.bits
  let m := 2^w.bits
  have lt : x < m := Nat.mod_lt _ (by cases w <;> decide)
  let z := (x : Int) - (y : Int)
  have src : IIR.Scalar.binary 65 w.bits false a b =
      (if 0 ≤ z ∧ z < (m : Int) then some ((z % (m : Int)).toNat) else none) := by
    change IIR.Scalar.encode w.bits false z = _
    simp only [IIR.Scalar.encode, show 0 < w.bits by cases w <;> decide, true_and] <;>
      cases w <;> rfl
  have dst : Flow.evalInt .int_sub .checked_trap w.bits false a b =
      (if y ≤ x then some (x-y) else none) := by cases w <;> rfl
  rw [src, dst]
  by_cases small : y ≤ x
  · have lo : 0 ≤ z := by omega
    have hi : z < (m : Int) := by omega
    rw [ite_eq_left ⟨lo,hi⟩, ite_eq_left small, Int.emod_eq_of_lt lo hi]
    exact congrArg some (by omega)
  · rw [ite_eq_right small, ite_eq_right (by omega)]

theorem arithmetic (w : Width) (op : Arith) (s : Bool) (a b : Nat) :
    IIR.Scalar.binary op.code w.bits s a b =
      Flow.evalInt op.flow .checked_trap w.bits s a b := by
  cases s with
  | true => exact signed_arithmetic w op a b
  | false =>
    cases op with
    | add => exact unsigned_add w a b
    | sub => exact unsigned_sub w a b
    | mul =>
      have nz : w.bits ≠ 0 := by cases w <;> decide
      simp only [Arith.code, Arith.flow, IIR.Scalar.binary, IIR.Scalar.interpret,
        Bool.false_and, Bool.false_eq_true, ↓reduceIte, Flow.evalInt, nz, encoding]
      rfl

def checkedValue (w : Nat) : Option Nat → Except Fault Value
  | none => .error .overflow
  | some x => .ok (.bits w x)

/-- Evaluating the emitted checked packet recovers both the IIR result and
the overflow outcome. Input registers need not be the same as node IDs. -/
theorem packet_simulation (w : Width) (op : Arith) (s : Bool) (a b : Nat)
    (rid : Nat) (origin : Option Nat) (lhs rhs : Flow.Val) :
    Flow.evalPure (binaryNode rid origin op.flow .checked_trap (w.ty s) lhs rhs)
      [.bits w.bits a, .bits w.bits b] =
    checkedValue w.bits (IIR.Scalar.binary op.code w.bits s a b) := by
  rw [arithmetic]
  change Flow.evalBinary (w.ty s) [op.flow.code,0] [.bits w.bits a, .bits w.bits b] = _
  have hw := (w.layout s).1
  have hs := (w.layout s).2.1
  simp only [Flow.evalBinary, Flow.IntBinOp.decode_code,
    show Flow.OverflowMode.decode 0 = some .checked_trap by rfl, hw, hs]
  cases h : Flow.evalInt op.flow .checked_trap w.bits s a b <;> cases op <;> rfl

/-- Relational comparisons are selected from the left operand's type.
The result type is always bool and cannot determine signedness. -/
inductive OrderingOp where
  | lt | le | gt | ge

def OrderingOp.raw : OrderingOp → Nat
  | .lt => 71
  | .le => 72
  | .gt => 73
  | .ge => 74

def OrderingOp.cc : OrderingOp → Bool → Flow.CmpKind
  | .lt, false => .ult
  | .le, false => .ule
  | .gt, false => .ugt
  | .ge, false => .uge
  | .lt, true => .slt
  | .le, true => .sle
  | .gt, true => .sgt
  | .ge, true => .sge

theorem comparison (w : Width) (op : OrderingOp) (s : Bool) (a b : Nat) :
    cmpOp op.raw s = some (op.cc s) ∧
    IIR.Scalar.cmp op.raw w.bits s a b =
      some (Flow.evalCmp (op.cc s) w.bits a b) := by
  constructor
  · cases op <;> cases s <;> rfl
  cases s with
  | true =>
    cases op <;> simp only [OrderingOp.raw, IIR.Scalar.cmp, signed_operand] <;> rfl
  | false =>
    cases op <;> simp only [OrderingOp.raw, IIR.Scalar.cmp, IIR.Scalar.interpret,
      Bool.false_and, Bool.false_eq_true, ↓reduceIte, Flow.evalCmp, OrderingOp.cc]
      <;> simp only [Option.some.injEq, decide_eq_decide] <;> omega

theorem slice_success (w x lo hi : Nat) (start : lo ≤ hi) (bound : hi ≤ w) :
    ∃ v, IIR.Scalar.slice w x lo hi = some v ∧ Flow.interval w x lo hi = .ok v := by
  refine ⟨.bits (hi-lo) ((x / 2^lo) % 2^(hi-lo)), ?_, ?_⟩
  · exact ite_eq_left ⟨start,bound⟩
  · simp [Flow.interval, start, bound, Nat.shiftRight_eq_div_pow]

theorem slice_fault (w x lo hi : Nat) (bad : hi < lo ∨ w < hi) :
    IIR.Scalar.slice w x lo hi = none ∧ Flow.interval w x lo hi = .error .bounds := by
  have invalid : ¬ (lo ≤ hi ∧ hi ≤ w) := by omega
  exact ⟨ite_eq_right invalid, ite_eq_right invalid⟩

theorem cmp_signedness_observable :
    IIR.Scalar.cmp 71 8 true 128 0 = some true ∧
    Flow.evalCmp .ult 8 128 0 = false ∧ Flow.evalCmp .slt 8 128 0 = true := by
  decide

end Flurry.Neo.Lower
