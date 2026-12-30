import Flurry.Neo.Schedule.SemanticsCFG
import Flurry.Neo.Schedule.SemanticsPC

namespace Flurry.Neo.Schedule.Semantics

open Mach Machine

def residual (f : Func) (s : State) : List Inst :=
  match f.blocks[s.block]? with
  | none => []
  | some b => b.insts.drop s.pos

variable {f g : Func} {s t : State} {host : Host}

theorem residual_fetch (f : Func) (s : State) : (residual f s).head? = fetch f s := by
  cases h : f.blocks[s.block]? <;> simp [residual, fetch, h, List.head?_eq_getElem?]

theorem residual_tail (block : t.block = s.block) (pos : t.pos = s.pos + 1) :
    residual f t = (residual f s).tail := by
  unfold residual
  rw [block,pos]
  cases f.blocks[s.block]? with
  | none => rfl
  | some b => simp

theorem init_zero {input : Input} (h : init f input = some s) : s.pos = 0 := by
  simp [init, Option.bind_eq_some_iff] at h
  obtain ⟨_, _, _, _, _, h⟩ := h
  split at h
  · cases h; rfl
  · exact (bind_args h).1

theorem Certified.entry {p : Policy} (a : Certified p f g) (pos : s.pos = 0) :
    summary f (residual f s) = summary g (residual g s) := by
  cases e : f.blocks[s.block]? with
  | none => simp [residual,e,a.missing e,summary]
  | some b =>
    obtain ⟨d, h, _, _, _, same⟩ := a.paired e
    simpa [residual,e,h,pos] using same

/-- Silent steps through the current window strictly consume the target's
remaining block budget. A loop back-edge always synchronizes separately. -/
inductive Drain (host : Host) (f : Func) : State → State → Prop where
  | nil (s : State) : Drain host f s s
  | next {s t u : State} (step : (machineWith host f).step s [] t)
      (lt : (residual f t).length < (residual f s).length)
      (rest : Drain host f t u) : Drain host f s u

theorem Drain.path (d : Drain host f s t) : (machineWith host f).Path s [] t := by
  induction d with
  | nil => exact .nil _
  | next step _ _ ih => exact .next step ih

private theorem stuck_of_no_step (live : s.exit = none)
    (no : ¬ ∃ tr v, (machineWith host f).step s tr v) :
    (machineWith host f).Stuck s := by
  refine ⟨no, ?_⟩
  rintro ⟨x,m,exit,_⟩
  rw [live] at exit
  contradiction

private theorem empty_stuck (live : s.exit = none) (done : residual f s = []) :
    (machineWith host f).Stuck s := by
  apply stuck_of_no_step live
  rintro ⟨tr,v,_,i,found,_⟩
  rw [← residual_fetch, done] at found
  contradiction

private theorem none_run (f : Func) (xs : List Inst) : run (stateStep f) xs none = none := by
  induction xs with | nil => rfl | cons i xs ih => exact ih

/-- A failed window has an actual silent prefix ending at a stuck state.
A successful one identifies the suffix and proves the exit is still open. -/
theorem window (host : Host) {xs tail : List Inst}
    (live : s.exit = none) (rows : residual f s = xs ++ tail)
    (good : ∀ i ∈ xs, ready i = true) :
    match run (stateStep f) xs (some s) with
    | none => ∃ v, Drain host f s v ∧ (machineWith host f).Stuck v
    | some v => Drain host f s v ∧ v.exit = none ∧ residual f v = tail := by
  induction xs generalizing s with
  | nil => exact ⟨.nil _, live, rows⟩
  | cons i xs ih =>
    have fetchI : fetch f s = some i := by rw [← residual_fetch, rows]; rfl
    have exactI := pure_exact (good i (by simp)) host f s
    rw [run]
    cases h : runPure f i s.regs with
    | none =>
      rw [stateStep, h, Option.map_none, none_run]
      refine ⟨s,.nil _, stuck_of_no_step live ?_⟩
      rintro ⟨_, _, _, j, found, e⟩
      have same := Option.some.inj (found.symm.trans fetchI)
      subst j
      rw [exactI, stateStep, h] at e
      contradiction
    | some r =>
      let v := pureNext s i r
      have step : (machineWith host f).step s [] v :=
        ⟨live, i, fetchI, by rw [exactI,stateStep,h]; rfl⟩
      have rest : residual f v = xs ++ tail := by
        rw [residual_tail (s := s) (t := v) rfl rfl, rows]
        rfl
      have lt : (residual f v).length < (residual f s).length := by
        rw [rest, rows, List.cons_append, List.length_cons]
        omega
      have more := ih (s := v) live rest (fun k hk => good k (List.mem_cons_of_mem _ hk))
      rw [stateStep,h,Option.map_some]
      cases e : run (stateStep f) xs (some v) with
      | none =>
        rw [e] at more
        obtain ⟨z, d, fail⟩ := more
        exact ⟨z, .next step lt d, fail⟩
      | some z =>
        rw [e] at more
        exact ⟨.next step lt more.1, more.2⟩

inductive Anchor (host : Host) (f g : Func) : State → State → Prop where
  | blocked {s t : State} (left : (machineWith host f).Stuck s)
      (right : (machineWith host g).Stuck t) : Anchor host f g s t
  | halted {s : State} (done : s.exit ≠ none) : Anchor host f g s s
  | pinned {s : State} {i : Inst} {xs ys : List Inst}
      (left : residual f s = i :: xs) (right : residual g s = i :: ys)
      (rest : summary f xs = summary g ys) : Anchor host f g s s

def Related (host : Host) (f g : Func) (s t : State) : Prop :=
  ∃ u v, (machineWith host f).Path s [] u ∧ Drain host g t v ∧ Anchor host f g u v

theorem align (host : Host)
    (same : s.exit ≠ none ∨ summary f (residual f s) = summary g (residual g s)) :
    Related host f g s s := by
  by_cases live : s.exit = none
  · have eq := same.resolve_left (fun h => h live)
    obtain ⟨xs, xt, hx, gx, ex, rx⟩ := summary_window f (residual f s)
    obtain ⟨ys, yt, hy, gy, ey, ry⟩ := summary_window g (residual g s)
    have runEq := ex.symm.trans ((congrArg Prod.fst eq).trans ey)
    have tailEq := congrArg Prod.snd eq
    have a := window host live hx gx
    have b := window host live hy gy
    rw [← runEq] at b
    cases k : run (stateStep f) xs (some s) <;> rw [k] at a b
    · obtain ⟨x, dx, blocked⟩ := a
      obtain ⟨y, dy, blocked'⟩ := b
      exact ⟨x, y, dx.path, dy, .blocked blocked blocked'⟩
    · obtain ⟨dx, openX, sx⟩ := a
      obtain ⟨dy, openY, sy⟩ := b
      refine ⟨_, _, dx.path, dy, ?_⟩
      rcases rx with ⟨rfl, bad⟩ | ⟨i, is, rfl, hit⟩ <;>
        rcases ry with ⟨rfl, other⟩ | ⟨j, js, rfl, here⟩
      · exact .blocked (empty_stuck openX sx) (empty_stuck openY sy)
      · rw [bad,here] at tailEq; contradiction
      · rw [hit,other] at tailEq; contradiction
      · rw [hit,here] at tailEq
        obtain ⟨pair, rest⟩ := List.cons.inj tailEq
        obtain ⟨rfl, transfer⟩ := Prod.mk.inj pair
        exact .pinned sx sy (Prod.ext transfer rest)
  · exact ⟨s, s, .nil _, .nil _, .halted live⟩

end Flurry.Neo.Schedule.Semantics
