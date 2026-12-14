import Flurry.Rules

namespace Flurry.Examples

inductive AllocErr where
  | outOfMemory
  deriving DecidableEq, Repr

/-- An abstract custom allocator may deliver a new descriptor or fail.
    Its private state is outside this example. Only the caller's descriptor
    is modeled, and the commit writes it after success. -/
def prepare (new : Nat) : Cmd (Fallible AllocErr Nat) :=
  .choice (.ret (.value new)) (.ret (.error .outOfMemory))

def publish (r : Ref) (new : Nat) : Cmd (Fallible AllocErr Unit) :=
  propagate (prepare new) fun descriptor =>
    .bind (.step (.write r descriptor)) fun _ => .ret (.value ())

def published (i : Nat) (old : Cell) (new : Nat) : Post (Fallible AllocErr Unit) :=
  exactObs (.ok (.value ())) (single i (.full (old.write new))) [.write ⟨i, old.generation⟩]

def unchanged (i : Nat) (old : Cell) : Post (Fallible AllocErr Unit) :=
  exactObs (.ok (.error .outOfMemory)) (single i (.full old)) []

theorem strong_failure (i : Nat) (old : Cell) (new : Nat) :
    Triple (owns i (.full old)) (publish ⟨i, old.generation⟩ new)
      (published i old new ⊕ₒ unchanged i old) := by
  rintro _ rfl
  unfold published unchanged exactObs
  rw [split_atoms]
  simp [Safe, exec, support, publish, propagate, prepare, run, advance, Prim.eval,
    change, Obs.prepend, show single i (.full old) i = .full old by simp [single, put],
    put_single, must, may]

theorem publish_framed (i : Nat) (old : Cell) (new : Nat) (R : Assertion) :
    Triple (owns i (.full old) ∗ R) (publish ⟨i, old.generation⟩ new)
      (framed R (published i old new) ⊕ₒ framed R (unchanged i old)) :=
  consequence (frame (strong_failure i old new) R) (fun _ => id) (fun _ => frame_split)

/-- Default allocator identity has already been decided at instantiation.
    The same internal error becomes an abort and cannot escape in the row. -/
theorem default_delivery (new : Nat) :
    Triple emp (handleError (prepare new) fun _ => .step .abort)
      (exactObs (.ok new) empty [] ⊕ₒ exactObs (.stop .abort) empty [.abort]) := by
  rintro _ rfl
  unfold exactObs
  rw [split_atoms]
  simp [Safe, exec, support, handleError, prepare, run, advance, Prim.eval, Obs.prepend,
    must, may]

theorem missing_branch (v : Nat) :
    ¬ Triple emp (.ret v) (atom (fun o => o.exit = .ok v) ⊕ₒ
      atom (fun o => o.exit = .stop .abort)) := by
  intro t
  have p := (t _ rfl).2
  rw [split_atoms] at p
  simp [may, exec, support, run] at p

/-- A failed call skips the success continuation, then drops both live
    resources exactly once in reverse order. -/
theorem unwind_error (h : Heap) (a b : Nat) (x y : Cell) (sep : a ≠ b)
    (ha : h a = .full x) (hb : h b = .full y) (k : Nat → Cmd (Fallible AllocErr Unit)) :
    run (scope (propagate (.ret (.error .outOfMemory)) k)
      [.step (.kill ⟨a, x.generation⟩), .step (.kill ⟨b, y.generation⟩)]) h =
      [⟨.ok (.error .outOfMemory), put (put h b .empty) a .empty,
        [.kill ⟨b, y.generation⟩, .kill ⟨a, x.generation⟩]⟩] := by
  have still : put h b .empty a = .full x := by simp [put, sep, ha]
  simp [scope, propagate, run, advance, Prim.eval, change, hb, still, Obs.prepend]

theorem killed_read_faults (i : Nat) (x : Cell) :
    ¬ Triple (owns i (.full x))
      (.bind (.step (.kill ⟨i, x.generation⟩)) fun _ => .step (.read ⟨i, x.generation⟩))
      (fun _ => True) := by
  intro t
  have bad := (t _ rfl).1
  simp [Safe, exec, support, run, advance, Prim.eval, change, inspect, Obs.prepend,
    single, put] at bad

theorem repeated_request (r : Ref) (h : Heap) (c : Cell) (hr : h r.slot = .half c)
    (live : c.generation = r.generation) :
    run (install (.step (.read r)) fun n => .ret (n, n)) h =
      [⟨.ok (c.value, c.value), h, [.read r]⟩] := by
  simp [install, run, advance, Prim.eval, inspect, hr, live, Obs.prepend]

/-- Two matching cases. Only the first, evaluated on entry, permits the write.
    Re-evaluating after writing a new version would select the wrong case. -/
theorem entry_bound (i : Nat) (c : Cell) (v : Nat) :
    Contract (owns i (.full c)) (.step (.write ⟨i, c.generation⟩ v))
      (casesAt [
        fun h => (decide (h i = .full c), fun e => e = .write ⟨i, c.generation⟩),
        fun _ => (true, fun _ => False)] (fun _ => False))
      (fun _ => exactObs (.ok ()) (single i (.full (c.write v))) [.write ⟨i, c.generation⟩]) := by
  rintro _ rfl
  obtain ⟨s, p⟩ := write_rule i c v _ rfl
  refine ⟨s, ?_, p⟩
  intro o ho e he
  have eq := p.2 o ho
  subst o
  simpa [casesAt, single, put] using he

theorem nested_absence (α : Type) :
    (OptionalValue.present (.absent : OptionalValue α)) ≠ .absent := by
  intro e
  cases e

end Flurry.Examples
