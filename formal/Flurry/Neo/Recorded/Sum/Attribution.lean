import Flurry.Neo.X86.TrapSite
import Flurry.Neo.ARM.CheckedMulRefinement
import Flurry.Neo.Recorded.Endpoint

/-! Source fault attribution at the checked carry branches. These observers
leave the raw machines and their counterexamples intact. The sites are
relative to the bytes read from the function, not the process entry. -/
namespace Flurry.Neo.Recorded.Sum
open Pipeline Machine Pipeline.Endpoint
open Witness (input output overflow)

def armSite : ARM.TrapSite := ⟨8,.overflow⟩
def amdSite : X86.TrapSite := ⟨9,.overflow⟩

theorem sites :
    ARM.fetch armBytes armSite.pc = some (.brk 1) ∧
    X86.decode (amdBytes.drop amdSite.pc) = some (.ud2,[]) := by decide

theorem wrong_x86_site (s : X86.State) (pc : s.pc ≠ 11) :
    amdSite.observe amdBytes s = s.exit := by
  refine Classical.byContradiction fun h => ?_
  exact pc (amdSite.evidence amdBytes s h).2.1

theorem wrong_arm_site (s : ARM.State) (pc : s.pc ≠ 8) :
    armSite.observe armBytes s = s.done :=
  armSite.off_site _ s (.inl pc)

theorem truncated (x : X86.State) (y : ARM.State) :
    amdSite.observe (amdBytes.take 10) x = x.exit ∧
    armSite.observe (armBytes.take 11) y = y.done := by
  constructor
  · refine Classical.byContradiction fun h => ?_
    obtain ⟨_,_,tail,decoded,_⟩ := amdSite.evidence _ x h
    have failed : X86.decode ((amdBytes.take 10).drop amdSite.pc) = none := by decide
    rw [failed] at decoded
    contradiction
  · apply ARM.TrapSite.off_site
    by_cases atSite : y.pc = armSite.pc
    · exact .inr (by rw [atSite]; decide)
    · exact .inl atSite

def attributed : (a : Arch) → Hydrate.Bytes → Machine (Load.State a)
  | .x86_64,bs => amdSite.observeMachine (Load.x86Bytes bs)
  | .aarch64,bs => armSite.observeMachine (Load.armBytes bs) 0

theorem attributed_det (a : Arch) : (attributed a (code a)).Determinate := by
  cases a
  · exact amdSite.determinate amdBytes
  · exact armSite.determinate armBytes 0

def Delivers {S : Type} (c : Machine S) := ∀ x y m, x < 2^64 → y < 2^64 →
  c.Starts (input x y m) ∧ ∀ s, c.initial (input x y m) s → c.Complete s (answer x y m)

theorem amd_delivers : Delivers (amdSite.observeMachine amdBytes) := by
  intro x y m hx hy
  obtain ⟨starts,steps⟩ := amd_located x y m hx hy
  refine ⟨starts,?_⟩
  intro s entry
  obtain ⟨t,path,⟨exit,mem⟩,high⟩ := steps s entry
  rw [answer,equation x y hx hy]
  unfold observed at path exit
  split
  · rename_i fits
    rw [ite_eq_left fits] at path exit
    refine ⟨t,amdSite.path path,?_,mem⟩
    change amdSite.observe amdBytes t = _
    rw [X86.TrapSite.observe,exit]
    rfl
  · rename_i over
    rw [ite_eq_right over] at path exit
    have pc := high over
    have hit : amdSite.hit amdBytes t = true := by
      rw [X86.TrapSite.hit,pc,sites.2]
      decide
    refine ⟨t,amdSite.path path,?_,mem⟩
    change amdSite.observe amdBytes t = _
    rw [X86.TrapSite.observe,exit]
    exact ite_eq_left hit

theorem arm_delivers : Delivers (armSite.observeMachine armBytes 0) := by
  intro x y m hx hy
  obtain ⟨starts,steps⟩ := arm_located x y m hx hy
  refine ⟨starts,?_⟩
  intro s entry
  obtain ⟨t,path,⟨exit,mem⟩,high⟩ := steps s entry
  rw [answer,equation x y hx hy]
  unfold observed at path exit
  split
  · rename_i fits
    rw [ite_eq_left fits] at path exit
    refine ⟨t,armSite.path path,?_,mem⟩
    change armSite.observe armBytes t = _
    rw [ARM.TrapSite.observe,exit]
    rfl
  · rename_i over
    rw [ite_eq_right over] at path exit
    have pc : t.pc = armSite.pc := high over
    refine ⟨t,armSite.path path,?_,mem⟩
    change armSite.observe armBytes t = _
    rw [ARM.TrapSite.observe,exit]
    exact ite_eq_left ⟨pc,pc.symm ▸ sites.1⟩

theorem delivers (a : Arch) : Delivers (attributed a (code a)) := by
  cases a
  · exact amd_delivers
  · exact arm_delivers

theorem attributed_assembly (a : Arch) {S : Type} {c : Machine S} (left : Total c) :
    (c.onInputs Words).Refines ((attributed a (code a)).onInputs Words) := by
  apply ((attributed_det a).restrict Words).refine_of_complete
  · rintro i ⟨_,h,_⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := h
    obtain ⟨s,init⟩ := (delivers a x y m hx hy).1
    exact ⟨s,⟨x,y,m,rfl,hx,hy⟩,init⟩
  · rintro i t ⟨h,entry⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := h
    obtain ⟨v,path,fin⟩ := (delivers a x y m hx hy).2 t entry
    exact ⟨_,(restricted_return Words _ _).mpr ⟨⟨x,y,m,rfl,hx,hy⟩,left x y m hx hy⟩,
      v,(restricted_path Words).mpr path,fin⟩

theorem attributed_chain (a : Arch) :
    Chain Words ((attributed a (code a)).onInputs Words)
      (atFlow Words (g a true)) (RecordedMach.stages (path a)) := by
  apply Chain.of_runs (Runs := @Total)
    (start := fun x y m _ _ => flow_returns a true x y m)
  · exact fun l r => to_mach l r (fun _ h => h)
  · exact attributed_assembly a
  · exact all_snapshots a

theorem all_words (t : System) :
    check (sample t) (plan t) = true ∧
    ∃ bytes, fetch (sample t) (plan t) = some bytes ∧
      ((src t.arch).onInputs Words).Refines ((attributed t.arch bytes).onInputs Words) :=
  ⟨aligned t,code t.arch,(via_capture t).2.1,
    (through_middle t.arch).trans (attributed_chain t.arch).sound⟩

end Flurry.Neo.Recorded.Sum
