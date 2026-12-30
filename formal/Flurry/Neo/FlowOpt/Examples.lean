import Flurry.Neo.FlowOpt.Replay
import Flurry.Neo.FlowOpt.Memory
import Flurry.Neo.FlowOpt.Unroll
import Flurry.Neo.Flow.Execute

namespace Flurry.Neo.FlowOpt.Examples

open Flow

/-- Node order in the arena intentionally differs from its schedule. -/
def expression (mode : OverflowMode) : Graph :=
  { nodes := [
      { op := .int_binary, ty := 19,
        packet := some { inputs := [.out 1, .out 2], outputs := [19],
                         aux := [IntBinOp.int_add.code, mode.code] } },
      { op := .const_int, ty := 19, data := 255 },
      { op := .const_int, ty := 19, data := 1 }]
    regions := [{ kind := .fn_region, nodes := [1,2,0], results := [.out 0] }] }

def substitute (mode : OverflowMode) (value : Nat) : Graph :=
  let g := expression mode
  { g with nodes := g.nodes.set 0 { op := .const_int, ty := 19, data := value } }

theorem wrapping_propagated :
    Constants.commit (expression .wrapping) = substitute .wrapping 0 := by decide

theorem no_wrapping_on_overflow :
    Replay.accepts (expression .checked_trap) (substitute .checked_trap 0) = false := by decide

theorem saturating_candidate :
    Replay.accepts (expression .saturating) (substitute .saturating 255) = true := by decide

theorem original_returns :
    (machine (expression .wrapping)).Returns {}
      { exit := .returned (.bits 8 0), mem := Memory.empty } :=
  (execute_iff {} _ _ _).mp ⟨4,rfl⟩

theorem optimized_returns :
    (machine (Constants.commit (expression .wrapping))).Returns {}
      { exit := .returned (.bits 8 0), mem := Memory.empty } := by
  rw [wrapping_propagated]
  exact (execute_iff {} _ _ _).mp ⟨4,rfl⟩

theorem optimized_traps :
    (machine (Constants.commit (expression .checked_trap))).Returns {}
      { exit := .trapped .overflow, mem := Memory.empty } := by
  rw [show Constants.commit (expression .checked_trap) = expression .checked_trap by decide]
  exact (execute_iff {} _ _ _).mp ⟨3,rfl⟩

def field (offset width chain : Nat) : Window.Place :=
  ⟨⟨16,1,offset⟩,width,1,some chain⟩

theorem preserves_neighbor :
    Window.dseCheck (.write (field 0 4 1) 2) (.write (field 0 4 1) 3)
      [.read (field 4 4 1)] = true := by decide

theorem separate_chain_insufficient :
    Window.dseCheck (.write (field 0 4 1) 2) (.write (field 0 4 1) 3)
      [.read (field 3 4 2)] = false := by decide

theorem cannot_kill_other_chain :
    Window.dseCheck (.write (field 0 4 1) 2) (.write (field 0 4 2) 3) [] = false := by decide

private def trip : Counted.Body (List Nat) := fun i seen => .ok (seen ++ [i])

theorem tail_after_bundle :
    Counted.grouped trip 2 10 4 1 1 0 [] = some (.ok [0,2,4,6,8]) := rfl

theorem do_while_one_trip :
    Counted.grouped trip 2 10 4 1 1 10 [] = some (.ok [10]) := rfl

theorem pretest_zero_trip :
    Counted.pretested 10 10 [] (Counted.grouped trip 2 10 4 1 1) = some (.ok []) := rfl

end Flurry.Neo.FlowOpt.Examples
