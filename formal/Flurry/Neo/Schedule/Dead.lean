import Flurry.Neo.Schedule.Mach

namespace Flurry.Neo.Schedule.Dead

open Mach

/-!
The producer may discover liveness by tracing SSA definitions, iterating
a backward pass, or solving the entire CFG simultaneously. For a proposed
subsequence, the consumer reconstructs the registers needed at its entry.
It uses a separate bit for implicit RFLAGS/NZCV, as in mach_ir/src/dce.fl.
-/

def flagsUse (i : Inst) : Bool :=
  i.flags.usesFlags ||
  i.operands.any (fun o => o.isUse && (o.cls == .flags || o.fixed? == some 96))

def flagsDef (i : Inst) : Bool :=
  i.flags.defsFlags || i.flags.isMacroFusible || i.flags.isCall ||
  i.operands.any (fun o =>
    (o.isDef && (o.cls == .flags || o.fixed? == some 96)) ||
    (o.role == .clobber_preg && o.aux == 96))

def flagsBefore (i : Inst) (after : Bool) : Bool :=
  flagsUse i || (after && !flagsDef i)

def flagsIn (b : Block) (after : Bool) : Bool := b.insts.foldr flagsBefore after

/-- The successor argument list is part of the edge, so two edges
with equal targets still have distinct observable arguments. -/
def edgeLive (b : Block) : List VReg := b.succs.flatMap Edge.args

theorem edge_included {b : Block} {e : Edge} {v : VReg}
    (hedge : e ∈ b.succs) (harg : v ∈ e.args) : v ∈ edgeLive b :=
  List.mem_flatMap.mpr ⟨e, hedge, harg⟩

def canRemove (i : Inst) (flagsAfter : Bool) : Bool :=
  !(i.flags.isCall || i.flags.isTerminator || i.flags.hasSideEffect ||
    i.flags.hasMemRead || i.flags.hasMemWrite || (flagsDef i && flagsAfter) ||
    (i.defs.isEmpty && !flagsDef i) ||
    i.operands.any (fun o => o.role == .fixed_def || o.role == .clobber_preg))

structure Plan where
  code : List Inst
  live : List VReg
  flags : Bool
  deriving DecidableEq, Repr

def before (i : Inst) (out : List VReg) : List VReg :=
  i.uses ++ out.filter fun k => decide (k ∉ i.defs)

def retain (i : Inst) (p : Plan) : Plan :=
  ⟨i :: p.code, before i p.live, flagsBefore i p.flags⟩

/-- The deletion request is external. A producer can keep extra rows,
but cannot erase an observable operation or the last live producer. -/
def prepend (erase : Inst → Bool) (i : Inst) (p : Plan) : Plan :=
  if (erase i && canRemove i p.flags) && apart p.live i.defs then p
  else retain i p

def plan (erase : Inst → Bool) (src : List Inst) (out : List VReg) (flags : Bool) : Plan :=
  src.foldr (prepend erase) ⟨[], out, flags⟩

def preRA (f : Func) : Bool :=
  f.ssaValid && f.edits.isEmpty && f.copies.isEmpty && f.assigned.isEmpty

def blockPlan (f : Func) (b : Block) (erase : Inst → Bool)
    (out : List VReg) (flags : Bool) : Plan :=
  plan (fun i => preRA f && erase i) b.insts (edgeLive b ++ out) flags

abbrev SameOn (ks : List VReg) (s t : RegFile) : Prop :=
  Agree inspect ks s t

theorem reads_equal {f : Func} {r s : RegFile} {xs : List Operand}
    (agree : ∀ o, o ∈ xs → o.isUse = true → r o.payload = s o.payload) :
    xs.mapM (readInput f r) = xs.mapM (readInput f s) := by
  induction xs with
  | nil => rfl
  | cons o os ih =>
    have hd : readInput f r o = readInput f s o := by
      by_cases hu : o.isUse = true
      · simp [readInput, hu, agree o (by simp) hu]
      · simp [readInput, hu]
    have ht := ih (fun a ha => agree a (by simp [ha]))
    simp only [List.mapM_cons, hd, ht]

theorem retained_step {f : Func} {r s r' : RegFile} {out : List VReg} {i : Inst}
    (ok : runPure f i r = some r') (agree : SameOn (before i out) r s) :
    ∃ s', runPure f i s = some s' ∧ SameOn out r' s' := by
  obtain ⟨d, xs, v, hd, hr, he, rfl⟩ := runPure_effect ok
  have same : i.inputs.mapM (readInput f r) = i.inputs.mapM (readInput f s) := by
    apply reads_equal
    intro o member hu
    refine agree o.payload ?_
    apply List.mem_append.mpr
    left
    have ho := (List.mem_filter.mp member).1
    exact List.mem_map.mpr ⟨o, List.mem_filter.mpr ⟨ho, hu⟩, rfl⟩
  rw [same] at hr
  refine ⟨writeReg s d v, runPure_intro hd hr he, ?_⟩
  intro k hk
  by_cases h : k = d
  · subst k
    simp [inspect]
  · have ho : k ∈ before i out := by
      apply List.mem_append.mpr
      right
      simp [hk, hd, h]
    change writeReg r d v k = writeReg s d v k
    rw [writeReg_other h, writeReg_other h]
    exact agree k ho

theorem erased_step {f : Func} {r s r' : RegFile} {out : List VReg} {i : Inst}
    (ok : runPure f i r = some r') (agree : SameOn out r s)
    (dead : apart out i.defs = true) : SameOn out r' s :=
  fun k hk => (runPure_frame ok ((apart_iff _ _).mp dead k hk)).trans (agree k hk)

theorem stopped (f : Func) (xs : List Inst) : run (pureStep f) xs none = none := by
  induction xs with
  | nil => rfl
  | cons i xs ih => exact ih

/-- Forward simulation of all successful pure executions. A faulting or
unsupported operation is outside the statement. For full Mach code, a
requested erasure also needs a nontrapping proof and a flags certificate. -/
theorem plan_sound {f : Func} (erase : Inst → Bool) (src : List Inst)
    (out : List VReg) (flags : Bool) {r t s : RegFile}
    (ok : run (pureStep f) src (some r) = some t)
    (agree : SameOn (plan erase src out flags).live r s) :
    ∃ u, run (pureStep f) (plan erase src out flags).code (some s) = some u ∧
      SameOn out t u := by
  induction src generalizing r s with
  | nil =>
    change some r = some t at ok
    cases ok
    exact ⟨s, rfl, agree⟩
  | cons i xs ih =>
    change run (pureStep f) xs (runPure f i r) = some t at ok
    cases e : runPure f i r with
    | none => simp [e, stopped] at ok
    | some r' =>
      rw [e] at ok
      let p := plan erase xs out flags
      change SameOn (prepend erase i p).live r s at agree
      change ∃ u, run (pureStep f) (prepend erase i p).code (some s) = some u ∧ SameOn out t u
      by_cases dead : ((erase i && canRemove i p.flags) && apart p.live i.defs) = true
      · rw [prepend, ite_eq_left dead] at agree ⊢
        exact ih ok (erased_step e agree (Bool.and_eq_true_iff.mp dead).2)
      · rw [prepend, ite_eq_right dead] at agree ⊢
        obtain ⟨s', hs, related⟩ := retained_step (out := p.live) e agree
        obtain ⟨u, hu, final⟩ := ih ok related
        refine ⟨u, ?_, final⟩
        change run (pureStep f) p.code (runPure f i s) = some u
        rw [hs]
        exact hu

theorem block_edges {f : Func} {b : Block} (erase : Inst → Bool)
    (out : List VReg) (flags : Bool) {r t : RegFile}
    (ok : run (pureStep f) b.insts (some r) = some t) :
    ∃ u, run (pureStep f) (blockPlan f b erase out flags).code (some r) = some u ∧
      ∀ e, e ∈ b.succs → e.args.map t = e.args.map u := by
  obtain ⟨u, hu, live⟩ := plan_sound (s := r) (fun i => preRA f && erase i)
    b.insts (edgeLive b ++ out) flags ok (fun _ _ => rfl)
  refine ⟨u, hu, ?_⟩
  intro e he
  apply capture_eq
  exact fun k hk => live k (List.mem_append.mpr (Or.inl (edge_included he hk)))

theorem schedule_then_plan (c : Context) (b : Block) (candidate : List Inst)
    (erase : Inst → Bool) (out : List VReg) (flags : Bool) {r t : RegFile}
    (ok : run (pureStep c.func) b.insts (some r) = some t) :
    ∃ u, run (pureStep c.func)
      (plan erase (schedule c b candidate).insts out flags).code (some r) = some u ∧
      SameOn out t u := by
  rw [schedule_pure c b candidate] at ok
  exact plan_sound erase _ out flags ok (fun _ _ => rfl)

end Flurry.Neo.Schedule.Dead
