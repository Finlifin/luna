import Flurry.Neo.Pipeline.Simulation
import Flurry.Neo.Pipeline.Finite

/-! Finite, externally silent target executions give a backwards diagram.
The key requirement is a *total* target path from each allowed entry,
including every admissible register file. There is no global fuel bound.
A deterministic terminal path fixes the exact remaining step count, so
stuttering cannot hide either an infinite loop or an extra observation. -/
namespace Flurry.Neo.Machine
variable {S T : Type} {m : Machine S} {s t : S} {n k : Nat}
  {e x : Exit} {h g : Memory}

inductive SilentTo (m : Machine S) : S → Exit → Memory → Nat → Prop where
  | stop {s : S} {e : Exit} {h : Memory} (done : m.final s e h) : SilentTo m s e h 0
  | next {s t : S} {e : Exit} {h : Memory} {n : Nat} (step : m.step s [] t) (rest : SilentTo m t e h n) :
      SilentTo m s e h (n+1)

theorem SilentTo.of_path {a : Trace} (path : m.Path s a t) (empty : a = [])
    (done : m.final t e h) : ∃ n, m.SilentTo s e h n := by
  induction path with
  | nil => exact ⟨0, .stop done⟩
  | next step _ ih =>
    obtain ⟨rfl, rfl⟩ := List.append_eq_nil_iff.mp empty
    obtain ⟨length, tail⟩ := ih rfl done
    exact ⟨length+1, .next step tail⟩

theorem SilentTo.length_unique (det : m.Determinate)
    (one : m.SilentTo s e h n) (two : m.SilentTo s x g k) : n = k := by
  induction one generalizing k with
  | stop fin =>
    cases two with
    | stop => rfl
    | next step _ => exact (det.terminal fin step).elim
  | next step _ ih =>
    cases two with
    | stop fin => exact (det.terminal fin step).elim
    | next other rest =>
      obtain ⟨_, rfl⟩ := det.step step other
      exact congrArg Nat.succ (ih rest)

noncomputable def silentRank (m : Machine S) (s : S) : Nat := by
  classical
  exact if feasible : ∃ n e h, m.SilentTo s e h n then Classical.choose feasible else 0

theorem SilentTo.rank (det : m.Determinate) (run : m.SilentTo s e h n) :
    silentRank m s = n := by
  have feasible : ∃ n e h, m.SilentTo s e h n := ⟨n,e,h,run⟩
  unfold silentRank
  rw [dite_eq_left feasible]
  obtain ⟨_, _, chosen⟩ := Classical.choose_spec feasible
  exact chosen.length_unique det run

noncomputable def Diagram.ofSilent {dst : Machine T} (det : dst.Determinate)
    (accept : ∀ i, m.Starts i → dst.Starts i)
    (deliver : ∀ i t, dst.initial i t →
      ∃ e h, m.Returns i {exit := e, mem := h} ∧ dst.Complete t {exit := e, mem := h}) :
    Diagram m dst where
  relates s t := ∃ e h n, m.Complete s {exit := e, mem := h} ∧ dst.SilentTo t e h n
  rank := silentRank dst
  accepts := accept
  start i t init := by
    obtain ⟨e,h,⟨v,⟨s,source,path⟩,endSrc⟩,w,target,endDst⟩ := deliver i t init
    obtain ⟨len, silent⟩ := SilentTo.of_path target rfl endDst
    exact ⟨s,source,e,h,len,⟨v,path,endSrc⟩,silent⟩
  simulate s t a u rel step := by
    obtain ⟨e,h,n,src,tgt⟩ := rel
    have steps := tgt.rank det
    cases tgt with
    | stop fin => exact (det.terminal fin step).elim
    | next other rest =>
      obtain ⟨rfl, rfl⟩ := det.step step other
      right
      refine ⟨rfl, ?_, e,h,_,src,rest⟩
      rw [steps, rest.rank det]
      exact Nat.lt_succ_self _
  finish s t e h rel final := by
    obtain ⟨x,g,n,src,tgt⟩ := rel
    cases tgt with
    | stop fin =>
      obtain ⟨rfl,rfl⟩ := det.exit fin final
      exact src
    | next other _ => exact (det.terminal final other).elim
  block s t rel stuck := by
    obtain ⟨_,_,_,_,tgt⟩ := rel
    cases tgt with
    | stop fin => exact (stuck.2 ⟨_,_,fin⟩).elim
    | next step _ => exact (stuck.1 ⟨_,_,step⟩).elim

end Flurry.Neo.Machine
