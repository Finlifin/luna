import Flurry.Neo.TPDE.Scalar
import Flurry.Neo.X86.Mach

namespace Flurry.Neo.X86

def fromAlu : TPDE.Alu → Binary
  | .add => .add
  | .sub => .sub
  | .mul => .mul
  | .bitAnd => .band
  | .bitOr => .bor
  | .bitXor => .bxor

/-- Track 1 enters after frame setup. The TPDE .frame offsets are
RBP-relative, including incoming stack arguments above the return slot.
importWord and rrr are AArch64 templates. -/
def tpdeInsn : TPDE.Inst → Option Insn
  | .mov d r => do return .rr ⟨.w64, .mov, ← gpr d, ← gpr r⟩
  | .zero32 d => do
    let reg ← gpr d
    return .rr ⟨.w32, .bxor, reg, reg⟩
  | .mov32 d x => do return .imm .w32 (← gpr d) (x % 2^32)
  | .mov64 d x => do return .imm .w64 (← gpr d) (x % 2^64)
  | .load d off => do return .mem .w64 .load (← gpr d) (.based 5 none off)
  | .store off r => do return .mem .w64 .store (← gpr r) (.based 5 none off)
  | .rr op d r => do return (fromAlu op).inst .w64 (← gpr d) (← gpr r)
  | .ri op d x => do
    guard (x < 2^32)
    return .ri .w64 (← (fromAlu op).op) (← gpr d) (Rel.rel32.sign x)
  | .imul d r x => do
    guard (x < 2^32)
    return .imulImm .w64 (← gpr d) (← gpr r) (Rel.rel32.sign x)
  | .importWord .. | .rrr .. => none

def emitTPDE (code : List TPDE.Inst) : Option Bytes := do
  let is ← code.mapM tpdeInsn
  checkedEmit is []

theorem emitTPDE_sound {code : List TPDE.Inst} {bs : Bytes} (h : emitTPDE code = some bs) :
    ∃ is, code.mapM tpdeInsn = some is ∧ Decodes is bs [] := by
  cases p : code.mapM tpdeInsn with
  | none => simp [emitTPDE, p] at h
  | some is =>
    have ok : checkedEmit is [] = some bs := by simpa [emitTPDE, p] using h
    exact ⟨is, rfl, by simpa using checkedEmit_sound ok⟩

theorem tpde_immediate (v x : Nat) (h : TPDE.foldImm v = some x) :
    (Rel.rel32.sign x % 18446744073709551616).toNat = v := by
  obtain ⟨hx, hv⟩ := TPDE.foldImm_correct h
  simp only [Rel.sign, Rel.half]
  unfold TPDE.signExtend32 at hv
  by_cases hi : (x : Int) ≥ 2147483648 <;> simp [hi] <;> split at hv <;> omega

theorem tpde_register (a : TPDE.Alu) (d r : Gpr) (s : State) :
    ((tpdeInsn (.rr a d.val r.val)).bind (s.eval ·)).map (fun t => t.bank.regs d) =
      some (a.run (s.bank.regs d) (s.bank.regs r)) := by
  cases a <;> simp [tpdeInsn, gpr, d.isLt, r.isLt, fromAlu, Binary.inst, Binary.op,
    State.eval, State.write, RR.exec, alu, State.aluResult, opValue, TPDE.Alu.run,
    TPDE.word, Size.clip, Size.modulus]

theorem tpde_flow (a : TPDE.Alu) (d r : Gpr) (s : State) (sgn : Bool) :
    ((tpdeInsn (.rr a d.val r.val)).bind (s.eval ·)).map (fun t => t.bank.regs d) =
      Flow.evalInt a.op .wrapping 64 sgn (s.bank.regs d) (s.bank.regs r) := by
  rw [tpde_register, TPDE.Alu.flow_agrees]

end Flurry.Neo.X86
