import Flurry.Neo.Lower.Located
import Flurry.Neo.Recorded.Sum.Verified

namespace Flurry.Neo.Recorded

set_option maxRecDepth 8192
set_option maxHeartbeats 3000000

theorem leaf_located (a : Arch) :
    Lower.Located.lower {} 2 (unit a) = .ok (graph a false) := by
  cases a <;> rfl

namespace Sum
theorem located (a : Arch) :
    Lower.Located.lower {} 3 (unit (sym a)) = .ok (g a false) := by
  cases a <;> rfl

theorem recorded_lower (a : Arch) :
    ∃ graph, Lower.Located.lower {} 3 (unit (sym a)) = .ok graph ∧
      Pipeline.Capture.graphOf (rows a false) = some graph ∧
      graph.root = 0 ∧ (graph.region? graph.root).map Flow.Region.purity = some 4 ∧
      (graph.node? 1).map Flow.Node.span = some (70,5) :=
  ⟨_,located a,capture a false,rfl,rfl,rfl⟩

end Sum
end Flurry.Neo.Recorded
