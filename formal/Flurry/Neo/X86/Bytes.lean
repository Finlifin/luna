import Std

/-!
Wire-level x86-64 definitions. Addresses and offsets are byte units.
The parser takes the *rest of the code image* after an instruction. This
matters for proving that a successful parse does not eat the following
instruction, in particular in front of another REX byte.
-/
namespace Flurry.Neo.X86

abbrev Octet := Fin 256
abbrev Bytes := List Octet
abbrev Gpr := Fin 16
abbrev CC := Fin 16

def oct (n : Nat) : Octet := ⟨n % 256, Nat.mod_lt _ (by decide)⟩

def little : Nat → Nat → Bytes
  | 0, _ => []
  | n + 1, x => oct x :: little n (x / 256)

def readLE : Nat → Bytes → Option (Nat × Bytes)
  | 0, bs => some (0, bs)
  | _ + 1, [] => none
  | n + 1, b :: bs => do
    let (hi, rest) ← readLE n bs
    return (b.val + 256 * hi, rest)

@[simp] theorem little_length (n x : Nat) : (little n x).length = n := by
  induction n generalizing x with
  | zero => rfl
  | succ n ih => simp [little, ih]

theorem readLE_little (n x : Nat) (tail : Bytes) (hx : x < 256 ^ n) :
    readLE n (little n x ++ tail) = some (x, tail) := by
  induction n generalizing x with
  | zero =>
    have : x = 0 := by omega
    subst x
    rfl
  | succ n ih =>
    rw [Nat.pow_succ] at hx
    have h : x / 256 < 256 ^ n := (Nat.div_lt_iff_lt_mul (by decide)).mpr hx
    simp [little, readLE, ih (x / 256) h, oct, Nat.mod_add_div]

inductive Rel where
  | rel8 | rel32
  deriving DecidableEq, Repr

def Rel.bytes : Rel → Nat
  | .rel8 => 1
  | .rel32 => 4

def Rel.half : Rel → Int
  | .rel8 => 128
  | .rel32 => 2147483648

def Rel.fits (k : Rel) (d : Int) : Bool := decide (-k.half ≤ d ∧ d < k.half)

def Rel.encode (k : Rel) (d : Int) : Bytes :=
  little k.bytes ((if d < 0 then d + 2 * k.half else d).toNat)

def Rel.sign (k : Rel) (value : Nat) : Int :=
  if (value : Int) ≥ k.half then (value : Int) - 2 * k.half else (value : Int)

def Rel.read (k : Rel) (bs : Bytes) : Option (Int × Bytes) := do
  let (n, rest) ← readLE k.bytes bs
  return (k.sign n, rest)

@[simp] theorem Rel.encode_length (k : Rel) (d : Int) : (k.encode d).length = k.bytes := by
  simp [encode]

theorem Rel.read_encode {k : Rel} {d : Int} (hd : k.fits d = true) (tail : Bytes) :
    k.read (k.encode d ++ tail) = some (d, tail) := by
  simp only [fits, decide_eq_true_eq] at hd
  let n := (if d < 0 then d + 2 * k.half else d).toNat
  have hn : n < 256 ^ k.bytes := by
    by_cases h : d < 0
    · cases k <;> simp [n, h, bytes, half] at hd ⊢ <;> omega
    · cases k <;> simp [n, h, bytes, half] at hd ⊢ <;> omega
  have hs : k.sign n = d := by
    unfold sign
    by_cases h : d < 0
    · simp only [n, ite_eq_left h]
      split <;> omega
    · simp only [n, ite_eq_right h]
      split <;> omega
  unfold read encode
  rw [readLE_little _ _ _ hn]
  change some (k.sign n, tail) = _
  rw [hs]

inductive Size where
  | w32 | w64
  deriving DecidableEq, Repr

def Size.bits : Size → Nat
  | .w32 => 32
  | .w64 => 64

def Size.bytes : Size → Nat
  | .w32 => 4
  | .w64 => 8

def Size.modulus : Size → Nat
  | .w32 => 4294967296
  | .w64 => 18446744073709551616

def Size.clip (w : Size) (x : Nat) : Nat := x % w.modulus

@[simp] theorem Size.clip_clip (w : Size) (x : Nat) : w.clip (w.clip x) = w.clip x :=
  Nat.mod_mod _ _

def regOf (n : Nat) : Gpr := ⟨n % 16, Nat.mod_lt _ (by decide)⟩

def rex (w : Size) (r x b : Nat) : Nat :=
  (if w = .w64 then 72 else 64) + 4 * r + 2 * x + b

def emitRex (n : Nat) (forceByte : Bool := false) : Bytes :=
  if n = 64 ∧ !forceByte then [] else [oct n]

/-- 0x40, with no extension bits set, also describes absence of REX for
non-byte operations. -/
def readRex : Bytes → Nat × Bytes
  | [] => (64, [])
  | x :: xs =>
    if 64 ≤ x.val ∧ x.val < 80 then (x.val, xs) else (64, x :: xs)

theorem readRex_emit {n : Nat} (lo : 64 ≤ n) (hi : n < 80)
    (op : Octet) (outside : op.val < 64 ∨ 80 ≤ op.val) (tail : Bytes) :
    readRex (emitRex n ++ op :: tail) = (n, op :: tail) := by
  by_cases h : n = 64
  · subst n
    have h' : ¬ (64 ≤ op.val ∧ op.val < 80) := by omega
    simp [emitRex, readRex, h']
  · simp [emitRex, h, readRex, oct, Nat.mod_eq_of_lt (show n < 256 by omega), lo, hi]

def sizeOfRex (r : Nat) : Size := if r ≥ 72 then .w64 else .w32
def regField (r b : Nat) : Gpr := regOf (8 * (r / 4 % 2) + b / 8 % 8)
def rmField (r b : Nat) : Gpr := regOf (8 * (r % 2) + b % 8)
def indexField (r b : Nat) : Gpr := regOf (8 * (r / 2 % 2) + b / 8 % 8)

def regRex (w : Size) (dst src : Gpr) : Nat := rex w (src.val / 8) 0 (dst.val / 8)
def modRM (dst src : Gpr) : Octet := oct (192 + 8 * (src.val % 8) + dst.val % 8)

theorem regRex_range (w : Size) (dst src : Gpr) :
    64 ≤ regRex w dst src ∧ regRex w dst src < 80 := by
  cases w <;> simp [regRex, rex] <;> omega

theorem modRM_reg (dst src : Gpr) : 192 ≤ (modRM dst src).val := by
  simp [modRM, oct]
  omega

theorem regRex_fields (w : Size) (dst src : Gpr) :
    sizeOfRex (regRex w dst src) = w ∧
    rmField (regRex w dst src) (modRM dst src).val = dst ∧
    regField (regRex w dst src) (modRM dst src).val = src := by
  refine ⟨?_, Fin.ext ?_, Fin.ext ?_⟩
  · unfold sizeOfRex
    split <;> cases w <;> simp [regRex, rex] at * <;> omega
  · cases w <;> simp [rmField, regOf, regRex, modRM, rex, oct] <;> omega
  · cases w <;> simp [regField, regOf, regRex, modRM, rex, oct] <;> omega

end Flurry.Neo.X86
