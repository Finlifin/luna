import Flurry.Neo.Pipeline.Load
import Flurry.Neo.Lower.Function
import Flurry.Neo.IIR.Semantics
import Flurry.Neo.Flow.Execute

/-! Checked addition compared with allocated leaves omitting the check.
The input restriction is essential. -/
namespace Flurry.Neo.Witness

def input (x y : Nat) (m : Memory) : Input := {args := [.bits 64 x, .bits 64 y], mem := m}
def output (z : Nat) (m : Memory) : Outcome := {exit := .returned (.bits 64 z), mem := m}
def overflow (m : Memory) : Outcome := {exit := .trapped .overflow, mem := m}

def addUnit := Lower.Function.source .add false
def program := Lower.Function.program .add false
def graph := Lower.Function.target .add false

theorem lowered : Lower.lower 2 addUnit = .ok graph :=
  Lower.Function.translation .add false

theorem checked (x y : Nat) (fits : x + y < 2^64) (m : Memory) :
    (IIR.machine program).Returns (input x y m) (output (x+y) m) ∧
    (Flow.machine graph).Returns (input x y m) (output (x+y) m) := by
  have h := Lower.Function.preservation (op := .add) (s := false) lowered m x y
  have op := Lower.arithmetic .w64 .add false x y
  change IIR.Scalar.binary Lower.Arith.add.code 64 false x y =
    (if x % 2^64 + y % 2^64 < 2^64 then some (x % 2^64 + y % 2^64) else none) at op
  simp only [Nat.mod_eq_of_lt (show x < 2^64 by omega),
      Nat.mod_eq_of_lt (show y < 2^64 by omega), ite_eq_left fits] at op
  dsimp only at h
  rw [op] at h
  exact h

theorem arm_path (x y : Nat) (fits : x+y < 2^64) (m : Memory) :
    ∃ bs, Load.linkLeaf {arch := .aarch64} ARM.addLeaf = some bs ∧
      (ARM.machine (Load.armBytes bs) 0).Returns (input x y m) (output (x+y) m) ∧
      ∀ o, (ARM.machine (Load.armBytes bs) 0).Returns (input x y m) o →
        (Mach.machine ARM.addLeaf).Returns (input x y m) o ∧
        (Flow.machine graph).Returns (input x y m) o ∧
        (IIR.machine program).Returns (input x y m) o := by
  obtain ⟨bs, read, path⟩ := Load.arm_linked_result x y (by omega) (by omega) m
  rw [Nat.mod_eq_of_lt fits] at path
  refine ⟨bs, read, path, ?_⟩
  intro o observed
  have eq : o = output (x+y) m := ARM.returns_unique observed path
  subst o
  have mach := ARM.addLeaf_mach_returns x y m
  rw [Nat.mod_eq_of_lt fits] at mach
  exact ⟨mach, (checked x y fits m).2, (checked x y fits m).1⟩

theorem x86_result (x y : Nat) (fits : x+y < 2^64) (m : Memory) (initialRegs : X86.Regs) :
    ((Load.linkLeaf {} X86.Examples.addLeaf).bind fun bs =>
      X86.Examples.result (Load.x86Bytes bs) (input x y m) initialRegs) = some (x+y) ∧
    (IIR.machine program).Returns (input x y m) (output (x+y) m) ∧
    (Flow.machine graph).Returns (input x y m) (output (x+y) m) := by
  have h := Load.x86_linked_result x y m initialRegs
  change ((Load.linkLeaf {} X86.Examples.addLeaf).bind fun bs =>
    X86.Examples.result (Load.x86Bytes bs)
      (input (x % 2^64) (y % 2^64) m) initialRegs) = some ((x+y) % 2^64) at h
  rw [Nat.mod_eq_of_lt fits, Nat.mod_eq_of_lt (show x < 2^64 by omega),
    Nat.mod_eq_of_lt (show y < 2^64 by omega)] at h
  exact ⟨h, checked x y fits m⟩

/-- The same translation with no input bound would erase a trap. -/
theorem omitted_check_changes_exit (m : Memory) :
    let i := input (2^64-1) 1 m
    (IIR.machine program).Returns i (overflow m) ∧
    (Flow.machine graph).Returns i (overflow m) ∧
    (Mach.machine ARM.addLeaf).Returns i (output 0 m) ∧
    ∃ bs, Load.linkLeaf {arch := .aarch64} ARM.addLeaf = some bs ∧
      (ARM.machine (Load.armBytes bs) 0).Returns i (output 0 m) ∧
      ¬ (ARM.machine (Load.armBytes bs) 0).Returns i (overflow m) := by
  dsimp only
  obtain ⟨bs, read, path⟩ :=
    Load.arm_linked_result (2^64-1) 1 (by decide) (by decide) m
  refine ⟨IIR.run_sound (fuel := 12) rfl,
    (Flow.execute_iff {} graph _ _).mp ⟨2, rfl⟩,
    ARM.addLeaf_mach_returns (2^64-1) 1 m, bs, read, path, ?_⟩
  intro bad
  have eq : output 0 m = overflow m := ARM.returns_unique path bad
  cases eq

end Flurry.Neo.Witness
