import Flurry.Logic

namespace Flurry

variable {α : Type}

def exactObs (e : Exit α) (h : Heap) (tr : List Event) : Post α :=
  atom fun o => o = ⟨e, h, tr⟩

theorem singleton_rule {c : Cmd α} {h t : Heap} {e : Exit α} {tr : List Event}
    (runs : run c h = [⟨e, t, tr⟩]) (valid : e ≠ .stop .fault) :
    Triple (fun m => m = h) c (exactObs e t tr) := by
  rintro _ rfl
  simp [exec, runs, Safe, support, exactObs, atom, must, valid]

theorem put_single (i : Nat) (p q : Piece) :
    put (single i p) i q = single i q := by
  funext j
  by_cases e : j = i <;> simp [single, put, e]

theorem read_rule (i : Nat) (c : Cell) :
    Triple (owns i (.half c)) (.step (.read ⟨i, c.generation⟩))
      (exactObs (.ok c.value) (single i (.half c)) [.read ⟨i, c.generation⟩]) := by
  apply singleton_rule _ (by simp)
  simp [run, Prim.eval, inspect, single, put]

theorem write_rule (i : Nat) (c : Cell) (v : Nat) :
    Triple (owns i (.full c)) (.step (.write ⟨i, c.generation⟩ v))
      (exactObs (.ok ()) (single i (.full (c.write v))) [.write ⟨i, c.generation⟩]) := by
  apply singleton_rule _ (by simp)
  simp [run, Prim.eval, change, show single i (.full c) i = .full c by simp [single, put],
    put_single]

theorem kill_rule (i : Nat) (c : Cell) :
    Triple (owns i (.full c)) (.step (.kill ⟨i, c.generation⟩))
      (exactObs (.ok ()) empty [.kill ⟨i, c.generation⟩]) := by
  apply singleton_rule _ (by simp)
  have free : single i .empty = empty := by funext j; simp [single, put, empty]
  simp [run, Prim.eval, change, show single i (.full c) i = .full c by simp [single, put],
    put_single, free]

/-- Frame an exact local result into an ordinary spatial postcondition. -/
theorem frame_exact {P : Assertion} {c : Cmd α} {e : Exit α} {h : Heap} {tr}
    (proof : Triple P c (exactObs e h tr)) (R : Assertion) :
    Triple (P ∗ R) c (atom fun o =>
      o.exit = e ∧ ((fun m => m = h) ∗ R) o.heap ∧ o.trace = tr) := by
  apply consequence (frame proof R) (fun _ => id)
  rintro _ ⟨f, _, hr, ⟨⟨x, hx⟩, all⟩, m⟩
  obtain ⟨y, hy, _⟩ := m.forward x hx
  refine ⟨⟨y, hy⟩, ?_⟩
  intro o ho
  obtain ⟨a, ha, ext⟩ := m.backward o ho
  have eq := all a ha
  subst a
  exact ⟨ext.exit.symm, ⟨_, _, ext.heap, rfl, hr⟩, ext.trace.symm⟩

/-- A false memory precondition cannot be repaired by weakening the post. -/
theorem half_cannot_write (i : Nat) (c : Cell) (v : Nat) (Φ : Post Unit) :
    ¬ Triple (owns i (.half c)) (.step (.write ⟨i, c.generation⟩ v)) Φ := by
  intro t
  have bad := (t _ rfl).1
  simp [Safe, exec, support, run, Prim.eval, change, single, put] at bad

theorem stale_cannot_read (i : Nat) (c : Cell) (g : Nat) (stale : c.generation ≠ g)
    (Φ : Post Nat) : ¬ Triple (owns i (.full c)) (.step (.read ⟨i, g⟩)) Φ := by
  intro t
  have bad := (t _ rfl).1
  simp [Safe, exec, support, run, Prim.eval, inspect, single, put, stale] at bad

end Flurry
