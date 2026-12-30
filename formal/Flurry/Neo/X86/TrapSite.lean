import Flurry.Neo.X86.Machine
import Flurry.Neo.Pipeline.Finite

/-! External attribution of a terminal UD2 in the byte machine. The machine
has already advanced past the decoded instruction when it sets exit.
The offset describes the first byte, not an OS signal context. -/
namespace Flurry.Neo.X86

structure TrapSite where
  pc : Nat
  reason : Fault

def TrapSite.hit (site : TrapSite) (bs : Bytes) (s : State) : Bool :=
  decide (s.pc = site.pc + 2) &&
  match decode (bs.drop site.pc) with
  | some (.ud2,rest) => decide ((bs.drop site.pc).length = rest.length + 2)
  | _ => false

def TrapSite.observe (site : TrapSite) (bs : Bytes) (s : State) : Option Exit :=
  match s.exit with
  | some (.trapped .unreachable) =>
    if site.hit bs s then some (.trapped site.reason) else s.exit
  | _ => s.exit

def TrapSite.observeMachine (site : TrapSite) (bs : Bytes) : Machine State :=
  {machine bs with final := fun s e m => site.observe bs s = some e ∧ s.mem = m}

theorem TrapSite.evidence (site : TrapSite) (bs : Bytes) (s : State)
    (changed : site.observe bs s ≠ s.exit) :
    s.exit = some (.trapped .unreachable) ∧ s.pc = site.pc+2 ∧
    ∃ rest, decode (bs.drop site.pc) = some (.ud2,rest) ∧
      (bs.drop site.pc).length = rest.length+2 := by
  unfold observe at changed
  split at changed
  · rename_i eq
    split at changed
    · rename_i h
      obtain ⟨pc,op⟩ := Bool.and_eq_true_iff.mp h
      refine ⟨eq,of_decide_eq_true pc,?_⟩
      split at op
      · exact ⟨_,by assumption,of_decide_eq_true op⟩
      · contradiction
    · contradiction
  · contradiction

theorem TrapSite.path {bs : Bytes} {s t : State} {a : Trace} (site : TrapSite)
    (p : (machine bs).Path s a t) : (site.observeMachine bs).Path s a t := by
  induction p with
  | nil => exact .nil _
  | next e _ ih => exact .next e ih

theorem TrapSite.determinate (site : TrapSite) (bs : Bytes) :
    (site.observeMachine bs).Determinate where
  step l r := step_unique _ l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1),l.2.symm.trans r.2⟩
  terminal := by
    intro s e h a t fin edge
    have done : site.observe bs s = some e := fin.1
    cases he : s.exit with
    | none => simp [observe,he] at done
    | some x =>
      have impossible := (step_terminal he bs).symm.trans edge.2
      contradiction

end Flurry.Neo.X86
