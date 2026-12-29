import Flurry.Neo.Mach.Machine
import Flurry.Neo.Pipeline.Behavior
import Flurry.Neo.Schedule.State

namespace Flurry.Neo.Schedule

open Mach

/-- Rows for which the target is unwilling to establish purity may have
an arbitrary transition. A row marked movable must pass the partial
pure evaluator on the actual input or the certificate gives no execution. -/
def mixed (c : Context) (pinned : Inst → Option State → Option State)
    (i : Inst) : Option State → Option State :=
  if barrier c i then pinned i else stateStep c.func i

theorem mixed_commutes (c : Context) (pinned : Inst → Option State → Option State) :
    Commutes (allowed c) (mixed c pinned) := by
  intro a b h s
  obtain ⟨ha,hb⟩ := no_cross h
  simpa [mixed,ha,hb] using
    state_commutes c.func a b (Bool.and_eq_true_iff.mp h).1 s

theorem mixed_replay (c : Context) (pinned : Inst → Option State → Option State)
    (b : Block) (candidate : List Inst) (s : State) :
    run (mixed c pinned) b.insts (some s) =
      run (mixed c pinned) (schedule c b candidate).insts (some s) :=
  (check_spec (mixed_commutes c pinned) (schedule_checked c b candidate)).2 _

private theorem run_none (f : Func) (xs : List Inst) : run (stateStep f) xs none = none := by
  induction xs with
  | nil => rfl
  | cons i xs ih => exact ih

/-- Lift a prefix calculation to fetched transitions of the Mach machine.
The suffix is unrestricted: a terminator following the scheduled prefix
is left at precisely the same program counter. -/
theorem fetched_prefix {f : Func} {b : Block} {s t : State} {xs tail : List Inst}
    (atBlock : f.blocks[s.block]? = some b)
    (atPos : b.insts.drop s.pos = xs ++ tail)
    (running : s.exit = none)
    (defined : run (stateStep f) xs (some s) = some t) :
    (machine f).Path s [] t ∧ t.pos = s.pos + xs.length ∧ t.block = s.block ∧
    t.exit = none ∧ t.mem = s.mem := by
  induction xs generalizing s with
  | nil =>
    change some s = some t at defined
    cases defined
    exact ⟨.nil s, rfl, rfl, running, rfl⟩
  | cons i xs ih =>
    have pos : b.insts[s.pos]? = some i := by
      have h := congrArg (fun ys : List Inst => ys[0]?) atPos
      simpa [List.getElem?_drop] using h
    have fetchI : fetch f s = some i := by simp [fetch, atBlock, pos]
    cases hp : runPure f i s.regs with
    | none => simp [run, stateStep, hp, run_none] at defined
    | some r =>
      have next : run (stateStep f) xs (some (pureNext s i r)) = some t := by
        simpa [run, stateStep, hp] using defined
      have rest : b.insts.drop (s.pos + 1) = xs ++ tail := by
        exact (List.drop_drop (i := 1) (j := s.pos) (l := b.insts)).symm.trans
          (congrArg (List.drop 1) atPos)
      obtain ⟨path, endPos, endBlock, endExit, endMem⟩ :=
        ih (s := pureNext s i r) atBlock rest running next
      refine ⟨Machine.Path.next (a := []) (b := []) (step_pure running fetchI hp) path,
        ?_, endBlock, endExit, endMem⟩
      change t.pos = s.pos + 1 + xs.length at endPos
      rw [List.length_cons]
      omega

theorem same_state_step {f g : Func} (pool : f.imm64Pool = g.imm64Pool) :
    stateStep f = stateStep g := by
  have same : readInput f = readInput g := by
    funext r o
    simp only [readInput, pool]
  funext i s
  cases s with
  | none => rfl
  | some r => simp only [stateStep, runPure, same]

/-- Both snapshots execute their own fetched instructions with the same
observable trace and finish the window in *equal complete states*. The
operand proof includes pointer provenance and preservation of unmodified
implicit flags. It does not certify the continuation after the window. -/
theorem window_paths {f g : Func} {b d : Block} {s t : State}
    {xs ys tail₁ tail₂ : List Inst}
    (pool : f.imm64Pool = g.imm64Pool)
    (source : f.blocks[s.block]? = some b) (target : g.blocks[s.block]? = some d)
    (srcRows : b.insts.drop s.pos = xs ++ tail₁)
    (dstRows : d.insts.drop s.pos = ys ++ tail₂)
    (running : s.exit = none)
    (order : check (mayPass regFlow) xs ys = true)
    (defined : run (stateStep f) xs (some s) = some t) :
    (machine f).Path s [] t ∧ (machine g).Path s [] t := by
  have eq := (check_spec (state_commutes f) order).2 (some s)
  have other : run (stateStep g) ys (some s) = some t := by
    rw [← same_state_step pool, ← eq, defined]
  exact ⟨(fetched_prefix source srcRows running defined).1,
         (fetched_prefix target dstRows running other).1⟩

/-- For fully pure blocks, the producer-snapshot check discharges the
order, constant pool, index and instruction-fetch premises itself. -/
theorem snapshot_paths {p : Policy} {f g : Func} {b : Block} {s t : State}
    (certificate : validate p f g = true)
    (source : f.blocks[s.block]? = some b)
    (start : s.pos = 0) (running : s.exit = none)
    (defined : run (stateStep f) b.insts (some s) = some t) :
    (machine f).Path s [] t ∧ (machine g).Path s [] t := by
  obtain ⟨d, target, pair⟩ := verified_pair certificate source
  have comm : Commutes (allowed (p.atBlock f s.block b)) (stateStep f) :=
    fun a x h => state_commutes f a x (Bool.and_eq_true_iff.mp h).1
  have eq := (check_spec comm (verified_order pair)).2 (some s)
  have other : run (stateStep g) d.insts (some s) = some t := by
    rw [← same_state_step (verified_pool certificate), ← eq, defined]
  exact ⟨(fetched_prefix (xs := b.insts) (tail := []) source (by simp [start]) running defined).1,
    (fetched_prefix (xs := d.insts) (tail := []) target (by simp [start]) running other).1⟩

end Flurry.Neo.Schedule
