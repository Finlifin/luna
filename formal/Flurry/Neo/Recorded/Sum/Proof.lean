import Flurry.Neo.Recorded.Sum.Stages

namespace Flurry.Neo.Recorded.Sum
open Machine Pipeline
open Witness (input output overflow InRange)

def Words (i : Input) := ∃ x y m, i = input x y m ∧ x < 2^64 ∧ y < 2^64

def src (a : Arch) := IIR.machine (pg (sym a))
def cpu (a : Arch) := Load.native a ((options a).cc (unit (sym a))) (code a)

theorem native_runs (a : Arch) : Runs (cpu a) a := by
  cases a
  · exact amd_runs
  · exact arm_runs

theorem cpu_det (a : Arch) : (cpu a).Determinate := by
  cases a
  · exact Witness.x86Det _
  · exact Witness.armDet _

theorem src_det (a : Arch) : (src a).Determinate where
  step l r := IIR.step_unique l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1),l.2.trans r.2.symm⟩
  terminal fin step := by
    have h := (IIR.final_no_step fin).symm.trans step
    contradiction

def answer (x y : Nat) (m : Memory) := Lower.Function.outcome m (result x y)

def Computes {S : Type} (c : Machine S) :=
  ∀ x y m, c.Returns (input x y m) (answer x y m)

theorem flow_refines (a : Arch) (post : Bool) {S : Type} {c : Machine S}
    (source : Computes c) (P : Input → Prop) (scope : ∀ i, P i → Words i) :
    (c.onInputs P).Refines (atFlow P (g a post)) := by
  apply ((flow_det _).restrict P).refine_of_complete
  · rintro i ⟨_,h,_⟩
    obtain ⟨x,y,m,rfl,_⟩ := scope i h
    obtain ⟨_,⟨s,init,_⟩,_⟩ := flow_returns a post x y m
    exact ⟨s,h,init⟩
  · rintro i t ⟨h,init⟩
    obtain ⟨x,y,m,rfl,_⟩ := scope i h
    obtain ⟨v,⟨u,start,path⟩,fin⟩ := flow_returns a post x y m
    have eq : t = u := init.2.symm.trans start.2
    subst t
    exact ⟨_,(restricted_return P _ _).mpr ⟨h,source x y m⟩,
      v,(restricted_path P).mpr path,fin⟩

theorem pipeline (a : Arch) (P : Input → Prop) (scope : ∀ i, P i → Words i) :
    ((src a).onInputs P).Refines (atFlow P (g a true)) :=
  (flow_refines a false (c := src a) (source_returns (sym a)) P scope).trans
    (flow_refines a true (flow_returns a false) P scope)

theorem raw_returns (a : Arch) (x y : Nat) (m : Memory) (hx : x < 2^64) (hy : y < 2^64) :
    (cpu a).Returns (input x y m) (observed a x y m) := by
  obtain ⟨⟨s,init⟩,run⟩ := native_runs a x y m hx hy
  obtain ⟨v,path,fin⟩ := run s init
  exact ⟨v,⟨s,init,path⟩,fin⟩

theorem overflow_disagrees (a : Arch) (x y : Nat) (m : Memory)
    (hx : x < 2^64) (hy : y < 2^64) (high : ¬x+y < 2^64) :
    (src a).Returns (input x y m) (overflow m) ∧
    (cpu a).Returns (input x y m) (observed a x y m) ∧
    ¬ (src a).Returns (input x y m) (observed a x y m) := by
  have source := source_returns (sym a) x y m
  rw [equation x y hx hy,ite_eq_right high] at source
  refine ⟨source,raw_returns a x y m hx hy,?_⟩
  rintro ⟨t,⟨s,init,path⟩,fin⟩
  obtain ⟨v,⟨u,start,p⟩,done⟩ := source
  have same : s = u := init.trans start.symm
  rw [← same] at p
  have eq := (src_det a).unique (x := observed a x y m) (y := overflow m)
    ⟨t,path,fin⟩ ⟨v,p,done⟩
  rw [observed,ite_eq_right high] at eq
  cases a <;> cases eq

/-- Sharp bound under raw terminal reasons. No change to the meaning
of the x86 invalid instruction or the arm64 breakpoint is assumed. -/
theorem raw_iff (a : Arch) (P : Input → Prop) (scope : ∀ i, P i → Words i) :
    ((src a).onInputs P).Refines ((cpu a).onInputs P) ↔ ∀ i, P i → InRange i := by
  constructor
  · intro ref i h
    obtain ⟨x,y,m,rfl,hx,hy⟩ := scope i h
    refine ⟨x,y,m,rfl,?_⟩
    apply Decidable.by_contra
    intro high
    obtain ⟨_,target,impossible⟩ := overflow_disagrees a x y m hx hy high
    exact impossible ((restricted_return P _ _).mp
      (ref.termination _ _ ((restricted_return P _ _).mpr ⟨h,target⟩))).2
  · intro small
    apply (pipeline a P scope).trans
    apply ((cpu_det a).restrict P).refine_of_complete
    · rintro i ⟨_,h,_⟩
      obtain ⟨x,y,m,rfl,hx,hy⟩ := scope i h
      obtain ⟨s,init⟩ := (native_runs a x y m hx hy).1
      exact ⟨s,h,init⟩
    · rintro i s ⟨h,init⟩
      obtain ⟨x,y,m,rfl,fit⟩ := small i h
      have hx : x < 2^64 := by omega
      have hy : y < 2^64 := by omega
      have flow := flow_returns a true x y m
      rw [equation x y hx hy,ite_eq_left fit] at flow
      have run := (native_runs a x y m hx hy).2 s init
      rw [observed,ite_eq_left fit] at run
      obtain ⟨v,path,fin⟩ := run
      exact ⟨output (x+y) m,(restricted_return P _ _).mpr ⟨h,flow⟩,
        v,(restricted_path P).mpr path,fin⟩

theorem counterexample (a : Arch) (m : Memory) :
    (src a).Returns (input (2^64-1) 1 m) (overflow m) ∧
    (cpu a).Returns (input (2^64-1) 1 m) {exit := .trapped (fault a),mem := m} ∧
    ¬ ((src a).onInputs Words).Refines ((cpu a).onInputs Words) := by
  obtain ⟨s,t,absent⟩ := overflow_disagrees a (2^64-1) 1 m (by decide) (by decide) (by decide)
  refine ⟨s,t,?_⟩
  intro ref
  have h : Words (input (2^64-1) 1 m) := ⟨_,_,_,rfl,by decide,by decide⟩
  exact absent ((restricted_return Words _ _).mp
    (ref.termination _ _ ((restricted_return Words _ _).mpr ⟨h,t⟩))).2

end Flurry.Neo.Recorded.Sum
