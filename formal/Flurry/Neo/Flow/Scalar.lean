import Flurry.Neo.Flow.Graph

namespace Flurry.Neo.Flow

/-- Two's complement, including the sign bit of an i1. -/
def asSigned (w x : Nat) : Int :=
  let m := 2^w
  let v := x % m
  if v < m / 2 then Int.ofNat v else Int.ofNat v - Int.ofNat m

def residue (w : Nat) (x : Int) : Nat := (x % (2^w : Int)).toNat

def intResult (mode : OverflowMode) (w : Nat) (signed : Bool) (x : Int) : Option Nat :=
  let m := (2^w : Int)
  let lo := if signed then -(m / 2) else 0
  let hi := if signed then m / 2 - 1 else m - 1
  match mode with
  | .wrapping => some (residue w x)
  | .saturating => some (residue w (min hi (max lo x)))
  | .checked_trap | .elided_proven => if lo ≤ x ∧ x ≤ hi then some (residue w x) else none

def popCount (w x : Nat) : Nat :=
  ((List.range w).filter (fun i => x.testBit i)).length

def trailing (w x : Nat) : Nat := (List.range w).takeWhile (fun i => !x.testBit i) |>.length

def leading (w x : Nat) : Nat :=
  (List.range w).reverse.takeWhile (fun i => !x.testBit i) |>.length

def lowMask (w : Nat) : Nat := 2^w - 1

/-- Gather the source bits under the sparse mask from low to high.
    Deposit consumes a source bit only at set mask positions. -/
def gather : Nat → Nat → Nat → Nat
  | 0, _, _ => 0
  | w+1, x, mask =>
    let rest := gather w (x / 2) (mask / 2)
    if mask % 2 = 0 then rest else x % 2 + 2 * rest

def deposit : Nat → Nat → Nat → Nat
  | 0, _, _ => 0
  | w+1, x, mask =>
    if mask % 2 = 0 then 2 * deposit w x (mask / 2)
    else x % 2 + 2 * deposit w (x / 2) (mask / 2)

def byteSwap (w x : Nat) : Nat :=
  (List.range (w / 8)).foldl (fun a i => 256 * a + (x / 256^i) % 256) 0

def evalUnary (sub w a : Nat) : Option Nat :=
  let x := a % 2^w
  match sub with
  | 0 => some ((2^w - x) % 2^w)
  | 1 => some (x ^^^ lowMask w)
  | 2 => some (popCount w x)
  | 3 => some (leading w x)
  | 4 => some (trailing w x)
  | 5 => if w % 8 = 0 then some (byteSwap w x) else none
  | 6 => some (x &&& (x - 1))
  | _ => none

def mulHigh (w : Nat) (signed : Bool) (x y : Nat) : Nat :=
  if signed then residue w ((asSigned w x * asSigned w y) / (2^w : Int))
  else ((x % 2^w) * (y % 2^w)) / 2^w

def arithShift (w a count : Nat) : Nat :=
  residue w (asSigned w a / (2^count : Int))

def rotateRight (w a count : Nat) : Nat :=
  let k := count % w
  ((a >>> k) ||| (a <<< (w - k))) % 2^w

/-- Scalar operation on raw bits. Checked overflow and absent evidence for
    elision both fail. The packet evaluator distinguishes them and division
    by zero. Ternary selects and vector LUT packets use their own decoders. -/
def evalInt (op : IntBinOp) (mode : OverflowMode) (width : Nat)
    (signed : Bool) (a b : Nat) : Option Nat :=
  if width = 0 then none else
  let m := 2^width
  let x := a % m
  let y := b % m
  let sx := asSigned width x
  let sy := asSigned width y
  let lhs := if signed then sx else Int.ofNat x
  let rhs := if signed then sy else Int.ofNat y
  let k := y % width
  match op with
  | .int_add =>
    match mode with
    | .wrapping => some ((x+y)%m)
    | .checked_trap | .elided_proven =>
      if signed then intResult mode width true (sx+sy)
      else if x+y < m then some (x+y) else none
    | .saturating => intResult mode width signed (lhs+rhs)
  | .int_sub =>
    match mode with
    | .wrapping => some ((x+m-y)%m)
    | .checked_trap | .elided_proven =>
      if signed then intResult mode width true (sx-sy)
      else if y ≤ x then some (x-y) else none
    | .saturating => intResult mode width signed (lhs-rhs)
  | .int_mul =>
    if mode == .wrapping then some ((x*y)%m)
    else intResult mode width signed (lhs*rhs)
  | .bit_and => some ((x &&& y)%m)
  | .bit_or => some ((x ||| y)%m)
  | .bit_xor => some ((x ^^^ y)%m)
  | .bit_shl => some ((x <<< k)%m)
  | .bit_shr => some ((x >>> k)%m)
  | .bit_sar => some (arithShift width x k)
  | .int_udiv => if y = 0 then none else some (x/y)
  | .int_urem => if y = 0 then none else some (x%y)
  | .int_sdiv | .int_srem =>
    if y = 0 ∨ (x = m/2 ∧ y = m-1) then none
    else if op == .int_sdiv then some (residue width (sx.tdiv sy))
    else some (residue width (sx - sx.tdiv sy * sy))
  | .bit_rotl => some (rotateRight width x (width-k))
  | .bit_rotr => some (rotateRight width x k)
  | .bit_andn => some ((x ^^^ (m-1)) &&& y)
  | .bit_bextr => some ((x >>> (y%256)) % 2^((y/256)%256))
  | .bit_blsr => some (x &&& (x-1))
  | .bit_blsi => some (x &&& (m-x))
  | .bit_popcnt => some (popCount width x)
  | .bit_tzcnt => some (trailing width x)
  | .bit_lzcnt => some (leading width x)
  | .bit_pext => some (gather width x y)
  | .bit_pdep => some (deposit width x y)
  | .int_mulhi_u => some (mulHigh 64 false x y)
  | .int_mulhi_s => some (mulHigh 64 true x y)
  | .int_mulhi_u32 => some (mulHigh 32 false x y)
  | .int_mulhi_s32 => some (mulHigh 32 true x y)
  | .simd_prefix_xor =>
    some ((List.range width).foldl (fun z i => z ^^^ ((x <<< i) % m)) 0)
  | .simd_byte_lut | .cmov_select => none

def evalCmp (op : CmpKind) (width a b : Nat) : Bool :=
  let m := 2^width
  let x := a % m
  let y := b % m
  let d := (x + m - y) % m
  let sx := asSigned width x
  let sy := asSigned width y
  let over := decide (sx - sy ≠ asSigned width d)
  let parity := popCount 8 d % 2 == 0
  match op with
  | .overflow => over
  | .not_overflow => !over
  | .ult => decide (x < y)
  | .uge => decide (x ≥ y)
  | .eq => x == y
  | .ne => x != y
  | .ule => decide (x ≤ y)
  | .ugt => decide (x > y)
  | .sign => decide (d ≥ m/2)
  | .not_sign => decide (d < m/2)
  | .parity => parity
  | .not_parity => !parity
  | .slt => decide (sx < sy)
  | .sge => decide (sx ≥ sy)
  | .sle => decide (sx ≤ sy)
  | .sgt => decide (sx > sy)

/-- Match graph.fl's narrow signed selector against a zero-extended u32 case
    word. A 64-bit selector retains its high word even for a signed case. -/
def switchKey (width : Nat) (signed : Bool) (x : Nat) : Nat :=
  if signed && (width == 8 || width == 16) then residue 32 (asSigned width x)
  else x % 2^width

def caseWord (width : Nat) (signed : Bool) (tag : Nat) : Nat :=
  if tag < 2^width ∧ (width = 8 ∨ width = 16) then switchKey width signed tag else tag

theorem switchKey_high (x : Nat) (s : Bool) (lo : 2^32 ≤ x) (hi : x < 2^64)
    (tag : Nat) (ht : tag < 2^32) : switchKey 64 s x ≠ caseWord 64 s tag := by
  simp [switchKey, caseWord, Nat.mod_eq_of_lt hi]
  omega

theorem checked_add_ok {a b w : Nat} (hw : w ≠ 0) (ha : a < 2^w) (hb : b < 2^w)
    (h : a+b < 2^w) :
    evalInt .int_add .checked_trap w false a b = some (a+b) := by
  simp [evalInt, hw, Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb, h]

theorem checked_add_traps {a b w : Nat} (hw : w ≠ 0) (ha : a < 2^w) (hb : b < 2^w)
    (h : 2^w ≤ a+b) :
    evalInt .int_add .checked_trap w false a b = none := by
  simp [evalInt, hw, Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb, Nat.not_lt.mpr h]

theorem checked_add_refines_wrapping {a b w v : Nat}
    (h : evalInt .int_add .checked_trap w false a b = some v) :
    evalInt .int_add .wrapping w false a b = some v := by
  by_cases hw : w = 0
  · simp [hw, evalInt] at h
  by_cases hsum : a % 2^w + b % 2^w < 2^w
  · simpa [evalInt, hw, hsum, Nat.mod_eq_of_lt hsum] using h
  · simp [evalInt, hw, hsum] at h

theorem div_zero (a w : Nat) (mode : OverflowMode) (signed : Bool) :
    evalInt .int_udiv mode w signed a 0 = none := by
  simp [evalInt]

end Flurry.Neo.Flow
