import Flurry.Neo.Recorded.Sum.Mach
import Flurry.Neo.Recorded.Darwin.Proof

namespace Flurry.Neo.Recorded.Sum
open Pipeline Machine
open Witness (input output overflow InRange)

theorem stages_refine (a : Arch) (k : Stage) (P : Input → Prop)
    (scope : ∀ i, P i → Words i) :
    ((src a).onInputs P).Refines (atMach P (body a k)) := by
  apply (pipeline a P scope).trans
  apply ((RecordedMach.mach_det _).restrict P).refine_of_complete
  · rintro i ⟨_,h,_⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := scope i h
    obtain ⟨_,⟨s,init,_⟩,_⟩ := mach_returns a k x y m hx hy
    exact ⟨s,h,init⟩
  · rintro i t ⟨h,entry⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := scope i h
    obtain ⟨v,⟨u,init,path⟩,fin⟩ := mach_returns a k x y m hx hy
    have eq : u = t := Option.some.inj (init.symm.trans entry)
    subst t
    exact ⟨_,(restricted_return P _ _).mpr ⟨h,flow_returns a true x y m⟩,
      v,(restricted_path P).mpr path,fin⟩

theorem words (i : Input) (h : InRange i) : Words i := by
  obtain ⟨x,y,m,rfl,fit⟩ := h
  exact ⟨x,y,m,rfl,by omega,by omega⟩

theorem end_to_end (a : Arch) (k : Stage) :
    ((src a).onInputs InRange).Refines ((cpu a).onInputs InRange) := by
  apply (stages_refine a k InRange words).trans
  apply Witness.implements (src := Mach.machine (body a k)) _ (cpu_det a)
  · intro x y m fit
    have run := native_runs a x y m (by omega) (by omega)
    rwa [observed,ite_eq_left fit] at run
  · intro x y m fit
    have run := mach_returns a k x y m (by omega) (by omega)
    rw [answer,equation x y (by omega) (by omega),ite_eq_left fit] at run
    exact run

theorem verified (a : Arch) :
    ∃ bs, generate (options a) (unit (sym a)) (g a true) (.optimizing (ev a)) = .ok bs ∧
      Hydrate.ELFRead.fetch a (image a) "add_words" = some bs ∧
      ((src a).onInputs InRange).Refines (atHost InRange (options a) (unit (sym a)) bs) ∧
      ∀ k, ((src a).onInputs Words).Refines (atMach Words (body a k)) :=
  ⟨_,emitted a,fetched a,end_to_end a .elision,fun k => stages_refine a k Words (fun _ h => h)⟩

def darwin := Darwin.config .o1

theorem verified_darwin :
    ∃ bs, Hydrate.MachORead.fetch SumDarwin.ARM64.image "_add_words"
        SumDarwin.ARM64.code.length = some bs ∧
      ((src .aarch64).onInputs InRange).Refines
        (atHost InRange darwin SumDarwin.ARM64.source bs) :=
  ⟨_,SumDarwin.ARM64.fetched,end_to_end .aarch64 .elision⟩

end Flurry.Neo.Recorded.Sum
