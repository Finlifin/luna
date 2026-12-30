import Flurry.Neo.Schedule.SemanticsWindow

namespace Flurry.Neo.Schedule.Semantics
open Mach Machine

variable {f g : Func} {p : Policy} {s t u : State} {host : Host} {tr : Trace}

private theorem drain_before {m : Machine State} {a : Trace} (silent : m.Path s a t)
    (last : m.step t tr u) : m.Plus s (a ++ tr) u := by
  cases silent with
  | nil => exact .single last
  | next e es =>
    rw [List.append_assoc]
    exact .head e (by simpa using es.join (.single last))

/-- The checker derives these three local facts in both directions. -/
structure Agreement (f g : Func) : Prop where
  init_eq : ∀ i, init f i = init g i
  execute_eq : ∀ host s i, execute host f s i = execute host g s i
  entry : ∀ {s : State}, s.pos = 0 → summary f (residual f s) = summary g (residual g s)

theorem Certified.agreement (a : Certified p f g) : Agreement f g :=
  ⟨a.init_eq, a.execute_eq, fun pos => a.entry pos⟩

theorem Agreement.symm (a : Agreement f g) : Agreement g f :=
  ⟨fun i => (a.init_eq i).symm, fun h s i => (a.execute_eq h s i).symm,
    fun pos => (a.entry pos).symm⟩

theorem Anchor.steps (a : Agreement f g) (r : Anchor host f g s t)
    (e : (machineWith host g).step t tr u) :
    (machineWith host f).step s tr u ∧ Related host f g u u := by
  cases r with
  | blocked _ stop => exact (stop.1 ⟨_,_,e⟩).elim
  | halted exit => exact (exit e.1).elim
  | @pinned i xs ys left right rest =>
    obtain ⟨live,j,found,eval⟩ := e
    rw [← residual_fetch,right] at found
    have eq : i = j := Option.some.inj found
    subst j
    have src : fetch f s = some i := by rw [← residual_fetch,left]; rfl
    refine ⟨⟨live,i,src,by rw [a.execute_eq]; exact eval⟩, align host ?_⟩
    rcases execute_pc eval with done | entry | ⟨block,pos⟩
    · exact .inl done
    · exact .inr (a.entry entry)
    · right
      rw [residual_tail block pos, residual_tail (f := g) block pos, left, right]
      exact rest

theorem Anchor.stops (a : Agreement f g) (r : Anchor host f g s t)
    (h : (machineWith host g).Stuck t) : (machineWith host f).Stuck s := by
  cases r with
  | blocked stop _ => exact stop
  | halted exit =>
    refine ⟨?_,h.2⟩
    rintro ⟨_,_,e⟩
    exact exit e.1
  | @pinned i xs ys left right rest =>
    refine ⟨?_,h.2⟩
    rintro ⟨tr,u,live,j,found,eval⟩
    rw [← residual_fetch,left] at found
    have eq : i = j := Option.some.inj found
    subst j
    exact h.1 ⟨tr,u,live,i,by rw [← residual_fetch,right]; rfl,
      by rw [← a.execute_eq]; exact eval⟩

/-- The target may spend any number of steps inside a movable region.
The residual length decreases strictly until the next synchronization.
At that point a nonempty source path pays for the entire region and the
same observable operation. In particular silent cycles still progress. -/
def Agreement.diagram (a : Agreement f g) (host : Host) (P : Input → Prop) :
    Diagram ((machineWith host f).onInputs P) ((machineWith host g).onInputs P) where
  relates := Related host f g
  rank t := (residual g t).length
  accepts i h := by
    obtain ⟨s,scope,e⟩ := h
    exact ⟨s, scope, (a.init_eq i).symm.trans e⟩
  start i t h := by
    obtain ⟨scope,e⟩ := h
    exact ⟨t, ⟨scope,(a.init_eq i).trans e⟩, align host (.inr (a.entry (init_zero e)))⟩
  simulate s t tr u r step := by
    obtain ⟨x,y,path,drain,anchor⟩ := r
    cases drain with
    | nil =>
      obtain ⟨move, synced⟩ := anchor.steps a step
      exact .inl ⟨u, drain_before (a := []) ((restricted_path _).mpr path) move, synced⟩
    | next e lt rest =>
      obtain ⟨rfl,rfl⟩ := deterministic step e
      exact .inr ⟨rfl, lt, _, _, path, rest, anchor⟩
  finish s t x m r final := by
    obtain ⟨left,right,path,drain,anchor⟩ := r
    cases drain with
    | next e _ _ => exact (final_no_step final _ e).elim
    | nil =>
      cases anchor with
      | blocked _ stop => exact (stop.2 ⟨_,_,final⟩).elim
      | halted | pinned => exact ⟨_, (restricted_path _).mpr path, final⟩
  block s t r stuck := by
    obtain ⟨left,right,path,drain,anchor⟩ := r
    cases drain with
    | next e _ _ => exact (stuck.1 ⟨_,_,e⟩).elim
    | nil => exact ⟨_, (restricted_path _).mpr path, anchor.stops a stuck⟩

def Certified.diagram (a : Certified p f g) (host : Host) (P : Input → Prop) :
    Diagram ((machineWith host f).onInputs P) ((machineWith host g).onInputs P) :=
  a.agreement.diagram host P

theorem Certified.refines (a : Certified p f g) (host : Host) (P : Input → Prop) :
    ((machineWith host f).onInputs P).Refines ((machineWith host g).onInputs P) :=
  (a.diagram host P).sound

/-- Both directions follow from one order certificate. In particular
a stuck execution hidden by the reordering would contradict the second
refinement, even if all other executions were unchanged. -/
theorem Certified.equivalent (a : Certified p f g) (host : Host) (P : Input → Prop) :
    ((machineWith host f).onInputs P).Refines ((machineWith host g).onInputs P) ∧
    ((machineWith host g).onInputs P).Refines ((machineWith host f).onInputs P) :=
  ⟨a.refines host P, (a.agreement.symm.diagram host P).sound⟩

def verifyRaw (policy : Policy) (src dst : Raw.MachFunc) : Bool :=
  match src.decode, dst.decode with
  | some f, some g => validate policy f g && safe policy f g
  | _, _ => false

theorem verifyRaw_sound {src dst : Raw.MachFunc}
    (ok : verifyRaw p src dst = true) :
    ∃ f g, src.decode = some f ∧ dst.decode = some g ∧
      ∀ host P, ((machineWith host f).onInputs P).Refines ((machineWith host g).onInputs P) ∧
        ((machineWith host g).onInputs P).Refines ((machineWith host f).onInputs P) := by
  unfold verifyRaw at ok
  split at ok
  · rename_i f g source target
    obtain ⟨checked, dom⟩ := Bool.and_eq_true_iff.mp ok
    exact ⟨f, g, source, target, (Certified.mk checked dom).equivalent⟩
  · contradiction

end Flurry.Neo.Schedule.Semantics
