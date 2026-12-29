import Flurry.Neo.Runtime.Stack

/-!
Rechecking a closure bound from pipeline/src/facts.fl. The producer may
share DFS memo entries, but the checker verifies each finite certificate
by inspecting the actual edges. A strict rank prevents a zero-frame cycle
from passing. Unknown external calls and dynamic calls cannot be certified.
-/
namespace Flurry.Neo.Runtime.Bounds

inductive Edge where
  | direct (callee : Nat)
  | suspend (argsRetBytes : Nat)
  | dropOnHost
  deriving DecidableEq, Repr

structure Facts where
  frameBytes : Nat
  edges : List Edge
  dynamic : Bool := false
  unboundedExtern : Bool := false
  exactMachine : Bool := true
  deriving DecidableEq, Repr

/-- Effect sites contribute at most one truncation and one cleanup
edge in driver/src/native_rt.fl. Direct callees include runtime CGUs. -/
def summarize (frame : Nat) (imports : List Nat) (suspends drops : Nat)
    (dynamicCall externCall : Bool) : Facts :=
  {frameBytes := frame, dynamic := dynamicCall, unboundedExtern := externCall
   edges := imports.map Edge.direct ++
     (if suspends = 0 then [] else [.suspend 32]) ++
     (if drops = 0 then [] else [.dropOnHost])}

def suspendCost (args : Nat) : Nat := ABI.roundUp (64 + args + 32) 16

/-- A separate target-aware obligation keeps the abstract cost from
silently serving as a bound on a concrete AArch64 switch. -/
def enoughForSwitch (arch : Arch) (args : Nat) : Bool :=
  decide (switchBytes arch ≤ suspendCost args)

theorem truncation_budget :
    suspendCost 32 = 128 ∧ enoughForSwitch .x86_64 32 = true ∧
    enoughForSwitch .aarch64 32 = false := by decide

structure Entry where
  bytes : Nat
  rank : Nat
  exactMachine : Bool
  deriving DecidableEq, Repr

abbrev Graph := List Facts
abbrev Table := List (Option Entry)

def edgeOK (table : Table) (parent : Entry) (localBytes : Nat) : Edge → Bool
  | .dropOnHost => true
  | .suspend arg => decide (localBytes + suspendCost arg ≤ parent.bytes)
  | .direct v =>
    match table[v]? with
    | some (some child) =>
      decide (child.rank < parent.rank ∧ localBytes + child.bytes ≤ parent.bytes ∧
        (parent.exactMachine = true → child.exactMachine = true))
    | _ => false

def nodeOK (table : Table) (f : Facts) (c : Entry) : Bool :=
  decide (f.dynamic = false ∧ f.unboundedExtern = false ∧
    f.frameBytes ≤ c.bytes ∧ c.bytes < 2^32 ∧
    (c.exactMachine = true → f.exactMachine = true)) &&
  f.edges.all (edgeOK table c f.frameBytes)

def check (g : Graph) (table : Table) : Bool :=
  (List.range table.length).all fun i =>
    match table[i]?, g[i]? with
    | some (some c), some f => nodeOK table f c
    | some none, _ => true
    | _, _ => false

theorem checked_node {g : Graph} {table : Table} {u : Nat} {f : Facts} {c : Entry}
    (pass : check g table = true) (atNode : g[u]? = some f)
    (cert : table[u]? = some (some c)) :
    f.frameBytes ≤ c.bytes ∧ ∀ e ∈ f.edges, edgeOK table c f.frameBytes e = true := by
  obtain ⟨hu, _⟩ := List.getElem?_eq_some_iff.mp cert
  unfold check at pass
  have ok := List.all_eq_true.mp pass u (List.mem_range.mpr hu)
  simp only [cert, atNode] at ok
  simp only [nodeOK, Bool.and_eq_true, decide_eq_true_iff, List.all_eq_true] at ok
  exact ⟨ok.1.2.2.1, ok.2⟩

theorem checked_callee {table : Table} {c : Entry} {n v : Nat}
    (edge : edgeOK table c n (.direct v) = true) :
    ∃ d, table[v]? = some (some d) ∧ d.rank < c.rank ∧ n + d.bytes ≤ c.bytes := by
  cases hv : table[v]? with
  | none => simp [edgeOK, hv] at edge
  | some value =>
    cases value with
    | none => simp [edgeOK, hv] at edge
    | some d =>
      simp only [edgeOK, hv, decide_eq_true_iff] at edge
      exact ⟨d, rfl, edge.1, edge.2.1⟩

/-- An observation is a peak on one finite nested call path, in the
units of the solver. Cleanup on S0 adds no bytes to the observed S. -/
inductive Peak (g : Graph) : Nat → Nat → Prop where
  | here {u : Nat} {f : Facts} : g[u]? = some f → Peak g u f.frameBytes
  | suspend {u : Nat} {f : Facts} {args : Nat} : g[u]? = some f → Edge.suspend args ∈ f.edges →
      Peak g u (f.frameBytes + suspendCost args)
  | call {u : Nat} {f : Facts} {v n : Nat} : g[u]? = some f → Edge.direct v ∈ f.edges →
      Peak g v n → Peak g u (f.frameBytes + n)

theorem peak_bounded {g : Graph} {table : Table} {u n : Nat} {c : Entry}
    (pass : check g table = true) (cert : table[u]? = some (some c))
    (path : Peak g u n) : n ≤ c.bytes := by
  induction path generalizing c with
  | here h => exact (checked_node pass h cert).1
  | suspend h mem =>
    have hc := (checked_node pass h cert).2 _ mem
    exact of_decide_eq_true hc
  | call h mem _ ih =>
    obtain ⟨d, hd, _, le⟩ := checked_callee ((checked_node pass h cert).2 _ mem)
    have child := ih hd
    omega

inductive DirectPath (g : Graph) : Nat → Nat → Prop where
  | edge {u : Nat} {f : Facts} {v : Nat} : g[u]? = some f → Edge.direct v ∈ f.edges → DirectPath g u v
  | trans {u v w} : DirectPath g u v → DirectPath g v w → DirectPath g u w

theorem rank_decreases {g : Graph} {table : Table} {u v : Nat} {c : Entry}
    (pass : check g table = true) (cert : table[u]? = some (some c))
    (path : DirectPath g u v) :
    ∃ d, table[v]? = some (some d) ∧ d.rank < c.rank := by
  induction path generalizing c with
  | edge h mem =>
    obtain ⟨d, hd, lt, _⟩ := checked_callee ((checked_node pass h cert).2 _ mem)
    exact ⟨d, hd, lt⟩
  | trans _ _ left right =>
    obtain ⟨d, hd, lt⟩ := left cert
    obtain ⟨e, he, lt'⟩ := right hd
    exact ⟨e, he, Nat.lt_trans lt' lt⟩

theorem recursive_rejected {g : Graph} {table : Table} {u : Nat} {c : Entry}
    (pass : check g table = true) (cert : table[u]? = some (some c)) :
    ¬ DirectPath g u u := by
  intro path
  obtain ⟨d, hd, lt⟩ := rank_decreases pass cert path
  rw [cert] at hd
  cases hd
  exact Nat.lt_irrefl _ lt

/-- The validated capacity API composes with the certificate. Turning
a synthetic cap_start success into this stronger hypothesis requires
independent checking of the running headroom. -/
theorem on_lease {g : Graph} {table : Table} {u n : Nat} {c : Entry}
    {a : Arch} {l : Lease} {out : Nat} {certified : Bool}
    (pass : check g table = true) (cert : table[u]? = some (some c))
    (path : Peak g u n) (fits : helperOK a l c.bytes out certified = true) :
    l.base + n + callBytes a ≤ (place a l out).output := by
  have hn := peak_bounded pass cert path
  have hcap := (helper_separates fits).2
  omega

example : check [summarize 32 [1] 0 0 false false, summarize 16 [] 1 1 false false]
    [some ⟨176,1,true⟩, some ⟨144,0,true⟩] = true := by decide

example : check [summarize 0 [0] 0 0 false false] [some ⟨0,0,true⟩] = false := by decide

end Flurry.Neo.Runtime.Bounds
