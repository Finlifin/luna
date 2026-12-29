import Flurry.Neo.Flow.Graph
import Flurry.Neo.IIR.Syntax

/-!
Type cores use pool/src/term_ids.fl. IIR Binary payload codes use
body_ir/src/body_ids.fl. Packet auxiliary words use flow_ir/src/ops.fl.
-/
namespace Flurry.Neo.Lower

def isVoid : Nat → Bool
  | 8 | 9 | 10 => true
  | _ => false

def isInt : Nat → Bool
  | 2 | 3 | 14 | 15 | 16 | 17 | 19 | 20 | 21 | 22 | 24 | 25 => true
  | _ => false

def isFloat : Nat → Bool
  | 28 | 29 => true
  | _ => false

def narrowSigned : Nat → Bool
  | 14 | 15 | 16 => true
  | _ => false

def narrowMask : Nat → Option Nat
  | 2 => some 1
  | 19 => some 255
  | 20 => some 65535
  | 21 => some 4294967295
  | _ => none

def signFill (width raw : Nat) : Nat :=
  let low := raw % (2 ^ width)
  if low < 2 ^ (width - 1) then low else 2 ^ 64 - 2 ^ width + low

/-- Sign extension to register width for narrow signed literals. -/
def canonicalize (ty raw : Nat) : Nat :=
  if narrowSigned ty then signFill (Flow.widthOf ty) raw
  else match narrowMask ty with
    | some mask => raw % (mask + 1)
    | none => raw

theorem signFill_low {w : Nat} (h : w = 8 ∨ w = 16 ∨ w = 32) (x : Nat) :
    signFill w x % 2^w = x % 2^w ∧ signFill w x < 2^64 := by
  rcases h with rfl | rfl | rfl <;> simp only [signFill] <;> split <;> omega

theorem signFill_idem {w : Nat} (h : w = 8 ∨ w = 16 ∨ w = 32) (x : Nat) :
    signFill w (signFill w x) = signFill w x := by
  have low := (signFill_low h x).1
  change (if signFill w x % 2^w < 2^(w-1) then signFill w x % 2^w
    else 2^64 - 2^w + signFill w x % 2^w) = _
  rw [low] <;> rfl

theorem narrow_width {ty : Nat} (h : narrowSigned ty = true) :
    Flow.widthOf ty = 8 ∨ Flow.widthOf ty = 16 ∨ Flow.widthOf ty = 32 := by
  have hty : ty = 14 ∨ ty = 15 ∨ ty = 16 := by
    unfold narrowSigned at h
    split at h <;> first | contradiction | omega
  rcases hty with rfl | rfl | rfl <;> decide

theorem canonical_idem (ty x : Nat) :
    canonicalize ty (canonicalize ty x) = canonicalize ty x := by
  by_cases s : narrowSigned ty = true
  · simp only [canonicalize, if_pos s]
    exact signFill_idem (narrow_width s) x
  · cases h : narrowMask ty <;> simp [canonicalize, s, h, Nat.mod_mod]

def intOp (code : Nat) (signed : Bool) : Option Flow.IntBinOp :=
  match code with
  | 64 => some .int_add
  | 65 => some .int_sub
  | 66 => some .int_mul
  | 67 => some (if signed then .int_sdiv else .int_udiv)
  | 68 => some (if signed then .int_srem else .int_urem)
  | _ => none

def floatOp : Nat → Option Flow.FloatBinOp
  | 76 => some .add
  | 77 => some .sub
  | 78 => some .mul
  | 79 => some .div
  | 80 => some .rem
  | _ => none

def cmpOp (code : Nat) (signed : Bool) : Option Flow.CmpKind :=
  match code with
  | 69 | 81 | 82 => some .eq
  | 70 => some .ne
  | 71 | 84 => some (if signed then .slt else .ult)
  | 72 | 83 => some (if signed then .sle else .ule)
  | 73 | 85 => some (if signed then .sgt else .ugt)
  | 74 | 86 => some (if signed then .sge else .uge)
  | _ => none

def recoverInt : Flow.IntBinOp → Option Nat
  | .int_add => some 64
  | .int_sub => some 65
  | .int_mul => some 66
  | .int_sdiv | .int_udiv => some 67
  | .int_srem | .int_urem => some 68
  | _ => none

theorem intOp_faithful {code : Nat} {s : Bool} {op : Flow.IntBinOp}
    (h : intOp code s = some op) : recoverInt op = some code := by
  unfold intOp at h
  split at h <;> cases s <;> cases h <;> rfl

theorem intOp_injective {a b : Nat} {s t : Bool} {op : Flow.IntBinOp}
    (ha : intOp a s = some op) (hb : intOp b t = some op) : a = b := by
  exact Option.some.inj ((intOp_faithful ha).symm.trans (intOp_faithful hb))

def overflow (elided : Bool) : Flow.OverflowMode :=
  if elided then .elided_proven else .checked_trap

def intPacket (op : Flow.IntBinOp) (mode : Flow.OverflowMode)
    (ty : Nat) (a b : Flow.Val) : Flow.Packet :=
  { inputs := [a,b], outputs := [ty], aux := [op.code, mode.code] }

def decodeInt (p : Flow.Packet) :
    Option (Flow.IntBinOp × Flow.OverflowMode × Nat × Flow.Val × Flow.Val) :=
  match p.inputs, p.outputs, p.aux, p.stateIn, p.stateOut with
  | [a,b], [ty], [op,mode], [], [] => do
    let fn ← Flow.IntBinOp.decode op
    let ov ← Flow.OverflowMode.decode mode
    return (fn, ov, ty, a, b)
  | _, _, _, _, _ => none

theorem decode_intPacket (op : Flow.IntBinOp) (mode : Flow.OverflowMode)
    (ty : Nat) (a b : Flow.Val) :
    decodeInt (intPacket op mode ty a b) = some (op, mode, ty, a, b) := by
  simp [decodeInt, intPacket]

/-- Native inline aggregates use bit offsets and widths, two bytes per
descriptor. Reject truncations rather than silently aliasing a field. -/
def fieldDesc (off width : Nat) : Option Nat :=
  if off < 64 ∧ width ≤ 64 ∧ off + width ≤ 64 then some (off + 256 * width) else none

theorem fieldDesc_decode {off width word : Nat}
    (h : fieldDesc off width = some word) :
    word % 256 = off ∧ word / 256 % 256 = width ∧ off + width ≤ 64 := by
  unfold fieldDesc at h
  split at h
  · cases h
    omega
  · contradiction

def fieldDescriptors : List Nat → List IIR.Layout → Option (List Nat)
  | [], [] => some []
  | off :: os, f :: fs => do
    let desc ← fieldDesc (8 * off) (8 * f.size)
    let tail ← fieldDescriptors os fs
    return desc :: tail
  | _, _ => none

theorem fieldDescriptors_arity {os : List Nat} {fs : List IIR.Layout} {ws : List Nat}
    (h : fieldDescriptors os fs = some ws) :
    os.length = ws.length ∧ fs.length = ws.length := by
  induction os generalizing fs ws with
  | nil =>
    cases fs with
    | nil => cases h; simp
    | cons => simp [fieldDescriptors] at h
  | cons x xs ih =>
    cases fs with
    | nil => simp [fieldDescriptors] at h
    | cons f fs =>
      cases hd : fieldDesc (8 * x) (8 * f.size) with
      | none => simp [fieldDescriptors, hd] at h
      | some d =>
        cases ht : fieldDescriptors xs fs with
        | none => simp [fieldDescriptors, hd, ht] at h
        | some tail =>
          have arity := ih ht
          simp [fieldDescriptors, hd, ht] at h
          subst ws
          simp [arity.1, arity.2]

end Flurry.Neo.Lower
