import Flurry.Neo.Mach.Model

/-!
Validation of allocated instructions by symbolic replay. This uses the final
assignment and ordered edit lists. No invariant of the coloring heuristics
enters the checker. Equations can name both halves of the simulation state,
including the saved value *on function entry* and a recipe's denotation.

A transfer represents either an instruction (uses, kills and fresh definitions)
or a single successor occurrence (serialized copies and parallel phi bindings).
The outputs of the instruction are universally quantified. Rematerialization
requires an independent proof about the defining instruction's result.
-/
namespace Flurry.Neo.Allocation
open Mach

inductive Key where
  | v (id : Nat)
  | loc (l : PhysLoc)
  | entry (raw : Nat)
  | token (id : Nat)
  deriving DecidableEq, Repr

/-- Neo keeps full 30-bit literal IDs disjoint from 29-bit recipe IDs. -/
def place : PhysLoc → Key
  | .remat i => .token i
  | .recipe i => .token (0x40000000 + i)
  | l => .loc l

abbrev File (α : Type) := Key → α
abbrev Facts := List (Key × Key)
abbrev Move := PhysLoc × PhysLoc

def Models {α} (s : File α) (c : Facts) : Prop :=
  ∀ a b, (a, b) ∈ c → s a = s b

private def linked (c : Facts) (a b : Key) : Bool :=
  decide (a = b ∨ (a,b) ∈ c ∨ (b,a) ∈ c)

private theorem linked_sound {α} {s : File α} {c : Facts} {a b : Key}
    (h : Models s c) (ok : linked c a b = true) : s a = s b := by
  unfold linked at ok
  rcases of_decide_eq_true ok with eq | ab | ba
  · exact congrArg s eq
  · exact h a b ab
  · exact (h b a ba).symm

/-- One intermediate equality permits a saved or rematerialized duplicate.
    An incomplete set of facts can cause safe rejection. -/
def derives (c : Facts) (a b : Key) : Bool :=
  linked c a b || c.any fun p =>
    (linked c a p.1 && linked c p.1 b) || (linked c a p.2 && linked c p.2 b)

theorem derives_of_mem {c : Facts} {x y : Key} (h : (x,y) ∈ c) :
    derives c x y = true := by
  unfold derives
  apply Bool.or_eq_true_iff.mpr
  left
  unfold linked
  exact decide_eq_true (Or.inr (Or.inl h))

theorem derives_sound {α} {s : File α} {c : Facts} {a b : Key}
    (h : Models s c) (ok : derives c a b = true) : s a = s b := by
  simp only [derives, Bool.or_eq_true, List.any_eq_true, Bool.and_eq_true] at ok
  rcases ok with hab | ⟨p, _, hp | hp⟩
  · exact linked_sound h hab
  · exact (linked_sound h hp.1).trans (linked_sound h hp.2)
  · exact (linked_sound h hp.1).trans (linked_sound h hp.2)

inductive Origin where
  | old (k : Key)
  | result (id : Nat)
  | destroyed (l : PhysLoc)
  deriving DecidableEq, Repr

structure Results (α : Type) where
  value : Nat → α
  garbage : PhysLoc → α

def denote {α} (s : File α) (r : Results α) : Origin → α
  | .old k => s k
  | .result i => r.value i
  | .destroyed l => r.garbage l

def equalOrigin (c : Facts) : Origin → Origin → Bool
  | .old a, .old b => derives c a b
  | a, b => decide (a = b)

theorem equalOrigin_sound {α} {s : File α} {c : Facts} (r : Results α)
    (h : Models s c) {a b : Origin} (ok : equalOrigin c a b = true) :
    denote s r a = denote s r b := by
  cases a <;> cases b <;> simp only [equalOrigin] at ok
  · exact derives_sound h ok
  all_goals exact congrArg (denote s r) (of_decide_eq_true ok)

/-- Edits are ordered. Reading the old state for *every* copy would hide
    missing cycle-breaking scratch moves. Writes only affect writable cells. -/
def edit {α} (s : File α) (m : Move) : File α :=
  fun k => if k = .loc m.2 then s (place m.1) else s k

def edits {α} (s : File α) (ms : List Move) : File α := ms.foldl edit s

theorem edits_map {α β} (g : α → β) (s : File α) (ms : List Move) :
    edits (g ∘ s) ms = g ∘ edits s ms := by
  induction ms generalizing s with
  | nil => rfl
  | cons m ms ih =>
    have he : edit (g ∘ s) m = g ∘ edit s m := by
      funext k
      simp only [edit, Function.comp_apply]
      split <;> rfl
    change edits (edit (g ∘ s) m) ms = g ∘ edits (edit s m) ms
    rw [he, ih]

theorem edits_fixed {α} (s : File α) (ms : List Move) (k : Key)
    (frozen : ∀ l, k ≠ .loc l) : edits s ms k = s k := by
  induction ms generalizing s with
  | nil => rfl
  | cons m ms ih =>
    change edits (edit s m) ms k = _
    rw [ih]
    simp only [edit, ite_eq_right (frozen m.2)]

structure Transfer where
  pre : List Move := []
  uses : List (Nat × PhysLoc) := []
  kills : List PhysLoc := []
  defs : List (Nat × PhysLoc) := []
  post : List Move := []
  /-- (successor parameter, predecessor argument) pairs. -/
  phi : List (Nat × Nat) := []
  /-- (canonical vreg, literal or recipe token) pairs, only for new results. -/
  material : List (Nat × Nat) := []
  deriving Repr

/-- The semantics of a result need only justify tokens selected by the plan.
    Witnesses are required even for an output with no physical destination. -/
def Results.Valid {α} (r : Results α) (s : File α) (t : Transfer) : Prop :=
  ∀ v k, (v,k) ∈ t.material → r.value v = s (.token k)

def Transfer.newValue (t : Transfer) (v : Nat) : Origin :=
  match t.material.find? (fun p => decide (p.1 = v)) with
  | some p => .old (.token p.2)
  | none => .result v

theorem Transfer.newValue_correct {α} {t : Transfer} {s : File α} {r : Results α}
    (hr : r.Valid s t) (v : Nat) : denote s r (t.newValue v) = r.value v := by
  unfold newValue
  split
  · rename_i p found
    have hp : p ∈ t.material := List.mem_of_find?_eq_some found
    have matched := List.find?_some found
    have h : p.1 = v := of_decide_eq_true matched
    subst v
    exact (hr p.1 p.2 hp).symm
  · rfl

/-- Parallel definitions read no overwritten cell. Only explicitly named
    clobbers are invalidated. A definition wins over a call clobber. -/
def Transfer.body {α} (t : Transfer) (s : File α) (r : Results α) : File α
  | .v v =>
    match t.phi.find? (fun p => decide (p.1 = v)) with
    | some p => s (.v p.2)
    | none =>
      if t.defs.any (fun p => decide (p.1 = v)) then r.value v else s (.v v)
  | .loc l =>
    match t.defs.find? (fun p => decide (p.2 = l)) with
    | some p => r.value p.1
    | none => if t.kills.any (fun k => decide (k = l)) then r.garbage l else edits s t.pre (.loc l)
  | .entry p => s (.entry p)
  | .token k => s (.token k)

def Transfer.exec {α} (t : Transfer) (s : File α) (r : Results α) : File α :=
  edits (t.body s r) t.post

theorem Transfer.entry_fixed {α} (t : Transfer) (s : File α) (r : Results α) (p : Nat) :
    t.exec s r (.entry p) = s (.entry p) := by
  exact edits_fixed (t.body s r) t.post (.entry p) (by intro l he; cases he)

theorem Transfer.token_fixed {α} (t : Transfer) (s : File α) (r : Results α) (k : Nat) :
    t.exec s r (.token k) = s (.token k) := by
  exact edits_fixed (t.body s r) t.post (.token k) (by intro l he; cases he)

theorem Transfer.phi_value {α} {t : Transfer} (s : File α) (r : Results α)
    {v u : Nat} (h : t.phi.find? (fun p => decide (p.1 = v)) = some (v,u)) :
    t.exec s r (.v v) = s (.v u) := by
  unfold exec
  rw [edits_fixed _ _ (.v v) (by intro l he; cases he)]
  simp [body, h]

def Transfer.replay (t : Transfer) : File Origin :=
  t.exec Origin.old ⟨t.newValue, .destroyed⟩

theorem replay_correct {α} {t : Transfer} {s : File α} {r : Results α}
    (hr : r.Valid s t) : t.exec s r = denote s r ∘ t.replay := by
  have hpre : edits s t.pre = denote s r ∘ edits Origin.old t.pre :=
    edits_map (denote s r) Origin.old t.pre
  have hb : t.body s r = denote s r ∘ t.body Origin.old ⟨t.newValue, .destroyed⟩ := by
    funext k
    cases k with
    | v v =>
      simp only [Transfer.body, Function.comp_apply]
      split
      · rfl
      · split
        · exact (Transfer.newValue_correct hr v).symm
        · rfl
    | loc l =>
      simp only [Transfer.body, Function.comp_apply]
      split
      · exact (Transfer.newValue_correct hr _).symm
      · split
        · rfl
        · exact congrFun hpre (.loc l)
    | entry => rfl
    | token => rfl
  unfold Transfer.replay Transfer.exec
  rw [hb, edits_map]

def Transfer.vread {α} (t : Transfer) (s : File α) : List α :=
  t.uses.map fun p => s (.v p.1)

def Transfer.pread {α} (t : Transfer) (s : File α) : List α :=
  t.uses.map fun p => edits s t.pre (place p.2)

def Transfer.check (t : Transfer) (c d : Facts) : Bool :=
  (t.uses.all fun p => derives c (.v p.1) (edits id t.pre (place p.2))) &&
  (d.all fun p => equalOrigin c (t.replay p.1) (t.replay p.2))

theorem Transfer.reads {α} {s : File α} {t : Transfer} {c d : Facts}
    (hc : Models s c) (ok : t.check c d = true) : t.vread s = t.pread s := by
  have hu := (Bool.and_eq_true_iff.mp ok).1
  have hm : edits s t.pre = s ∘ edits id t.pre := edits_map s id t.pre
  unfold vread pread
  apply List.map_congr_left
  intro p hp
  rw [hm]
  exact derives_sound hc (List.all_eq_true.mp hu p hp)

theorem Transfer.preserves {α} {s : File α} {r : Results α} {t : Transfer} {c d : Facts}
    (hc : Models s c) (ok : t.check c d = true) (hr : r.Valid s t) :
    Models (t.exec s r) d := by
  have hd := (Bool.and_eq_true_iff.mp ok).2
  rw [replay_correct hr]
  intro a b h
  exact equalOrigin_sound r hc (List.all_eq_true.mp hd (a,b) h)

/-- A real scratch register breaks a two-cycle. The discarded scratch value
    may be arbitrary. These equalities hold for spills and reloads too. -/
theorem scratch_swap {α} (s : File α) (p q tmp : Nat)
    (pq : p ≠ q) (pt : p ≠ tmp) (qt : q ≠ tmp) :
    let out := edits s [(.reg p, .reg tmp), (.reg q, .reg p), (.reg tmp, .reg q)]
    out (.loc (.reg p)) = s (.loc (.reg q)) ∧
      out (.loc (.reg q)) = s (.loc (.reg p)) := by
  simp [edits, edit, place, pq, Ne.symm pt, qt]

theorem spill_reload {α} (s : File α) (p q slot : Nat) :
    edits s [(.reg p, .stack slot), (.stack slot, .reg q)] (.loc (.reg q)) =
      s (.loc (.reg p)) := by
  simp [edits, edit, place]

end Flurry.Neo.Allocation
