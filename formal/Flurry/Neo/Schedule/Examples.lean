import Flurry.Neo.Schedule.Execution
import Flurry.Neo.Schedule.Flags

namespace Flurry.Neo.Schedule.Examples

open Mach

def immediate (id dst value : Nat) : Inst :=
  { id, op := .x86 .mov_ri32,
    operands := [{ role := .def_vreg, payload := dst }, { role := .imm32, payload := value }] }

def copy (id dst src : Nat) : Inst :=
  { id, op := .x86 .mov_rr64,
    operands := [{ role := .def_vreg, payload := dst }, { role := .use_vreg, payload := src }] }

def first := immediate 0 0 17
def second := immediate 1 1 19
def third := copy 2 2 0
def source : Block := { insts := [first, second, third] }
def target : Block := { insts := [first, third, second] }

def pre : Policy := { phase := .preRA, movable := fun _ => true }
def post : Policy := { phase := .postRA, movable := fun _ => true }

def sample (b : Block) : Func := { blocks := [b], classes := [.gpr64, .gpr64, .gpr64] }

set_option maxRecDepth 4096
set_option maxHeartbeats 800000

theorem moves_independent_writer : validate pre (sample source) (sample target) = true := by
  decide

theorem changes_neither_value_nor_origin {s t : State} (entry : s.block = 0)
    (start : s.pos = 0) (running : s.exit = none)
    (defined : run (stateStep (sample source)) source.insts (some s) = some t) :
    (machine (sample source)).Path s [] t ∧ (machine (sample target)).Path s [] t :=
  snapshot_paths (b := source) moves_independent_writer
    (by simp [sample, entry]) start running defined

theorem rejects_dropped_row :
    validate pre (sample source) (sample { insts := [first, third] }) = false := by decide

theorem rejects_repeated_row :
    validate pre (sample source) (sample { insts := [first, third, third] }) = false := by decide

theorem rejects_changed_immediate :
    validate pre (sample source)
      (sample { insts := [immediate 0 0 27, second, third] }) = false := by decide

theorem rejects_early_use :
    validate pre (sample source) (sample { insts := [third, first, second] }) = false := by
  decide

/-- The virtual names are pairwise distinct. Reusing the register of
the first definition for the second introduces an output dependence. -/
def reused : Func :=
  { sample source with assigned := [some (.reg 3), some (.reg 3), some (.reg 2)] }

theorem rejects_physical_overlap :
    verifyPair post reused 0 source { insts := [second, first, third] } = false := by decide

def withEdit : Func :=
  { sample source with edits := [
    { block := 0, pos := 1, beforeInst := true, src := .stack 0, dst := .reg 3, cls := .gpr64 }] }

theorem retains_edit_anchor : verifyPair post withEdit 0 source target = false := by decide

def readSlot (id slot chain : Nat) : Inst :=
  { id, op := .x86 .mov_rm64, operands := [{role := .mem_slot, payload := slot}],
    flags := { hasMemRead := true }, memChain := chain }

def writeSlot (id slot chain : Nat) : Inst :=
  { id, op := .x86 .mov_mr64, operands := [{role := .mem_slot, payload := slot}],
    flags := { hasMemWrite := true }, memChain := chain }

def frame (right : Int) : Func :=
  { slots := [{ offset := -16, sizeBytes := 8 }, { offset := right, sizeBytes := 4 }] }

def slotPair (right : Int) (chain : Nat) : Bool :=
  let st := writeSlot 4 0 1
  let ld := readSlot 5 1 chain
  verifyPair post (frame right) 1 { insts := [st, ld] } { insts := [ld, st] }

theorem rejects_partial_frame_overlap : slotPair (-10) 2 = false := by decide
theorem allows_touching_frames : slotPair (-8) 2 = true := by decide
theorem rejects_chain_collision : slotPair (-8) 64 = false := by decide
theorem rejects_unclassified_memory : slotPair (-8) 0 = false := by decide

def cmp : Inst := { id := 7, op := .x86 .cmp_rr64, flags := { defsFlags := true } }
def flagRead : Inst := { id := 8, op := .x86 .setcc_r8, flags := { usesFlags := true } }
def call : Inst := { id := 9, op := .x86 .call_sym, flags := { isCall := true } }

theorem rejects_flags_war : verifyPair pre {} 0
    { insts := [flagRead, cmp] } { insts := [cmp, flagRead] } = false := by decide

theorem rejects_call_motion : verifyPair pre {} 0
    { insts := [second, call] } { insts := [call, second] } = false := by decide

def loop : Func := { blocks := [
  { insts := [cmp], succs := [{target := 1}] },
  { insts := [flagRead], succs := [{target := 1}] }] }

theorem refuses_dead_flags_on_loop : Dead.acceptsFlags loop (fun _ => false) = false := by
  decide

theorem preserves_flags_on_loop : Dead.acceptsFlags loop (fun _ => true) = true := by
  decide

theorem drops_only_unneeded :
    (Dead.plan (fun _ => true) source.insts [2] false).code = [first, third] := by decide

theorem keeps_edge_arguments :
    (Dead.blockPlan (sample source) {source with succs := [{args := [1]}]}
      (fun _ => true) [2] false).code = source.insts := by decide

end Flurry.Neo.Schedule.Examples
