import Flurry.Neo.ABI.Classify

/-! SysV pair masks and compact parameter codes, and AArch64 HFA/HVA auxiliary words. -/
namespace Flurry.Neo.ABI

def pairMagic : Nat := 0x53565032
def argMagic : Nat := 0x53564132

structure PairMask where
  lowFP : Bool
  highFP : Bool
  deriving DecidableEq, Repr

def PairMask.encode (m : PairMask) : Nat :=
  (if m.lowFP then 1 else 0) + (if m.highFP then 2 else 0)

def PairMask.decode : Nat → Option PairMask
  | 0 => some ⟨false, false⟩
  | 1 => some ⟨true, false⟩
  | 2 => some ⟨false, true⟩
  | 3 => some ⟨true, true⟩
  | _ => none

def PairMask.mode (m : PairMask) : ResultMode :=
  match m.lowFP, m.highFP with
  | true, true => .fp .f64 2
  | false, false => .gp 2
  | low, _ => .mixed low

def sysvReturnPair : List Nat → Option PairMask
  | 4 :: magic :: mask :: _ => if magic = pairMagic then PairMask.decode mask else none
  | _ => none

theorem pair_inverse (m : PairMask) (tail : List Nat) :
    sysvReturnPair (4 :: pairMagic :: m.encode :: tail) = some m := by
  rcases m with ⟨lo, hi⟩
  cases lo <;> cases hi <;> rfl

inductive SysvArg where
  | gp | xmm | pair (layout : PairMask)
  deriving Repr, DecidableEq

/-- The parameter codes and the return mask use different bit orders. -/
def SysvArg.code : SysvArg → Nat
  | .gp => 0
  | .xmm => 1
  | .pair ⟨false, false⟩ => 2
  | .pair ⟨false, true⟩ => 3
  | .pair ⟨true, false⟩ => 4
  | .pair ⟨true, true⟩ => 5

def SysvArg.read : Nat → SysvArg
  | 1 => .xmm
  | 2 => .pair ⟨false, false⟩
  | 3 => .pair ⟨false, true⟩
  | 4 => .pair ⟨true, false⟩
  | 5 => .pair ⟨true, true⟩
  | _ => .gp

@[simp] theorem SysvArg.read_code (a : SysvArg) : read a.code = a := by
  cases a with
  | gp | xmm => rfl
  | pair m =>
    obtain ⟨lo, hi⟩ := m
    cases lo <;> cases hi <;> rfl

def encodeArgs (xs : List SysvArg) : List Nat :=
  argMagic :: xs.length :: xs.map SysvArg.code

def decodeArgs : List Nat → List SysvArg
  | x :: xs =>
    match xs with
    | [] => []
    | n :: rest =>
      if x = argMagic then (rest.take (min n 16)).map SysvArg.read else decodeArgs xs
  | [] => []

theorem decodeArgs_inverse (xs : List SysvArg) (h : xs.length ≤ 16) :
    decodeArgs (encodeArgs xs) = xs := by
  unfold encodeArgs
  change (if argMagic = argMagic then
    ((xs.map SysvArg.code).take (min xs.length 16)).map SysvArg.read
    else decodeArgs (xs.length :: xs.map SysvArg.code)) = xs
  have hl : (xs.map SysvArg.code).length = xs.length := List.length_map _
  rw [ite_eq_left rfl, Nat.min_eq_left h, List.take_of_length_le (Nat.le_of_eq hl)]
  clear h hl
  induction xs with
  | nil => rfl
  | cons x xs ih => simp only [List.map_cons, SysvArg.read_code, ih]

/-- Target AArch64 uses the same physical half lane for f16 and bf16. -/
def FPKind.packet : FPKind → Nat
  | .f64 => 0
  | .f32 => 1
  | .vec128 => 2
  | .f16 | .bf16 => 3
  | .vec64 => 4

def FPKind.ofPacket : Nat → FPKind
  | 1 => .f32
  | 2 => .vec128
  | 3 => .f16
  | 4 => .vec64
  | _ => .f64

def hfaAux (n k : Nat) : Homogeneous := ⟨FPKind.ofPacket k, min (max n 1) 4⟩

theorem hfaAux_shape (k : FPKind) (n : Nat) (lo : 1 ≤ n) (hi : n ≤ 4) :
    (hfaAux n k.packet).count = n ∧ (hfaAux n k.packet).elem.bytes = k.bytes := by
  constructor
  · change min (max n 1) 4 = n
    omega
  · cases k <;> rfl

end Flurry.Neo.ABI
