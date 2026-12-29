import Flurry.Neo.Hydrate.Product

namespace Flurry.Neo.Hydrate

/-! GC and IPRA share the same finite saturation procedure. Separating
the post-fixpoint check from the path witnesses makes the proofs independent
of the number of graph iterations, including cyclic call graphs. -/

section Closure

variable {α : Type} [DecidableEq α]

def unique : List α → List α
  | [] => []
  | x :: xs =>
    let ys := unique xs
    if x ∈ ys then ys else x :: ys

@[simp] theorem mem_unique {x : α} {xs : List α} : x ∈ unique xs ↔ x ∈ xs := by
  induction xs with
  | nil => simp [unique]
  | cons y ys ih =>
    simp only [unique, List.mem_cons]
    split
    · rename_i h
      rw [ih]
      refine ⟨Or.inr, ?_⟩
      rintro (rfl | hm)
      · exact ih.mp h
      · exact hm
    · simp only [List.mem_cons, ih]

variable (edges : α → List α) (roots : List α)

inductive Reach : α → Prop where
  | root {x} (h : x ∈ roots) : Reach x
  | follow {x y} (r : Reach x) (edge : y ∈ edges x) : Reach y

def saturate : Nat → List α
  | 0 => roots
  | n+1 =>
    let prev := saturate n
    unique (prev ++ prev.flatMap edges)

def closed (xs : List α) : Bool :=
  xs.all fun x => (edges x).all fun y => decide (y ∈ xs)

theorem retains (n : Nat) {x : α} (h : x ∈ roots) :
    x ∈ saturate edges roots n := by
  induction n with
  | zero => exact h
  | succ _ ih =>
    rw [saturate, mem_unique, List.mem_append]
    exact Or.inl ih

theorem reaches (n : Nat) {x : α} (h : x ∈ saturate edges roots n) :
    Reach edges roots x := by
  induction n generalizing x with
  | zero => exact .root h
  | succ _ ih =>
    rw [saturate, mem_unique, List.mem_append, List.mem_flatMap] at h
    rcases h with hx | ⟨y,hy,hxy⟩
    · exact ih hx
    · exact .follow (ih hy) hxy

theorem exact_closure {n : Nat} (h : closed edges (saturate edges roots n) = true)
    (x : α) : x ∈ saturate edges roots n ↔ Reach edges roots x := by
  refine ⟨reaches edges roots n, ?_⟩
  intro r
  induction r with
  | root hx => exact retains edges roots n hx
  | follow _ edge ih =>
    have ha := List.all_eq_true.mp h _ ih
    exact of_decide_eq_true (List.all_eq_true.mp ha _ edge)

end Closure

def importedIds (syms : Symbols) (p : Product) : List Id :=
  p.imports.filterMap fun im => (lookup syms im.name).map (·.id)

/-- build_gc_graph followed by run_gc_sections. An FDE has no forward
liveness edges. Reverse liveness is represented as owner → FDE. -/
def gcEdges (ps : Products) (syms : Symbols) (src : Id) : List Id :=
  match ps[src.cgu]?, getSection ps src with
  | some p, some s =>
    if s.kind = .ehFrame then []
    else (p.sections.zipIdx.filterMap fun (t, j) =>
      if j != src.idx && (t.kind != .ehFrame || src.idx == 0) then
        some (Id.mk src.cgu j)
      else none) ++ importedIds syms p
  | _, _ => []

theorem unwind_no_forward_edge (ps : Products) (syms : Symbols) (i : Id)
    {s : Section} (h : getSection ps i = some s) (k : s.kind = .ehFrame) :
    gcEdges ps syms i = [] := by
  unfold gcEdges
  rw [h]
  cases ps[i.cgu]? with
  | none => rfl
  | some p => simp [k]

def liveSections (cfg : Config) (ps : Products) (syms : Symbols) (entry : Id) :
    Except LinkError (List Id) := do
  let edges := gcEdges ps syms
  let live := if cfg.gc then saturate edges [entry] (allIds ps).length else allIds ps
  if !closed edges live then throw .incompleteClosure
  for (p, i) in ps.zipIdx do
    if live.any (·.cgu == i) then
      for im in p.imports do
        if (lookup syms im.name).isNone then throw (.missing im.name)
  return live

def callees (ps : Products) (syms : Symbols) (i : Nat) : List Nat :=
  match ps[i]? with
  | none => []
  | some p => (importedIds syms p).filterMap fun b =>
      match ps[b.cgu]? with
      | some q => if q.dataUnit then none else some b.cgu
      | none => none

def conservative (p : Product) : Bool :=
  p.summary.indirect || p.summary.externC || (p.runtimePrimitive && p.summary.gpr == 0)

def abiMask (arch : Arch) (vec : Bool) : Nat :=
  if vec then 0xffffffff else
    match arch with
    | .x86_64 => 0x0fc7
    | .aarch64 => 0x4007ffff

def localClobber (arch : Arch) (ps : Products) (vec : Bool) (reg i : Nat) : Bool :=
  match ps[i]? with
  | none => true
  | some p =>
    let mask := if vec then p.summary.vec else p.summary.gpr
    mask.testBit reg || (conservative p && (abiMask arch vec).testBit reg)

def permit (arch : Arch) (ps : Products) (p : Product) (targets : List Nat)
    (a : Patch) : Bool :=
  let vec := a.kind == 2
  p.summary.fast && (a.kind == 0 || vec) && a.reg < 32 &&
  !(conservative p && (abiMask arch vec).testBit a.reg) &&
  !(targets.any (localClobber arch ps vec a.reg))

theorem permit_excludes_transitive_clobber (arch : Arch) (ps : Products)
    (p : Product) (edges : Nat → List Nat) (direct : List Nat) (n : Nat)
    (a : Patch) (hc : closed edges (saturate edges direct n) = true)
    (ha : permit arch ps p (saturate edges direct n) a = true)
    {i : Nat} (hi : Reach edges direct i) :
    localClobber arch ps (a.kind == 2) a.reg i = false := by
  have hmem := (exact_closure edges direct hc i).mpr hi
  have hn := (Bool.and_eq_true_iff.mp ha).2
  cases h : localClobber arch ps (a.kind == 2) a.reg i with
  | false => rfl
  | true =>
    have hex : (saturate edges direct n).any
        (localClobber arch ps (a.kind == 2) a.reg) = true :=
      List.any_eq_true.mpr ⟨i,hmem,h⟩
    simp [hex] at hn

def shrinkFrame (frame : Nat) : List Patch → Nat
  | [] => frame
  | a :: rest => shrinkFrame (frame - a.shrink) rest

theorem shrink_monotone (asites : List Patch) (actual bound : Nat)
    (h : actual ≤ bound) : shrinkFrame actual asites ≤ bound := by
  induction asites generalizing actual with
  | nil => exact h
  | cons _ _ ih => exact ih _ (Nat.le_trans (Nat.sub_le _ _) h)

abbrev Approved := List (Id × Patch)

def approve (cfg : Config) (ps : Products) (syms : Symbols) :
    Except LinkError Approved := do
  if !cfg.ipra then return []
  let edges := callees ps syms
  let mut out : Approved := []
  for (p, i) in ps.zipIdx do
    let targets := saturate edges (edges i) ps.length
    if !closed edges targets then throw .incompleteClosure
    let sites := p.patches.filter (permit cfg.arch ps p targets)
    let actual := shrinkFrame p.summary.frame sites
    if actual > p.summary.bound.getD p.summary.frame then throw .frameExceeded
    for a in sites do
      if a.length > 0 then out := out ++ [(⟨i,a.sectionIdx⟩, a)]
  return out

structure Graph where
  cfg : Config
  ps : Products
  syms : Symbols
  entry : Binding
  live : List Id
  patches : Approved

def collect (cfg : Config) (ps : Products) : Except LinkError Graph := do
  for p in ps do p.check cfg
  let syms ← register ps
  let some entry := lookupEntry cfg syms | throw (.missing cfg.entry)
  let live ← liveSections cfg ps syms entry.id
  let patches ← approve cfg ps syms
  return {cfg, ps, syms, entry, live, patches}

end Flurry.Neo.Hydrate
