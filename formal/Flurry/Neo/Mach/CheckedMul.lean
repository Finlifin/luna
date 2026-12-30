import Flurry.Neo.Mach.Arithmetic

namespace Flurry.Neo.Mach

/-- Neo encodes multiplication as twice the width plus a sign bit.
Addition and subtraction instead encode a choice of two widths. -/
theorem arm_mul_packet (width a b : Nat) (sign : Bool) :
    exceptionalALU (.arm .muls_checked) [a, b, 2 * width + sign.toNat] =
      some (checkedResult .mul width a b sign) := by
  have w : (2 * width + sign.toNat) / 2 = width := by cases sign <;> simp <;> omega
  have s : ((2 * width + sign.toNat) % 2 == 1) = sign := by
    cases sign <;> simp <;> omega
  simp only [exceptionalALU, w, s]

example : exceptionalALU (.arm .muls_checked) [128,255,17] = some (.error .overflow) := rfl
example : exceptionalALU (.arm .muls_checked) [128,1,17] = some (.ok (2^64-128)) := rfl
example : exceptionalALU (.arm .muls_checked) [2^32-1,2,64] = some (.error .overflow) := rfl
example : registerResult (.arm .muls_checked) [2^32-1,2,65] (2^32-2) = 2^64-2 := rfl
example : exceptionalALU (.arm .muls_checked) [2^63,2,128] = some (.error .overflow) := rfl

end Flurry.Neo.Mach
