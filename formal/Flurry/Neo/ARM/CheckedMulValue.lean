import Flurry.Neo.ARM.Semantics
import Flurry.Neo.Lower.Arithmetic
import Flurry.Neo.Mach.CheckedMul
import Flurry.Neo.Mach.Pure

/-!
The checked multiplier has three distinct tests. Compare against the
extended low part for small products, compare against the sign mask for
SMULH, and test the upper word for UMULL and UMULH. This file
isolates the numerical proofs from register assignment and byte fetch.
-/
namespace Flurry.Neo.ARM.CheckedMul

def aux (w : Lower.Width) (sg : Bool) := 2*w.bits + sg.toNat

def operand (w : Lower.Width) (sg : Bool) (x : Nat) : Int :=
  if sg then Mach.signed w.bits x else Int.ofNat (x % 2^w.bits)

def product (w : Lower.Width) (sg : Bool) (x y : Nat) :=
  operand w sg x * operand w sg y

def fits (w : Lower.Width) (sg : Bool) (z : Int) : Prop :=
  let lo := if sg then -Int.ofNat (2^(w.bits-1)) else 0
  lo ≤ z ∧ z < lo + Int.ofNat (2^w.bits)

instance (w : Lower.Width) (sg : Bool) (z : Int) : Decidable (fits w sg z) := by
  unfold fits
  infer_instance

def low (z : Int) := signedField u64 z

theorem low_range (z : Int) : low z < u64 := by
  unfold low signedField u64
  omega

theorem low_mul (a b : Int) : low a * low b % u64 = low (a*b) := by
  have h₁ : 0 ≤ a % (u64 : Int) := Int.emod_nonneg _ (by decide)
  have h₂ : 0 ≤ b % (u64 : Int) := Int.emod_nonneg _ (by decide)
  unfold low signedField
  rw [Int.mul_emod a b, Int.toNat_emod (Int.mul_nonneg h₁ h₂) (by decide),
    Int.toNat_mul h₁ h₂, Int.toNat_natCast]

theorem low_of_nat (x : Nat) : low x = x % u64 := by
  unfold low signedField
  rw [Int.toNat_emod (by omega) (by omega), Int.toNat_natCast, Int.toNat_natCast]

theorem mach_result (w : Lower.Width) (sg : Bool) (x y : Nat) :
    let z := product w sg x y
    Mach.exceptionalALU (.arm .muls_checked) [x,y,aux w sg] =
      some (if fits w sg z then
        .ok (Mach.word (if sg && w.bits < 32 then 64 else w.bits) z)
        else .error .overflow) := by
  have good : (w.bits == 8 || w.bits == 16 || w.bits == 32 || w.bits == 64) = true := by
    cases w <;> decide
  unfold aux
  rw [Mach.arm_mul_packet]
  simp only [Mach.checkedResult, good, ite_true, Mach.CheckOp.compute]
  rfl

theorem register_result (w : Lower.Width) (sg : Bool) (x y : Nat) (z : Int)
    (ok : fits w sg z) :
    Mach.registerResult (.arm .muls_checked) [x,y,aux w sg]
      (Mach.word (if sg && w.bits < 32 then 64 else w.bits) z) = low z := by
  cases w <;> cases sg <;>
    first | rfl | (simp [Mach.registerResult, Mach.sx32, Mach.word, low, signedField, u64,
      fits, aux, Lower.Width.bits] at *; first | omega | (split <;> omega))

theorem mach_pure (w : Lower.Width) (sg : Bool) (x y : Nat) :
    let z := product w sg x y
    Mach.evalPure (.arm .muls_checked) [x,y,aux w sg] =
      if fits w sg z then some (low z) else none := by
  let op := Mach.Opcode.arm .muls_checked
  let args := [x,y,aux w sg]
  change (match Mach.exceptionalALU op args with
    | some (.ok v) => some (Mach.registerResult op args v)
    | some (.error _) => none
    | none => Mach.evalVector op args) = _
  unfold op args
  rw [mach_result]
  by_cases h : fits w sg (product w sg x y)
  · rw [ite_eq_left h, ite_eq_left h]
    exact congrArg some (register_result w sg x y _ h)
  · rw [ite_eq_right h, ite_eq_right h]

theorem operand_value (w : Lower.Width) (sg : Bool) (x : Nat) :
    IIR.Scalar.interpret w.bits sg x = operand w sg x := by
  cases sg
  · rfl
  · rw [Lower.signed_operand]
    simp only [Flow.asSigned, Nat.mod_mod]
    cases w <;> rfl

theorem iir_result (w : Lower.Width) (sg : Bool) (x y : Nat) :
    IIR.Scalar.binary 66 w.bits sg x y =
      (Mach.evalPure (.arm .muls_checked) [x,y,aux w sg]).map (· % 2^w.bits) := by
  have pos : w.bits > 0 := by cases w <;> decide
  rw [mach_pure]
  change IIR.Scalar.encode w.bits sg
    (IIR.Scalar.interpret w.bits sg x * IIR.Scalar.interpret w.bits sg y) = _
  rw [operand_value, operand_value]
  have width : (↑(2^w.bits : Nat) : Int) / 2 = ↑(2^(w.bits-1) : Nat) := by cases w <;> rfl
  simp only [IIR.Scalar.encode, pos, true_and, width]
  let z := product w sg x y
  change (if fits w sg z then some (Mach.word w.bits z) else none) = _
  by_cases h : fits w sg z
  · rw [ite_eq_left h, ite_eq_left h]
    apply congrArg some
    change Mach.word w.bits z = low z % 2 ^ w.bits
    have dvd : (↑(2^w.bits : Nat) : Int) ∣ (u64 : Int) := by cases w <;> decide
    have hpos : 0 ≤ z % (u64 : Int) := Int.emod_nonneg _ (by decide)
    change (z % (↑(2^w.bits : Nat) : Int)).toNat = _
    unfold low signedField
    rw [← Int.emod_emod_of_dvd z dvd, Int.toNat_emod hpos (by omega)]
    rfl
  · rw [ite_eq_right h, ite_eq_right h]
    rfl

theorem flow_result (w : Lower.Width) (sg : Bool) (x y : Nat)
    (rid : Nat) (origin : Option Nat) (lhs rhs : Flow.Val) :
    Flow.evalPure (Lower.binaryNode rid origin .int_mul .checked_trap (w.ty sg) lhs rhs)
      [.bits w.bits x, .bits w.bits y] =
    Lower.checkedValue w.bits
      ((Mach.evalPure (.arm .muls_checked) [x,y,aux w sg]).map (· % 2^w.bits)) := by
  rw [← iir_result]
  exact Lower.packet_simulation w .mul sg x y rid origin lhs rhs

theorem signed_bound (w : Lower.Width) (x y : Nat) :
    let k := ((2^(w.bits-1) : Nat) : Int);
    -(k*k) ≤ product w true x y ∧ product w true x y ≤ k*k := by
  let m := 2^(w.bits-1)
  have bound (a : Nat) : -(m : Int) ≤ operand w true a ∧ operand w true a < m := by
    by_cases h : a % 2 ^ w.bits < 2 ^ (w.bits-1)
    · simp only [operand, Mach.signed, ite_true, h]
      cases w <;> simp [m, Lower.Width.bits] at * <;> omega
    · simp only [operand, Mach.signed, ite_true, h, ite_false]
      cases w <;> simp [m, Lower.Width.bits] at * <;> omega
  obtain ⟨a,b⟩ := bound x
  obtain ⟨c,d⟩ := bound y
  exact ⟨Int.neg_mul_le_mul a b c d, Int.mul_le_mul_of_natAbs_le
    (x := operand w true x) (y := operand w true y) (s := m) (t := m) (by omega) (by omega)⟩

theorem unsigned_bound (w : Lower.Width) (x y : Nat) :
    let k := ((2^w.bits : Nat) : Int)
    0 ≤ product w false x y ∧ product w false x y < k*k := by
  let k := 2^w.bits
  have h : 0 < k := Nat.pow_pos (by decide)
  have a := Nat.mod_lt x h
  have b := Nat.mod_lt y h
  change 0 ≤ (↑(x%k) : Int) * ↑(y%k) ∧ (↑(x%k) : Int) * ↑(y%k) < (↑k : Int) * ↑k
  exact ⟨Int.mul_nonneg (by omega) (by omega),
    Int.mul_lt_mul' (by omega) (by omega) (by omega) (by omega)⟩

theorem equal_test (x y : Nat) :
    (sumFlags .w64 true x y).z = true ↔ x % u64 = y % u64 := by
  simp [sumFlags, sumBits, modulus, Width.bits, u64]
  omega

theorem extension_check (w : Lower.Width) (small : w ≠ .w64)
    (sg : Bool) (x y : Nat) :
    let z := product w sg x y
    (sumFlags .w64 true (low z) (fieldValue sg (low z) 0 (w.bits-1))).z = true ↔
      fits w sg z := by
  dsimp only
  rw [equal_test]
  have h : (if sg then -(2^63 : Int) else 0) ≤ product w sg x y ∧
      product w sg x y < (if sg then (2^63 : Int) else 2^64) := by
    cases sg
    · have b := unsigned_bound w x y
      cases w <;> simp [Lower.Width.bits] at * <;> omega
    · have b := signed_bound w x y
      cases w <;> simp [Lower.Width.bits] at * <;> omega
  generalize product w sg x y = z at h ⊢
  cases w <;> cases sg <;>
    simp [fieldValue, signExtend, fits, Lower.Width.bits, low, signedField, u64] at * <;>
    first | omega | (split <;> omega)

theorem signed_high_check (x y : Nat) :
    let z := product .w64 true x y
    let h := signedField (u64*u64) z / u64
    (sumFlags .w64 true (h % u64) (signedField u64 (signed .w64 (low z) / 2^63))).z =
      true ↔ fits .w64 true z := by
  dsimp only
  rw [equal_test]
  have b := signed_bound .w64 x y
  generalize product .w64 true x y = z at b ⊢
  simp [fits, low, signedField, signed, modulus, signExtend, Lower.Width.bits, Width.bits, u64] at *
  split <;> omega

theorem unsigned_high_check (x y : Nat) (hx : x < u64) (hy : y < u64) :
    x * y / u64 % u64 = 0 ↔ fits .w64 false (product .w64 false x y) := by
  have eq : product .w64 false x y = ↑(x*y) := by
    change (↑(x % u64) : Int) * ↑(y % u64) = _
    rw [Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy, Int.natCast_mul]
  have b := unsigned_bound .w64 x y
  rw [eq] at b ⊢
  simp [fits, Lower.Width.bits, u64] at b ⊢
  omega

theorem unsigned_long_check (x y : Nat) :
    let z := product .w32 false x y
    fieldValue false (low z) 32 63 % u64 = 0 ↔ fits .w32 false z := by
  have b := unsigned_bound .w32 x y
  generalize product .w32 false x y = z at b ⊢
  simp [fieldValue, fits, signedField, low, Lower.Width.bits, u64] at b ⊢
  omega

end Flurry.Neo.ARM.CheckedMul
