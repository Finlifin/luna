import Flurry.Neo.IIR.Verify
import Flurry.Neo.IIR.Semantics

namespace Flurry.Neo.IIR.Examples

-- Packet [arity=2, left=0, right=1, int_add, check_elided=false].
def addBody : RawBody where
  hot := [⟨8, 40, 19⟩, ⟨8, 2, 19⟩, ⟨44, 5 * 2^32, 19⟩]
  extra := [2, 0, 1, 64, 0]

def addUnit : IirUnit where
  body := [
    {op := .lit_u64, data := 40, ty := ⟨19,0⟩},
    {op := .lit_u64, data := 2, ty := ⟨19,0⟩},
    {op := .int_binary, inputs := [0,1], aux := [64,0], ty := ⟨19,0⟩}]
  spans := [.synthetic, .synthetic, .source 10 3]
  retTy := ⟨19,0⟩
  root := 2

theorem packet_example : addBody.decode = some addUnit.body := by decide

theorem bad_child :
    ({addBody with extra := [2, 0, 2, 64, 0]} : RawBody).decode = none := by decide

def plus : Program := {units := [addUnit], entry := 0}
theorem add_well_formed : checkProgram plus = true := by decide

theorem add_returns (m : Memory) :
    (machine plus).Returns {mem := m} ⟨.returned (.bits 8 42), m, []⟩ := by
  apply run_iff.mpr
  exact ⟨10, rfl⟩

def branch : IirUnit where
  body := [
    {op := .lit_bool, data := 1, ty := ⟨2,0⟩},
    {op := .lit_u64, data := 42, ty := ⟨19,0⟩},
    {op := .lit_u64, data := 255, ty := ⟨19,0⟩},
    {op := .int_binary, inputs := [1,2], aux := [64,0], ty := ⟨19,0⟩},
    {op := .if_op, inputs := [0,1,3], ty := ⟨19,0⟩}]
  spans := [.synthetic, .synthetic, .synthetic, .source 5 3, .synthetic]
  retTy := ⟨19,0⟩
  root := 4

-- The overflow is reachable in storage order but not on the chosen edge.
theorem lazy_branch (m : Memory) :
    run {units := [branch], entry := 0} 12 {mem := m} =
      some ⟨.returned (.bits 8 42), m, []⟩ := rfl

theorem executed_overflow (m : Memory) :
    run {units := [{branch with root := 3}], entry := 0} 12 {mem := m} =
      some ⟨.trapped .overflow, m, []⟩ := rfl

def dropInst (slot : Nat) (unwind : Bool) : Inst :=
  {op := .drop_call, ty := ⟨8,0⟩,
   aux := [slot, niche, if unwind then 1 else 0, 9, 0, 0, 0]}

def cleanupUnit : IirUnit where
  body := [dropInst 0 true, dropInst 1 false, dropInst 2 true, {op := .unit, ty := ⟨8,0⟩}]
  root := 3

def cleanup (cold : List Nat) : Inst :=
  {op := .cleanup_scope, inputs := [3,0,1,2], aux := cold, ty := ⟨8,0⟩}

theorem unwind_order :
    validCleanup cleanupUnit (cleanup [0,2]) = true ∧
    validCleanup cleanupUnit (cleanup [2,0]) = false ∧
    validCleanup cleanupUnit (cleanup [0]) = false := by decide

-- The host packet has an extra resolved operation code. A binding or
-- intrinsic packet cannot be decoded as an already projected host call.
theorem separate_calls :
    (Inst.shape {op := .intrinsic_op, aux := [17, 0, 0], ty := ⟨19,0⟩}) = true ∧
    (Inst.shape {op := .builtin_op, aux := [17, 0, 0], ty := ⟨19,0⟩}) = true ∧
    (Inst.shape {op := .host_op, aux := [17, 0, 0], ty := ⟨19,0⟩}) = false ∧
    (Inst.shape {op := .intrinsic_op, aux := [17, 0, 77, 0], ty := ⟨19,0⟩}) = false ∧
    (Inst.shape {op := .builtin_op, aux := [17, 0, 2], ty := ⟨19,0⟩}) = false := by decide

-- Evaluate service 77 before the body, then query the installed value
-- twice. Runtime invocation would add two extra observable events.
def installed : IirUnit where
  body := [
    {op := .host_op, aux := [17, 0, 77, 0], ty := ⟨19,0⟩},
    {op := .effect_request, aux := [11, 1, 0, 0, 64, 0], ty := ⟨19,0⟩},
    {op := .int_binary, inputs := [1,1], aux := [64,0], ty := ⟨19,0⟩},
    {op := .effect_handle, inputs := [2,0],
     aux := [1, 0, 11, 0, 1, niche, 64, 0, 1, 0, niche, 1], ty := ⟨19,0⟩}]
  patterns := [{op := 0, data := 0}]
  spans := List.replicate 4 (.source 0 1)
  retTy := ⟨19,0⟩
  root := 3

def installProgram : Program where
  units := [installed]
  entry := 0
  pool := {types := [(⟨64,0⟩, .function [] ⟨19,0⟩ ⟨47,0⟩ ⟨49,0⟩)]}
  world := {invoke := fun service args m =>
    match service, args with
    | .host 77, [] => some ⟨.returned (.bits 8 21), m, [.system 77 []]⟩
    | _, _ => none}

theorem install_once (m : Memory) :
    run installProgram 20 {mem := m} =
      some ⟨.returned (.bits 8 42), m, [.system 77 []]⟩ := rfl

end Flurry.Neo.IIR.Examples
