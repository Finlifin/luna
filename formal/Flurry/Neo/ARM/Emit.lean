import Flurry.Neo.ARM.Fixups
import Flurry.Neo.ARM.Atomics
import Flurry.Neo.Mach.Model

namespace Flurry.Neo.ARM

set_option maxRecDepth 4096

/-- The two scratch registers have already been reserved by allocation.
The immediate split uses the same order as CodeBuffer.try_mov_imm64. -/
def materialize (d value : Nat) : List Inst :=
  let chunks := (List.range 4).map (fun i => (i, value / 65536 ^ i % 65536))
  let zeros := (chunks.filter (fun p => p.2 == 0)).length
  let ones := (chunks.filter (fun p => p.2 == 65535)).length
  let inv := decide (ones > zeros)
  let skip := if inv then 65535 else 0
  match chunks.filter (fun p => p.2 != skip) with
  | [] => [.wide (if inv then .movn else .movz) .w64 d 0 0]
  | (part, imm) :: more =>
    let first := if inv then Inst.wide .movn .w64 d part (65535 - imm)
                 else Inst.wide .movz .w64 d part imm
    first :: more.map (fun p => .wide .movk .w64 d p.1 p.2)

def move (d n : Nat) : List Inst :=
  if d = n then [] else [.reg .orr .w64 d 31 n]

def addOffset (d n : Nat) (off : Int) : Option (List Inst) := do
  if off = 0 then return move d n
  if off.natAbs ≤ 4095 then
    return [.immediate (decide (off < 0)) false .w64 d n off.natAbs false]
  guard (0 < off ∧ off < 16777216)
  let hi := off.toNat / 4096
  let lo := off.toNat % 4096
  let head := Inst.immediate false false .w64 d n hi true
  if lo = 0 then return [head]
  return [head, .immediate false false .w64 d d lo false]

def memOp (load : Bool) (size rt rn : Nat) (off : Int) : Option (List Inst) := do
  let unitBytes := 2 ^ size
  if 0 ≤ off ∧ off.toNat % unitBytes = 0 ∧ off.toNat / unitBytes ≤ 4095 then
    return [.access load size rt rn off true]
  if -256 ≤ off ∧ off ≤ 255 ∧ (rn ≠ 31 ∨ 0 ≤ off) then
    return [.access load size rt rn off false]
  guard (load ∨ rt ≠ 16)
  let addr ← addOffset 16 rn off
  return addr ++ [.access load size rt 16 0 true]

def trapCC (sub sg : Bool) : Nat :=
  if sg then 6 else if sub then 3 else 2

def checked (w : Width) (sub sg : Bool) (d n m : Nat) : List Inst :=
  [.reg (if sub then .subs else .adds) w d n m,
   .bcond (invert (trapCC sub sg)) 8, .brk 1]

def checkedMach (sub : Bool) (d n m bits : Nat) : List Inst :=
  let sg := bits.testBit 1
  let w := if bits.testBit 0 then Width.w64 else .w32
  checked w sub sg d n m ++
    (if w = .w32 ∧ sg = true then [.bitfield true d d 0 31] else [])

/-- The checked paths in target_aarch64/src/encode_alu.fl. X16/X17 are
reserved scratch locations. The result can alias either source. Only the
four integer widths supported by Mach.checkedResult are admitted. -/
def checkedMul (w : Nat) (sg : Bool) (d n m : Nat) : Option (List Inst) := do
  guard (d ≠ 16 ∧ d ≠ 17 ∧ n ≠ 16 ∧ n ≠ 17 ∧ m ≠ 16 ∧ m ≠ 17)
  if w = 8 ∨ w = 16 then
    let extend := fun dst src => if sg then Inst.bitfield true dst src 0 (w-1)
                                else .narrow dst src w
    return [extend 16 n, extend 17 m, .mulAcc false d 16 17 31,
            .cmpExt sg (if w = 8 then 0 else 1) d d, .bcond 0 8, .brk 1]
  if w = 32 then
    if sg then return [.mulLong true d n m, .cmpExt true 2 d d, .bcond 0 8, .brk 1]
    return [.mulLong false d n m, .bitfield false 17 d 32 63, .cb false .w64 17 8, .brk 1]
  guard (w = 64)
  if sg then
    return [.highMul true 17 n m, .mulAcc false d n m 31, .cmpAsr 17 d 63,
            .bcond 0 8, .brk 1]
  return [.highMul false 17 n m, .mulAcc false d n m 31, .cb false .w64 17 8, .brk 1]

def mulHi32 (sg : Bool) (d n m : Nat) : List Inst :=
  let ext := fun dst src => if sg then Inst.bitfield true dst src 0 31
                            else .reg .orr .w32 dst 31 src
  [ext 16 n, ext 17 m, .mulAcc false d 16 17 31, .bitfield sg d d 32 63]

def remainder (sg : Bool) (d n m : Nat) : List Inst :=
  [.reg (if sg then .sdiv else .udiv) .w64 16 n m, .mulAcc true d 16 m n]

def orderedMem (load : Bool) (bytes ord rt rn : Nat) : Option (List Inst) := do
  let size ← match bytes with
    | 1 => some 0
    | 2 => some 1
    | 4 => some 2
    | 8 => some 3
    | _ => none
  guard (ord ≤ 4)
  if ord ≥ 3 ∨ (if load then ord = 1 else ord = 2) then
    return [.ordered load size rt rn]
  return [.access load size rt rn 0 true]

def gpr (f : Mach.Func) (o : Mach.Operand) : Option Nat := do
  guard (o.isDef || o.isUse)
  let r ← match o.fixed? with
    | some p => some p
    | none => do
      let some (.reg p) ← f.assigned[o.payload]? | none
      return p
  guard (r < 31)
  return r

def regAt (f : Mach.Func) (ops : List Mach.Operand) (k : Nat) : Option Nat := do
  let o ← ops[k]?
  gpr f o

def immAt (ops : List Mach.Operand) (k : Nat) : Option Nat := do
  let o ← ops[k]?
  guard (o.role = .imm32 ∧ o.payload < 4294967296)
  return o.payload

def sizeOfMem : Mach.Aarch64MachOp → Option (Bool × Nat)
  | .ldr_m64 => some (true, 3)
  | .ldr_m32 => some (true, 2)
  | .ldrh_m16 => some (true, 1)
  | .ldrb_m8 => some (true, 0)
  | .str_m64 => some (false, 3)
  | .str_m32 => some (false, 2)
  | .strh_m16 => some (false, 1)
  | .strb_m8 => some (false, 0)
  | _ => none

def regOpOf : Mach.Aarch64MachOp → Option RegOp
  | .add_rr64 => some .add
  | .sub_rr64 => some .sub
  | .sdiv_rr64 => some .sdiv
  | .udiv_rr64 => some .udiv
  | .and_rr64 => some .andReg
  | .orr_rr64 => some .orr
  | .eor_rr64 => some .eor
  | .lsl_rr64 => some .lslv
  | .lsr_rr64 => some .lsrv
  | .asr_rr64 => some .asrv
  | .ror_rr64 => some .rorv
  | _ => none

/-- Resolve physical locations at the same indices as try_emit_mach_inst.
Unallocated operands, unknown opcodes and unresolved symbol references fail
closed. This entry is for the no-prologue, no-edge-copy leaf path. -/
def emitInst (f : Mach.Func) (i : Mach.Inst) (lse : Bool := false) : Option (List Inst) := do
  let .arm op := i.op | none
  let r := regAt f i.operands
  let imm := immAt i.operands
  if let some alu := regOpOf op then
    return [.reg alu .w64 (← r 0) (← r 1) (← r 2)]
  if let some (load, size) := sizeOfMem op then
    memOp load size (← r 0) (← r 1) (signExtend 4294967296 (← imm 2))
  else
    match op with
    | .nop | .param_def => return []
    | .mov_rr64 => return move (← r 0) (← r 1)
    | .mov_rr32 => return [.reg .orr .w32 (← r 0) 31 (← r 1)]
    | .mov_imm64 =>
      let idx ← i.operands[1]?
      guard (idx.role = .imm64_idx)
      let v ← f.imm64Pool[idx.payload]?
      guard (v < u64)
      return materialize (← r 0) v
    | .add_ri12 | .sub_ri12 =>
      let off := signExtend 4294967296 (← imm 2)
      addOffset (← r 0) (← r 1) (if op = .sub_ri12 then -off else off)
    | .adds_checked | .subs_checked =>
      return checkedMach (op == .subs_checked) (← r 0) (← r 1) (← r 2) (← imm 3)
    | .muls_checked =>
      let bits ← imm 3
      checkedMul (bits / 2) (bits % 2 == 1) (← r 0) (← r 1) (← r 2)
    | .mul_rr64 => return [.mulAcc false (← r 0) (← r 1) (← r 2) 31]
    | .madd_rrr64 | .msub_rrr64 =>
      return [.mulAcc (op == .msub_rrr64) (← r 0) (← r 1) (← r 2) (← r 3)]
    | .smulh_rr64 | .umulh_rr64 =>
      return [.highMul (op == .smulh_rr64) (← r 0) (← r 1) (← r 2)]
    | .smulh_rr32 | .umulh_rr32 =>
      let m ← r 2
      guard (m ≠ 16)
      return mulHi32 (op == .smulh_rr32) (← r 0) (← r 1) m
    | .srem_rr64 | .urem_rr64 =>
      let n ← r 1
      let m ← r 2
      guard (n ≠ 16 ∧ m ≠ 16)
      return remainder (op == .srem_rr64) (← r 0) n m
    | .bic_rr64 => return [.reg .bic .w64 (← r 0) (← r 2) (← r 1)]
    | .rol_rr64 =>
      let n ← r 1
      guard (n ≠ 16)
      return [.reg .sub .w64 16 31 (← r 2), .reg .rorv .w64 (← r 0) n 16]
    | .lsl_ri | .lsr_ri | .asr_ri =>
      let sh := (← imm 2) % 64
      if op = .lsl_ri then return [.bitfield false (← r 0) (← r 1) ((64 - sh) % 64) (63 - sh)]
      return [.bitfield (op == .asr_ri) (← r 0) (← r 1) sh 63]
    | .neg_r64 => return [.reg .sub .w64 (← r 0) 31 (← r 1)]
    | .mvn_r64 => return [.reg .orn .w64 (← r 0) 31 (← r 1)]
    | .sxtw_r64 => return [.bitfield true (← r 0) (← r 1) 0 31]
    | .ubfx_ri =>
      let start ← imm 2
      let len ← imm 3
      guard (0 < len ∧ start + len ≤ 64)
      return [.bitfield false (← r 0) (← r 1) start (start + len - 1)]
    | .cmp_rr32 | .cmp_rr64 =>
      return [.reg .subs (if op = .cmp_rr32 then .w32 else .w64) 31 (← r 0) (← r 1)]
    | .cmp_ri12 =>
      let a ← imm 1
      let n ← r 0
      if a ≤ 4095 then return [.immediate true true .w64 31 n a false]
      guard (n ≠ 16)
      return materialize 16 a ++ [.reg .subs .w64 31 n 16]
    | .blsr_r64 =>
      let n ← r 1
      guard (n ≠ 16)
      return [.immediate true false .w64 16 n 1 false, .reg .andReg .w64 (← r 0) n 16]
    | .tst_rr64 => return [.reg .ands .w64 31 (← r 0) (← r 1)]
    | .cset_cc =>
      let cc ← imm 1
      guard (cc < 14)
      return [.select .csinc (← r 0) 31 31 (invert cc)]
    | .csel_cc | .csinc_cc | .csinv_cc | .csneg_cc =>
      let cc ← imm 3
      guard (cc ≤ 14)
      let sop := match op with
        | .csinc_cc => SelectOp.csinc
        | .csinv_cc => .csinv
        | .csneg_cc => .csneg
        | _ => .csel
      return [.select sop (← r 0) (← r 1) (← r 2) cc]
    | .atomic_load | .atomic_store =>
      orderedMem (op == .atomic_load) (← imm 2) (← imm 3) (← r 0) (← r 1)
    | .atomic_rmw =>
      Atomic.emitRmw lse (← imm 3) (← imm 4) (← imm 5) (← r 0) (← r 1) (← r 2)
    | .atomic_cas =>
      Atomic.emitCAS lse (← imm 4) (← imm 5) (← r 0) (← r 1) (← r 2) (← r 3)
    | .dmb_ish =>
      let ord ← imm 1
      guard (ord ≤ 4)
      return if ord = 0 then [] else [.dmb (if ord = 1 then 9 else 11)]
    | .yield_hint => return [.yieldHint]
    | .ret => return [.jump .ret 30]
    | .brk => return [.brk 1]
    | _ => none

def emitBody (f : Mach.Func) (block : Mach.Block) (lse : Bool := false) : Option (List Inst) := do
  guard (f.arch = .aarch64 ∧ f.edits = [] ∧ f.copies = [] ∧ f.slots = [] ∧ block.succs = [])
  let chunks ← block.insts.mapM (fun i => emitInst f i lse)
  return chunks.flatten

def emitBlock (f : Mach.Func) (block : Mach.Block) : Option (List Nat) :=
  (emitBody f block).bind assemble

def emitBlockLSE (f : Mach.Func) (block : Mach.Block) : Option (List Nat) :=
  (emitBody f block true).bind assemble

theorem emitted_step {f : Mach.Func} {block : Mach.Block} {bytes : List Nat}
    (h : emitBlock f block = some bytes) :
    ∃ is, emitBody f block = some is ∧ bytes.length = 4 * is.length ∧
      ∀ (k : Nat) (i : Inst) (s : State), is[k]? = some i → s.done = none → s.pc = 4 * k →
        step bytes s = some (execute s i) := by
  cases e : emitBody f block with
  | none => simp [emitBlock, e] at h
  | some is =>
    have ha : assemble is = some bytes := by simpa [emitBlock, e] using h
    exact ⟨is, rfl, assemble_length ha, fun _ _ _ hk live pc => step_assembled ha live pc hk⟩

/-- Example with virtual registers resolved through the actual assignment
table. Pair this with ADD X0,X0,X1 and RET in the target ISA. -/
def addOp : Mach.Inst :=
  { op := .arm .add_rr64, operands := [
      { role := .def_vreg, payload := 2 },
      { role := .use_vreg, payload := 0 },
      { role := .use_vreg, payload := 1 }] }

def retOp : Mach.Inst :=
  { id := 1, op := .arm .ret, flags := { isTerminator := true },
    operands := [{ role := .fixed_use, aux := 0, payload := 2 }] }

def addLeaf : Mach.Func :=
  { arch := .aarch64, assigned := [some (.reg 0), some (.reg 1), some (.reg 0)],
    classes := [.gpr64, .gpr64, .gpr64], defInst := [none, none, some 0],
    blocks := [{ params := [0,1], insts := [addOp, retOp] }] }

def emitLeaf (f : Mach.Func) : Option (List Nat) := do
  guard (f.blocks.length = 1)
  let block ← f.blocks[f.entry]?
  emitBlock f block

theorem addLeaf_bytes :
    emitLeaf addLeaf = some [0x00,0x00,0x01,0x8b,0xc0,0x03,0x5f,0xd6] := by decide

example : emitLeaf { addLeaf with assigned := [] } = none := by decide
example : materialize 0 (u64 - 2) = [.wide .movn .w64 0 0 1] := by decide
example : materialize 3 0x1234000056780000 =
    [.wide .movz .w64 3 1 0x5678, .wide .movk .w64 3 3 0x1234] := by decide

end Flurry.Neo.ARM
