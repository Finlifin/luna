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
