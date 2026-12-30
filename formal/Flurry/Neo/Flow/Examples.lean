import Flurry.Neo.Flow.Execute

namespace Flurry.Neo.Flow.Examples

def branch : Graph :=
  { nodes := [
      { op := .const_int, data := 17, ty := 22, region := 1 },
      { op := .runtime_trap, ty := 10, region := 2 },
      { op := .gamma_branch, ty := 22,
        packet := some { inputs := [.arg 0], outputs := [22], aux := [1,2] } } ]
    regions := [
      { kind := .fn_region, args := [.arg 0], nodes := [2], results := [.out 2] },
      { kind := .gamma, parent := some 0, owner := some 2, nodes := [0], results := [.out 0] },
      { kind := .gamma, parent := some 0, owner := some 2, nodes := [1] } ]
    argTypes := [some 2] }

theorem valid : branch.valid = true := by decide

def input (x : Nat) : Input := { args := [.bits 1 x] }

theorem selected : (machine branch).Returns (input 1)
    { exit := .returned (.bits 64 17), mem := Memory.empty } :=
  (execute_iff {} branch _ _).mp ⟨4,rfl⟩

theorem trap_arm : (machine branch).Returns (input 0)
    { exit := .trapped .abort, mem := Memory.empty } :=
  (execute_iff {} branch _ _).mp ⟨2,rfl⟩

/-- The result port is the updated accumulator. A true first body result
    causes a fresh activation with the new accumulator, without re-running
    the enclosing constants. -/
def countdown : Graph :=
  { nodes := [
      { op := .const_int, data := 1, ty := 22 },
      { op := .const_int, data := 0, ty := 22 },
      { op := .int_binary, ty := 22, region := 1,
        packet := some { inputs := [.arg 1,.out 0], outputs := [22], aux := [1,0] } },
      { op := .scalar_cmp, ty := 2, region := 1,
        packet := some { inputs := [.out 2,.out 1], outputs := [2], aux := [5] } },
      { op := .theta_loop, ty := 22,
        packet := some { inputs := [.arg 0], outputs := [22], aux := [1] } } ]
    regions := [
      { kind := .fn_region, args := [.arg 0], nodes := [0,1,4], results := [.out 4] },
      { kind := .theta, parent := some 0, owner := some 4, args := [.arg 1],
        nodes := [2,3], results := [.out 3,.out 2] } ]
    argTypes := [some 22,some 22] }

theorem two_iterations : (machine countdown).Returns { args := [.bits 64 2] }
    { exit := .returned (.bits 64 0), mem := Memory.empty } :=
  (execute_iff {} countdown _ _).mp ⟨10,rfl⟩

theorem first_iteration_underflow : (machine countdown).Returns { args := [.bits 64 0] }
    { exit := .trapped .overflow, mem := Memory.empty } :=
  (execute_iff {} countdown _ _).mp ⟨4,rfl⟩

/-- Sorting the schedule by numeric ID would allow a use of the owner inside
    an arm. A proper ancestor check stops at the owner position. -/
theorem cyclic_capture :
    let cycle : Node :=
      { op := .int_binary, ty := 22, region := 1,
        packet := some { inputs := [.arg 1,.out 4], outputs := [22], aux := [1,0] } }
    ({ countdown with nodes := countdown.nodes.set 2 cycle } : Graph).valid = false := by decide

theorem no_new_chain :
    let g : Graph := { chains := [.system_io, .volatile_mmio] }
    let n : Node :=
      { op := .mem_store, flags := .io,
        packet := some { stateIn := [0], stateOut := [1] } }
    n.linear g = false := by decide

theorem signed_switch : (Switch.decode [1, 2, 255, 1]).bind
    (fun t => t.select 8 true 0xffffffffffffffff) = some 1 := rfl

theorem full_width_switch : (Switch.decode [1, 2, 255, 1]).bind
    (fun t => t.select 64 false 0x1000000ff) = some 2 := rfl

theorem malformed_header : Packet.decode [1,0,1,0,0x40000000] = none := rfl

theorem ambiguous_abi : ({ aux := [1] } : Packet).exitKind = none := rfl

end Flurry.Neo.Flow.Examples
