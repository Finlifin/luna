import Flurry.Gradual
import Flurry.Rules

/-! Checked reads of a live scalar slice. Indices count logical slots.
    Physical offsets and overflow obligations precede this abstraction. -/
namespace Flurry

structure Slice where
  base : Nat
  generation : Nat
  size : Nat

def Slice.refAt (s : Slice) (i : Nat) : Ref := ⟨s.base + i, s.generation⟩

/-- No uniqueness or separation follows from the address expression.
    This assertion explicitly supplies a readable, current cell at each index. -/
def Slice.live (s : Slice) (data : Nat → Nat) : Assertion := fun h =>
  ∀ i, i < s.size → ∃ c : Cell, c.generation = s.generation ∧ c.value = data i ∧
    (h (s.base + i) = .half c ∨ h (s.base + i) = .full c)

theorem Slice.load {s : Slice} {data : Nat → Nat} {h : Heap} (live : s.live data h)
    {i : Nat} (bound : i < s.size) :
    inspect (s.refAt i) h = ⟨.ok (data i), h, [.read (s.refAt i)]⟩ := by
  obtain ⟨c, gen, value, half | full⟩ := live i bound
  · simp [inspect, refAt, half, gen, value]
  · simp [inspect, refAt, full, gen, value]

def bounds (n : Nat) (available : Bool) : Monitor (fun _ => True) (fun i => i < n) where
  test i := if available then (if i < n then .pass else .reject) else .lost
  pass := by
    intro i _ ok
    split at ok <;> simp_all
  reject := by
    intro i _ no
    split at no <;> simp_all

def debugBounds (n : Nat) (available : Bool) :
    Plan .debugAssumes (fun _ => True) (fun i => i < n) :=
  .residual (.inl rfl) (bounds n available)

theorem bounds_resolution (n : Nat) (available : Bool) :
    resolve .debugAssumes .unknown (some (bounds n available)) =
      .ready (debugBounds n available) := rfl

def checkedRead (s : Slice) (i : Nat) (available := true) : Cmd Nat :=
  protect (debugBounds s.size available) "in_bounds" i (.step (.read (s.refAt i)))

theorem checked_read_safe (s : Slice) (i : Nat) (available : Bool)
    (data : Nat → Nat) (h : Heap) (live : s.live data h) :
    Triple (fun t => t = h) (checkedRead s i available)
      (must (guardedPost "in_bounds" (i < s.size) h
        (fun o => o = ⟨.ok (data i), h, [.read (s.refAt i)]⟩))) := by
  apply gradual_sound _ _ _ trivial
  intro ok
  simp [vc, Prim.eval, Slice.load live ok]

theorem lost_evidence (s : Slice) (i : Nat) (h : Heap) :
    run (checkedRead s i false) h =
      [⟨.stop (.failed "in_bounds"), h, [.check "in_bounds" .lost]⟩] :=
  protect_stop (m := bounds s.size false) (x := i) (allowed := Or.inl rfl)
    (by simp [bounds]) _ _ _

/-- Both the read and the named failure must be witnessed. The input
    choice is external, not a nondeterministic interpretation of an if. -/
theorem checked_read_split (s : Slice) (data : Nat → Nat) (nonempty : 0 < s.size) :
    Triple (s.live data) (.choice (checkedRead s 0) (checkedRead s s.size))
      (atom (fun o => o.exit = .ok (data 0) ∧
        o.trace = [.check "in_bounds" .pass, .read (s.refAt 0)]) ⊕ₒ
       atom (fun o => o.exit = .stop (.failed "in_bounds") ∧
        o.trace = [.check "in_bounds" .reject])) := by
  rw [vc_split]
  intro h live
  simp [checkedRead, protect, debugBounds, bounds, nonempty, vc, Demand.branch, Prim.eval,
    Slice.load live nonempty, Obs.prepend]

/-- Erasing an unproved debug assumes would run an invalid read. -/
theorem unguarded_empty_slice (base gen : Nat) :
    let s : Slice := ⟨base, gen, 0⟩
    run (checkedRead s 0) empty =
      [⟨.stop (.failed "in_bounds"), empty, [.check "in_bounds" .reject]⟩] ∧
    ¬ Triple emp (.step (.read (s.refAt 0))) (fun _ => True) := by
  dsimp only
  constructor
  · rfl
  · intro t
    have invalid := (t _ rfl).1
    simp [Safe, exec, support, run, Prim.eval, inspect, empty] at invalid

/-- Knowing a numerical bound grants no permission to read. -/
theorem absent_permission (s : Slice) (nonempty : 0 < s.size) :
    ¬ Triple emp (checkedRead s 0) (fun _ => True) := by
  intro t
  have invalid := (t _ rfl).1
  simp [Safe, exec, support, checkedRead, protect, debugBounds, bounds, nonempty, run,
    advance, Prim.eval, inspect, empty, Obs.prepend] at invalid

end Flurry
