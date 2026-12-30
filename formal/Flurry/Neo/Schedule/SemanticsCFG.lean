import Flurry.Neo.Schedule.SemanticsSummary

namespace Flurry.Neo.Schedule.Semantics

open Mach

def targets (b : Block) := b.insts.map Inst.targets

def protect (p : Policy) : Policy :=
  {p with movable := fun i => p.movable i && ready i}

/-- Check the extra local prerequisites for the full-machine proof.
The target column includes the empty entries, preserving positions of
repeated edges to the same successor across the whole instruction list.
If a nominally movable opcode occurs in a different operand form (e.g.
a frame LEA), replay again with that form pinned. Thus unchanged rows
and independent motion on either side of these barriers are accepted. -/
def safe (p : Policy) (f g : Func) : Bool :=
  ((f.blocks.all fun b => b.insts.all fun i => !p.movable i || ready i) ||
      validate (protect p) f g) &&
    decide (f.blocks.map targets = g.blocks.map targets)

structure Certified (p : Policy) (f g : Func) : Prop where
  checked : validate p f g = true
  domain : safe p f g = true

namespace Certified

variable {p : Policy} {f g : Func} (a : Certified p f g)
include a

theorem pool : f.imm64Pool = g.imm64Pool := verified_pool a.checked

theorem length : f.blocks.length = g.blocks.length :=
  of_decide_eq_true (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp a.checked).2).1

theorem paired {idx : Nat} {b : Block} (e : f.blocks[idx]? = some b) :
    ∃ d, g.blocks[idx]? = some d ∧ b.params = d.params ∧ b.succs = d.succs ∧
      targets b = targets d ∧ summary f b.insts = summary g d.insts := by
  obtain ⟨d, atD, pair⟩ := verified_pair a.checked e
  obtain ⟨params, _, edges⟩ := verified_edges pair
  have h := Bool.and_eq_true_iff.mp a.domain
  have same := congrArg (fun xs : List (List (List Nat)) => xs[idx]?) (of_decide_eq_true h.2)
  refine ⟨d, atD, params, edges, by simpa [e, atD] using same, ?_⟩
  apply Eq.trans _ (same_summary a.pool d.insts)
  rcases Bool.or_eq_true_iff.mp h.1 with readyRows | replay
  · have rows := List.all_eq_true.mp readyRows b (List.mem_of_getElem? e)
    apply summary_checked (verified_order pair)
    intro i hi unpinned
    have m : p.movable i = true := by
      cases mov : p.movable i with
      | true => rfl
      | false => simp [barrier, Policy.atBlock, context, mov] at unpinned
    simpa [m] using List.all_eq_true.mp rows i hi
  · obtain ⟨d', atD', pair'⟩ := verified_pair replay e
    have eq := Option.some.inj (atD'.symm.trans atD)
    subst d'
    apply summary_checked (verified_order pair')
    intro i _ unpinned
    cases hit : ready i with
    | true => rfl
    | false => simp [barrier, Policy.atBlock, context, protect, hit] at unpinned

theorem missing {idx : Nat} (h : f.blocks[idx]? = none) : g.blocks[idx]? = none := by
  rw [List.getElem?_eq_none_iff, ← a.length]
  exact List.getElem?_eq_none_iff.mp h

theorem jump_eq (s : State) (dst : Nat) : jump f s dst = jump g s dst := by
  cases e : f.blocks[s.block]? with
  | none => simp [jump,e,a.missing e]
  | some b =>
    obtain ⟨d, atD, _, edges, column, _⟩ := a.paired e
    have same : b.branchEdge s.pos dst = d.branchEdge s.pos dst := by
      have prefixes := congrArg (List.take s.pos) column
      simp only [targets] at prefixes
      simp only [Block.branchEdge, edges, List.flatMap_def, List.map_take, prefixes]
    cases he : d.branchEdge s.pos dst with
    | none => simp [jump,e,atD,same,he]
    | some edge =>
      cases h : f.blocks[edge.target]? with
      | none => simp [jump,e,atD,same,he,h,a.missing h]
      | some src =>
        obtain ⟨toB, lookup, params, _⟩ := a.paired h
        simp [jump,e,atD,same,he,h,lookup,params]

theorem execute_eq (host : Host) (s : State) (i : Inst) :
    execute host f s i = execute host g s i := by
  have readEq : readInput f = readInput g := by
    funext r o
    simp only [readInput, a.pool]
  have ctl : controlStep f s i = controlStep g s i := by
    funext xs
    simp only [controlStep, a.jump_eq]
  simp only [execute, runPure, readEq, ctl]

theorem init_eq (input : Input) : init f input = init g input := by
  have same := of_decide_eq_true (Bool.and_eq_true_iff.mp a.checked).1
  have entry : f.entry = g.entry := by have h := congrArg Func.entry same; exact h
  have slots : f.slots = g.slots := by have h := congrArg Func.slots same; exact h
  cases e : f.blocks[f.entry]? with
  | none => simp only [init, ← entry, slots, e, a.missing e]
  | some b =>
    obtain ⟨d, atD, params, _⟩ := a.paired e
    simp [init, ← entry, slots, e, atD, params]

end Certified
end Flurry.Neo.Schedule.Semantics
