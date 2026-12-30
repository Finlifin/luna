import Flurry.Neo.IIR.Syntax

namespace Flurry.Neo.IIR.Scalar

/-- Signed values are encoded in two's complement. 'elided' is evidence
requested from the optimizer, never an alternate overflow semantics. -/
def interpret (width : Nat) (signed : Bool) (x : Nat) : Int :=
  let v := x % 2 ^ width
  if signed && 2 * v >= 2 ^ width then (v : Int) - (↑(2 ^ width : Nat) : Int) else ↑v

def encode (width : Nat) (signed : Bool) (value : Int) : Option Nat :=
  let r : Int := ↑(2 ^ width : Nat)
  let lo := if signed then -(r / 2) else 0
  if width > 0 ∧ lo ≤ value ∧ value < lo + r then some (value % r).toNat else none

def binary (code width : Nat) (signed : Bool) (x y : Nat) : Option Nat :=
  let a := interpret width signed x
  let b := interpret width signed y
  match code with
  | 64 => encode width signed (a + b)
  | 65 => encode width signed (a - b)
  | 66 => encode width signed (a * b)
  | 67 => if b == 0 then none else encode width signed (a.tdiv b)
  -- Neo's guard_division checks the quotient for both division and
  -- remainder, even after the nonzero test has been discharged.
  | 68 => do
    guard (b != 0)
    let _ ← encode width signed (a.tdiv b)
    encode width signed (a.tmod b)
  | _ => none

def cmp (code width : Nat) (signed : Bool) (x y : Nat) : Option Bool :=
  let a := interpret width signed x
  let b := interpret width signed y
  match code with
  | 69 | 81 | 82 => some (a == b)
  | 70 => some (a != b)
  | 71 | 84 => some (decide (a < b))
  | 72 | 83 => some (decide (a ≤ b))
  | 73 | 85 => some (decide (a > b))
  | 74 | 86 => some (decide (a ≥ b))
  | _ => none

def slice (w x lo hi : Nat) : Option Value :=
  if lo ≤ hi ∧ hi ≤ w then some (.bits (hi - lo) ((x / 2 ^ lo) % 2 ^ (hi - lo))) else none

def replace (w x lo hi width y : Nat) : Option Nat :=
  if lo ≤ hi ∧ hi ≤ w ∧ hi - lo = width ∧ y < 2 ^ width then
    some (x % 2 ^ lo + y * 2 ^ lo + (x / 2 ^ hi) * 2 ^ hi)
  else none

def literal (pool : Pool) (i : Inst) : Option Value := do
  match i.op with
  | .unit => return .unit
  | .lit_str | .lit_sym | .fn_ref => return .symbol i.data
  | .lit_term => pool.values.lookup i.data
  | .lit_char | .lit_bool | .lit_f16 | .lit_bf16 | .lit_f32 | .lit_f64 | .lit_i64 | .lit_u64 =>
    let w ← pool.width? i.ty
    if i.op == .lit_i64 && w > 64 then
      let x ← encode w true (interpret 64 true i.data)
      return .bits w x
    return .bits w (i.data % 2 ^ w)
  | _ => none

theorem add_comm (w a b : Nat) (s : Bool) :
    binary 64 w s a b = binary 64 w s b a := by
  simp only [binary, Int.add_comm (interpret w s a) (interpret w s b)]

theorem mul_comm (w a b : Nat) (s : Bool) :
    binary 66 w s a b = binary 66 w s b a := by
  simp only [binary, Int.mul_comm (interpret w s a) (interpret w s b)]

theorem encoded_range {w n : Nat} {v : Int} {s : Bool} (h : encode w s v = some n) :
    w > 0 ∧ n < 2 ^ w := by
  simp only [encode] at h
  generalize (if s then -((↑(2 ^ w : Nat) : Int) / 2) else 0) = lo at h
  split at h
  · rename_i hw
    cases h
    refine ⟨hw.1, ?_⟩
    have hp : (0 : Int) < ↑(2 ^ w : Nat) := by
      have : 0 < (2 ^ w : Nat) := Nat.pow_pos (by decide)
      omega
    have hm := Int.emod_lt_of_pos v hp
    omega
  · contradiction

theorem unsigned_add_overflow (w x y : Nat) (hx : x < 2 ^ w)
    (hy : y < 2 ^ w) (h : 2 ^ w ≤ x + y) :
    binary 64 w false x y = none := by
  simp only [binary, interpret, Bool.false_and, Bool.false_eq_true, ↓reduceIte,
    Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy, encode]
  split <;> first | rfl | omega

theorem division_by_zero (w x : Nat) (s : Bool) :
    binary 67 w s x 0 = none := by
  have pos : 0 < 2 ^ w := Nat.pow_pos (by decide)
  have hz : interpret w s 0 = 0 := by
    simp [interpret, show ¬ (2 ^ w : Nat) ≤ 0 from Nat.not_le.mpr pos]
  simp [binary, hz]

theorem slice_concat (a b wa wb : Nat) (ha : a < 2 ^ wa) (hb : b < 2 ^ wb) :
    slice (wa + wb) (a * 2 ^ wb + b) wb (wa + wb) = some (.bits wa a) := by
  have hp : 0 < 2 ^ wb := Nat.pow_pos (by decide)
  have hdiv : (a * 2 ^ wb + b) / 2 ^ wb = a := by
    rw [Nat.add_comm, Nat.add_mul_div_right _ _ hp, Nat.div_eq_of_lt hb, Nat.zero_add]
  simp [slice, hdiv, Nat.mod_eq_of_lt ha]

example : binary 67 8 true 0x80 0xff = none := by decide
example : binary 68 8 true 0x80 0xff = none := by decide
example : binary 67 8 true 0xf9 2 = some 0xfd := by decide
example : binary 68 8 true 0xf9 2 = some 0xff := by decide
example : cmp 71 8 true 0x80 0 = some true := by decide
example : cmp 71 8 false 0x80 0 = some false := by decide

end Flurry.Neo.IIR.Scalar
