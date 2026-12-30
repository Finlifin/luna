import Flurry.Neo.Allocation.Simulation

/-! Backwards certificate synthesis. Start with each instruction's reads,
    edge parameter deliveries, and the optional callee-save exit condition.
    Pull successor equations back through ordered copies, definitions and
    kills. The worklist heuristic is outside the trusted result: all returns
    are checked again, including every predecessor of every loop header. -/
namespace Flurry.Neo.Allocation
open Mach

/-- The only obligations an incoming state can discharge are equations
    between incoming cells. Independent fresh outputs cannot be equated. -/
def pull : Origin → Origin → Option (Key × Key)
  | .old a, .old b => some (a,b)
  | _, _ => none

def possible : Origin → Origin → Bool
  | .old _, .old _ => true
  | a, b => decide (a = b)

def Transfer.readNeeds (t : Transfer) : Facts :=
  t.uses.map (fun p => (.v p.1, edits id t.pre (place p.2)))

def Transfer.postNeeds (t : Transfer) (d : Facts) : Facts :=
  d.filterMap (fun p => pull (t.replay p.1) (t.replay p.2))

def Transfer.needs (t : Transfer) (d : Facts) : Facts :=
  t.readNeeds ++ t.postNeeds d

def Transfer.feasible (t : Transfer) (d : Facts) : Bool :=
  d.all fun p => possible (t.replay p.1) (t.replay p.2)

private theorem pull_sound (c : Facts) (x y : Origin)
    (feas : possible x y = true) (h : ∀ p, pull x y = some p → p ∈ c) :
    equalOrigin c x y = true := by
  cases x <;> cases y
  · exact derives_of_mem (h _ rfl)
  all_goals exact feas

/-- Local completeness of synthesizing the immediate obligations. It is
    independent of termination of the global dataflow solver. -/
theorem Transfer.needs_sufficient (t : Transfer) {c d : Facts}
    (feas : t.feasible d = true) (contain : ∀ p ∈ t.needs d, p ∈ c) :
    t.check c d = true := by
  apply Bool.and_eq_true_iff.mpr
  constructor
  · apply List.all_eq_true.mpr
    intro p hp
    exact derives_of_mem (contain _ (List.mem_append.mpr (.inl (List.mem_map.mpr ⟨p,hp,rfl⟩))))
  · apply List.all_eq_true.mpr
    intro p hp
    apply pull_sound c _ _ (List.all_eq_true.mp feas p hp)
    intro q hq
    exact contain q (List.mem_append.mpr (.inr (List.mem_filterMap.mpr ⟨p,hp,hq⟩)))

private theorem pull_necessary {α} {s : File α} {c : Facts} (h : Models s c)
    {x y : Origin} (ok : equalOrigin c x y = true) {a b : Key}
    (eq : pull x y = some (a,b)) : s a = s b := by
  cases x <;> cases y <;> simp [pull] at eq
  obtain ⟨rfl,rfl⟩ := eq
  exact derives_sound h ok

/-- Every state accepted by any certificate satisfies the pulled-back
    equations. Even indirect evidence in a certificate can discharge them. -/
theorem Transfer.needs_necessary {α} {s : File α} {c d : Facts} {t : Transfer}
    (ok : t.check c d = true) (h : Models s c) : Models s (t.needs d) := by
  obtain ⟨uses,post⟩ := Bool.and_eq_true_iff.mp ok
  intro a b hab
  rcases List.mem_append.mp hab with hr | hp
  · obtain ⟨p, member, he⟩ := List.mem_map.mp hr
    have hh := derives_sound h (List.all_eq_true.mp uses p member)
    cases he
    exact hh
  · obtain ⟨p, member, he⟩ := List.mem_filterMap.mp hp
    exact pull_necessary h (List.all_eq_true.mp post p member) he

def pointTable (f : Func) (gen : Point → Facts) : Certificate :=
  f.blocks.zipIdx.map fun q =>
    (List.range (q.1.insts.length + 1)).map fun pos => gen (q.2,pos)

def returnNeeds (f : Func) (cfg : Config) (p : Point) : Facts :=
  if enforceSaves f cfg && (exits f).contains p then savedFacts f else []

def propagate (f : Func) (cfg : Config) (old : Certificate) : Certificate :=
  let edges := arcs f cfg
  pointTable f fun p =>
    let needed := edges.flatMap fun a =>
      if a.src == p then a.plan.needs (factsAt old a.dst ++ a.required) else []
    (factsAt old p ++ returnNeeds f cfg p ++ needed).eraseDups

def guess (f : Func) (cfg : Config) : Nat → Certificate → Certificate
  | 0, old => old
  | fuel+1, old =>
    let candidate := propagate f cfg old
    if candidate == old then old else guess f cfg fuel candidate

/-- Failure includes insufficient fuel. In particular a single reverse pass
    is insufficient to close every backedge. No partial result is accepted. -/
def infer (f : Func) (cfg : Config) (fuel : Nat) : Option Certificate :=
  let c := guess f cfg fuel (pointTable f (returnNeeds f cfg))
  if validate f cfg c then some c else none

theorem inferred_valid {f : Func} {cfg : Config} {fuel : Nat} {c : Certificate}
    (h : infer f cfg fuel = some c) : validate f cfg c = true := by
  simp only [infer] at h
  split at h
  · rename_i ok
    cases h
    exact ok
  · contradiction

theorem inferred_equivalence {α σ : Type} {run : Execute α σ}
    {f : Func} {cfg : Config} {fuel : Nat} {c : Certificate}
    (h : infer f cfg fuel = some c) (remat : MaterialSound f cfg c run)
    {s : File α} (start : Models s (entryFacts f))
    {w z : σ} {q : Point} {t : File α} {tr : Trace} :
    Walk f cfg run .logical (entryPoint f) s w tr q t z ↔
    Walk f cfg run .allocated (entryPoint f) s w tr q t z :=
  allocation_equivalence (inferred_valid h) remat start

end Flurry.Neo.Allocation
