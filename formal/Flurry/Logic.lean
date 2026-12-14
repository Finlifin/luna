import Flurry.Locality

/-! The finite powerset instance of Outcome Logic. Heap splitting (∗) and
    splitting a set of reachable observations (⊕ₒ) are independent. -/
namespace Flurry

variable {α β : Type}

abbrev Post (α : Type) := Outcomes α → Prop

def must (q : Obs α → Prop) : Post α := fun X => ∀ o, X o → q o
def may (q : Obs α → Prop) : Post α := fun X => ∃ o, X o ∧ q o
def atom (q : Obs α → Prop) : Post α := fun X => (∃ o, X o) ∧ must q X

def splitPost (Φ Ψ : Post α) : Post α := fun X =>
  ∃ A B, (∀ o, X o ↔ A o ∨ B o) ∧ Φ A ∧ Ψ B

infixr:55 " ⊕ₒ " => splitPost

/-- Exact coverage plus two witnesses. The subsets may overlap. -/
theorem split_atoms (p q : Obs α → Prop) (X : Outcomes α) :
    (atom p ⊕ₒ atom q) X ↔ must (fun o => p o ∨ q o) X ∧ may p X ∧ may q X := by
  constructor
  · rintro ⟨A, B, cover, ⟨⟨a, ha⟩, hp⟩, ⟨⟨b, hb⟩, hq⟩⟩
    exact ⟨fun o ho => ((cover o).mp ho).imp (hp o) (hq o),
      ⟨a, (cover a).mpr (.inl ha), hp a ha⟩, ⟨b, (cover b).mpr (.inr hb), hq b hb⟩⟩
  · rintro ⟨all, l, r⟩
    refine ⟨fun o => X o ∧ p o, fun o => X o ∧ q o, ?_, ⟨l, fun _ h => h.2⟩,
      ⟨r, fun _ h => h.2⟩⟩
    intro o
    exact ⟨fun ho => (all o ho).imp (And.intro ho) (And.intro ho),
      fun h => h.elim And.left And.left⟩

def exec (c : Cmd α) (h : Heap) : Outcomes α := support (run c h)

/-- A contract at each concrete entry snapshot. Safety excludes invalid
    accesses even when the client postcondition is unconstrained. -/
def Triple (P : Assertion) (c : Cmd α) (Φ : Post α) : Prop :=
  ∀ h, P h → Safe (exec c h) ∧ Φ (exec c h)

variable {P Q R : Assertion} {c d : Cmd α} {Φ Ψ : Post α}

theorem consequence (t : Triple P c Φ) (pre : ∀ h, Q h → P h)
    (post : ∀ X, Φ X → Ψ X) : Triple Q c Ψ :=
  fun h hq => ⟨(t h (pre h hq)).1, post _ (t h (pre h hq)).2⟩

theorem choice (l : Triple P c Φ) (r : Triple P d Ψ) :
    Triple P (.choice c d) (Φ ⊕ₒ Ψ) := by
  intro h hp
  obtain ⟨sl, pl⟩ := l h hp
  obtain ⟨sr, pr⟩ := r h hp
  exact ⟨fun o ho => (List.mem_append.mp ho).elim (sl o) (sr o),
    exec c h, exec d h, fun _ => List.mem_append, pl, pr⟩

/-- Push the entire intermediate outcome through a continuation. -/
def thenPost (k : α → Cmd β) (Ψ : Post β) : Post α := fun X =>
  let Y := fun o => ∃ a, X a ∧ o ∈ advance (fun x => run (k x)) a
  Safe Y ∧ Ψ Y

theorem seq {k : α → Cmd β} {post : Post β}
    (first : Triple P c Φ) (next : ∀ X, Φ X → thenPost k post X) :
    Triple P (.bind c k) post := by
  intro h hp
  have eq : exec (.bind c k) h =
      fun o => ∃ a, exec c h a ∧ o ∈ advance (fun x => run (k x)) a :=
    funext fun _ => propext List.mem_flatMap
  rw [eq]
  exact next _ (first h hp).2

/-- The same portion is preserved for every branch from this entry. -/
def framed (R : Assertion) (Φ : Post α) : Post α :=
  fun Y => ∃ f X, R f ∧ Φ X ∧ Matches f X Y

theorem frame (t : Triple P c Φ) (R : Assertion) :
    Triple (P ∗ R) c (framed R Φ) := by
  rintro _ ⟨h, f, s, hp, hr⟩
  obtain ⟨safe, post⟩ := t h hp
  have m := locality c s safe
  exact ⟨m.safe safe, f, _, hr, post, m⟩

/-- Framing a split preserves both witnesses and coverage. -/
theorem frame_split {Y : Outcomes α} (p : framed R (Φ ⊕ₒ Ψ) Y) :
    (framed R Φ ⊕ₒ framed R Ψ) Y := by
  obtain ⟨f, X, hr, ⟨A, B, cover, pa, pb⟩, m⟩ := p
  let lift := fun (Z : Outcomes α) y => Y y ∧ ∃ x, Z x ∧ Extends f x y
  have liftMatch (Z : Outcomes α) (sub : ∀ x, Z x → X x) : Matches f Z (lift Z) := by
    constructor
    · intro x hx
      obtain ⟨y, hy, e⟩ := m.forward x (sub _ hx)
      exact ⟨y, ⟨hy, x, hx, e⟩, e⟩
    · exact fun _ hy => hy.2
  refine ⟨lift A, lift B, ?_, ⟨f, A, hr, pa, liftMatch A fun x hx => (cover x).mpr (.inl hx)⟩,
    ⟨f, B, hr, pb, liftMatch B fun x hx => (cover x).mpr (.inr hx)⟩⟩
  intro y
  constructor
  · intro hy
    obtain ⟨x, hx, e⟩ := m.backward y hy
    exact ((cover x).mp hx).imp (fun a => ⟨hy, x, a, e⟩) (fun b => ⟨hy, x, b, e⟩)
  · exact fun h => h.elim And.left And.left

/-- Entry-selected footprint bounds include every recorded cleanup action. -/
def within (allowed : Event → Prop) : Post α :=
  must fun o => ∀ ev, ev ∈ o.trace → allowed ev

def casesAt (arms : List (Heap → Bool × (Event → Prop))) (fallback : Event → Prop)
    (entry : Heap) : Event → Prop :=
  match arms with
  | [] => fallback
  | arm :: rest =>
    let (test, allowed) := arm entry
    if test then allowed else casesAt rest fallback entry

/-- Entry conditions select the footprint once. Guarantees may compare
    each final observation with the unmodified entry snapshot. -/
def Contract (P : Assertion) (c : Cmd α) (bound : Heap → Event → Prop)
    (post : Heap → Post α) : Prop :=
  ∀ h, P h → Safe (exec c h) ∧ within (bound h) (exec c h) ∧ post h (exec c h)

theorem frame_within {allowed : Event → Prop} {X : Outcomes α}
    (p : framed R (within allowed) X) : within allowed X := by
  obtain ⟨_, _, _, h, m⟩ := p
  intro o ho ev he
  obtain ⟨x, hx, e⟩ := m.backward _ ho
  exact h x hx ev (e.trace.symm ▸ he)

end Flurry
