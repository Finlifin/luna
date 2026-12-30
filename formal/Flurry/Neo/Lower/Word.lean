import Flurry.Neo.ABI.Layout

/-!
The scalar register transfer used by native_lower_state.emit_mem_{load,store}.
One transfer can have a non-power-of-two *storage* width. The machine may not
round it to a register, nor may it reuse an overlapping last word: the bytes
may be adjacent to unrelated live storage and the transfer may be volatile.

The footprint theorem talks about byte addresses in the order touched. It
does not collapse multiple volatile observations into one atomic observation.
-/
namespace Flurry.Neo.Lower.Word

structure Part where
  disp : Nat
  bytes : Nat
  deriving Repr, DecidableEq

/-- Only the 3-, 5-, 6-, and 7-byte cases invoke next_word_part. -/
def parts : Nat → List Part
  | 1 => [⟨0, 1⟩]
  | 2 => [⟨0, 2⟩]
  | 3 => [⟨0, 2⟩, ⟨2, 1⟩]
  | 4 => [⟨0, 4⟩]
  | 5 => [⟨0, 4⟩, ⟨4, 1⟩]
  | 6 => [⟨0, 4⟩, ⟨4, 2⟩]
  | 7 => [⟨0, 4⟩, ⟨4, 2⟩, ⟨6, 1⟩]
  | 8 => [⟨0, 8⟩]
  | _ => []

def Part.offsets (p : Part) : List Nat :=
  (List.range p.bytes).map (p.disp + ·)

def footprint (ps : List Part) : List Nat :=
  ps.flatMap Part.offsets

def Part.valid (p : Part) (width : Nat) : Bool :=
  [1, 2, 4, 8].contains p.bytes &&
  decide (p.disp % p.bytes = 0) && decide (p.disp + p.bytes ≤ width)

private theorem widths {n : Nat} (pos : 0 < n) (lim : n ≤ 8) :
    n = 1 ∨ n = 2 ∨ n = 3 ∨ n = 4 ∨ n = 5 ∨ n = 6 ∨ n = 7 ∨ n = 8 := by
  omega

theorem exact_bytes {width : Nat} (h : 0 < width) (l : width ≤ 8) :
    footprint (parts width) = List.range width := by
  rcases widths h l with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;> decide

theorem valid_parts {width : Nat} (h : 0 < width) (l : width ≤ 8) :
    (parts width).all (·.valid width) = true := by
  rcases widths h l with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;> decide

theorem no_repeated_access {width : Nat} (h : 0 < width) (l : width ≤ 8) :
    (footprint (parts width)).Nodup := by
  rw [exact_bytes h l]
  exact List.nodup_range

theorem no_widening {width base addr : Nat} (h : 0 < width) (l : width ≤ 8) :
    addr ∈ (footprint (parts width)).map (base + ·) ↔
      base ≤ addr ∧ addr < base + width := by
  rw [exact_bytes h l, List.mem_map]
  constructor
  · rintro ⟨i, hi, eq⟩
    rw [List.mem_range] at hi
    omega
  · intro ha
    refine ⟨addr - base, List.mem_range.mpr ?_, ?_⟩ <;> omega

/-- Logical right shift at the store and truncation by the memory operation. -/
def Part.digit (radix v : Nat) (p : Part) : Nat :=
  (v / radix ^ p.disp) % radix ^ p.bytes

def Part.extract := Part.digit 256

/-- Assembly from disjoint subwords, in base 256. -/
def joinAt (radix : Nat) (load : Part → Nat) : List Part → Nat
  | [] => 0
  | p :: ps => load p * radix ^ p.disp + joinAt radix load ps

def join := joinAt 256

private theorem split_mod (v a b : Nat) (ha : 0 < a) (hb : 0 < b) :
    v % a + (v / a % b) * a = v % (a * b) := by
  have rem := Nat.mod_lt v ha
  have quot := Nat.mod_lt (v / a) hb
  have fits : v % a + (v / a % b) * a < a * b := calc
    _ < a + (v / a % b) * a := Nat.add_lt_add_right rem _
    _ = a * (v / a % b + 1) := by rw [Nat.mul_succ, Nat.mul_comm a, Nat.add_comm]
    _ ≤ a * b := Nat.mul_le_mul_left a quot
  have eq : v = v % a + (v / a % b) * a + a * b * (v / a / b) := calc
    _ = v % a + a * (v / a) := (Nat.mod_add_div v a).symm
    _ = v % a + a * ((v / a % b) + b * (v / a / b)) :=
      congrArg (fun k => v % a + a * k) (Nat.mod_add_div (v / a) b).symm
    _ = _ := by rw [Nat.mul_add, Nat.mul_comm a (v / a % b), Nat.add_assoc, Nat.mul_assoc]
  conv => rhs; rw [eq, Nat.add_mul_mod_self_left, Nat.mod_eq_of_lt fits]

/-- The load of the exact bytes just stored recovers precisely the low
bits. The caller supplies preservation of the individual memory contents. -/
theorem round_trip {width : Nat} (v : Nat) (h : 0 < width) (l : width ≤ 8) :
    join (Part.extract v) (parts width) = v % 256 ^ width := by
  suffices ∀ radix : Nat, 0 < radix →
      joinAt radix (Part.digit radix v) (parts width) = v % radix ^ width from this 256 (by decide)
  intro radix positive
  rcases widths h l with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
    simp only [parts, joinAt, Part.digit, Nat.pow_zero, Nat.mul_one, Nat.add_zero, Nat.div_one]
  · simpa only [← Nat.pow_add] using split_mod v (radix^2) (radix^1)
      (Nat.pow_pos positive) (Nat.pow_pos positive)
  · simpa only [← Nat.pow_add] using split_mod v (radix^4) (radix^1)
      (Nat.pow_pos positive) (Nat.pow_pos positive)
  · simpa only [← Nat.pow_add] using split_mod v (radix^4) (radix^2)
      (Nat.pow_pos positive) (Nat.pow_pos positive)
  · have tail := split_mod (v / radix^4) (radix^2) (radix^1)
      (Nat.pow_pos positive) (Nat.pow_pos positive)
    rw [Nat.div_div_eq_div_mul] at tail
    have top := split_mod v (radix^4) (radix^2 * radix^1)
      (Nat.pow_pos positive) (Nat.mul_pos (Nat.pow_pos positive) (Nat.pow_pos positive))
    rw [← tail, Nat.add_mul, Nat.mul_assoc, Nat.mul_comm (radix^2) (radix^4)] at top
    simpa only [← Nat.pow_add] using top

theorem join_congr {ps : List Part} {a b : Part → Nat}
    (h : ∀ p ∈ ps, a p = b p) : join a ps = join b ps := by
  induction ps with
  | nil => rfl
  | cons p ps ih =>
    have head := h p (by simp)
    have tail := ih (fun q hq => h q (by simp [hq]))
    change a p * 256 ^ p.disp + join a ps = b p * 256 ^ p.disp + join b ps
    rw [head, tail]

theorem reload {width v : Nat} {load : Part → Nat}
    (h : 0 < width) (l : width ≤ 8) (fits : v < 256 ^ width)
    (bytes : ∀ p ∈ parts width, load p = Part.extract v p) :
    join load (parts width) = v := by
  rw [join_congr bytes, round_trip v h l, Nat.mod_eq_of_lt fits]

/-- Tag bytes used for the addressable form. The private call ABI may
still transport the same tag in an entire register. -/
abbrev discriminantBytes := ABI.tagBytes

theorem tag_fits {tag domain : Nat} (fits : domain ≤ 2^32) (index : tag < domain) :
    tag < 256 ^ discriminantBytes domain := by
  unfold discriminantBytes ABI.tagBytes
  split
  · omega
  · split <;> omega

theorem minimal_tag {domain : Nat} {width : Nat}
    (legal : width = 1 ∨ width = 2 ∨ width = 4) (fits : domain ≤ 256 ^ width) :
    discriminantBytes domain ≤ width := by
  unfold discriminantBytes ABI.tagBytes
  by_cases small : domain ≤ 256
  · rw [ite_eq_left small]
    omega
  · by_cases medium : domain ≤ 65536
    · rw [ite_eq_right small, ite_eq_left medium]
      rcases legal with rfl | rfl | rfl <;> omega
    · rw [ite_eq_right small, ite_eq_right medium]
      rcases legal with rfl | rfl | rfl <;> omega

end Flurry.Neo.Lower.Word
