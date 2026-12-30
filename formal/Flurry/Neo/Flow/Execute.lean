import Flurry.Neo.Flow.Machine
import Flurry.Neo.Pipeline.Behavior

namespace Flurry.Neo.Flow

/-- Execute exactly k transitions. Exhausting k does not cause a language
    trap or an observation. Steps after termination give no witness. -/
def drive (sv : Services) (g : Graph) : Nat → State → Option (Trace × State)
  | 0, s => some ([],s)
  | k+1, s => do
    let (head,t) ← stepWith sv g s
    let (tail,u) ← drive sv g k t
    return (head ++ tail,u)

theorem drive_sound {sv : Services} {g : Graph} {k : Nat} {s t : State} {tr : Trace}
    (h : drive sv g k s = some (tr,t)) : (machineWith sv g).Path s tr t := by
  induction k generalizing s tr with
  | zero =>
    cases h
    exact .nil _
  | succ k ih =>
    cases hs : stepWith sv g s with
    | none => simp [drive,hs] at h
    | some pair =>
      obtain ⟨a,r⟩ := pair
      cases hr : drive sv g k r with
      | none => simp [drive,hs,hr] at h
      | some rest =>
        obtain ⟨b,u⟩ := rest
        have he : some (a++b,u) = some (tr,t) := by
          simpa [drive,hs,hr] using h
        cases he
        exact .next hs (ih hr)

theorem drive_complete {sv : Services} {g : Graph} {s t : State} {tr : Trace}
    (h : (machineWith sv g).Path s tr t) :
    ∃ k, drive sv g k s = some (tr,t) := by
  induction h with
  | nil s => exact ⟨0,rfl⟩
  | @next s t u a b edge _ ih =>
    obtain ⟨k,hk⟩ := ih
    change stepWith sv g s = some (a,t) at edge
    exact ⟨k+1, by simp [drive,edge,hk]⟩

/-- A checked, exact-length termination certificate. The same start
    condition, complete trace, exit and memory are used by host refinement. -/
def execute (sv : Services) (g : Graph) (input : Input) (k : Nat) : Option Outcome := do
  guard g.valid
  let (trace,t) ← drive sv g k (start g input)
  let (exit,mem) ← finish t
  return { exit,mem,trace }

theorem execute_iff (sv : Services) (g : Graph) (input : Input) (o : Outcome) :
    (∃ k, execute sv g input k = some o) ↔ (machineWith sv g).Returns input o := by
  constructor
  · rintro ⟨k,h⟩
    cases hg : g.valid with
    | false => simp [execute,guard,hg] at h; cases h
    | true =>
      cases he : drive sv g k (start g input) with
      | none => simp [execute,hg,he] at h
      | some pair =>
        obtain ⟨a,t⟩ := pair
        cases ht : finish t with
        | none => simp [execute,hg,he,ht] at h
        | some result =>
          obtain ⟨x,m⟩ := result
          have eq : (⟨x,m,a⟩ : Outcome) = o := by
            simpa [execute,guard,hg,he,ht] using h
          subst o
          exact ⟨t,⟨start g input,⟨hg,rfl⟩,drive_sound he⟩,ht⟩
  · rintro ⟨t,⟨s,initial,path⟩,final⟩
    change g.valid = true ∧ start g input = s at initial
    obtain ⟨hg,rfl⟩ := initial
    obtain ⟨k,hk⟩ := drive_complete path
    change finish t = some (o.exit,o.mem) at final
    exact ⟨k, by simp [execute,guard,hg,hk,final]⟩

theorem never_blocks (sv : Services) (g : Graph) (input : Input) (trace : Trace) :
    ¬ (machineWith sv g).Blocks input trace := by
  rintro ⟨s,_,hstep,hfinal⟩
  exact (progress sv g s).elim hstep hfinal

end Flurry.Neo.Flow
