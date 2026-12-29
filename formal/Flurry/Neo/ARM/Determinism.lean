import Flurry.Neo.ARM.Whole

namespace Flurry.Neo.ARM

variable {bytes : List Nat} {entry : Nat}
variable {s t u : State} {a b : Trace}

theorem step_unique (left : (machine bytes entry).step s a t)
    (right : (machine bytes entry).step s b u) : a = b ∧ t = u :=
  Prod.mk.inj (Option.some.inj (left.symm.trans right))

theorem cannot_step_after_exit (halt : s.done ≠ none)
    (e : (machine bytes entry).step s a t) : False := by
  change step bytes s = some (a,t) at e
  cases hd : s.done with
  | none => exact halt hd
  | some x => simp [step, hd] at e

theorem path_unique (left : (machine bytes entry).Path s a t)
    (right : (machine bytes entry).Path s b u)
    (stopL : t.done ≠ none) (stopR : u.done ≠ none) : a = b ∧ t = u := by
  revert right stopL stopR
  induction left generalizing b u with
  | nil =>
    intro right stopL _
    cases right with
    | nil => exact ⟨rfl,rfl⟩
    | next e _ => exact False.elim (cannot_step_after_exit stopL e)
  | next l _ ih =>
    intro right stopL stopR
    cases right with
    | nil => exact False.elim (cannot_step_after_exit stopR l)
    | next r tail =>
      obtain ⟨rfl,rfl⟩ := step_unique l r
      obtain ⟨rfl,rfl⟩ := ih tail stopL stopR
      exact ⟨rfl,rfl⟩

theorem returns_unique {input : Input} {o q : Outcome}
    (left : (machine bytes entry).Returns input o)
    (right : (machine bytes entry).Returns input q) : o = q := by
  obtain ⟨t, ⟨s, hs, p⟩, et, mt⟩ := left
  obtain ⟨u, ⟨s', hs', p'⟩, eu, mu⟩ := right
  have init : s = s' := Option.some.inj (hs.symm.trans hs')
  subst s'
  obtain ⟨tr,rfl⟩ := path_unique p p' (by simp [et]) (by simp [eu])
  have eqExit := Option.some.inj (et.symm.trans eu)
  have eqMem := mt.symm.trans mu
  change Outcome.mk o.exit o.mem o.trace = Outcome.mk q.exit q.mem q.trace
  rw [tr, eqExit, eqMem]

/-- For this leaf the observations of every terminating byte execution
are admitted by the allocated Mach function, including final heap and
ordered event trace. -/
theorem addLeaf_preserves {x y : Nat} (hx : x < 2^64) (hy : y < 2^64) (mem : Memory)
    (assembled : emitLeaf addLeaf = some bytes) {o : Outcome}
    (observed : (machine bytes 0).Returns
      { args := [.bits 64 x, .bits 64 y], mem := mem } o) :
    (Mach.machine addLeaf).Returns { args := [.bits 64 x, .bits 64 y], mem := mem } o := by
  obtain ⟨source, bs, h, target⟩ := addLeaf_both x y hx hy mem
  have same := Option.some.inj (h.symm.trans assembled)
  subst bs
  rw [returns_unique observed target]
  exact source

end Flurry.Neo.ARM
