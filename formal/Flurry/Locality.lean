import Flurry.Semantics

/-! Exact locality on fault-free executions, including early stops. -/
namespace Flurry

variable {α β : Type}

abbrev Outcomes (α : Type) := Obs α → Prop
def support (xs : List (Obs α)) : Outcomes α := fun o => o ∈ xs
def Safe (X : Outcomes α) : Prop := ∀ o, X o → o.exit ≠ .stop .fault

structure Extends (f : Heap) (x y : Obs α) : Prop where
  exit : x.exit = y.exit
  heap : Splits x.heap f y.heap
  trace : x.trace = y.trace

/-- Both inclusions matter. An upper bound alone would lose reachability. -/
structure Matches (f : Heap) (X Y : Outcomes α) : Prop where
  forward : ∀ x, X x → ∃ y, Y y ∧ Extends f x y
  backward : ∀ y, Y y → ∃ x, X x ∧ Extends f x y

variable {f h t : Heap}

theorem Matches.safe {X Y : Outcomes α} (m : Matches f X Y) (s : Safe X) : Safe Y := by
  intro y hy
  obtain ⟨x, hx, e⟩ := m.backward _ hy
  rw [← e.exit]
  exact s x hx

private theorem singleton {x y : Obs α} (e : Extends f x y) :
    Matches f (support [x]) (support [y]) := by
  constructor <;> simp [support, e]

private theorem append {a b c d : List (Obs α)}
    (l : Matches f (support a) (support b)) (r : Matches f (support c) (support d)) :
    Matches f (support (a ++ c)) (support (b ++ d)) := by
  constructor
  · intro x hx
    rcases List.mem_append.mp hx with ha | hc
    · obtain ⟨y, hy, e⟩ := l.forward x ha
      exact ⟨y, List.mem_append_left _ hy, e⟩
    · obtain ⟨y, hy, e⟩ := r.forward x hc
      exact ⟨y, List.mem_append_right _ hy, e⟩
  · intro y hy
    rcases List.mem_append.mp hy with hb | hd
    · obtain ⟨x, hx, e⟩ := l.backward y hb
      exact ⟨x, List.mem_append_left _ hx, e⟩
    · obtain ⟨x, hx, e⟩ := r.backward y hd
      exact ⟨x, List.mem_append_right _ hx, e⟩

private theorem prepend {xs ys : List (Obs α)}
    (m : Matches f (support xs) (support ys)) (tr : List Event) :
    Matches f (support (xs.map (Obs.prepend tr))) (support (ys.map (Obs.prepend tr))) := by
  constructor
  · intro _ ho
    obtain ⟨x, hx, rfl⟩ := List.mem_map.mp ho
    obtain ⟨y, hy, e⟩ := m.forward x hx
    exact ⟨_, List.mem_map.mpr ⟨_, hy, rfl⟩, e.exit, e.heap, congrArg (tr ++ ·) e.trace⟩
  · intro _ ho
    obtain ⟨y, hy, rfl⟩ := List.mem_map.mp ho
    obtain ⟨x, hx, e⟩ := m.backward y hy
    exact ⟨_, List.mem_map.mpr ⟨_, hx, rfl⟩, e.exit, e.heap, congrArg (tr ++ ·) e.trace⟩

private theorem change_local (s : Splits h f t) (r : Ref) (op : Cell → Piece) (ev : Event)
    (ok : (change r op ev h).exit ≠ .stop .fault) :
    Extends f (change r op ev h) (change r op ev t) := by
  have j := s r.slot
  cases he : h r.slot <;> simp [change, he] at ok
  rename_i c
  rw [he] at j
  have pair : f r.slot = .empty ∧ t r.slot = .full c := by
    generalize f r.slot = b, t r.slot = u at j ⊢
    cases j
    exact ⟨rfl, rfl⟩
  have gen : c.generation = r.generation := by
    by_cases eq : c.generation = r.generation
    · exact eq
    · simp [eq] at ok
  simp [change, he, pair.2, gen]
  exact ⟨rfl, s.replace _ pair.1 _, rfl⟩

private theorem inspect_local (s : Splits h f t) (r : Ref)
    (ok : (inspect r h).exit ≠ .stop .fault) :
    Extends f (inspect r h) (inspect r t) := by
  have j := s r.slot
  unfold inspect at *
  generalize h r.slot = a, f r.slot = b, t r.slot = u at j ok ⊢
  cases j <;> simp at ok ⊢
  · cases a <;> simp at ok ⊢ <;> split <;> exact ⟨rfl, s, rfl⟩
  · split <;> exact ⟨rfl, s, rfl⟩

theorem Prim.locality (p : Prim α) (s : Splits h f t)
    (ok : (p.eval h).exit ≠ .stop .fault) : Extends f (p.eval h) (p.eval t) := by
  cases p with
  | read => exact inspect_local s _ ok
  | write | kill => exact change_local s _ _ _ ok
  | check | abort => exact ⟨rfl, s, rfl⟩

private theorem flatMap {xs ys : List (Obs α)} {g : Obs α → List (Obs β)}
    (m : Matches f (support xs) (support ys))
    (each : ∀ x y, x ∈ xs → Extends f x y → Matches f (support (g x)) (support (g y))) :
    Matches f (support (xs.flatMap g)) (support (ys.flatMap g)) := by
  constructor
  · intro a ha
    obtain ⟨x, hx, hax⟩ := List.mem_flatMap.mp ha
    obtain ⟨y, hy, e⟩ := m.forward _ hx
    obtain ⟨b, hb, eb⟩ := (each x y hx e).forward _ hax
    exact ⟨b, List.mem_flatMap.mpr ⟨_, hy, hb⟩, eb⟩
  · intro b hb
    obtain ⟨y, hy, hby⟩ := List.mem_flatMap.mp hb
    obtain ⟨x, hx, e⟩ := m.backward _ hy
    obtain ⟨a, ha, ea⟩ := (each x y hx e).backward _ hby
    exact ⟨a, List.mem_flatMap.mpr ⟨_, hx, ha⟩, ea⟩

theorem locality (c : Cmd α) (s : Splits h f t) (safe : Safe (support (run c h))) :
    Matches f (support (run c h)) (support (run c t)) := by
  induction c generalizing h t with
  | ret => exact singleton ⟨rfl, s, rfl⟩
  | step p => exact singleton (p.locality s (safe _ (List.mem_singleton_self _)))
  | choice l r il ir =>
    exact append (il s fun o ho => safe o (List.mem_append_left _ ho))
      (ir s fun o ho => safe o (List.mem_append_right _ ho))
  | bind c k ic ik =>
    have first : Safe (support (run c h)) := by
      rintro ⟨e, m, tr⟩ ho rfl
      exact safe _ (List.mem_flatMap.mpr ⟨_, ho, List.mem_singleton_self _⟩) rfl
    apply flatMap (ic s first)
    rintro ⟨e, m, tr⟩ ⟨e', m', tr'⟩ ho ⟨he, hs, ht⟩
    change e = e' at he
    change tr = tr' at ht
    subst e' tr'
    cases e with
    | stop => exact singleton ⟨rfl, hs, rfl⟩
    | ok x =>
      apply prepend
      apply ik x hs
      intro o hx
      exact safe (o.prepend tr) (List.mem_flatMap.mpr ⟨_, ho, List.mem_map.mpr ⟨_, hx, rfl⟩⟩)

end Flurry
