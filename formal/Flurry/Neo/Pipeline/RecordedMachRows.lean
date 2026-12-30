import Flurry.Neo.ABI.Extracted
import Flurry.Neo.Pipeline.RecordedMachBody
import Flurry.Neo.Recorded.AMD64
import Flurry.Neo.Recorded.ARM64

namespace Flurry.Neo.Pipeline.RecordedMach
open Machine Identity Recorded

set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

def selected : Arch → Mach.Raw.MachFunc
  | .x86_64 => AMD64.mach0
  | .aarch64 => ARM64.mach0

def assigned : Arch → Mach.Raw.MachFunc
  | .x86_64 => AMD64.mach1
  | .aarch64 => ARM64.mach1

def elided : Arch → Mach.Raw.MachFunc
  | .x86_64 => AMD64.mach2
  | .aarch64 => ARM64.mach2

def stage (a : Arch) (done : Bool) := if done then elided a else assigned a

def virtualBody (a : Arch) (allocated : Bool) :=
  (if allocated then assigned a else selected a).decode.getD {}

def physicalBody (a : Arch) (done : Bool) := (decoder true (stage a done)).getD {}

theorem selected_decode (a : Arch) (allocated : Bool) :
    (if allocated then assigned a else selected a).decode = some (virtualBody a allocated) := by
  cases a <;> cases allocated <;> rfl

theorem placed_decode (a : Arch) (done : Bool) :
    decoder true (stage a done) = some (physicalBody a done) := by
  cases a <;> cases done <;> rfl

theorem virtual_run (a : Arch) (allocated : Bool) :
    Executes (Mach.machine (virtualBody a allocated)) := by
  apply executed _ 4
  · intro x m; cases a <;> cases allocated <;> rfl
  · intro x m; cases a <;> cases allocated <;> rfl
  · intro x m h
    cases a <;> cases allocated <;>
      change some (Exit.returned (.bits 64 ((((x % 2^64) % 2^64) % 2^64) % 2^64))) = _ <;>
      simp only [Nat.mod_eq_of_lt h]
  · intro x m; cases a <;> cases allocated <;> rfl
  · intro x m; cases a <;> cases allocated <;> rfl

def count (a : Arch) (done : Bool) :=
  if done then if a = .aarch64 then 2 else 3 else 4

theorem physical_run (a : Arch) (done : Bool) :
    Executes (Mach.machine (physicalBody a done)) := by
  apply executed _ (count a done)
  · intro x m; cases a <;> cases done <;> rfl
  · intro x m; cases a <;> cases done <;> rfl
  · intro x m h
    cases done with
    | false =>
      cases a <;>
        change some (Exit.returned (.bits 64 ((((x % 2^64) % 2^64) % 2^64) % 2^64))) = _ <;>
        simp only [Nat.mod_eq_of_lt h]
    | true =>
      cases a with
      | x86_64 =>
        change some (Exit.returned (.bits 64 (((x % 2^64) % 2^64) % 2^64))) = _
        simp only [Nat.mod_eq_of_lt h]
      | aarch64 =>
        change some (Exit.returned (.bits 64 ((x % 2^64) % 2^64))) = _
        simp only [Nat.mod_eq_of_lt h]
  · intro x m; cases a <;> cases done <;> rfl
  · intro x m; cases a <;> cases done <;> rfl

/-- The parameter pseudo-operation is omitted from emitted text. Check its
destination against the extracted incoming argument register, and check
the physical return operand against the outgoing register. Both operands
remain explicit and fixed before and after copy elision. -/
theorem abi_ports (a : Arch) (done : Bool) :
    let f := physicalBody a done
    let cc := (Identity.request a).options.cc Identity.unit
    let regs := ABI.extracted cc
    f.callConv = ABI.toMach cc ∧
    ∃ inputReg resultReg,
      regs.gpArgs.head? = some inputReg ∧ regs.gpRets.head? = some resultReg ∧
      (f.instructions.head?.map Mach.Inst.operands) =
        some [{role := .fixed_def, aux := inputReg, payload := inputReg}] ∧
      (f.instructions.getLast?.map Mach.Inst.operands) =
        some [{role := .fixed_use, aux := resultReg, payload := resultReg}] := by
  cases a <;> cases done
  · exact ⟨rfl,7,0,rfl,rfl,rfl,rfl⟩
  · exact ⟨rfl,7,0,rfl,rfl,rfl,rfl⟩
  · exact ⟨rfl,0,0,rfl,rfl,rfl,rfl⟩
  · exact ⟨rfl,0,0,rfl,rfl,rfl,rfl⟩

/-- The move-elision pass removed a copy, so a virtual register no longer has a
definition. This reproduces a blocked virtual execution for every input,
not a failure in the executable. On AArch64 the return uses v2, on x86
the remaining copy reads v0. Both failures occur after the parameter row. -/
theorem elided_virtual_blocks (a : Arch) (x : Nat) (m : Memory) :
    ∃ f, (elided a).decode = some f ∧
      (Mach.machine f).Blocks (input x m) [] ∧ ¬ Executes (Mach.machine f) := by
  let f := (elided a).decode.getD {}
  have decode : (elided a).decode = some f := by cases a <;> rfl
  have bad (y : Nat) : (Mach.machine f).Blocks (input y m) [] := by
    apply blocked _ 1
    all_goals cases a <;> rfl
  exact ⟨f,decode,bad x,not_executes (bad 0) (by decide)⟩

end Flurry.Neo.Pipeline.RecordedMach
