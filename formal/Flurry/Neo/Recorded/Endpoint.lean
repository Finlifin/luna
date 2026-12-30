import Flurry.Neo.Pipeline.Endpoint
import Flurry.Neo.Recorded.Optimized

namespace Flurry.Neo.Recorded
open Pipeline Machine Pipeline.Endpoint
open Identity (Allowed Executes)

set_option maxRecDepth 8192
set_option maxHeartbeats 3000000

inductive System where
  | linux (a : Arch)
  | darwin

def System.arch : System → Arch
  | .linux a => a
  | .darwin => .aarch64

def System.config : System → Driver.Options
  | .linux a => options a
  | .darwin => Darwin.config .o1

def leafSample : System → Sample
  | .linux a => ⟨raw a,unit a,columns a false,columns a true,RecordedMach.path a,image a,"identity"⟩
  | .darwin => ⟨Darwin.ARM64.raw,Darwin.ARM64.source,Darwin.ARM64.lowered,
      Darwin.ARM64.optimized,Darwin.ARM64.path,Darwin.ARM64.image,"identity"⟩

def leafPlan (t : System) : Plan :=
  ⟨t.config,2,graph t.arch false,graph t.arch true,ev t.arch,code t.arch⟩

theorem leaf_checked (t : System) : check (leafSample t) (leafPlan t) = true := by
  apply Endpoint.checked.mpr
  cases t with
  | linux a =>
    obtain ⟨source,_,first,last,path,_⟩ := decoded a
    exact ⟨source,leaf_located a,first,last,optimized a,path,generated a,fetched a⟩
  | darwin =>
    obtain ⟨source,_,first,last,path,_⟩ := decoded .aarch64
    exact ⟨source,leaf_located .aarch64,first,last,optimized .aarch64,path,
      Darwin.generation.1,Darwin.fetched .o1⟩

theorem reject_ambiguous_entry :
    check {leafSample .darwin with image := Darwin.legacy .o1, symbol := "main"} (leafPlan .darwin) = false := by
  apply Endpoint.reject_read
  intro found
  have absent := Darwin.reject_ambiguous .o1 (code .aarch64).length
  change Hydrate.MachORead.fetch (Darwin.legacy .o1) "_main" (code .aarch64).length = _ at found
  rw [absent] at found
  contradiction

theorem leaf_chain (a : Arch) :
    Chain Allowed (atHost Allowed (options a) (unit a) (code a))
      (atFlow Allowed (graph a true)) (RecordedMach.stages (RecordedMach.path a)) := by
  apply Chain.of_runs (Runs := @Executes) (start := flow_runs a true)
  · intro S c f l r
    exact (RecordedMach.diagram l r (RecordedMach.mach_det _)).sound
  · intro S c runs
    obtain ⟨host,det⟩ := Identity.runs a
    have edge := (RecordedMach.diagram runs host det).sound
    cases a <;> exact edge
  · intro r member
    exact RecordedMach.executes (RecordedMach.recorded a r member)

theorem leaf_verified (t : System) :
    check (leafSample t) (leafPlan t) = true ∧
    fetch (leafSample t) (leafPlan t) = some (code t.arch) ∧
    (start t.arch).Refines (atHost Allowed t.config (unit t.arch) (code t.arch)) := by
  refine ⟨leaf_checked t,?_⟩
  cases t with
  | linux a => exact (Endpoint.sound (leaf_checked (.linux a)) (lower_refines a) (leaf_chain a)).2
  | darwin =>
    exact (Endpoint.sound (leaf_checked .darwin) (lower_refines .aarch64) (leaf_chain .aarch64)).2

namespace Sum
open Witness (input InRange)

def rawSum : Arch → IIR.RawBody
  | .x86_64 => AMD64.raw
  | .aarch64 => ARM64.raw

def sample : System → Sample
  | .linux a => ⟨rawSum a,unit (sym a),rows a false,rows a true,path a,image a,"add_words"⟩
  | .darwin => ⟨SumDarwin.ARM64.raw,SumDarwin.ARM64.source,SumDarwin.ARM64.lowered,
      SumDarwin.ARM64.optimized,SumDarwin.ARM64.path,SumDarwin.ARM64.image,"add_words"⟩

def plan (t : System) : Plan :=
  ⟨t.config,3,g t.arch false,g t.arch true,ev t.arch,code t.arch⟩

theorem aligned (t : System) : check (sample t) (plan t) = true := by
  apply Endpoint.checked.mpr
  cases t with
  | linux a =>
    exact ⟨by cases a <;> rfl,located a,capture a false,capture a true,optimized a,
      (allocated a).1,emitted a,fetched a⟩
  | darwin =>
    refine ⟨rfl,located .aarch64,capture .aarch64 false,capture .aarch64 true,
      optimized .aarch64,(allocated .aarch64).1,?_,SumDarwin.ARM64.fetched⟩
    exact emitted .aarch64

def Total {S : Type} (c : Machine S) :=
  ∀ x y m, x < 2^64 → y < 2^64 → c.Returns (input x y m) (answer x y m)

theorem to_mach {S : Type} {c : Machine S} {f : Mach.Func}
    (left : Total c) (right : Total (Mach.machine f))
    {P : Input → Prop} (scope : ∀ i, P i → Words i) :
    (c.onInputs P).Refines (atMach P f) := by
  apply ((RecordedMach.mach_det _).restrict P).refine_of_complete
  · rintro i ⟨_,h,_⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := scope i h
    obtain ⟨_,⟨s,init,_⟩,_⟩ := right x y m hx hy
    exact ⟨s,h,init⟩
  · rintro i t ⟨h,entry⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := scope i h
    obtain ⟨v,⟨u,init,path⟩,fin⟩ := right x y m hx hy
    have eq : u = t := Option.some.inj (init.symm.trans entry)
    subst t
    exact ⟨_,(restricted_return P _ _).mpr ⟨h,left x y m hx hy⟩,
      v,(restricted_path P).mpr path,fin⟩

theorem assembly (a : Arch) {S : Type} {c : Machine S} (left : Total c) :
    (c.onInputs InRange).Refines ((cpu a).onInputs InRange) := by
  apply Witness.implements _ (cpu_det a)
  · intro x y m fit
    have run := native_runs a x y m (by omega) (by omega)
    rwa [observed,ite_eq_left fit] at run
  · intro x y m fit
    have run := left x y m (by omega) (by omega)
    rw [answer,equation x y (by omega) (by omega),ite_eq_left fit] at run
    exact run

theorem chain (a : Arch) :
    Chain InRange ((cpu a).onInputs InRange)
      (atFlow InRange (g a true)) (RecordedMach.stages (path a)) := by
  apply Chain.of_runs (Runs := @Total)
    (start := fun x y m _ _ => flow_returns a true x y m)
  · exact fun l r => to_mach l r words
  · exact assembly a
  · exact all_snapshots a

theorem via_capture (t : System) :
    check (sample t) (plan t) = true ∧
    fetch (sample t) (plan t) = some (code t.arch) ∧
    ((src t.arch).onInputs InRange).Refines
      (atHost InRange t.config (unit (sym t.arch)) (code t.arch)) := by
  have first (a : Arch) := flow_refines a false (c := src a) (source_returns (sym a)) InRange words
  refine ⟨aligned t,?_⟩
  cases t with
  | linux a => exact (Endpoint.sound (aligned (.linux a)) (first a) (chain a)).2
  | darwin => exact (Endpoint.sound (aligned .darwin) (first .aarch64) (chain .aarch64)).2

end Sum
end Flurry.Neo.Recorded
