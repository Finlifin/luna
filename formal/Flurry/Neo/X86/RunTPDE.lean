import Flurry.Neo.X86.RunTPDESaved
import Flurry.Neo.Pipeline.Preservation
import Flurry.Neo.Pipeline.Agreement

/-!
The register-only TPDE route discharges the machine-code obligation in
the pipeline. These theorems concern the x86-64 leaf ABI understood by
X86.entry, with no stack arguments or spills. The caller still supplies
the lowering and projection proofs for the unprojected graph.
-/
namespace Flurry.Neo.X86.Tpde
open Pipeline

variable {cfg : TPDE.Config} {b : TPDE.Body} {p : TPDE.Product} {P : Input → Prop}
  {cc : ABI.Conv} {bs : Hydrate.Bytes}

theorem unpack (bytes : directBytes .x86_64 p = .ok bs) :
    (∀ i ∈ p.code, NoStack i) ∧ ∃ body, emitTPDE p.code = some body ∧
      Load.x86Bytes bs = body ++ [0xc3] := by
  by_cases frame : (p.saves.isEmpty && p.spills == 0 && p.code.all registerOnly) = true
  · have reg := (Bool.and_eq_true_iff.mp frame).2
    constructor
    · intro i hi
      have ok := List.all_eq_true.mp reg i hi
      cases i <;> first | contradiction | exact True.intro
    cases emit : emitTPDE p.code with
    | none => simp [directBytes, frame, emit] at bytes
    | some body =>
      simp [directBytes, frame, emit] at bytes
      cases bytes
      refine ⟨body, rfl, ?_⟩
      simp [Load.x86Bytes, List.map_map, Function.comp_def]
  · simp [directBytes, frame] at bytes; contradiction

theorem determinate (cc : ABI.Conv) (code : Bytes) :
    (machineFor cc code).Determinate where
  step l r := step_unique _ l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1), l.2.symm.trans r.2⟩
  terminal fin next := by
    have h := (step_terminal fin.1 code).symm.trans next.2
    contradiction

/-- No symbolic execution assumption about the source graph is required.
Even if an untracked register is read, the value of a defined result is
independent of its arbitrary initial contents. -/
theorem implements (supported : cc = .x86Fast ∨ cc = .sysv64)
    (regs : cfg.paramRegs = cc.regs.gpArgs)
    (arity : b.args.length ≤ cfg.paramRegs.length)
    (domain : Admits P b) (bytes : directBytes .x86_64 p = .ok bs) :
    ImplementsProduct (Load.native .x86_64 cc bs) P cfg b.args.length p := by
  obtain ⟨reg, body, emit, loaded⟩ := unpack bytes
  rw [Load.native, loaded]
  refine ⟨determinate _ _, ?_, ?_⟩
  · intro i hi
    obtain ⟨args, m, rfl⟩ := domain i hi
    obtain ⟨s, init, _⟩ := entry_args supported regs b.args arity args m (fun _ => 0)
    exact ⟨s, fun _ => 0, fun _ => (by decide : 0 < 2^64), init⟩
  · intro ports len args m v result s initial
    obtain ⟨rs, _, start⟩ := initial
    obtain ⟨t, ok, pc, live, mem, agree⟩ :=
      entry_args supported regs ports (len ▸ arity) args m rs
    have same := Option.some.inj (start.symm.trans ok)
    subst s
    rw [len] at agree
    rw [← mem]
    exact execute cc args v reg emit live pc agree result

theorem driver_product {o : Driver.Options} {u : IIR.IirUnit}
    (arch : o.link.arch = .x86_64)
    (supported : o.cc u = .x86Fast ∨ o.cc u = .sysv64)
    (arity : b.args.length ≤ (directCfg o u).paramRegs.length)
    (domain : Admits P b) (bytes : directBytes o.link.arch p = .ok bs) :
    ImplementsProduct (Load.native o.link.arch (o.cc u) bs) P (directCfg o u) b.args.length p := by
  rw [arch] at bytes ⊢
  exact implements supported (direct_args o u) arity domain bytes

theorem certified_refines {g : Flow.Graph}
    (accepted : TPDE.certify cfg g = some (b,p))
    (supported : cc = .x86Fast ∨ cc = .sysv64)
    (regs : cfg.paramRegs = cc.regs.gpArgs)
    (arity : b.args.length ≤ cfg.paramRegs.length)
    (domain : Admits P b) (bytes : directBytes .x86_64 p = .ok bs) :
    (atFlow P g).Refines ((Load.native .x86_64 cc bs).onInputs P) :=
  certified_product accepted domain (implements supported regs arity domain bytes)

/-- Every completed physical execution preserves the original bank at all
callee saves, the stack pointer and the reserved scratch register. This
includes argument delivery, the byte machine's execution and its RET. -/
theorem callee_saved {s t : State} {i : Input} {rs : Regs} {r : Gpr} {n : Nat}
    (arch : cfg.arch = .x86_64) (supported : cc = .x86Fast ∨ cc = .sysv64)
    (legal : p.legal cfg n = true) (bytes : directBytes .x86_64 p = .ok bs)
    (keep : Kept cc r) (word : rs r < 2^64)
    (start : entry cc i rs = some s) {tr : Trace} {e : Exit} {m : Memory}
    (path : (machineFor cc (Load.x86Bytes bs)).Path s tr t)
    (done : (machineFor cc (Load.x86Bytes bs)).final t e m) :
    t.bank.regs r = rs r := by
  obtain ⟨absent, protect⟩ := kept_facts supported arch keep
  obtain ⟨same,pc,live⟩ := entry_other absent start
  obtain ⟨reg, body, emit, loaded⟩ := unpack bytes
  have noSave : p.saves = [] := by
    cases h : p.saves with
    | nil => rfl
    | cons => simp [directBytes, h] at bytes; contradiction
  rw [loaded] at path done
  exact (protected_run cc (determinate _ _) reg emit legal noSave protect live pc
    (same.symm ▸ word) path done).trans same

namespace Example
open TPDE.Examples

def words (b : TPDE.Body) (i : Input) :=
  ∃ args m, i = TPDE.arguments b args m

/-- SysV argument RDI, immediate addition in RAX, and RET. The quantifier
includes inputs causing unsigned wraparound. -/
theorem plus :
    (atFlow (words plus42Body) plus42).Refines
      ((Load.native .x86_64 .sysv64 [0x48,0x89,0xf8,0x48,0x83,0xc0,0x2a,0xc3]).onInputs
        (words plus42Body)) :=
  certified_refines accepted_x86 (.inr rfl) rfl (by decide) (fun _ h => h) rfl

theorem spill_rejected :
    directBytes .x86_64 spilled = .error .frame := rfl

/-- The same low word is a negative operand in the hardware IMUL and in
the concrete target semantics. Exercise the long and short encodings. -/
theorem negative_literals :
    directBytes .x86_64 {amdCode with code := [.imul 0 7 0x80000000, .ri .sub 0 0xffffffff]} =
      .ok [0x48,0x69,0xc7,0,0,0,0x80,0x48,0x83,0xe8,0xff,0xc3] ∧
    emitTPDE [.ri .add 0 (2^32)] = none :=
  ⟨rfl,rfl⟩

end Example
end Flurry.Neo.X86.Tpde
