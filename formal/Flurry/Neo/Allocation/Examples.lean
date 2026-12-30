import Flurry.Neo.Allocation.Pure
import Flurry.Neo.Allocation.Infer
import Flurry.Neo.Allocation.Frame

namespace Flurry.Neo.Allocation.Examples
open Mach

private def inputs : Facts := [(.v 0,.loc (.reg 0)), (.v 1,.loc (.reg 1))]
private def outputs : Facts := [(.v 2,.loc (.reg 0)), (.v 3,.loc (.reg 1))]

private def swapEdge (copies : List Move) : Transfer :=
  { phi := [(2,1),(3,0)], post := copies }

theorem two_cycle_valid :
    (swapEdge [(.reg 0,.reg 11),(.reg 1,.reg 0),(.reg 11,.reg 1)]).check
      inputs outputs = true := by decide

theorem two_cycle_lost_source :
    (swapEdge [(.reg 1,.reg 0),(.reg 0,.reg 1)]).check
      inputs outputs = false := by decide

theorem call_spill :
    Transfer.check
      { pre := [(.reg 1,.stack 0)], kills := [.reg 1], post := [(.stack 0,.reg 1)] }
      inputs inputs = true := by decide

theorem call_spill_missing :
    Transfer.check { kills := [.reg 1] } inputs inputs = false := by decide

theorem wrong_edit_order :
    Transfer.check
      { pre := [(.reg 0,.reg 1), (.reg 1,.stack 0)], uses := [(1,.stack 0)] }
      inputs [] = false := by decide

theorem accepts_token :
    Transfer.check { pre := [(.recipe 7, .reg 10)], uses := [(1,.reg 10)] }
      [(.v 1,.token 0x40000007)] [] = true := by decide

theorem literal_recipe_separation :
    Transfer.check { pre := [(.recipe 7, .reg 10)], uses := [(1,.reg 10)] }
      [(.v 1,.token 7)] [] = false := by decide

private def both (slot : Nat) : EdgeCopy :=
  { fromBlock := 0, toBlock := 1, succPos := slot, src := .reg slot,
    dst := .reg 2, cls := .gpr64 }

private def diamond : Func :=
  { classes := [.gpr64,.gpr64,.gpr64]
    assigned := [some (.reg 0),some (.reg 1),some (.reg 2)]
    blocks :=
      [{ params := [0,1], succs := [{target := 1, args := [0]}, {target := 1, args := [1]}] },
       { params := [2], preds := [0,0] }]
    copies := [both 0, both 1] }

private def diamondCert : Certificate := [[inputs], [[(.v 2,.loc (.reg 2))]]]

-- Two outgoing edges to the same label pass distinct arguments.
set_option maxHeartbeats 1000000 in
theorem repeated_dest : validate diamond {} diamondCert = true := by decide

set_option maxHeartbeats 1000000 in
theorem repeated_dest_missing :
    validate {diamond with copies := [both 0]} {} diamondCert = false := by decide

set_option maxHeartbeats 1000000 in
theorem synthesize_repeated_dest : (infer diamond {} 1).isSome = true := by decide

set_option maxHeartbeats 1000000 in
theorem reject_missing_copy : (infer {diamond with copies := [both 0]} {} 1).isSome = false :=
  by decide

private def slot (lo hi : Nat) : SpillSlot :=
  { offset := -8, liveStart := lo, liveEnd := hi }

theorem reuse_at_boundary :
    Frame.compatible (0,slot 0 3) (1,slot 3 8) = true := by decide

theorem reject_partial_overlap :
    Frame.compatible (0,slot 0 4) (1,{slot 3 8 with offset := -4}) = false := by decide

theorem pin_unknown_lifetime :
    Frame.compatible (0,slot 0 0) (1,slot 4 8) = false := by decide

theorem flags_cannot_spill :
    validPlace {slots := [{}]} {} .flags true (.stack 0) = false := by decide

theorem vector_too_wide :
    validPlace {slots := [{sizeBytes := 32}]} {} .vec512 true (.stack 0) = false := by decide

theorem displacement_overflow :
    Frame.extend 0x7ffffff8 4 16 = none := by decide

theorem aapcs_record :
    Frame.placeNew true 16 { sizeBytes := 8, alignBytes := 8 } = some (16,24) := by decide

theorem sysv_negative :
    Frame.placeNew false 8 { sizeBytes := 16, alignBytes := 16 } = some (-32,32) := by decide

end Flurry.Neo.Allocation.Examples
