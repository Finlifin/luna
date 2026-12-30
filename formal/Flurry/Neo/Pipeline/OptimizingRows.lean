import Flurry.Neo.Pipeline.Capture

/-!
Column witnesses for the two-argument checked addition. The Flow node is
still checked. The selected add instruction is valid only under the sum
bound in Witness.InRange. The inputs of this model are explicit snapshots,
independent of the programs they are checked against. They are not traces
recorded from a running compiler.
-/
namespace Flurry.Neo.Pipeline.Optimizing
open Witness Driver

set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

def sourceRows : IIR.RawBody :=
  ⟨[⟨12,0,22⟩, ⟨12,1,22⟩, ⟨44,5 * 2^32,22⟩], [2,0,1,64,0], []⟩

/-- Region slices occupy eight words followed by two nine-word packets.
The result refers to node 1, not region argument 1. -/
def graphRows : Flow.Columns.Image :=
  { hot := [
      {opcode := 16, flags := {}, isPacket := false, reserved := 0, region := 0, ty := 8, data := 0},
      {opcode := 29, flags := {noTrap := false}, isPacket := true, reserved := 0,
       region := 0, ty := 22, data := 8 + 9 * 2^32},
      {opcode := 10, flags := {}, isPacket := true, reserved := 0, region := 0,
       ty := 22, data := 17 + 9 * 2^32}]
    cold := [{span := Flow.syntheticSpan}, {span := Flow.syntheticSpan, origin := 2}, {span := Flow.syntheticSpan}]
    regions := [{kind := 3, purity := 5, args := ⟨0,2⟩, results := ⟨2,1⟩,
                 stateIn := ⟨3,1⟩, stateOut := ⟨4,1⟩, nodes := ⟨5,3⟩}]
    extra := [0,1,0x40000001,0,0,0,1,2, 2,0,1,0,0,1,22,0,0, 1,0,0,0,0x40000001,0,0,0,0]
    argTypes := [some 22,some 22] }

theorem source_matches : sourceRows.decode = some addUnit.body := rfl
theorem graph_matches : Capture.graphOf graphRows = some graph := rfl

def code : Arch → Hydrate.Bytes
  | .aarch64 => [0,0,1,0x8b,0xc0,3,0x5f,0xd6]
  | .x86_64 => [0x48,0x01,0xf7,0x48,0x89,0xf8,0xc3]

def add : Arch → Mach.Inst
  | .aarch64 => ARM.addOp
  | .x86_64 =>
    {op := .x86 .add_rr64, operands := [
      {role := .def_vreg, payload := 2}, {role := .use_vreg, payload := 0},
      {role := .use_vreg, payload := 1}]}

def move : Mach.Inst :=
  {id := 1, op := .x86 .mov_rr64, flags := {isCopy := true}, operands := [
    {role := .def_vreg, payload := 3}, {role := .use_vreg, payload := 2}]}

def ret : Arch → Mach.Inst
  | .aarch64 => ARM.retOp
  | .x86_64 =>
    {id := 2, op := .x86 .ret, flags := {isTerminator := true},
     operands := [{role := .fixed_use, aux := 0, payload := 3}]}

/-- Virtual register numbers are independent of ABI register numbers.
Unallocated input uses empty assignment cells. On x86 the add reuses
the first argument's register, then a copy delivers the value in RAX. -/
def body (a : Arch) (allocated : Bool) : Mach.Func :=
  match a with
  | .aarch64 =>
    {ARM.addLeaf with rematConst := [none,none,none], origAlias := [none,none,none]
                      assigned := if allocated then ARM.addLeaf.assigned else [none,none,none]}
  | .x86_64 =>
    {blocks := [{params := [0,1], insts := [add a, move, ret a]}]
     classes := [.gpr64,.gpr64,.gpr64,.gpr64]
     defInst := [none,none,some 0,some 1]
     rematConst := [none,none,none,none]
     origAlias := [none,none,none,none]
     assigned := if allocated then [some (.reg 7),some (.reg 6),some (.reg 7),some (.reg 0)]
                 else [none,none,none,none]}

def machRows (a : Arch) (allocated : Bool) : Mach.Raw.MachFunc :=
  match a with
  | .aarch64 =>
    {arch := .aarch64, name := 0, callConv := .flurry_fast
     hot := [
       {opcode := Mach.Aarch64MachOp.add_rr64.code, operands := ⟨0,3⟩},
       {opcode := Mach.Aarch64MachOp.ret.code, operands := ⟨3,1⟩, flags := {isTerminator := true}}]
     operands := [{role := .def_vreg, payload := 2}, {role := .use_vreg, payload := 0},
                  {role := .use_vreg, payload := 1}, {role := .fixed_use, payload := 2, aux := 0}]
     vregClasses := [.gpr64,.gpr64,.gpr64]
     vregDefInst := [none,none,some 0]
     vregRematConst := [none,none,none]
     vregOrigAlias := [none,none,none]
     vregAssigned := if allocated then [some (.reg 0),some (.reg 1),some (.reg 0)]
                     else [none,none,none]
     blocks := [{insts := ⟨0,2⟩, params := ⟨0,2⟩}], blockInsts := [0,1], blockParams := [0,1]}
  | .x86_64 =>
    {arch := .x86_64, name := 0, callConv := .flurry_fast
     hot := [
       {opcode := Mach.X86MachOp.add_rr64.code, operands := ⟨0,3⟩},
       {opcode := Mach.X86MachOp.mov_rr64.code, operands := ⟨3,2⟩, flags := {isCopy := true}},
       {opcode := Mach.X86MachOp.ret.code, operands := ⟨5,1⟩, flags := {isTerminator := true}}]
     operands := [{role := .def_vreg, payload := 2}, {role := .use_vreg, payload := 0},
                  {role := .use_vreg, payload := 1}, {role := .def_vreg, payload := 3},
                  {role := .use_vreg, payload := 2}, {role := .fixed_use, payload := 3, aux := 0}]
     vregClasses := [.gpr64,.gpr64,.gpr64,.gpr64]
     vregDefInst := [none,none,some 0,some 1]
     vregRematConst := [none,none,none,none]
     vregOrigAlias := [none,none,none,none]
     vregAssigned := if allocated then [some (.reg 7),some (.reg 6),some (.reg 7),some (.reg 0)]
                     else [none,none,none,none]
     blocks := [{insts := ⟨0,3⟩, params := ⟨0,2⟩}], blockInsts := [0,1,2], blockParams := [0,1]}

theorem columns (a : Arch) (allocated : Bool) :
    (machRows a allocated).decode = some (body a allocated) := by
  cases a <;> cases allocated <;> rfl

theorem shape (a : Arch) (allocated : Bool) : (body a allocated).checkShape = true := by
  cases a <;> cases allocated <;> rfl

theorem emits (a : Arch) : Load.emit a (body a true) = some (code a) := by
  cases a <;> rfl

theorem allocates (a : Arch) :
    (Allocation.infer (body a true) {} 4).isSome = true := by
  cases a <;> rfl

end Flurry.Neo.Pipeline.Optimizing
