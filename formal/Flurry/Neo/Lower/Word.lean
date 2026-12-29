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

set_option maxHeartbeats 500000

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
def Part.extract (v : Nat) (p : Part) : Nat :=
  (v / 256 ^ p.disp) % 256 ^ p.bytes

/-- Assembly from disjoint subwords, in base 256. -/
def join (load : Part → Nat) : List Part → Nat
  | [] => 0
  | p :: ps => load p * 256 ^ p.disp + join load ps

/-- The load of the exact bytes just stored recovers precisely the low
bits. The caller supplies preservation of the individual memory contents. -/
theorem round_trip {width : Nat} (v : Nat) (h : 0 < width) (l : width ≤ 8) :
    join (Part.extract v) (parts width) = v % 256 ^ width := by
  rcases widths h l with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
    simp [parts, join, Part.extract] <;> omega

theorem join_congr {ps : List Part} {a b : Part → Nat}
    (h : ∀ p ∈ ps, a p = b p) : join a ps = join b ps := by
  induction ps with
  | nil => rfl
  | cons p ps ih =>
    have head := h p (by simp)
    have tail := ih (fun q hq => h q (by simp [hq]))
    simp only [join, head, tail]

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
  · rw [if_pos small]
    omega
  · by_cases medium : domain ≤ 65536
    · rw [if_neg small, if_pos medium]
      rcases legal with rfl | rfl | rfl <;> omega
    · rw [if_neg small, if_neg medium]
      rcases legal with rfl | rfl | rfl <;> omega

end Flurry.Neo.Lower.Word
