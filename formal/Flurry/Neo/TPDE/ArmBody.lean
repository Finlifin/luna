import Flurry.Neo.TPDE.Validate
import Flurry.Neo.ARM.Proofs

namespace Flurry.Neo.TPDE

/-- The incoming argument area is addressed relative to the caller's SP.
    ARM64's frame record is included in total. GP16 is reserved by the
    TPDE bank and the driver uses it to import whole stack words. -/
def armTemplate (total : Nat) : Inst → Option (List ARM.Inst)
  | .mov d r => some (ARM.move d r)
  | .mov64 d v => some (ARM.materialize d v)
  | .load d off => ARM.memOp true 3 d 29 off
  | .store off r => ARM.memOp false 3 r 29 off
  | .importWord off index => do
    let src := total + 8 * index
    guard (src < 2^31)
    let load ← ARM.memOp true 3 16 29 (Int.ofNat src)
    let store ← ARM.memOp false 3 16 29 off
    return load ++ store
  | .rrr a d n m => ARM.tpdeInt a.op .wrapping .w64 false d n m
  | _ => none

def armBody (p : Product) : Option (List Nat) := do
  let chunks ← p.code.mapM (armTemplate p.frame.total)
  ARM.assemble chunks.flatten

def basicAlu : ARM.Basic → Alu
  | .add => .add
  | .sub => .sub
  | .andReg => .bitAnd
  | .orr => .bitOr
  | .eor => .bitXor

theorem basic_op (b : ARM.Basic) : (basicAlu b).op = b.flow := by cases b <;> rfl

theorem arm_selected (b : ARM.Basic) (total d n m : Nat)
    (hd : d < 31) (hn : n < 31) (hm : m < 31) :
    armTemplate total (.rrr (basicAlu b) d n m) = some [.reg b.alu .w64 d n m] := by
  cases b <;> simp [armTemplate, basicAlu, Alu.op, ARM.Basic.alu, ARM.tpdeInt, guard, hd, hn, hm]

/-- One selected scalar node, from TPDE register assignment to the effect
    of fetching the bytes. The tail may contain arbitrary other code. -/
theorem arm_body_step (b : ARM.Basic) (total d n m : Nat)
    (hd : d < 31) (hn : n < 31) (hm : m < 31)
    (s : ARM.State) (live : s.done = none) (entryPC : s.pc = 0)
    (hx : s.zr n < 2^64) (hy : s.zr m < 2^64) (tail : List Nat) :
    ∃ bytes t,
      (armTemplate total (.rrr (basicAlu b) d n m)).bind ARM.assemble = some bytes ∧
      ARM.step (bytes ++ tail) s = some ([], t) ∧ t.pc = 4 ∧ t.mem = s.mem ∧
      (basicAlu b).run (s.zr n) (s.zr m) = t.regs d ∧
      ∀ k, k ≠ d → t.regs k = s.regs k := by
  have hd' : d < 32 := by omega
  have hn' : n < 32 := by omega
  have hm' : m < 32 := by omega
  let i := ARM.Inst.reg b.alu .w64 d n m
  let t := ARM.regStep s b.alu .w64 d n m
  have frame := ARM.regStep_frame s b.alu .w64 d n m 31 (by omega)
  refine ⟨ARM.le32 (ARM.word i), t, ?_, ?_, frame.2.2.2.1.trans (by omega),
    frame.2.2.1, ?_, fun k h => (ARM.regStep_frame s b.alu .w64 d n m k h).1⟩
  · rw [arm_selected b total d n m hd hn hm]
    simp [ARM.assemble, ARM.encode_reg b.alu .w64 hd' hn' hm', i]
  · have fetch : ARM.fetch (ARM.le32 (ARM.word i) ++ tail) 0 = some i :=
      ARM.fetch_reg b.alu .w64 hd' hn' hm' tail
    simp only [ARM.step, live, entryPC, fetch] <;> rfl
  · unfold t
    rw [ARM.regStep_value _ _ _ _ _ _ (by omega)]
    apply Option.some.inj
    rw [← Alu.flow_agrees _ false, basic_op, ARM.flow_mach b false hx hy]
    exact ARM.basic_agree b hx hy

end Flurry.Neo.TPDE
