import Flurry.Neo.X86.Register
import Flurry.Neo.Memory.Bytes

/-! ModRM memory modes and SIB. RSP is the no-index sentinel while R12,
which has the same low three bits, is a legal index. A zero displacement
on RBP/R13 must occupy one byte to avoid RIP-relative/no-base decoding. -/
namespace Flurry.Neo.X86

structure Index where
  reg : Gpr
  scale : Fin 4
  deriving DecidableEq, Repr

inductive Addr where
  | rip (disp : Int)
  | based (base : Gpr) (index : Option Index) (disp : Int)
  deriving DecidableEq, Repr

structure EncodedAddr where
  body : Bytes
  x : Nat
  b : Nat
  deriving DecidableEq, Repr

def Addr.emit (field : Nat) (a : Addr) (tupleScale : Nat := 1) : Option EncodedAddr := do
  guard (field < 8 ∧ 0 < tupleScale)
  match a with
  | .rip d =>
    guard (Rel.rel32.fits d)
    return ⟨oct (field * 8 + 5) :: Rel.rel32.encode d, 0, 0⟩
  | .based base idx d =>
    guard (Rel.rel32.fits d)
    let lo := base.val % 8
    let small := d / tupleScale
    let (mode, disp) :=
      if d = 0 ∧ lo ≠ 5 then (0, [])
      else if d % tupleScale = 0 ∧ Rel.rel8.fits small then (1, Rel.rel8.encode small)
      else (2, Rel.rel32.encode d)
    let headByte := mode * 64 + field * 8
    match idx with
    | none =>
      let body := if lo = 4 then oct (headByte + 4) :: 0x24 :: disp
        else oct (headByte + lo) :: disp
      return ⟨body, 0, base.val / 8⟩
    | some i =>
      guard (i.reg ≠ 4)
      let sib := oct (i.scale.val * 64 + i.reg.val % 8 * 8 + lo)
      return ⟨oct (headByte + 4) :: sib :: disp, i.reg.val / 8, base.val / 8⟩

def Addr.decode (rx : Nat) (bs : Bytes) (tupleScale : Nat := 1) :
    Option (Gpr × Addr × Bytes) := do
  guard (0 < tupleScale)
  let m :: body := bs | none
  let mode := m.val / 64
  let reg := regField rx m.val
  let rm := m.val % 8
  guard (mode ≠ 3)
  if mode = 0 ∧ rm = 5 then
    let (delta, rest) ← Rel.rel32.read body
    return (reg, .rip delta, rest)
  let (base, idx, bytes) ← if rm = 4 then do
      let sib :: tail := body | none
      let i := indexField rx sib.val
      let scale : Fin 4 := ⟨sib.val / 64, by omega⟩
      guard (mode ≠ 0 ∨ sib.val % 8 ≠ 5)
      let idx := if i = 4 then none else some (Index.mk i scale)
      pure (rmField rx sib.val, idx, tail)
    else some (rmField rx m.val, none, body)
  let (disp, rest) ← match mode with
    | 0 => some ((0 : Int), bytes)
    | 1 => do
      let (short, tail) ← Rel.rel8.read bytes
      pure (short * tupleScale, tail)
    | _ => Rel.rel32.read bytes
  return (reg, .based base idx disp, rest)

def Addr.effective (a : Addr) (next : Nat) (rs : Regs) : Int :=
  match a with
  | .rip d => next + d
  | .based b i d =>
    let offset := (i.map (fun k => rs k.reg * 2 ^ k.scale.val)).getD 0
    (rs b : Int) + offset + d

def Addr.word (a : Addr) (next : Nat) (rs : Regs) : Nat :=
  (a.effective next rs % 18446744073709551616).toNat

/-- Ghost storage identity originates in the base register. Integer-only
address construction can feed LEA but cannot authorize a later dereference.
A RIP-relative access uses an independently supplied static-region pointer. -/
abbrev Tags := Gpr → Option Ptr

def Addr.pointer (a : Addr) (next : Nat) (rs : Regs) (tags : Tags)
    (staticRegion : Option Ptr) : Option Ptr := do
  let origin ← match a with
    | .rip _ => staticRegion
    | .based r _ _ => do
      let p ← tags r
      guard (p.addr = rs r)
      pure p
  let raw := a.effective next rs
  guard ((origin.storage : Int) ≤ raw ∧ raw < 18446744073709551616)
  return { origin with offset := raw.toNat - origin.storage }

theorem Addr.no_forgery {r : Gpr} {idx : Option Index} {d : Int} {next : Nat}
    {rs : Regs} {tags : Tags} {staticRegion : Option Ptr}
    (h : tags r = none) :
    (Addr.based r idx d).pointer next rs tags staticRegion = none := by
  simp [pointer, h]

theorem Addr.origin_preserved {r : Gpr} {idx : Option Index} {d : Int} {next : Nat}
    {rs : Regs} {tags : Tags} {staticRegion : Option Ptr} {old new : Ptr}
    (ho : tags r = some old)
    (h : (Addr.based r idx d).pointer next rs tags staticRegion = some new) :
    new.storage = old.storage ∧ new.generation = old.generation := by
  unfold pointer at h
  by_cases ok : old.addr = rs r
  · by_cases hr : (old.storage : Int) ≤ (Addr.based r idx d).effective next rs ∧
        (Addr.based r idx d).effective next rs < 18446744073709551616
    · simp [guard, ho, ok, hr] at h
      cases h
      exact ⟨rfl, rfl⟩
    · simp [guard, ho, ok, hr] at h; cases h
  · simp [guard, ho, ok] at h; cases h

/-- emit_mach_inst.frame_addr and the eligibility condition on the
invariant stack depth. The proof is before truncation, including negative
frame offsets. -/
def frameAddr (off depth : Int) : Addr :=
  if off < -128 ∧ 0 < depth ∧ 0 ≤ off + depth ∧ off + depth ≤ 127 then
    .based 4 none (off + depth)
  else .based 5 none off

theorem frameAddr_correct (off depth : Int) (rs : Regs) (next : Nat)
    (h : (rs 4 : Int) + depth = rs 5) :
    (frameAddr off depth).effective next rs = (rs 5 : Int) + off := by
  unfold frameAddr
  split <;> simp [Addr.effective] <;> omega

example : (Addr.based 13 none 0).emit 0 = some ⟨[0x45, 0], 0, 1⟩ := by decide
example : (Addr.based 12 none 0).emit 0 = some ⟨[0x04, 0x24], 0, 1⟩ := by decide
example : (Addr.based 0 (some ⟨4, 0⟩) 0).emit 0 = none := by decide
example : (Addr.based 0 (some ⟨12, 0⟩) 0).emit 0 = some ⟨[4, 0x20], 1, 0⟩ := by decide
example : Addr.decode 0x4a [4, 0x20, 0xc3] =
    some (0, .based 0 (some ⟨12, 0⟩) 0, [0xc3]) := by decide
example : (Addr.based 1 none (-8192)).emit 0 64 = some ⟨[0x41, 0x80], 0, 0⟩ := by decide

end Flurry.Neo.X86
