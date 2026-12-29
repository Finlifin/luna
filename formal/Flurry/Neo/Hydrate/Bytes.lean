import Flurry.Neo.Hydrate.Product

namespace Flurry.Neo.Hydrate

def le (n : Nat) : Nat → Bytes
  | 0 => []
  | w+1 => UInt8.ofNat n :: le (n / 256) w

def unLE : Bytes → Nat
  | [] => 0
  | b :: bs => b.toNat + 256 * unLE bs

@[simp] theorem le_length (n w : Nat) : (le n w).length = w := by
  induction w generalizing n with
  | zero => rfl
  | succ _ ih => simp [le, ih]

theorem read_le (n w : Nat) (fit : n < 256^w) : unLE (le n w) = n := by
  induction w generalizing n with
  | zero =>
    rw [Nat.pow_zero] at fit
    exact (show 0 = n by omega)
  | succ w ih =>
    rw [Nat.pow_succ] at fit
    have hr : n / 256 < 256^w := by omega
    rw [le, unLE, ih _ hr]
    change n % 256 + 256 * (n / 256) = n
    omega

structure Edit where
  offset : Nat
  data : Bytes
  deriving DecidableEq, Repr

def Edit.stop (e : Edit) := e.offset + e.data.length

def Edit.apply (e : Edit) (bs : Bytes) : Except LinkError Bytes :=
  if e.stop ≤ bs.length then
    .ok (bs.take e.offset ++ e.data ++ bs.drop e.stop)
  else .error .overflow

theorem Edit.applied {e : Edit} {bs out : Bytes} (h : e.apply bs = .ok out) :
    e.stop ≤ bs.length ∧ out.length = bs.length ∧
    out.take e.offset = bs.take e.offset ∧
    (out.drop e.offset).take e.data.length = e.data ∧
    out.drop e.stop = bs.drop e.stop := by
  unfold apply at h
  split at h
  · rename_i fit
    cases h
    have ho : e.offset ≤ bs.length := by unfold stop at fit; omega
    have hlen : (bs.take e.offset).length = e.offset := by
      rw [List.length_take, Nat.min_eq_left ho]
    have hstop : (bs.take e.offset ++ e.data).length = e.stop := by
      rw [List.length_append, hlen]; rfl
    refine ⟨fit, ?_, ?_, ?_, ?_⟩
    · rw [List.length_append, hstop, List.length_drop]
      omega
    · rw [List.append_assoc]
      have t : (bs.take e.offset ++ (e.data ++ bs.drop e.stop)).take
          (bs.take e.offset).length = bs.take e.offset := List.take_left
      rw [hlen] at t
      exact t
    · rw [List.append_assoc]
      have d : (bs.take e.offset ++ (e.data ++ bs.drop e.stop)).drop
          (bs.take e.offset).length = e.data ++ bs.drop e.stop := List.drop_left
      rw [hlen] at d
      rw [d, List.take_left]
    · have d : (bs.take e.offset ++ e.data ++ bs.drop e.stop).drop
          (bs.take e.offset ++ e.data).length = bs.drop e.stop := List.drop_left
      rw [hstop] at d
      exact d
  · contradiction

def patchAll (bs : Bytes) : List Edit → Except LinkError Bytes
  | [] => .ok bs
  | e :: es =>
    match e.apply bs with
    | .error err => .error err
    | .ok next => patchAll next es

theorem patch_length (es : List Edit) {bs out : Bytes} (h : patchAll bs es = .ok out) :
    out.length = bs.length := by
  induction es generalizing bs with
  | nil => cases h; rfl
  | cons e es ih =>
    rw [patchAll] at h
    cases he : e.apply bs with
    | error => rw [he] at h; contradiction
    | ok next =>
      rw [he] at h
      exact (ih h).trans (Edit.applied he).2.1

def nopX86 : Nat → Bytes
  | 0 => []
  | 1 => [0x90]
  | 2 => [0x66,0x90]
  | 3 => [0x0f,0x1f,0]
  | 4 => [0x0f,0x1f,0x40,0]
  | 5 => [0x0f,0x1f,0x44,0,0]
  | 6 => [0x66,0x0f,0x1f,0x44,0,0]
  | 7 => [0x0f,0x1f,0x80,0,0,0,0]
  | 8 => [0x0f,0x1f,0x84,0,0,0,0,0]
  | 9 => [0x66,0x0f,0x1f,0x84,0,0,0,0,0]
  | n => List.replicate (n-9) 0x66 ++ [0x2e,0x0f,0x1f,0x84,0,0,0,0,0]

def nops (arch : Arch) (n : Nat) (cap : Nat := 15) : Except LinkError Bytes :=
  match arch with
  | .x86_64 =>
    let width := max 1 (min cap 15)
    .ok ((List.replicate (n / width) (nopX86 width)).flatten ++ nopX86 (n % width))
  | .aarch64 =>
    if n % 4 = 0 then .ok (List.replicate (n / 4) (le 0xd503201f 4)).flatten
    else .error .badPatch

end Flurry.Neo.Hydrate
