import Flurry.Neo
import Lean

/-!
Run with `lake env lean -j1 -M3072 -DwarningAsError=true NeoAudit.lean`.
Filter by defining module so private and generated theorems are included.
This audit checks dependencies, not whether the hypotheses of a theorem
hold of a particular compilation.
-/
open Lean in
run_cmd do
  let env ← getEnv
  let mut count : Nat := 0
  let mut used : NameSet := {}
  for (name, info) in env.constants do
    unless info.isTheorem do continue
    let some idx := env.getModuleIdxFor? name | continue
    unless (`Flurry.Neo).isPrefixOf env.header.moduleNames[idx.toNat]! do continue
    count := count + 1
    for dep in ← collectAxioms name do
      unless [`propext, `Classical.choice, `Quot.sound].contains dep do
        throwError "unexpected axiom {dep} in {name}"
      used := used.insert dep
  if count == 0 then throwError "no Neo theorems found"
  logInfo m!"{count} theorem declarations including generated lemmas, axioms {used.toList}"

#print axioms Flurry.Neo.Pipeline.Identity.refines
#print axioms Flurry.Neo.Pipeline.Capture.Example.source_to_fetched
#print axioms Flurry.Neo.Witness.host_refines
#print axioms Flurry.Neo.Pipeline.conditional_preservation
#print axioms Flurry.Neo.Lower.Function.preservation
#print axioms Flurry.Neo.Mach.arm_mul_packet
#print axioms Flurry.Neo.Concurrency.History.Consistent.serial_interleaving
#print axioms Flurry.Neo.TPDE.certified_flow
#print axioms Flurry.Neo.Allocation.inferred_equivalence
#print axioms Flurry.Neo.Pipeline.Optimizing.source_to_fetched
#print axioms Flurry.Neo.Lower.Tree.sound
#print axioms Flurry.Neo.Pipeline.Projection.replayed
#print axioms Flurry.Neo.X86.Tpde.callee_saved
#print axioms Flurry.Neo.TPDE.ArmRun.implements_product
#print axioms Flurry.Neo.Pipeline.CheckedSteps.discharge
#print axioms Flurry.Neo.ARM.CheckedMul.leaf_correct
#print axioms Flurry.Neo.ARM.CheckedMul.overflow_reason
#print axioms Flurry.Neo.ARM.CheckedMul.raw_refines_iff
#print axioms Flurry.Neo.Pipeline.finish_refines
#print axioms Flurry.Neo.Hydrate.ELFRead.fetch_mapped
#print axioms Flurry.Neo.Hydrate.ELFRead.fetch_origin
#print axioms Flurry.Neo.Recorded.verified
#print axioms Flurry.Neo.Pipeline.RecordedMach.elided_virtual_blocks
#print axioms Flurry.Neo.Recorded.Unoptimized.verified
#print axioms Flurry.Neo.Hydrate.MachORead.origin
#print axioms Flurry.Neo.Recorded.Direct.verified_arm
#print axioms Flurry.Neo.Recorded.Darwin.verified
#print axioms Flurry.Neo.Recorded.Darwin.reject_ambiguous
#print axioms Flurry.Neo.Recorded.Direct.verified_x86
#print axioms Flurry.Neo.Recorded.Direct.frame_run
#print axioms Flurry.Neo.Recorded.Sum.all_snapshots
#print axioms Flurry.Neo.Recorded.Sum.raw_iff
#print axioms Flurry.Neo.Recorded.Sum.counterexample
#print axioms Flurry.Neo.Recorded.Sum.verified
#print axioms Flurry.Neo.Recorded.Sum.verified_darwin
#print axioms Flurry.Neo.X86.CheckedLeaf.decoded
#print axioms Flurry.Neo.Lower.Located.four_iff
#print axioms Flurry.Neo.Lower.Located.sound
#print axioms Flurry.Neo.Recorded.leaf_located
#print axioms Flurry.Neo.Recorded.Sum.recorded_lower
#print axioms Flurry.Neo.FlowOpt.ScalarRun.run
#print axioms Flurry.Neo.FlowOpt.DeadUnit.sound
#print axioms Flurry.Neo.Recorded.leaf_preserved
#print axioms Flurry.Neo.Recorded.Sum.through_middle
#print axioms Flurry.Neo.Recorded.Sum.reject_new_operand
#print axioms Flurry.Neo.Recorded.Sum.reject_cold_change
#print axioms Flurry.Neo.Recorded.reject_live
#print axioms Flurry.Neo.Pipeline.Endpoint.allocation
#print axioms Flurry.Neo.Pipeline.Endpoint.sound
#print axioms Flurry.Neo.Pipeline.Endpoint.reject_missing_mach
#print axioms Flurry.Neo.Recorded.leaf_verified
#print axioms Flurry.Neo.Recorded.reject_ambiguous_entry
#print axioms Flurry.Neo.Recorded.Sum.via_capture
#print axioms Flurry.Neo.X86.TrapSite.evidence
#print axioms Flurry.Neo.Recorded.Sum.truncated
#print axioms Flurry.Neo.Recorded.Sum.attributed_chain
#print axioms Flurry.Neo.Recorded.Sum.all_words
#print axioms Flurry.Neo.Recorded.Darwin.linked
#print axioms Flurry.Neo.Recorded.Darwin.linked_sum
#print axioms Flurry.Neo.Recorded.Darwin.reject_legacy
#print axioms Flurry.Neo.Recorded.Darwin.branch
#print axioms Flurry.Neo.Recorded.Recovery.complete
#print axioms Flurry.Neo.Recorded.Recovery.sound
#print axioms Flurry.Neo.Recorded.Recovery.unique
#print axioms Flurry.Neo.Recorded.Recovery.identity
#print axioms Flurry.Neo.Recorded.Recovery.from_recording
