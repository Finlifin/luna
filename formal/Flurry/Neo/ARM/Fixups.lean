import Flurry.Neo.ARM.Semantics

namespace Flurry.Neo.ARM

/-! Label sealing follows target_aarch64/{fixup,relax}. Positions, labels and
relocations always refer to original byte offsets until the final pass. -/

inductive Field where
  | imm26 | imm19 | imm14 | adr21
  deriving DecidableEq, Repr

def Field.fits (k : Field) (d : Int) : Prop :=
  match k with
  | .imm26 => d % 4 = 0 ∧ -134217728 ≤ d ∧ d ≤ 134217724
  | .imm19 => d % 4 = 0 ∧ -1048576 ≤ d ∧ d ≤ 1048572
  | .imm14 => d % 4 = 0 ∧ -32768 ≤ d ∧ d ≤ 32764
  | .adr21 => -1048576 ≤ d ∧ d ≤ 1048575

instance (k : Field) (d : Int) : Decidable (k.fits d) := by
  cases k <;> unfold Field.fits <;> infer_instance

/-- Keep the non-immediate fields in the original word, including link,
condition and test register. ADR splits the signed byte distance 2+19. -/
def Field.patch (k : Field) (v : Nat) (d : Int) : Option Nat :=
  if k.fits d then
    some (match k with
    | .imm26 => v / 67108864 * 67108864 + signedField 67108864 (d / 4)
    | .imm19 => v / 16777216 * 16777216 + signedField 524288 (d / 4) * 32 + v % 32
    | .imm14 => v / 524288 * 524288 + signedField 16384 (d / 4) * 32 + v % 32
    | .adr21 =>
      let imm := signedField 2097152 d
      v / 2147483648 * 2147483648 + imm % 4 * 536870912 +
        v / 16777216 % 32 * 16777216 + imm / 4 * 32 + v % 32)
  else none

def Field.delta (k : Field) (v : Nat) : Int :=
  match k with
  | .imm26 => 4 * signExtend 67108864 (v % 67108864)
  | .imm19 => 4 * signExtend 524288 (v / 32 % 524288)
  | .imm14 => 4 * signExtend 16384 (v / 32 % 16384)
  | .adr21 => signExtend 2097152 (v / 32 % 524288 * 4 + v / 536870912 % 4)

theorem Field.patch_exact (k : Field) (v : Nat) (d : Int) (h : k.fits d) :
    (k.patch v d).map k.delta = some d := by
  unfold patch
  rw [if_pos h, Option.map_some]
  congr 1
  cases k <;> simp only [fits] at h <;>
    simp only [delta, signedField, signExtend] <;> split <;> omega

theorem Field.patch_rejects (k : Field) (v : Nat) (d : Int) (h : ¬k.fits d) :
    k.patch v d = none := if_neg h

inductive Branch where
  | direct (link : Bool)
  | cond (cc : Nat)
  | zero (nz : Bool) (w : Width) (rt : Nat)
  | testBit (nz : Bool) (bit rt : Nat)
  | address (rd : Nat)
  deriving DecidableEq, Repr

def Branch.field : Branch → Field
  | .direct _ => .imm26
  | .cond _ | .zero .. => .imm19
  | .testBit .. => .imm14
  | .address _ => .adr21

def Branch.withDelta (br : Branch) (d : Int) : Inst :=
  match br with
  | .direct link => .b link d
  | .cond cc => .bcond cc d
  | .zero nz w rt => .cb nz w rt d
  | .testBit nz bit rt => .tb nz bit rt d
  | .address rd => .adr false rd d

def Branch.skip? : Branch → Option Inst
  | .cond cc => some (.bcond (invert cc) 8)
  | .zero nz w rt => some (.cb (!nz) w rt 8)
  | .testBit nz bit rt => some (.tb (!nz) bit rt 8)
  | _ => none

def Branch.canNegate : Branch → Bool
  | .cond cc => cc < 14
  | .zero .. | .testBit .. => true
  | _ => false

structure Site where
  off : Nat
  label : Nat
  branch : Branch
  deriving Repr

structure Object where
  text : List Inst
  labels : List (Option Nat)
  sites : List Site
  relocs : List Nat := []
  deriving Repr

def remap (wide : List Nat) (p : Nat) : Nat :=
  p + 4 * (wide.filter fun x => x < p).length

theorem remap_cons (wide : List Nat) (x p : Nat) :
    remap (x :: wide) p = remap wide p + (if x < p then 4 else 0) := by
  by_cases h : x < p <;> simp [remap, h] <;> omega

theorem remap_strict (wide : List Nat) {p q : Nat} (h : p < q) :
    remap wide p < remap wide q := by
  induction wide with
  | nil => simpa [remap] using h
  | cons x xs ih =>
    rw [remap_cons, remap_cons]
    split <;> split <;> omega

theorem remap_aligned (wide : List Nat) (p : Nat) :
    remap wide p % 4 = p % 4 := by unfold remap; omega

/-- The widened site is counted for the following word but never for its
own label. This also applies to a relocation immediately after the site. -/
theorem remap_widen (wide : List Nat) (p : Nat) :
    remap (p :: wide) p = remap wide p ∧
    remap (p :: wide) (p + 4) = remap wide (p + 4) + 4 := by
  rw [remap_cons, remap_cons]
  simp

def targetAt (obj : Object) (fx : Site) : Option Nat := do
  let some p ← obj.labels[fx.label]? | none
  guard (p < 0x80000000 ∧ fx.off % 4 = 0 ∧ fx.off / 4 < obj.text.length)
  return p

def widenOne (obj : Object) (wide : List Nat) (fx : Site) : Option (List Nat) := do
  let target ← targetAt obj fx
  let delta := (remap wide target : Int) - (remap wide fx.off : Int)
  if wide.contains fx.off || fx.branch.skip?.isNone || decide (fx.branch.field.fits delta) then
    return wide
  return fx.off :: wide

/-- The pass cap matches Neo. The final pass checks the ranges again even
when no more rounds are available. -/
def plan (obj : Object) : Nat → List Nat → Option (List Nat)
  | 0, wide => some wide
  | fuel + 1, wide => do
    let ws ← obj.sites.foldlM (widenOne obj) wide
    if ws == wide then return wide
    plan obj fuel ws

def resolve (obj : Object) (wide : List Nat) (off : Nat) (inst : Inst) :
    Option (List Inst) := do
  match obj.sites.find? (fun fx => fx.off == off) with
  | none => return [inst]
  | some fx =>
    guard (inst = fx.branch.withDelta 0)
    let target ← targetAt obj fx
    let delta := (remap wide target : Int) - (remap wide off : Int)
    if wide.contains off then
      let skip ← fx.branch.skip?
      guard fx.branch.canNegate
      guard (Field.imm26.fits (delta - 4))
      return [skip, .b false (delta - 4)]
    let patched ← fx.branch.field.patch (word inst) delta
    let next := fx.branch.withDelta delta
    guard (word next = patched)
    return [next]

structure Sealed where
  bytes : List Nat
  labels : List (Option Nat)
  relocs : List Nat
  deriving Repr

def sealObject (obj : Object) : Option Sealed := do
  guard (obj.sites.map Site.off).Nodup
  let wide ← plan obj 16 []
  let words ← obj.text.zipIdx.mapM fun (i, k) => resolve obj wide (4 * k) i
  let bytes ← assemble words.flatten
  let labels := obj.labels.map (Option.map (remap wide))
  guard (labels.all fun x => (x.getD 0) < 0x80000000)
  guard (bytes.length < 0x80000000)
  return ⟨bytes, labels, obj.relocs.map (remap wide)⟩

/-- Discharge the two alternatives after widening B.cond. Fallthrough is
relocated from pc+4 to pc+8. The long B's own base advances by four. -/
def relaxedCond (s : State) (cc : Nat) (delta : Int) : State :=
  if s.flags.holds (invert cc) then s.branch 8
  else s.next.branch (delta - 4)

theorem relaxedCond_correct (s : State) (cc : Nat) (h : cc < 14) (delta : Int) :
    relaxedCond s cc delta = if s.flags.holds cc then s.branch delta else s.branch 8 := by
  unfold relaxedCond
  rw [holds_invert s.flags cc h]
  cases s.flags.holds cc with
  | false => rfl
  | true =>
    change s.next.branch (delta - 4) = s.branch delta
    unfold State.branch State.next
    rw [show ((s.pc + 4 : Nat) : Int) + (delta - 4) = (s.pc : Int) + delta by omega]

/-- regs.fl keeps AL unchanged under inversion. A distant B.AL needs
special handling by the emitter. This validator rejects the unsafe widening. -/
theorem al_is_not_invertible (f : Flags) : f.holds (invert 14) = f.holds 14 := rfl

example :
    let s : State := { pc := 0, mem := Memory.empty }
    (relaxedCond s 14 1048576).pc = 8 ∧ (s.branch 1048576).pc = 1048576 := by decide

example : Field.imm19.patch 0x54000000 (-4) = some 0x54ffffe0 := by decide
example : Field.imm19.patch 0x54000000 1048576 = none := by decide
example : Field.imm14.patch 0x36000001 2 = none := by decide
example : Field.imm26.patch 0x94000000 (-134217728) = some 0x96000000 := by decide
example : Field.adr21.patch 0x10000003 (-1) = some 0x70ffffe3 := by decide

end Flurry.Neo.ARM
