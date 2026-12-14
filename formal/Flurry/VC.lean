import Flurry.Logic

/-! Verification conditions for both universal bounds and witnesses.
    Structural recursion avoids building the interpreter's outcome lists. -/
namespace Flurry

inductive Demand where
  | all
  | witness

def Demand.branch : Demand → Prop → Prop → Prop
  | .all, p, q => p ∧ q
  | .witness, p, q => p ∨ q

def Demand.holds {α : Type} : Demand → Outcomes α → Post α
  | .all => must
  | .witness => may

def vc {α : Type} (d : Demand) : Cmd α → Heap → Outcomes α → Prop
  | .ret v, h, q => q ⟨.ok v, h, []⟩
  | .step p, h, q => q (p.eval h)
  | .choice l r, h, q => d.branch (vc d l h q) (vc d r h q)
  | .bind c k, h, q =>
    vc d c h fun o =>
      match o.exit with
      | .stop s => q ⟨.stop s, o.heap, o.trace⟩
      | .ok v => vc d (k v) o.heap (fun y => q (y.prepend o.trace))

variable {α β : Type}

private theorem vc_advance (d : Demand) (k : α → Cmd β) (q : Outcomes β)
    (ih : ∀ x h p, vc d (k x) h p ↔ d.holds p (exec (k x) h)) (o : Obs α) :
    (match o.exit with
      | .stop s => q ⟨.stop s, o.heap, o.trace⟩
      | .ok v => vc d (k v) o.heap (fun y => q (y.prepend o.trace))) ↔
      d.holds q (support (advance (fun x => run (k x)) o)) := by
  rcases o with ⟨e, m, es⟩
  cases e <;> cases d <;> simp [ih, advance, Demand.holds, must, may, exec, support]
  constructor
  · rintro ⟨o, ho, p⟩
    exact ⟨_, ⟨o, ho, rfl⟩, p⟩
  · rintro ⟨_, ⟨o, ho, rfl⟩, p⟩
    exact ⟨o, ho, p⟩

theorem vc_correct (d : Demand) (c : Cmd α) (h : Heap) (q : Outcomes α) :
    vc d c h q ↔ d.holds q (exec c h) := by
  induction c generalizing h with
  | ret | step => cases d <;> simp [vc, Demand.holds, must, may, exec, support, run]
  | choice l r il ir =>
    rw [vc, il, ir]
    cases d <;> simp [Demand.branch, Demand.holds, must, may, exec, support, run]
    · exact ⟨fun ⟨a, b⟩ o p => p.elim (a o) (b o),
        fun p => ⟨fun o a => p o (.inl a), fun o b => p o (.inr b)⟩⟩
    · constructor
      · rintro (⟨o, a, p⟩ | ⟨o, b, p⟩)
        · exact ⟨o, .inl a, p⟩
        · exact ⟨o, .inr b, p⟩
      · rintro ⟨o, a | b, p⟩
        · exact .inl ⟨o, a, p⟩
        · exact .inr ⟨o, b, p⟩
  | bind c k ic ik =>
    rw [vc, ic]
    have eq := funext fun o => propext (vc_advance d k q ik o)
    rw [eq]
    cases d <;> simp only [Demand.holds, must, may, exec, support, run, List.mem_flatMap]
    · constructor
      · rintro p y ⟨x, hx, hy⟩
        exact p x hx y hy
      · exact fun p x hx y hy => p y ⟨x, hx, hy⟩
    · constructor
      · rintro ⟨x, hx, y, hy, p⟩
        exact ⟨y, ⟨x, hx, hy⟩, p⟩
      · rintro ⟨y, ⟨x, hx, hy⟩, p⟩
        exact ⟨x, hx, y, hy, p⟩

theorem vc_must (P : Assertion) (c : Cmd α) (q : Outcomes α) :
    Triple P c (must q) ↔
      ∀ h, P h → vc .all c h (fun o => o.exit ≠ .stop .fault ∧ q o) := by
  simp only [Triple, vc_correct, Demand.holds, must, Safe, forall_and]

theorem vc_split (P : Assertion) (c : Cmd α) (p q : Outcomes α) :
    Triple P c (atom p ⊕ₒ atom q) ↔
      ∀ h, P h →
        vc .all c h (fun o => o.exit ≠ .stop .fault ∧ (p o ∨ q o)) ∧
        vc .witness c h p ∧ vc .witness c h q := by
  simp only [Triple, split_atoms, vc_correct, Demand.holds, must, Safe, forall_and, and_assoc]

end Flurry
