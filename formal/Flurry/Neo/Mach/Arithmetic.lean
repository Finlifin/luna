import Flurry.Neo.Mach.Model
import Flurry.Neo.Core

namespace Flurry.Neo.Mach

def sx32 (x : Nat) : Nat :=
  if x % 2^32 < 2^31 then x % 2^32 else x % 2^32 + (2^64 - 2^32)

theorem sx32_nonnegative {x : Nat} (h : x < 2^31) : sx32 x = x := by
  have h' : x < 2^32 := by omega
  simp [sx32, Nat.mod_eq_of_lt h', h]

theorem sx32_range (x : Nat) : sx32 x < 2^64 := by
  unfold sx32
  split <;> omega

def signed (w x : Nat) : Int :=
  let val := x % 2^w
  if val < 2^(w-1) then Int.ofNat val else Int.ofNat val - Int.ofNat (2^w)

def word (w : Nat) (x : Int) : Nat := (x % Int.ofNat (2^w)).toNat

def invBits (w x : Nat) : Nat := (2^w - 1) - x % 2^w

def arithmeticShift (w x count : Nat) : Nat :=
  word w (signed w x / Int.ofNat (2^(count % w)))

def ror (w x count : Nat) : Nat :=
  let k := count % w
  let z := x % 2^w
  ((z >>> k) ||| (z <<< (w - k))) % 2^w

def reverseChunks (x chunk n : Nat) : Nat :=
  (List.range n).foldl (fun acc k => (acc <<< chunk) + (x >>> (chunk*k)) % 2^chunk) 0

def popCount (w x : Nat) : Nat :=
  (List.range w).foldl (fun acc k => acc + (x >>> k) % 2) 0

def ctz (w x : Nat) : Nat :=
  ((List.range w).find? (fun k => (x >>> k) % 2 == 1)).getD w

def clz (w x : Nat) : Nat := ctz w (reverseChunks x 1 w)

def scatterBits (deposit : Bool) (x mask : Nat) : Nat :=
  let step := fun (acc : Nat × Nat) (k : Nat) =>
    if mask.testBit k then
      let src := if deposit then acc.1 else k
      let dst := if deposit then k else acc.1
      (acc.1 + 1, acc.2 + (((x >>> src) % 2) <<< dst))
    else acc
  ((List.range 64).foldl step (0, 0)).2

def bextr (x c : Nat) : Nat := ((x % 2^64) >>> (c % 256)) % 2^((c >>> 8) % 256)

def replaceField (x a k len : Nat) : Nat :=
  let start := min k 63
  let w := min len (64 - start)
  let mask := (2^w - 1) <<< start
  (x &&& invBits 64 mask) ||| ((a % 2^w) <<< start)

def highMul (w a b : Nat) (signedMul : Bool) : Nat :=
  if signedMul then word 64 (signed w a * signed w b / Int.ofNat (2^w))
  else (a % 2^w * (b % 2^w)) >>> w

/-- ARM returns zero for divide by zero and wraps MIN / (-1). x86 raises
    divide error for either condition, including when only RDX is used. -/
def divResult (x86 isSigned remainder : Bool) (x y : Nat) : Except Fault Nat := do
  let a := x % 2^64
  let b := y % 2^64
  if x86 && b == 0 then throw .divisionByZero
  if x86 && isSigned && a == 2^63 && b == 2^64 - 1 then throw .overflow
  if b == 0 then return if remainder then a else 0
  if isSigned then
    let m := signed 64 a
    let n := signed 64 b
    let q := m.tdiv n
    return word 64 (if remainder then m - q*n else q)
  else return if remainder then a % b else a / b

theorem div_zero_x86 (s rem : Bool) (a : Nat) :
    divResult true s rem a 0 = .error .divisionByZero := by rfl

theorem div_zero_arm (s rem : Bool) (a : Nat) :
    divResult false s rem a 0 = .ok (if rem then a % 2^64 else 0) := by rfl

inductive CheckOp where
  | add | sub | mul | neg
  deriving Repr, DecidableEq

def CheckOp.compute (op : CheckOp) (a b : Int) : Int :=
  match op with
  | .add => a + b
  | .sub => a - b
  | .mul => a * b
  | .neg => -a

def checkedResult (op : CheckOp) (w a b : Nat) (isSigned : Bool) : Except Fault Nat :=
  if w == 8 || w == 16 || w == 32 || w == 64 then
    let get := fun z => if isSigned then signed w z else Int.ofNat (z % 2^w)
    let z := op.compute (get a) (get b)
    let low := if isSigned then -Int.ofNat (2^(w-1)) else 0
    let high := low + Int.ofNat (2^w)
    if low ≤ z ∧ z < high then
      .ok (word (if isSigned && w < 32 then 64 else w) z)
    else .error .overflow
  else .error .invalidIR

/-- A successful checked result here denotes the source-width value.
    Physical register extension is applied by registerResult below. -/
def exceptionalALU (op : Opcode) (xs : List Nat) : Option (Except Fault Nat) :=
  match op, xs with
  | .x86 .sdiv_rr64, [a,b] => some (divResult true true false a b)
  | .x86 .udiv_rr64, [a,b] => some (divResult true false false a b)
  | .x86 .srem_rr64, [a,b] => some (divResult true true true a b)
  | .x86 .urem_rr64, [a,b] => some (divResult true false true a b)
  | .arm .sdiv_rr64, [a,b] => some (divResult false true false a b)
  | .arm .udiv_rr64, [a,b] => some (divResult false false false a b)
  | .arm .srem_rr64, [a,b] => some (divResult false true true a b)
  | .arm .urem_rr64, [a,b] => some (divResult false false true a b)
  | .x86 .add_checked, [a,b,w,s] => some (checkedResult .add w a b (s != 0))
  | .x86 .sub_checked, [a,b,w,s] => some (checkedResult .sub w a b (s != 0))
  | .x86 .imul_checked, [a,b,w] => some (checkedResult .mul w a b true)
  | .x86 .mul_fixed_checked, [a,b,w,s] => some (checkedResult .mul w a b (s != 0))
  | .x86 .neg_checked, [a,w,s] => some (checkedResult .neg w a 0 (s != 0))
  | .arm .muls_checked, [a,b,c] => some (checkedResult .mul (c / 2) a b (c % 2 == 1))
  | .arm .adds_checked, [a,b,c] =>
    some (checkedResult .add (if c % 2 == 1 then 64 else 32) a b (c.testBit 1))
  | .arm .subs_checked, [a,b,c] =>
    some (checkedResult .sub (if c % 2 == 1 then 64 else 32) a b (c.testBit 1))
  | _, _ => none

/-- emit_mach.fl applies SXTW on signed 32-bit successes. -/
def registerResult (op : Opcode) (xs : List Nat) (v : Nat) : Nat :=
  match op, xs with
  | .arm .muls_checked, [_,_,c] => if c == 65 then sx32 v else v
  | .arm .adds_checked, [_,_,c] | .arm .subs_checked, [_,_,c] =>
    if c % 4 == 2 then sx32 v else v
  | _, _ => v

end Flurry.Neo.Mach
