import Flurry.Neo.FlowOpt.DeadUnit
import Flurry.Neo.Recorded.Located

namespace Flurry.Neo.Recorded
open FlowOpt.DeadUnit Pipeline

set_option maxRecDepth 8192
set_option maxHeartbeats 2500000

theorem optimized (a : Arch) : validate (graph a false) (graph a true) = true := by
  cases a <;> rfl

theorem leaf_preserved (a : Arch) (sv : Flow.Services) (P : Input → Prop) :
    ((Flow.machineWith sv (graph a false)).onInputs P).Refines
      ((Flow.machineWith sv (graph a true)).onInputs P) :=
  sound (optimized a) sv P

namespace Sum

theorem optimized (a : Arch) : validate (g a false) (g a true) = true := by
  cases a <;> rfl

theorem preserved (a : Arch) (sv : Flow.Services) (P : Input → Prop) :
    ((Flow.machineWith sv (g a false)).onInputs P).Refines
      ((Flow.machineWith sv (g a true)).onInputs P) :=
  sound (optimized a) sv P

theorem through_middle (a : Arch) :
    ((src a).onInputs Words).Refines (atFlow Words (g a true)) :=
  (flow_refines a false (c := src a) (source_returns (sym a)) Words (fun _ h => h)).trans
    (preserved a {} Words)

/-- A valid graph with a different source span must fail the endpoint check. -/
theorem reject_cold_change (a : Arch) :
    let b := g a true
    let changed := {b with nodes := b.nodes.set 1 {op with span := (70,4)}}
    changed.valid = true ∧ validate (g a false) changed = false := by
  cases a <;> exact ⟨rfl,rfl⟩

theorem reject_new_operand (a : Arch) :
    let b := g a true
    let n := {op with packet := op.packet.map fun t => {t with inputs := [.arg 1,.arg 1]}}
    let changed := {b with nodes := b.nodes.set 1 n}
    changed.valid = true ∧ validate (g a false) changed = false := by
  cases a <;> exact ⟨rfl,rfl⟩

end Sum

/-- Independence includes uses in later instructions and in the return.
An argument numbered zero is in a different namespace from a node output. -/
theorem reject_live :
    FlowOpt.DeadUnit.independent 0 [(1,Lower.binaryNode 0 (some 2) (Lower.Arith.flow .add)
      .checked_trap 22 (.arg 0) (.out 0))] = false ∧
    FlowOpt.DeadUnit.independent 0 [(1,Sum.op)] = true ∧
    ∀ p : Plan, p.ret.value = .out p.id → ∀ a b, p.accepts a b = false := by
  refine ⟨rfl,rfl,?_⟩
  intro p use a b
  simp [Plan.accepts,use]

end Flurry.Neo.Recorded
