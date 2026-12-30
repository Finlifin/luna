import Flurry.Neo.Lower.Translate
import Flurry.Neo.IIR.Verify

/-! Delivery of source locations and the verification bound to native lowering.
The scalar builder describes packets. This layer also checks the independent
inputs that determine their cold columns and region bounds. -/
namespace Flurry.Neo.Lower.Located

/-- The volatile column is separate from the opcode in Neo. A missing
certificate uses ho_dosl.purity_from_summary's conservative fallback. -/
def bound (b : IIR.Behavior) (volatile : Bool) (certificate : Option Nat) : Nat :=
  if volatile then 0 else
  match certificate with
  | some k => min k 5
  | none => if b.readnoneMem then 5 else if b.readonlyMem then 3 else 1

theorem volatile_first (b : IIR.Behavior) (p : Option Nat) : bound b true p = 0 := rfl

theorem four_iff (b : IIR.Behavior) (v : Bool) (p : Option Nat) :
    bound b v p = 4 ↔ v = false ∧ p = some 4 := by
  cases v <;> cases p <;> simp [bound]
  · cases b.readnoneMem <;> cases b.readonlyMem <;> decide
  · omega

/-- For a runtime leaf starting at P5 with memory_effect = 0, no effects,
no callees and no resource actions, only the final control cap in
verify/src/purity_stack.fl remains. The control facts come from the IIR,
not from the region being compared. -/
def controlCap (b : IIR.Behavior) (initial : Nat) : Nat :=
  if b.terminates && b.noTrapOrUnwind then initial else min initial 4

def scalarRow (i : IIR.Inst) : Bool :=
  match i.op with
  | .local | .block | .lit_i64 | .lit_u64 | .lit_bool | .int_binary | .int_neg => true
  | _ => false

def scalarLeaf (u : IIR.IirUnit) : Bool :=
  u.behavior.readnoneMem && u.behavior.noSync && u.behavior.noFree &&
  !u.behavior.hasCapturingEffect && u.effectRow.core == 49 &&
  u.body.all scalarRow && u.drops.isEmpty && u.leafDrops.isEmpty && u.callees.isEmpty

def location : IIR.Span → Nat × Nat
  | .synthetic => Flow.syntheticSpan
  | .source start len => (start,len)
  | .expansion id => (2^32-1,id)

def locate (u : IIR.IirUnit) (n : Flow.Node) : Flow.Node :=
  match n.origin with
  | none => n
  | some i => {n with span := location (u.spans[i]?.getD .synthetic)}

theorem from_source (u : IIR.IirUnit) (n : Flow.Node) {i : Nat} {s : IIR.Span}
    (id : n.origin = some i) (atId : u.spans[i]? = some s) :
    (locate u n).span = location s := by simp [locate,id,atId]

theorem same_packet (u : IIR.IirUnit) (n : Flow.Node) :
    {locate u n with span := n.span} = n := by
  unfold locate
  split <;> rfl

def decorate (u : IIR.IirUnit) (k : Nat) (g : Flow.Graph) : Flow.Graph :=
  {g with nodes := g.nodes.map (locate u),
          regions := g.regions.map fun r => {r with purity := min r.purity k}}

theorem scheduled (u : IIR.IirUnit) (k : Nat) (g : Flow.Graph) :
    (decorate u k g).regions.map Flow.Region.nodes = g.regions.map Flow.Region.nodes := by
  simp [decorate,Function.comp_def]

theorem capped (u : IIR.IirUnit) (k : Nat) (g : Flow.Graph) {r : Flow.Region}
    (mem : r ∈ (decorate u k g).regions) : r.purity ≤ k := by
  obtain ⟨_,_,rfl⟩ := List.mem_map.mp mem
  exact Nat.min_le_right _ _

def lower (pool : IIR.Pool) (depth : Nat) (u : IIR.IirUnit) : Except Error Flow.Graph :=
  if scalarLeaf u && IIR.checkProgram {units := [u],entry := 0,pool} then
    let k := bound u.behavior false (some (controlCap u.behavior 5))
    verifyResult ((Lower.lowerWith pool depth u).map (decorate u k))
  else .error .abi

theorem sound {pool : IIR.Pool} {d : Nat} {u : IIR.IirUnit} {g : Flow.Graph}
    (ok : lower pool d u = .ok g) :
    scalarLeaf u = true ∧ IIR.checkProgram {units := [u],entry := 0,pool} = true ∧
    g.valid = true ∧ ∃ base, Lower.lowerWith pool d u = .ok base ∧
      decorate u (bound u.behavior false (some (controlCap u.behavior 5))) base = g := by
  unfold lower at ok
  split at ok
  · rename_i checked
    obtain ⟨leaf,valid⟩ := Bool.and_eq_true_iff.mp checked
    obtain ⟨built,vg⟩ := verifyResult_valid ok
    refine ⟨leaf,valid,vg,?_⟩
    cases h : Lower.lowerWith pool d u <;> rw [h] at built
    · contradiction
    · exact ⟨_,rfl,Except.ok.inj built⟩
  · contradiction

end Flurry.Neo.Lower.Located
