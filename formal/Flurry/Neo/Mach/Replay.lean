import Flurry.Neo.Mach.Machine
import Flurry.Neo.Pipeline.Behavior

namespace Flurry.Neo.Mach

/-- Exact length replay. Exhaustion is never given the semantics of a
    trap, and erasing an unsupported row cannot produce a completed run. -/
def replay (host : Host) (f : Func) : Nat → State → Option (Trace × State)
  | 0, s => some ([], s)
  | n+1, s => do
    guard s.exit.isNone
    let i ← fetch f s
    let (a, t) ← execute host f s i
    let (b, u) ← replay host f n t
    return (a ++ b, u)

variable {host : Host} {f : Func} {s t u : State} {a b : Trace} {n : Nat}

theorem replay_next (h : (machineWith host f).step s a t)
    (more : replay host f n t = some (b,u)) :
    replay host f (n+1) s = some (a ++ b,u) := by
  obtain ⟨running, i, fetchI, tick⟩ := h
  simp [replay, guard, running, fetchI, tick, more]

theorem replay_sound (h : replay host f n s = some (a,t)) :
    (machineWith host f).Path s a t := by
  induction n generalizing s a with
  | zero =>
    have eq : (([],s) : Trace × State) = (a,t) := Option.some.inj h
    cases eq
    exact .nil _
  | succ n ih =>
    cases live : s.exit with
    | some x => simp [replay, guard, live] at h; contradiction
    | none =>
      cases fetchI : fetch f s with
      | none => simp [replay, live, fetchI] at h
      | some i =>
        cases tick : execute host f s i with
        | none => simp [replay, live, fetchI, tick] at h
        | some pair =>
          obtain ⟨first, mid⟩ := pair
          cases rest : replay host f n mid with
          | none => simp [replay, live, fetchI, tick, rest] at h
          | some pair =>
            obtain ⟨tail, last⟩ := pair
            have once : (machineWith host f).step s first mid := ⟨live, i, fetchI, tick⟩
            have eq := Option.some.inj ((replay_next once rest).symm.trans h)
            obtain ⟨rfl,rfl⟩ := Prod.mk.inj eq
            exact .next once (ih rest)

theorem replay_complete (h : (machineWith host f).Path s a t) :
    ∃ n, replay host f n s = some (a,t) := by
  induction h with
  | nil => exact ⟨0, rfl⟩
  | next step _ ih =>
    obtain ⟨n, ok⟩ := ih
    exact ⟨n+1, replay_next step ok⟩

/-- Both directions preserve the complete external trace and exact
    caller memory. Frame projection remains a proof, not a runtime cast. -/
theorem returns_iff {input : Input} {out : Outcome} :
    (machineWith host f).Returns input out ↔
      ∃ start n stop, init f input = some start ∧
        replay host f n start = some (out.trace,stop) ∧
        stop.exit = some out.exit ∧ Release out.exit stop.frame stop.mem out.mem := by
  constructor
  · rintro ⟨stop, ⟨start, initOk, path⟩, done⟩
    obtain ⟨n, run⟩ := replay_complete path
    exact ⟨start, n, stop, initOk, run, done⟩
  · rintro ⟨start, n, stop, initOk, run, done⟩
    exact ⟨stop, ⟨start, initOk, replay_sound run⟩, done⟩

theorem release_unique {x : Exit} {frames : List Memory.Frame} {m a b : Memory}
    (left : Release x frames m a) (right : Release x frames m b) : a = b := by
  induction left generalizing b with
  | nil => cases right; rfl
  | cons _ _ pop ih =>
    cases right with
    | cons rest _ pop' =>
      rw [pop.result, pop'.result, ih rest]

theorem final_unique {x y : Exit} {m m' : Memory}
    (left : (machineWith host f).final s x m)
    (right : (machineWith host f).final s y m') : x = y ∧ m = m' := by
  have same := Option.some.inj (left.1.symm.trans right.1)
  subst y
  exact ⟨rfl, release_unique left.2 right.2⟩

end Flurry.Neo.Mach
