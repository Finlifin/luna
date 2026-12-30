import Flurry.Neo.Flow.Pure
import Flurry.Neo.Flow.Verify

/-!
Checked constant propagation on scheduled rows. A witness contains a value,
never authority to disregard the opcode. The checker recomputes the operation
with the original auxiliary words. The whole suffix is reanalysed after an
opaque action, so even a foreign dialect that replaces all bindings is safe.
-/
namespace Flurry.Neo.FlowOpt.Constants

open Flow

/-- Unknown represents a predecessor which has not been executed. It does
not license replacing the value of a reachable but opaque definition. -/
inductive Fact where
  | unknown
  | literal (ty payload : Nat)
  | copy (source : Val)
  | overdefined
  deriving Repr, DecidableEq

def Fact.below (a b : Fact) : Prop :=
  a = .unknown ∨ a = b ∨ b = .overdefined

def Fact.join (a b : Fact) : Fact :=
  if a = .unknown then b
  else if b = .unknown then a
  else if a = b then a
  else .overdefined

theorem Fact.join_least (a b c : Fact) :
    (join a b).below c ↔ a.below c ∧ b.below c := by
  unfold join below
  grind

def Fact.holds (e : Env) (v : Val) : Fact → Prop
  | .unknown => False
  | .literal t d => e v = some (.bits (widthOf t) d)
  | .copy s => e v = e s
  | .overdefined => True

theorem Fact.weaken {e : Env} {v : Val} {a b : Fact}
    (ab : a.below b) (h : Fact.holds e v a) : Fact.holds e v b := by
  rcases ab with h' | h' | h'
  · subst a
    exact False.elim h
  · subst a
    exact h
  · subst b
    trivial

theorem Fact.merge {e : Env} {v : Val} {a b : Fact}
    (h : Fact.holds e v a ∨ Fact.holds e v b) :
    Fact.holds e v (join a b) := by
  have bounds := (join_least a b (join a b)).mp (Or.inr (Or.inl rfl))
  exact h.elim (weaken bounds.1) (weaken bounds.2)

/-- Sparse positive information. A missing entry does not require the
corresponding runtime variable to be unbound. -/
def Sound (k e : Env) : Prop := ∀ v x, k v = some x → e v = some x

def clear : Env := fun _ => none

theorem clear_sound (e : Env) : Sound clear e := by
  intro v x h
  contradiction

theorem Sound.bind {k e : Env} (h : Sound k e) (v : Val) (x : Value) :
    Sound (k.bind v x) (e.bind v x) := by
  intro y z hy
  by_cases same : y = v
  · simpa [same] using hy
  · rw [Env.bind_other _ _ _ _ same] at hy ⊢
    exact h y _ hy

theorem Sound.read {k e : Env} (h : Sound k e) {vs : List Val} {xs : List Value}
    (known : k.read vs = some xs) : e.read vs = some xs := by
  unfold Env.read at known ⊢
  induction vs generalizing xs with
  | nil => simpa using known
  | cons v vs ih =>
    cases hv : k v with
    | none => simp [List.mapM_cons, hv] at known
    | some x =>
      cases ht : vs.mapM k with
      | none => simp [List.mapM_cons, hv, ht] at known
      | some ys =>
        simpa [List.mapM_cons, h v x hv, ih (xs := ys) ht] using
          (show some (x :: ys) = some xs by simpa [List.mapM_cons, hv, ht] using known)

def arithmetic : Op → Bool
  | .const_int | .int_binary | .int_unary | .bool_logic
  | .bit_eq | .bit_index | .bit_slice | .bit_window | .bit_concat
  | .bit_update => true
  | _ => false

def eligible (n : Node) : Bool :=
  arithmetic n.op && !n.flags.volatile && !n.flags.dialect &&
    !n.flags.stateful && !n.flags.dead && n.flags.noTrap &&
    n.flags.terminates && n.flags.purity == 5 &&
    n.env == 0 && n.stateIn.isEmpty && n.stateOut.isEmpty &&
    (n.outputs.isEmpty || n.outputs == [n.ty]) &&
    [2, 14, 15, 16, 17, 19, 20, 21, 22, 24, 25, 35, 36, 37, 38].contains n.ty

def asLiteral (n : Node) (d : Nat) : Node :=
  { n with op := .const_int, packet := none, data := d }

def potential (n : Node) (k : Env) : Option Nat :=
  match k.read n.inputs with
  | none => none
  | some xs =>
    match evalPure n xs with
    | .ok (.bits w d) => if w = widthOf n.ty ∧ d < 2^w then some d else none
    | _ => none

theorem potential_evidence {n : Node} {k e : Env} {d : Nat}
    (valid : Sound k e) (h : potential n k = some d) :
    ∃ xs, e.read n.inputs = some xs ∧ evalPure n xs = .ok (.bits (widthOf n.ty) d) := by
  cases hr : k.read n.inputs with
  | none => simp [potential, hr] at h
  | some xs =>
    cases he : evalPure n xs with
    | error => simp [potential, hr, he] at h
    | ok x =>
      cases x with
      | bits w v =>
        simp only [potential, hr, he] at h
        split at h
        · rename_i check
          rw [check.1] at he
          cases h
          exact ⟨xs, valid.read hr, he⟩
        · contradiction
      | _ => simp [potential, hr, he] at h

theorem potential_sound {n : Node} {k e : Env} {d : Nat}
    (valid : Sound k e) (h : potential n k = some d) (i : Nat) :
    pureStep i n e = .ok (e.bind (.out i) (.bits (widthOf n.ty) d)) := by
  obtain ⟨xs, hr, he⟩ := potential_evidence valid h
  exact pureStep_bind i n e hr he

theorem literal_step (n : Node) (i d : Nat) (e : Env) :
    pureStep i (asLiteral n d) e =
      .ok (e.bind (.out i) (.bits (widthOf n.ty) d)) :=
  pureStep_bind i (asLiteral n d) e (xs := []) rfl rfl

abbrev Row := Nat × Node

/-- Recompute a successful constant expression, retaining its source
location, type and environment. Clearing facts on a failed fold also
prevents accidental reuse on a redefinition of a node inside a loop. -/
def visit (k : Env) (r : Row) : Row × Env :=
  if eligible r.2 then
    match potential r.2 k with
    | some d =>
      ((r.1, asLiteral r.2 d), k.bind (.out r.1) (.bits (widthOf r.2.ty) d))
    | none => (r, clear)
  else (r, clear)

def optimize (k : Env) : List Row → List Row
  | [] => []
  | r :: rows => (visit k r).1 :: optimize (visit k r).2 rows

theorem ids_preserved (k : Env) (rows : List Row) :
    (optimize k rows).map Prod.fst = rows.map Prod.fst := by
  induction rows generalizing k with
  | nil => rfl
  | cons r rows ih =>
    rw [optimize, List.map_cons, ih, List.map_cons]
    unfold visit
    split
    · split <;> rfl
    · rfl

theorem stateful_untouched {i : Nat} {n : Node} (k : Env)
    (h : n.flags.stateful = true ∨ n.flags.volatile = true ∨ n.flags.dialect = true) :
    visit k (i, n) = ((i, n), clear) := by
  rcases h with h | h | h <;> simp [visit, eligible, h]

/-- Preserve a full frame, including control state managed by the caller.
A barrier can replace the environment, touch memory or exit early. -/
structure Frame (σ : Type) where
  env : Env
  memory : Memory
  trace : Trace
  control : σ

inductive Result (σ : Type) where
  | more (s : Frame σ)
  | stop (exit : Exit) (s : Frame σ)

abbrev Barrier (σ : Type) := Row → Frame σ → Result σ

variable {σ : Type}

def step (barrier : Barrier σ) (r : Row) (s : Frame σ) : Result σ :=
  if eligible r.2 then
    match pureStep r.1 r.2 s.env with
    | .ok e => .more { s with env := e }
    | .error f => .stop (.trapped f) s
  else barrier r s

def run (barrier : Barrier σ) : List Row → Frame σ → Result σ
  | [], s => .more s
  | r :: rows, s =>
    match step barrier r s with
    | .more t => run barrier rows t
    | .stop x t => .stop x t

theorem literal_eligible {n : Node} (ok : eligible n = true) (d : Nat) :
    eligible (asLiteral n d) = true := by
  simp only [eligible, Bool.and_eq_true] at ok
  simp [eligible, asLiteral, arithmetic, Node.stateIn, Node.stateOut, Node.outputs] <;>
    simp_all

theorem visit_sound (barrier : Barrier σ) (r : Row) (s : Frame σ)
    {k : Env} (ok : Sound k s.env) :
    step barrier (visit k r).1 s = step barrier r s ∧
    ∀ t, step barrier r s = .more t → Sound (visit k r).2 t.env := by
  unfold visit
  split
  · rename_i eligibleRow
    cases h : potential r.2 k with
    | none => exact ⟨rfl, fun t _ => clear_sound t.env⟩
    | some d =>
      have source := potential_sound ok h r.1
      constructor
      · simp only [step, eligibleRow, literal_eligible eligibleRow,
          ite_true, literal_step, source]
      · intro t advanced
        simp only [step, eligibleRow, ite_true, source, Result.more.injEq] at advanced
        subst t
        exact ok.bind _ _
  · exact ⟨rfl, fun t _ => clear_sound t.env⟩

theorem optimize_sound (barrier : Barrier σ) (rows : List Row) (s : Frame σ)
    {k : Env} (ok : Sound k s.env) :
    run barrier (optimize k rows) s = run barrier rows s := by
  induction rows generalizing k s with
  | nil => rfl
  | cons r rows ih =>
    obtain ⟨same, next⟩ := visit_sound barrier r s ok
    rw [optimize, run, run, same]
    cases h : step barrier r s with
    | stop => rfl
    | more t => exact ih t (next t h)

def fetch (g : Graph) : List Nat → Option (List Row)
  | [] => some []
  | i :: ids => do
    let n ← g.node? i
    let rest ← fetch g ids
    some ((i, n) :: rest)

def schedule (g : Graph) (id : Nat) : Option (List Row) := do
  let r ← g.region? id
  fetch g r.nodes

def checkRegion (original output : Graph) (id : Nat) : Bool :=
  match schedule original id, schedule output id with
  | some src, some dst => decide (optimize clear src = dst)
  | _, _ => false

/-- Guard the unmodified structure and all region schedules. A missing
node cannot validate via two equal failures of the schedule reader. -/
def check (original output : Graph) : Bool :=
  original.valid && output.valid &&
  decide ({ output with nodes := original.nodes, epoch := original.epoch } = original) &&
  decide (output.nodes.length = original.nodes.length) &&
  (List.range original.regions.length).all (checkRegion original output)

def runRegion (barrier : Barrier σ) (g : Graph) (id : Nat) (s : Frame σ) :
    Option (Result σ) := (schedule g id).map (fun rows => run barrier rows s)

theorem check_sound {original output : Graph} (accepted : check original output = true)
    (barrier : Barrier σ) (s : Frame σ) {id : Nat} (valid : id < original.regions.length) :
    runRegion barrier output id s = runRegion barrier original id s := by
  have regions := (Bool.and_eq_true_iff.mp accepted).2
  have validId := List.all_eq_true.mp regions id (List.mem_range.mpr valid)
  unfold runRegion
  cases a : schedule original id with
  | none => simp [checkRegion, a] at validId
  | some src =>
    cases b : schedule output id with
    | none => simp [checkRegion, a, b] at validId
    | some dst =>
      simp only [checkRegion, a, b, decide_eq_true_eq] at validId
      subst dst
      exact congrArg some (optimize_sound barrier src s (clear_sound _))

def install (g : Graph) (rows : List Row) : Graph :=
  { g with nodes := rows.foldl (fun ns row => ns.set row.1 row.2) g.nodes }

def build (original : Graph) : List Nat → Graph → Option Graph
  | [], output => some output
  | i :: ids, output => do
    let rows ← schedule original i
    build original ids (install output (optimize clear rows))

/-- A transactional form. Checking all regions also detects conflicting
rewrites if a malformed input shares scheduled nodes across two regions. -/
def commit (original : Graph) : Graph :=
  match build original (List.range original.regions.length) original with
  | none => original
  | some out => if check original out then out else original

theorem commit_valid {original : Graph} (ok : original.valid = true) :
    (commit original).valid = true := by
  unfold commit
  split
  · exact ok
  · split
    · rename_i accepted
      simp only [check, Bool.and_eq_true] at accepted
      exact accepted.1.1.1.2
    · exact ok

theorem commit_sound (original : Graph) (barrier : Barrier σ) (s : Frame σ)
    {id : Nat} (valid : id < original.regions.length) :
    runRegion barrier (commit original) id s = runRegion barrier original id s := by
  unfold commit
  split
  · rfl
  · split
    · rename_i ok
      exact check_sound ok barrier s valid
    · rfl

end Flurry.Neo.FlowOpt.Constants
