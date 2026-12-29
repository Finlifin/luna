import Flurry.Neo.TPDE.Connect

namespace Flurry.Neo.TPDE.Examples

def plus (mode : Flow.OverflowMode) (k : Nat) : Flow.Graph :=
  { nodes := [
      { op := .const_int, ty := 22, data := k },
      { op := .int_binary, ty := 22,
        packet := some { inputs := [.arg 0, .out 0], outputs := [22], aux := [0, mode.code] } },
      { op := .early_exit, ty := 22, packet := some { inputs := [.out 1] } } ]
    regions := [{ kind := .fn_region, args := [.arg 0], nodes := [0, 1, 2] }]
    argTypes := [some 22] }

def amd : Config := { arch := .x86_64, cc := .platform }
def arm : Config := { arch := .aarch64, cc := .platform }

def plus42 := plus .wrapping 42

def amdCode : Product :=
  { code := [.mov 0 7, .ri .add 0 42], saves := [], spills := 0,
    frame := ⟨16, 0, 0, 0, false⟩ }

def armCode : Product :=
  { code := [.mov64 1 42, .rrr .add 2 0 1, .mov 0 2], saves := [], spills := 0,
    frame := ⟨0, 0, 0, 0, false⟩ }

theorem x86_immediate : checked amd plus42 = some amdCode := by decide +kernel
theorem arm_register : checked arm plus42 = some armCode := by decide +kernel

/-- On the Flow small-step machine the input
    supplies a whole machine word, and the final heap is unchanged. -/
theorem plus42_flow (x : Nat) (m : Memory) :
    (Flow.machine plus42).Returns { args := [.bits 64 (word x)], mem := m }
      { exit := .returned (.bits 64 (Alu.add.run (word x) 42)), mem := m } :=
  (Flow.execute_iff {} plus42 _ _).mp ⟨3,rfl⟩

def plus42Body : Body :=
  { args := [.arg 0], defs := [.literal 0 42, .binary 1 .add (.arg 0) (.out 0)],
    result := .out 1 }

theorem accepted_x86 : certify amd plus42 = some (plus42Body, amdCode) := by decide +kernel
theorem accepted_arm : certify arm plus42 = some (plus42Body, armCode) := by decide +kernel

theorem both_targets (args : Nat → Nat) (m : Memory) :
    ∃ v, target amd 1 amdCode (concrete args) = some v ∧
      target arm 1 armCode (concrete args) = some v ∧
      (Flow.machine plus42).Returns { args := [.bits 64 (word (args 0))], mem := m }
        { exit := .returned (.bits 64 v), mem := m } := by
  obtain ⟨_, _, v, lhs, flow⟩ := certified_flow accepted_x86 args m
  obtain ⟨_, _, w, rhs, _⟩ := certified_flow accepted_arm args m
  have eq : v = w := by
    have hx : target amd 1 amdCode (concrete args) =
        target arm 1 armCode (concrete args) := rfl
    exact Option.some.inj (lhs.symm.trans (hx.trans rhs))
  exact ⟨v, lhs, by rw [eq]; exact rhs, flow⟩

theorem reject_unmodelled_overflow : checked amd (plus .checked_trap 42) = none :=
  by decide +kernel

theorem reject_too_small_frame : checked { amd with maxFrame := some 15 } plus42 = none :=
  by decide +kernel

theorem fold_negative : foldImm 0xffffffffffffffff = some 0xffffffff := rfl
theorem positive_not_sign_extended : foldImm 0xffffffff = none := rfl

theorem reject_wrong_rhs :
    validates amd plus42Body { amdCode with code := [.mov 0 7, .ri .add 0 41] } = false :=
  by decide +kernel

def spilled : Product :=
  { code := [.store (-8) 7, .zero32 7, .load 0 (-8), .ri .add 0 42],
    saves := [], spills := 1, frame := ⟨32, 16, 0, 16, false⟩ }

theorem spill_transparent : validates amd plus42Body spilled = true := by decide +kernel

theorem reject_dead_uninitialized_read :
    validates amd plus42Body { spilled with code := .load 0 (-8) :: spilled.code } = false :=
  by decide +kernel

theorem reject_incoming_write :
    validates amd plus42Body { spilled with code := .store 16 7 :: spilled.code } = false :=
  by decide +kernel

theorem reject_unsaved_clobber :
    validates amd plus42Body { amdCode with code := .zero32 3 :: amdCode.code } = false :=
  by decide +kernel

end Flurry.Neo.TPDE.Examples
