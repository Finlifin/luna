import Flurry.Neo.Mach.Pure
import Flurry.Neo.Schedule.Dependence

namespace Flurry.Neo.Schedule

open Mach

/-!
Actual Mach register evaluator. `none` means that a pure execution has
not been established, not that target traps may be reordered. For this
reason target-specific and observable effects are checked separately
by the full schedule validator.
-/

def regFlow (i : Inst) : Footprint VReg :=
  { reads := i.uses, writes := i.defs }

theorem inputs_stable {f : Func} {r : RegFile} {d v : Nat} {xs : List Operand}
    (free : ∀ o, o ∈ xs → o.isUse = true → o.payload ≠ d) :
    xs.mapM (readInput f (writeReg r d v)) = xs.mapM (readInput f r) := by
  induction xs with
  | nil => rfl
  | cons o os ih =>
    have atHead : readInput f (writeReg r d v) o = readInput f r o := by
      by_cases useO : o.isUse = true
      · simp [readInput, useO, writeReg, free o (by simp) useO]
      · simp [readInput, useO]
    have rest := ih (fun a ha => free a (by simp [ha]))
    simp only [List.mapM_cons, atHead, rest]

theorem write_stable {f : Func} {r : RegFile} {d v : Nat} {i : Inst}
    (free : d ∉ i.uses) :
    i.inputs.mapM (readInput f (writeReg r d v)) = i.inputs.mapM (readInput f r) := by
  apply inputs_stable
  intro o h useO he
  apply free
  have belongs := (List.mem_filter.mp h).1
  exact List.mem_map.mpr ⟨o, List.mem_filter.mpr ⟨belongs, useO⟩, he⟩

theorem distinct_writes {r : RegFile} {a b x y : Nat} (h : a ≠ b) :
    writeReg (writeReg r a x) b y = writeReg (writeReg r b y) a x := by
  funext k
  by_cases hk : k = a
  · subst k
    simp [writeReg, h]
  · simp [writeReg, hk]

theorem runPure_intro {f : Func} {i : Inst} {r : RegFile}
    {d v : Nat} {xs : List Nat}
    (hd : i.defs = [d]) (hr : i.inputs.mapM (readInput f r) = some xs)
    (he : evalPure i.op xs = some v) :
    runPure f i r = some (writeReg r d v) := by
  simp [runPure, hd, hr, he]

/-- No commutativity assumption on `evalPure`. Each opcode receives
its own original operand sequence, including all immediates. -/
theorem pure_diamond {f : Func} {a b : Inst} {r s t : RegFile}
    (safe : independent (regFlow a) (regFlow b) = true)
    (e₁ : runPure f a r = some s) (e₂ : runPure f b s = some t) :
    ∃ s', runPure f b r = some s' ∧ runPure f a s' = some t := by
  obtain ⟨_, ⟨raw, war⟩, waw⟩ := independent_spec safe
  obtain ⟨da, xa, va, ha, ra, ea, rfl⟩ := runPure_effect e₁
  obtain ⟨db, xb, vb, hb, rb, eb, rfl⟩ := runPure_effect e₂
  have ma : da ∈ (regFlow a).writes := by simp [regFlow, ha]
  have mb : db ∈ (regFlow b).writes := by simp [regFlow, hb]
  have fab : da ∉ b.uses := (apart_iff _ _).mp raw da ma
  have fba : db ∉ a.uses := (apart_iff _ _).mp (apart_flip war) db mb
  have ne : da ≠ db := by
    intro he
    exact (apart_iff _ _).mp waw da ma (he.symm ▸ mb)
  rw [write_stable fab] at rb
  refine ⟨writeReg r db vb, runPure_intro hb rb eb, ?_⟩
  rw [distinct_writes ne]
  apply runPure_intro ha _ ea
  rw [write_stable fba, ra]

def pureStep (f : Func) (i : Inst) (s : Option RegFile) : Option RegFile :=
  s.bind (runPure f i)

private theorem pure_swap_some {f : Func} {a b : Inst} {r : Option RegFile} {t : RegFile}
    (safe : independent (regFlow a) (regFlow b) = true)
    (ok : pureStep f b (pureStep f a r) = some t) :
    pureStep f a (pureStep f b r) = some t := by
  cases r with
  | none => simp [pureStep] at ok
  | some s =>
    change (runPure f a s).bind (runPure f b) = some t at ok
    cases e : runPure f a s with
    | none => simp [e] at ok
    | some u =>
      rw [e] at ok
      obtain ⟨u', he, he'⟩ := pure_diamond safe e (show runPure f b u = some t from ok)
      simp [pureStep, he, he']

theorem pure_commutes (f : Func) : Commutes (mayPass regFlow) (pureStep f) := by
  intro a b h r
  cases left : pureStep f b (pureStep f a r) with
  | some t => exact (pure_swap_some h left).symm
  | none =>
    cases right : pureStep f a (pureStep f b r) with
    | none => rfl
    | some t =>
      have contra := pure_swap_some (independent_symm (a := regFlow a) (b := regFlow b) h) right
      rw [left] at contra
      contradiction

theorem pure_replay (f : Func) {src dst : List Inst}
    (certificate : check (mayPass regFlow) src dst = true) (r : RegFile) :
    run (pureStep f) src (some r) = run (pureStep f) dst (some r) :=
  (check_spec (pure_commutes f) certificate).2 _

/-- Rewrites both the approval guard and the semantic relation. In
particular, an unsupported opcode can never certify a successful pure
run on just one side. -/
theorem pure_defined_iff (f : Func) {src dst : List Inst}
    (certificate : check (mayPass regFlow) src dst = true) (r t : RegFile) :
    run (pureStep f) src (some r) = some t ↔ run (pureStep f) dst (some r) = some t := by
  rw [pure_replay f certificate]

end Flurry.Neo.Schedule
