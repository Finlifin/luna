import Flurry.Neo.Flow.Access
import Flurry.Neo.Memory.Access

/-!
Local load numbering and dead-store elimination on ordinary scalar accesses.
State tokens constrain eligibility. Byte separation is independently required
so a bad HO-DOSL annotation cannot justify a conflicting memory rewrite.

A window records evaluated operands of a path in one region. `decode`
accepts only operations whose memory projection is defined here. In particular,
`atomic_op`, volatile accesses, calls, foreign dialects, and nested control
must end the window, even when their state packet is empty.
-/
namespace Flurry.Neo.FlowOpt.Window

open Flow

structure Place where
  target : Ptr
  width : Nat
  alignment : Nat
  chain : Option Nat
  deriving Repr, DecidableEq

def Place.apart (p q : Place) : Bool :=
  decide (p.target.storage ≠ q.target.storage ∨
    q.target.offset + q.width ≤ p.target.offset ∨
    p.target.offset + p.width ≤ q.target.offset)

theorem Place.apart_symm {p q : Place} (h : p.apart q = true) : q.apart p = true := by
  simp only [apart, decide_eq_true_eq] at *
  omega

def Place.load (p : Place) (m : Memory) : Option Nat :=
  m.read p.target p.width p.alignment

def Place.store (p : Place) (v : Nat) (m : Memory) : Option Memory :=
  m.write p.target p.width p.alignment v

/-- `none` rejects the shape. `some none` indicates no chain. -/
def singleChain (n : Node) : Option (Option Nat) :=
  match n.stateIn, n.stateOut with
  | [], [] => some none
  | [i], [j] => if n.flags.stateful && i == j then some (some i) else none
  | [i], [] => if n.flags.stateful && n.op == .mem_load then some (some i) else none
  | _, _ => none

def shift (p : Ptr) (word : Nat) : Option Ptr :=
  if word < 2 ^ 32 then (displace p word).toOption else none

inductive Action where
  | read (p : Place)
  | write (p : Place) (value : Nat)
  deriving DecidableEq, Repr

def decode (e : Env) (n : Node) (alignment : Nat) : Option Action := do
  guard (!n.flags.volatile && !n.flags.dead && !n.flags.dialect &&
    n.flags.terminates && n.flags.noTrap && n.env == 0 && alignment == 1)
  let chain ← singleChain n
  let [disp, w] := n.aux | none
  guard (w == 1 || w == 2 || w == 4 || w == 8)
  let base :: rest := n.inputs | none
  let .ptr ptr ← e base | none
  let target ← shift ptr disp
  let p : Place := ⟨target, w, alignment, chain⟩
  match n.op, rest with
  | .mem_load, [] => if n.ty == 50 || n.ty == 51 then none else some (.read p)
  | .mem_store, [rhs] =>
    let .bits _ x ← e rhs | none
    some (.write p x)
  | _, _ => none

theorem volatile_rejected (e : Env) (n : Node) (a : Nat) (h : n.flags.volatile = true) :
    decode e n a = none := by
  simp [decode, h]

theorem conflicting_chain_rejected (n : Node) {i j : Nat}
    (hi : n.stateIn = [i]) (ho : n.stateOut = [j]) (hne : i ≠ j) :
    singleChain n = none := by
  simp [singleChain, hi, ho, hne]

/-- A read result is recorded even if it is unused by the final store.
This lets intervening address and data computations consume these results. -/
def run : List Action → Memory → Option (List Nat × Memory)
  | [], m => some ([], m)
  | .read p :: ws, m => do
    let x ← p.load m
    let (xs, m') ← run ws m
    some (x :: xs, m')
  | .write p v :: ws, m => do
    let m' ← p.store v m
    run ws m'

def Action.transparentToRead (p : Place) : Action → Bool
  | .read _ => true
  | .write q _ => p.apart q

def Action.transparentToWrite (p : Place) : Action → Bool
  | .read q | .write q _ => p.apart q

theorem load_preserved {p : Place} {ws : List Action} {m m' : Memory} {xs : List Nat}
    (safe : ws.all (Action.transparentToRead p) = true)
    (exec : run ws m = some (xs, m')) : p.load m' = p.load m := by
  induction ws generalizing m xs with
  | nil =>
    simp only [run, Option.some.injEq, Prod.mk.injEq] at exec
    rw [exec.2]
  | cons w ws ih =>
    simp only [List.all_cons, Bool.and_eq_true] at safe
    obtain ⟨here, rest⟩ := safe
    cases w with
    | read q =>
      rw [run] at exec
      cases h : q.load m with
      | none => simp [h] at exec
      | some x =>
        cases r : run ws m with
        | none => simp [h, r] at exec
        | some pair =>
          obtain ⟨ys, last⟩ := pair
          have eq : last = m' := by
            simp [h, r] at exec
            exact exec.2
          subst last
          exact ih rest r
    | write q v =>
      rw [run] at exec
      cases h : q.store v m with
      | none => simp [h] at exec
      | some mid =>
        have tail : run ws mid = some (xs, m') := by simpa [h] using exec
        rw [ih rest tail]
        change p.apart q = true at here
        simp only [Place.apart, decide_eq_true_eq] at here
        exact Memory.read_write_disjoint h here

/-- Reusing a dominating load after a bounded search preserves its value.
A failed window, including an uninitialized read, produces no witness. -/
theorem cse {p : Place} {ws : List Action} {m m' : Memory} {xs : List Nat} {x : Nat}
    (accepted : (decide (0 < ws.length ∧ ws.length ≤ 16) &&
      ws.all (Action.transparentToRead p)) = true)
    (first : p.load m = some x) (exec : run ws m = some (xs, m')) :
    p.load m' = some x :=
  (load_preserved (Bool.and_eq_true_iff.mp accepted).2 exec).trans first

/-- Forward a scalar store, retaining truncation of narrow payloads. -/
theorem forward {p : Place} {ws : List Action} {m mid last : Memory}
    {xs : List Nat} {v : Nat}
    (safe : ws.all (Action.transparentToRead p) = true)
    (first : p.store v m = some mid) (exec : run ws mid = some (xs, last)) :
    p.load last = some (v % 256 ^ p.width) :=
  (load_preserved safe exec).trans (Memory.read_write first)

open Memory

def Place.patch (p : Place) (v : Nat) (m : Memory) : Memory :=
  m.patch p.target p.width (little (v % 256 ^ p.width))

theorem store_as_patch {m m' : Memory} {p : Place} {v : Nat}
    (h : p.store v m = some m') : m' = p.patch v m := by
  unfold Place.store Memory.write at h
  exact (Memory.stored h).2

theorem canStore_patch (m : Memory) (p q : Place) (x : Nat) :
    (p.patch x m).canStore q.target q.width q.alignment =
      m.canStore q.target q.width q.alignment := by
  by_cases key : q.target.storage = p.target.storage
  · simp [canStore, writable, valid, covers, alive, Slot.mayWrite, Slot.clearFor,
          Place.patch, Memory.patch, key]
  · simp [canStore, writable, valid, covers, alive, Place.patch, patch_other m p.target q.target p.width _ key]

private theorem put_shadow (m : Memory) (base : Nat) (a b : Slot) :
    (m.put base a).put base b = m.put base b := by
  unfold Memory.put
  apply congrArg (fun slots => { m with slots := slots })
  funext i
  by_cases hi : i = base <;> simp [hi]

theorem patch_shadow (p : Place) (x y : Nat) (m : Memory) :
    p.patch y (p.patch x m) = p.patch y m := by
  have overwrite : ∀ (old a b : Bytes) (i len : Nat),
      replace (replace old i len a) i len b = replace old i len b := by
    intro old a b i len
    funext j
    unfold replace
    by_cases inSpan : i ≤ j ∧ j < i + len <;> simp only [inSpan, if_true, if_false]
  simp only [Place.patch, Memory.patch, put_here, overwrite, put_shadow]

theorem patch_commute {p q : Place} (x y : Nat) (m : Memory)
    (sep : p.apart q = true) :
    q.patch y (p.patch x m) = p.patch x (q.patch y m) := by
  simp only [Place.apart, decide_eq_true_eq] at sep
  by_cases key : p.target.storage = q.target.storage
  · have apart := Or.symm (sep.resolve_left (not_not_intro key))
    simp only [Place.patch, Memory.patch, key, put_here, put_shadow,
      replace_commute _ _ _ _ _ _ _ apart]
  · simp only [Place.patch, Memory.patch, put_other m _ _ _ key,
        put_other m _ _ _ (Ne.symm key)]
    unfold Memory.put
    apply congrArg (fun slots => { m with slots := slots })
    funext i
    by_cases hi : i = p.target.storage
    · simp [hi, key]
    · simp [hi]

theorem write_through_patch {p q : Place} (x y : Nat) (m : Memory)
    (sep : p.apart q = true) :
    q.store y (p.patch x m) = (q.store y m).map (p.patch x) := by
  unfold Place.store Memory.write storeBytes
  rw [canStore_patch]
  split
  · exact congrArg some (patch_commute x y m sep)
  · rfl

theorem read_through_patch {p q : Place} (x : Nat) (m : Memory)
    (sep : p.apart q = true) :
    q.load (p.patch x m) = q.load m := by
  have sep' := Place.apart_symm sep
  simp only [Place.apart, decide_eq_true_eq] at sep'
  exact read_patch_disjoint _ _ _ _ _ _ _ sep'

/-- A pending store can move across the entire accepted window. Reads of
independent fields still return their original results. Invalid operations
remain invalid on either side. -/
theorem run_through_patch {p : Place} {ws : List Action} (x : Nat) (m : Memory)
    (safe : ws.all (Action.transparentToWrite p) = true) :
    run ws (p.patch x m) =
      (run ws m).map (fun r => (r.1, p.patch x r.2)) := by
  induction ws generalizing m with
  | nil => rfl
  | cons w ws ih =>
    simp only [List.all_cons, Bool.and_eq_true] at safe
    cases w with
    | read q =>
      rw [run, run, read_through_patch x m (show p.apart q = true from safe.1),
        ih m safe.2]
      cases q.load m <;> cases run ws m <;> rfl
    | write q y =>
      rw [run, run, write_through_patch x y m (show p.apart q = true from safe.1)]
      cases q.store y m with
      | none => rfl
      | some mid => exact ih mid safe.2

def finish (ws : List Action) (p : Place) (y : Nat) (m : Memory) :
    Option (List Nat × Memory) := do
  let (observations, mid) ← run ws m
  let last ← p.store y mid
  some (observations, last)

theorem overwrite_result (p : Place) (x y : Nat) (m : Memory) :
    p.store y (p.patch x m) = p.store y m := by
  unfold Place.store Memory.write storeBytes
  rw [canStore_patch]
  split
  · exact congrArg some (patch_shadow p x y m)
  · rfl

/-- Erasure requires evidence that the first store can execute. Dropping
a trapping store merely because its value is dead would be incorrect. -/
theorem eliminate_dead_store {p : Place} {ws : List Action}
    {m mid : Memory} {x : Nat} (y : Nat)
    (first : p.store x m = some mid)
    (safe : ws.all (Action.transparentToWrite p) = true) :
    finish ws p y mid = finish ws p y m := by
  rw [store_as_patch first]
  unfold finish
  rw [run_through_patch x m safe]
  cases run ws m with
  | none => rfl
  | some r =>
    obtain ⟨xs, tail⟩ := r
    simp [overwrite_result]

/-- Compare the entire location, including its generation and chain.
Matching the address bits alone is insufficient across reclamation. -/
def dseCheck (first last : Action) (middle : List Action) : Bool :=
  match first, last with
  | .write p _, .write q _ => decide (p = q) && middle.all (Action.transparentToWrite p)
  | _, _ => false

theorem dseCheck_sound {p q : Place} {ws : List Action} {m mid : Memory} {x y : Nat}
    (ok : dseCheck (.write p x) (.write q y) ws = true)
    (first : p.store x m = some mid) :
    finish ws q y mid = finish ws q y m := by
  simp only [dseCheck, Bool.and_eq_true, decide_eq_true_eq] at ok
  obtain ⟨rfl, safe⟩ := ok
  exact eliminate_dead_store y first safe


/-- Replacing an ordinary load by a cached scalar changes neither heap
nor trace. Volatile and typed pointer loads have different conclusions. -/
theorem forwarded_action {p : Place} {ws : List Action} {m mid last : Memory}
    {xs : List Nat} {v : Nat}
    (safe : ws.all (Action.transparentToRead p) = true)
    (first : p.store v m = some mid) (exec : run ws mid = some (xs, last)) :
    Flow.load last p.target p.width p.alignment false false =
      .ok ⟨.bits (8*p.width) (v % 256^p.width), last, []⟩ := by
  have value := forward safe first exec
  unfold Place.load at value
  rw [Flow.load, value]
  rfl

theorem cse_action {p : Place} {ws : List Action} {m last : Memory}
    {xs : List Nat} {v : Nat}
    (accepted : (decide (0 < ws.length ∧ ws.length ≤ 16) &&
      ws.all (Action.transparentToRead p)) = true)
    (first : p.load m = some v) (exec : run ws m = some (xs, last)) :
    Flow.load last p.target p.width p.alignment false false =
      .ok ⟨.bits (8*p.width) v, last, []⟩ := by
  have value := cse accepted first exec
  unfold Place.load at value
  rw [Flow.load, value]
  rfl

theorem volatile_keeps_observation {p : Place} {m : Memory} {v : Nat}
    (first : p.load m = some v) :
    Flow.load m p.target p.width p.alignment true false =
      .ok ⟨.bits (8*p.width) v, m, [.volatileRead p.target p.width v]⟩ := by
  unfold Place.load at first
  rw [Flow.load, first]
  rfl

end Flurry.Neo.FlowOpt.Window
