import Flurry.Neo.Flow.Scalar

/-!
Integer reference arithmetic. A positive finite encoding represents an
integer multiple of the least subnormal. Binary search over positive
encodings permits exact rounding of division and square root without
trusting Lean's machine floats. The execution profile uses nearest-even,
gradual underflow, canonical quiet NaNs for invalid arithmetic, and
unordered comparisons. NaN payload propagation is target dependent.
-/
namespace Flurry.Neo.Flow.FP

structure Format where
  frac : Nat
  expBits : Nat
  deriving Repr

def format : Nat → Except Fault Format
  | 16 => .ok ⟨10, 5⟩
  | 32 => .ok ⟨23, 8⟩
  | 64 => .ok ⟨52, 11⟩
  | _ => .error .unsupported

def Format.width (f : Format) := 1 + f.frac + f.expBits
def Format.sign (f : Format) : Nat := 2^(f.width-1)
def Format.inf (f : Format) : Nat := f.sign - 2^f.frac
def Format.nan (f : Format) : Nat := f.inf + 2^(f.frac-1)
def Format.scale (f : Format) : Nat := 2^(2^(f.expBits-1) - 2 + f.frac)
def Format.mag (f : Format) (x : Nat) := x % f.sign
def Format.neg (f : Format) (x : Nat) : Bool := x.testBit (f.width-1)
def Format.pack (f : Format) (s : Bool) (mag : Nat) : Nat :=
  if s then f.sign + mag else mag

/-- At the infinity encoding this returns the first *unrepresentable*
    power of two, needed for the final rounding threshold. -/
def Format.units (f : Format) (u : Nat) : Nat :=
  let k := 2^f.frac
  let e := u / k
  if e = 0 then u else (k + u%k) <<< (e-1)

def Format.signedUnits (f : Format) (x : Nat) : Int :=
  let a := Int.ofNat (f.units (f.mag x))
  if f.neg x then -a else a

def search (fits : Nat → Bool) : Nat → Nat → Nat → Nat
  | 0, lo, _ => lo
  | fuel+1, lo, hi =>
    let mid := (lo + hi + 1) / 2
    if fits mid then search fits fuel mid hi else search fits fuel lo (mid-1)

def Format.roundRatio (f : Format) (num den : Nat) (squareRoot := false) : Nat :=
  let pow := fun z : Nat => if squareRoot then z*z else z
  let lower := search (fun code => decide (pow (f.units code) * den ≤ num)) f.width 0 f.inf
  let upper := min (lower+1) f.inf
  let lhs := pow 2 * num
  let rhs := pow (f.units lower + f.units upper) * den
  if lhs < rhs ∨ (lhs = rhs ∧ lower%2 = 0) then lower else upper

def Format.fromUnits (f : Format) (n : Int) (den : Nat := 1) : Nat :=
  f.pack (decide (n < 0)) (f.roundRatio n.natAbs den)

def compareBits (op : CmpKind) (w a b : Nat) : Except Fault Bool := do
  let f ← format w
  let x := f.mag a
  let y := f.mag b
  let unordered := decide (x > f.inf ∨ y > f.inf)
  let l := f.signedUnits a
  let r := f.signedUnits b
  match op with
  | .eq => return !unordered && l == r
  | .ne => return unordered || l != r
  | .ult | .slt => return !unordered && decide (l < r)
  | .ule | .sle => return !unordered && decide (l ≤ r)
  | .ugt | .sgt => return !unordered && decide (l > r)
  | .uge | .sge => return !unordered && decide (l ≥ r)
  | .parity => return unordered
  | .not_parity => return !unordered
  | _ => throw .invalidIR

def arithmetic (op : FloatBinOp) (f : Format) (a b : Nat) : Nat :=
  let x := f.mag a
  let y := f.mag b
  let sx := f.neg a
  let sy := f.neg b
  let sign := sx != sy
  let u := f.units x
  let v := f.units y
  let l := f.signedUnits a
  let r := f.signedUnits b
  if x > f.inf ∨ y > f.inf then f.nan else
  match op with
  | .add | .sub =>
    let flip := op == .sub
    let right := sy != flip
    if x = f.inf ∧ y = f.inf ∧ sx ≠ right then f.nan
    else if x = f.inf then a
    else if y = f.inf then f.pack right y
    else if x = 0 ∧ y = 0 then f.pack (sx && right) 0
    else f.fromUnits (if flip then l-r else l+r)
  | .mul =>
    if x = f.inf ∨ y = f.inf then
      if x = 0 ∨ y = 0 then f.nan else f.pack sign f.inf
    else f.pack sign (f.roundRatio (u*v) f.scale)
  | .div =>
    if (x = 0 ∧ y = 0) ∨ (x = f.inf ∧ y = f.inf) then f.nan
    else if y = 0 ∨ x = f.inf then f.pack sign f.inf
    else if y = f.inf then f.pack sign 0
    else f.pack sign (f.roundRatio (u*f.scale) v)
  | .rem =>
    if x = f.inf ∨ y = 0 then f.nan
    else if y = f.inf then a
    else f.pack sx (f.roundRatio (u%v) 1)
  | .min => if l < r ∨ (l = r ∧ sx = true) then a else b
  | .max => if l > r ∨ (l = r ∧ sx = false) then a else b

def binary (aux : List Nat) (x y : Nat) : Except Fault Value := do
  let [code,w] := aux | throw .invalidIR
  let some op := FloatBinOp.decode code | throw .invalidIR
  let f ← format w
  return .bits w (arithmetic op f x y)

def unary (aux : List Nat) (x : Nat) : Except Fault Value := do
  let [code,w] := aux | throw .invalidIR
  let some op := FloatUnOp.decode code | throw .invalidIR
  let f ← format w
  let mag := f.mag x
  let sign := f.neg x
  if op == .neg then return .bits w (x ^^^ f.sign)
  if mag > f.inf then return .bits w f.nan
  if mag = 0 then return .bits w x
  if op == .sqrt && sign then return .bits w f.nan
  if mag = f.inf then return .bits w x
  let u := f.units mag
  if op == .sqrt then return .bits w (f.roundRatio (u*f.scale) 1 true)
  let whole := u / f.scale
  let rem := u % f.scale
  let inc := match op with
    | .floor => sign && rem != 0
    | .ceil => !sign && rem != 0
    | .round => decide (2*rem > f.scale ∨ (2*rem = f.scale ∧ whole%2 = 1))
    | _ => false
  let n := if inc then whole+1 else whole
  return .bits w (f.pack sign (f.roundRatio (n*f.scale) 1))

def changeFormat (src dst : Format) (x : Nat) : Nat :=
  let mag := src.mag x
  if mag > src.inf then dst.nan else
  dst.pack (src.neg x)
    (if mag = src.inf then dst.inf else dst.roundRatio (src.units mag * dst.scale) src.scale)

def convert (aux : List Nat) (w x : Nat) : Except Fault Value := do
  let [code] := aux | throw .invalidIR
  let some op := ScalarConvKind.decode code | throw .invalidIR
  match op with
  | .identity => return .bits w (x % 2^w)
  | .sext32 => return .bits w (residue w (asSigned 32 x))
  | .f32_to_f64 | .f64_to_f32 =>
    let src ← format (if code = 2 then 32 else 64)
    let dst ← format (if code = 2 then 64 else 32)
    return .bits dst.width (changeFormat src dst x)
  | .i64_to_f32 | .i64_to_f64 | .u64_to_f32 | .u64_to_f64 =>
    let f ← format (if code%2 = 0 then 32 else 64)
    let n := if code < 6 then asSigned 64 x else Int.ofNat (x % 2^64)
    return .bits f.width (f.fromUnits (n * Int.ofNat f.scale))
  | _ =>
    let f ← format (if code%2 = 0 then 32 else 64)
    let n := (f.signedUnits x).tdiv (Int.ofNat f.scale)
    if code ≥ 12 then
      let bits := if code < 14 then 8 else if code < 16 then 16 else 32
      let z := if f.mag x > f.inf then 0 else min n.toNat (lowMask bits)
      return .bits w z
    if f.mag x ≥ f.inf then throw .overflow
    let some v := intResult .checked_trap 64 (decide (code < 10)) n | throw .overflow
    return .bits 64 v

theorem sign_flip_twice (x w : Nat) : (x ^^^ 2^w ^^^ 2^w) = x := by
  rw [Nat.xor_assoc, Nat.xor_self, Nat.xor_zero]

end Flurry.Neo.Flow.FP
