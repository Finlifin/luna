import Flurry.Neo.Mach.State

namespace Flurry.Neo.Mach

/-- One entry per symbolic frame slot. Physical slot sharing is a separate
    proof obligation of stack placement. -/
def makeFrame : List SpillSlot → Memory → Option (List Memory.Frame × Memory)
  | [], m => some ([], m)
  | slot :: rest, m => do
    let (fr, m₁) ← Memory.Frame.push m slot.sizeBytes slot.alignBytes
    let (tail, m₂) ← makeFrame rest m₁
    return (fr :: tail, m₂)

def PublicExit (fr : Memory.Frame) (x : Exit) : Prop :=
  match x with
  | .returned (.ptr p) | .error _ _ (.ptr p) => fr.Public p
  | .returned (.aggregate vs) | .error _ _ (.aggregate vs) =>
    ∀ v ∈ vs, match v with
      | .ptr p => fr.Public p
      | .aggregate _ => False
      | _ => True
  | _ => True

inductive Release (x : Exit) : List Memory.Frame → Memory → Memory → Prop where
  | nil (m : Memory) : Release x [] m m
  | cons {fr frames m m₁ m₂} :
    Release x frames m m₁ → PublicExit fr x → fr.Pop m₁ m₂ → Release x (fr :: frames) m m₂

def State.pointer (s : State) (o : Operand) : Option Ptr := do
  if o.role == .mem_slot then
    let fr ← s.frame[o.payload]?
    return fr.ptr
  guard o.isUse
  let p ← s.origins o.payload
  guard (s.regs o.payload = some p.addr)
  return p

def displaced (p : Ptr) (off : Int) : Option Ptr := do
  let k := Int.ofNat p.offset + off
  guard (0 ≤ k ∧ p.storage + k.toNat < Memory.addressLimit)
  return { p with offset := k.toNat }

theorem displaced_identity (p : Ptr) (h : p.addr < Memory.addressLimit) :
    displaced p 0 = some p := by
  unfold Ptr.addr at h
  simp [displaced, guard, h]

structure Access where
  addr : Ptr
  width : Nat
  alignment : Nat := 1
  deriving Repr, DecidableEq

def load (s : State) (i : Inst) (a : Access) : Option State := do
  let v ← s.mem.read a.addr a.width a.alignment
  let p := if a.width == 8 then s.mem.readPtr a.addr a.alignment else none
  s.result i v p

def store (s : State) (a : Access) (o : Operand) : Option State := do
  let m ← if o.role = .imm32 then
      s.mem.write a.addr a.width a.alignment (sx32 o.payload)
    else do
      guard o.isUse
      let v ← s.regs o.payload
      match s.origins o.payload with
      | some p =>
        guard (a.width = 8 ∧ p.addr = v)
        s.mem.writePtr a.addr a.alignment p
      | none => s.mem.write a.addr a.width a.alignment v
  return { s.advance with mem := m }

theorem stale_load {s : State} {i : Inst} {a : Access} (dead : s.mem.alive a.addr = false) :
    load s i a = none := by simp [load, Memory.read_rejected dead]

theorem store_visible {s : State} {a : Access} {o : Operand} {v : Nat} {t : State}
    (useOp : o.isUse = true) (notImm : o.role ≠ .imm32)
    (value : s.regs o.payload = some v) (plain : s.origins o.payload = none)
    (ok : store s a o = some t) :
    t.mem.read a.addr a.width a.alignment = some (v % 256^a.width) := by
  cases h : s.mem.write a.addr a.width a.alignment v with
  | none => simp [store, useOp, notImm, value, plain, h] at ok
  | some m =>
    have ht : { s.advance with mem := m } = t := by
      simpa [store, guard, useOp, notImm, value, plain, h] using ok
    subst t
    exact Memory.read_write h

inductive AddrMode where
  | base | sib | armIndex
  deriving Repr, DecidableEq, BEq

structure MemOp where
  write : Bool
  width : Nat
  mode : AddrMode := .base
  aligned : Bool := false
  deriving Repr, DecidableEq

def memOp : Opcode → Option MemOp
  | .x86 .movzx_r64_m8 | .arm .ldrb_m8 => some { write := false, width := 1 }
  | .x86 .movzx_r64_m16 | .arm .ldrh_m16 => some { write := false, width := 2 }
  | .x86 .mov_rm32 | .arm .ldr_m32 | .arm .ldr_s => some { write := false, width := 4 }
  | .x86 .mov_rm64 | .arm .ldr_m64 | .arm .ldr_slot64 | .arm .ldr_d => some { write := false, width := 8 }
  | .x86 .mov_mr8 | .x86 .mov_mi8 | .arm .strb_m8 => some { write := true, width := 1 }
  | .x86 .mov_mr16 | .x86 .mov_mi16 | .arm .strh_m16 => some { write := true, width := 2 }
  | .x86 .mov_mr32 | .x86 .mov_mi32 | .arm .str_m32 | .arm .str_s => some { write := true, width := 4 }
  | .x86 .mov_mr64 | .x86 .mov_mi64 | .arm .str_m64 | .arm .str_slot64 | .arm .str_d =>
    some { write := true, width := 8 }
  | .x86 .mov_rm64_sib => some ⟨false, 8, .sib, false⟩
  | .x86 .mov_rm32_sib => some ⟨false, 4, .sib, false⟩
  | .x86 .movzx_r64_m16_sib => some ⟨false, 2, .sib, false⟩
  | .x86 .movzx_r64_m8_sib => some ⟨false, 1, .sib, false⟩
  | .x86 .mov_mr64_sib | .x86 .mov_mi64_sib => some ⟨true, 8, .sib, false⟩
  | .x86 .mov_mr32_sib | .x86 .mov_mi32_sib => some ⟨true, 4, .sib, false⟩
  | .x86 .mov_mr16_sib | .x86 .mov_mi16_sib => some ⟨true, 2, .sib, false⟩
  | .x86 .mov_mr8_sib | .x86 .mov_mi8_sib => some ⟨true, 1, .sib, false⟩
  | .arm .ldr_idx => some ⟨false, 0, .armIndex, false⟩
  | .arm .str_idx => some ⟨true, 0, .armIndex, false⟩
  | .arm .ldr_q | .x86 .vmovdqu_xm => some ⟨false, 16, .base, false⟩
  | .arm .str_q | .x86 .vmovdqu_mx => some ⟨true, 16, .base, false⟩
  | .x86 .vmovdqu_ym => some ⟨false, 32, .base, false⟩
  | .x86 .vmovdqu_my => some ⟨true, 32, .base, false⟩
  | .x86 .vmovdqa_xm => some ⟨false, 16, .base, true⟩
  | .x86 .vmovdqa_mx => some ⟨true, 16, .base, true⟩
  | .x86 .vmovdqa_ym => some ⟨false, 32, .base, true⟩
  | .x86 .vmovdqa_my => some ⟨true, 32, .base, true⟩
  | .x86 .vmovdqu_xm_sib => some ⟨false, 16, .sib, false⟩
  | .x86 .vmovdqu_mx_sib => some ⟨true, 16, .sib, false⟩
  | .x86 .vmovdqu_ym_sib => some ⟨false, 32, .sib, false⟩
  | .x86 .vmovdqu_my_sib => some ⟨true, 32, .sib, false⟩
  | .x86 .vmovdqa_xm_sib => some ⟨false, 16, .sib, true⟩
  | .x86 .vmovdqa_mx_sib => some ⟨true, 16, .sib, true⟩
  | .x86 .vmovdqa_ym_sib => some ⟨false, 32, .sib, true⟩
  | .x86 .vmovdqa_my_sib => some ⟨true, 32, .sib, true⟩
  | .x86 .vmovdqu8_zm => some ⟨false, 64, .base, false⟩
  | .x86 .vmovdqu8_mz => some ⟨true, 64, .base, false⟩
  | .x86 .vmovdqa64_zm => some ⟨false, 64, .base, true⟩
  | .x86 .vmovdqa64_mz => some ⟨true, 64, .base, true⟩
  | .x86 .vmovdqu8_zm_sib => some ⟨false, 64, .sib, false⟩
  | .x86 .vmovdqu8_mz_sib => some ⟨true, 64, .sib, false⟩
  | .x86 .vmovdqa64_zm_sib => some ⟨false, 64, .sib, true⟩
  | .x86 .vmovdqa64_mz_sib => some ⟨true, 64, .sib, true⟩
  | _ => none

def address (s : State) (i : Inst) (op : MemOp) : Option Access := do
  let baseIdx := if op.write && i.op.arch == .x86_64 then 0 else 1
  let base ← s.pointer (← i.operands[baseIdx]?)
  let align := if op.aligned then op.width else 1
  match op.mode with
  | .base =>
    let disp := (i.operands[2]?.map Operand.payload).getD 0
    return ⟨← displaced base (signed 32 disp), op.width, align⟩
  | .sib =>
    let idx ← i.operands[baseIdx+1]?
    let n ← s.regs idx.payload
    let k := (i.operands[3]?.map Operand.payload).getD 1
    let disp := (i.operands[4]?.map Operand.payload).getD 0
    guard (k = 1 ∨ k = 2 ∨ k = 4 ∨ k = 8)
    return ⟨← displaced base (signed 64 n * Int.ofNat k + signed 32 disp), op.width, align⟩
  | .armIndex =>
    let idx ← i.operands[2]?
    let n ← s.regs idx.payload
    let w := (← i.operands[3]?).payload
    guard (w = 1 ∨ w = 2 ∨ w = 4 ∨ w = 8)
    let k := if (← i.operands[4]?).payload == 0 then 1 else w
    return ⟨← displaced base (signed 64 n * Int.ofNat k), w, align⟩

def accessStep (s : State) (i : Inst) (op : MemOp) : Option State := do
  let a ← address s i op
  if op.write then
    let index := if i.op.arch == .aarch64 then 0 else if op.mode == .sib then 2 else 1
    store s a (← i.operands[index]?)
  else load s i a

end Flurry.Neo.Mach
