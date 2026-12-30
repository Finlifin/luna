import Std

/-!
Proposal 0015 v0.1 §§1–2. Byte order and ghost metadata for Neo's 64-bit
little-endian host targets. Widths, offsets and alignments are in bytes.
A pointer's storage is the base address of its allocation. Generation and
storage boundaries do not take up extra space in the target representation.
-/
namespace Flurry.Neo

structure Ptr where
  storage : Nat
  generation : Nat
  offset : Nat
  deriving DecidableEq, BEq, Repr, Inhabited

def Ptr.addr (p : Ptr) : Nat := p.storage + p.offset

def Ptr.advance (p : Ptr) (n : Nat) : Ptr := { p with offset := p.offset + n }

@[simp] theorem Ptr.addr_advance (p : Ptr) (n : Nat) :
    (p.advance n).addr = p.addr + n := by
  simp [Ptr.addr, Ptr.advance, Nat.add_assoc]

@[simp] theorem Ptr.advance_zero (p : Ptr) : p.advance 0 = p := by
  simp [Ptr.advance]

theorem Ptr.advance_twice (p : Ptr) (i j : Nat) :
    (p.advance i).advance j = p.advance (i + j) := by
  simp [Ptr.advance, Nat.add_assoc]

namespace Memory

/-- No integer-to-pointer recovery rule is assumed. A typed pointer load
requires all eight corresponding fragments in their original order. -/
structure Fragment where
  ptr : Ptr
  lane : Nat
  deriving DecidableEq, BEq, Repr

/-- Storage dependency, optionally sensitive to changes of layout. A raw
pointer may be stored or copied without validating the dependency. The user
of a view checks the requirements of the operation it actually performs. -/
structure Dependency where
  base : Ptr
  size : Nat
  layoutEpoch : Option Nat := none
  deriving DecidableEq, BEq, Repr

/-- Physical contents survive move-out. Initialization, dependency and
provenance information travel with the value on transfer. -/
structure Octet where
  bits : Fin 256 := 0
  ready : Bool := false
  origin : Option Fragment := none
  dependencies : List Dependency := []
  deriving DecidableEq, Repr

abbrev Bytes := Nat → Octet

def Octet.asMoved (c : Octet) : Octet := { bits := c.bits }

def blank : Bytes := fun _ => {}

def window (f : Bytes) (start : Nat) : Bytes := fun i => f (start + i)

def replace (old : Bytes) (start len : Nat) (src : Bytes) : Bytes := fun i =>
  if start ≤ i ∧ i < start + len then src (i - start) else old i

theorem replace_inside (old src : Bytes) (start len i : Nat) (hi : i < len) :
    replace old start len src (start + i) = src i := by
  simp [replace, hi]

theorem replace_outside (old src : Bytes) (start len i : Nat)
    (hi : i < start ∨ start + len ≤ i) :
    replace old start len src i = old i := by
  exact ite_eq_right (by omega)

theorem replace_commute (old left right : Bytes) (a b u v : Nat)
    (apart : a + u ≤ b ∨ b + v ≤ a) :
    replace (replace old a u left) b v right =
      replace (replace old b v right) a u left := by
  funext i
  by_cases ha : a ≤ i ∧ i < a + u
  · have hb : ¬ (b ≤ i ∧ i < b + v) := by omega
    simp [replace, ha, hb]
  · simp [replace, ha]

/-- Little-endian low bytes. No truncation is applied to the address or
alignment checks. Truncation applies only to the represented payload. -/
def little (value : Nat) : Nat → Octet
  | 0 => { bits := ⟨value % 256, Nat.mod_lt _ (by decide)⟩, ready := true }
  | i + 1 => little (value / 256) i

def decode (f : Bytes) : Nat → Option Nat
  | 0 => some 0
  | n + 1 =>
    if (f 0).ready then
      (decode (fun i => f (i + 1)) n).map (fun k => (f 0).bits.val + 256 * k)
    else none

theorem decode_congr {f g : Bytes} {n : Nat}
    (agree : ∀ i, i < n → f i = g i) : decode f n = decode g n := by
  induction n generalizing f g with
  | zero => rfl
  | succ n ih =>
    have tail : decode (fun i => f (i + 1)) n = decode (fun i => g (i + 1)) n :=
      ih (fun i hi => agree (i + 1) (by omega))
    rw [decode, decode, agree 0 (by omega), tail]

theorem decode_ready {f : Bytes} {n : Nat} :
    (decode f n).isSome = true ↔ ∀ i, i < n → (f i).ready = true := by
  induction n generalizing f with
  | zero => simp [decode]
  | succ n ih =>
    have tail := ih (f := fun i => f (i + 1))
    rw [decode]
    cases h : (f 0).ready with
    | false =>
      have missing : ¬ ∀ i, i < n + 1 → (f i).ready = true := by
        intro all
        have := all 0 (Nat.zero_lt_succ n)
        simp [h] at this
      simp [missing]
    | true =>
      simp only [ite_true, Option.isSome_map, tail]
      constructor
      · intro rest i hi
        cases i with
        | zero => exact h
        | succ j => exact rest j (by omega)
      · intro all i hi
        exact all (i + 1) (by omega)

theorem decode_little {v n : Nat} (fits : v < 256 ^ n) :
    decode (little v) n = some v := by
  induction n generalizing v with
  | zero =>
    have hz : v = 0 := by simpa using fits
    subst v
    rfl
  | succ n ih =>
    have hs : v / 256 < 256 ^ n := by
      rw [Nat.div_lt_iff_lt_mul (by decide : 0 < 256)]
      simpa [Nat.pow_succ] using fits
    change (decode (little (v / 256)) n).map
        (fun k => v % 256 + 256 * k) = some v
    rw [ih hs]
    exact congrArg some (Nat.mod_add_div v 256)

theorem decode_bound {f : Bytes} {n v : Nat} (ok : decode f n = some v) :
    v < 256 ^ n := by
  induction n generalizing f v with
  | zero =>
    change some 0 = some v at ok
    cases ok
    decide
  | succ n ih =>
    rw [decode] at ok
    split at ok
    · cases tail : decode (fun i => f (i + 1)) n with
      | none => rw [tail] at ok; contradiction
      | some x =>
        have smaller := ih tail
        have byte := (f 0).bits.isLt
        rw [tail, Option.map_some] at ok
        cases ok
        rw [Nat.pow_succ]
        omega
    · contradiction

theorem decode_replace (old src : Bytes) (start n : Nat) :
    decode (window (replace old start n src) start) n = decode src n := by
  exact decode_congr fun i hi => replace_inside old src start n i hi

theorem decode_other (old src : Bytes) (a n b k : Nat)
    (apart : a + n ≤ b ∨ b + k ≤ a) :
    decode (window (replace old a n src) b) k = decode (window old b) k := by
  exact decode_congr fun i hi => replace_outside old src a n (b + i) (by omega)

/-- Individual bits can share a single storage unit. In particular the
footprint of a masked update is never reduced to just the changed bits. -/
structure BitRange where
  first : Nat
  count : Nat
  deriving DecidableEq, Repr

def BitRange.extract (r : BitRange) (x : Nat) : Nat :=
  (x / 2 ^ r.first) % 2 ^ r.count

def BitRange.insert (r : BitRange) (old value : Nat) : Nat :=
  let lo := 2 ^ r.first
  let span := 2 ^ r.count
  old % lo + lo * (value % span + span * (old / (lo * span)))

theorem BitRange.extract_bounded (r : BitRange) (x : Nat) :
    r.extract x < 2 ^ r.count := Nat.mod_lt _ (Nat.pow_pos (by decide))

theorem BitRange.above_low (r : BitRange) (x v : Nat) :
    r.insert x v / 2 ^ r.first =
      v % 2 ^ r.count + 2 ^ r.count * (x / (2 ^ r.first * 2 ^ r.count)) := by
  dsimp only [BitRange.insert]
  rw [Nat.add_mul_div_left _ _ (Nat.two_pow_pos r.first),
    Nat.div_eq_of_lt (Nat.mod_lt x (Nat.two_pow_pos r.first)), Nat.zero_add]

theorem BitRange.extract_insert (r : BitRange) (x v : Nat) :
    r.extract (r.insert x v) = v % 2 ^ r.count := by
  rw [BitRange.extract, BitRange.above_low, Nat.add_mul_mod_self_left, Nat.mod_mod]

theorem BitRange.unchanged_low (r : BitRange) (x v : Nat) :
    r.insert x v % 2 ^ r.first = x % 2 ^ r.first := by
  dsimp only [BitRange.insert]
  rw [Nat.add_mul_mod_self_left, Nat.mod_mod]

theorem BitRange.unchanged_high (r : BitRange) (x v : Nat) :
    r.insert x v / 2 ^ (r.first + r.count) = x / 2 ^ (r.first + r.count) := by
  rw [Nat.pow_add, ← Nat.div_div_eq_div_mul, BitRange.above_low,
    Nat.add_mul_div_left _ _ (Nat.two_pow_pos r.count),
    Nat.div_eq_of_lt (Nat.mod_lt v (Nat.two_pow_pos r.count)), Nat.zero_add]

theorem BitRange.insert_fits {r : BitRange} {n x : Nat} (v : Nat)
    (inside : r.first + r.count ≤ n * 8) (fits : x < 256 ^ n) :
    r.insert x v < 256 ^ n := by
  let rest := n * 8 - (r.first + r.count)
  have size : 256 ^ n = 2 ^ (r.first + r.count) * 2 ^ rest := by
    have lengthEq : r.first + r.count + rest = n * 8 := Nat.add_sub_of_le inside
    have two8 : (2 : Nat) ^ 8 = 256 := by decide
    rw [← Nat.pow_add, lengthEq, Nat.mul_comm n 8, Nat.pow_mul, two8]
  rw [size, Nat.mul_comm, ← Nat.div_lt_iff_lt_mul (Nat.two_pow_pos (r.first + r.count))]
    at fits ⊢
  rw [BitRange.unchanged_high]
  exact fits

end Memory
end Flurry.Neo
