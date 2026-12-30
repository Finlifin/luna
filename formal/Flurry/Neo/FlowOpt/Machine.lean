import Flurry.Neo.FlowOpt.Constants
import Flurry.Neo.Flow.Machine

/-!
Local simulation of a rewritten packet in Neo's small-step Flow machine.
The cursor contains the rest of the source schedule. Both paths publish
the same value and ports, advance the same token clocks, and retain the
same activation stack. This lemma is local to the current program point.
-/
namespace Flurry.Neo.FlowOpt.Constants

open Flow

theorem arithmetic_dispatch (sv : Services) (g : Graph) (s : State) (i : Nat)
    (n : Node) (args : List Value) (h : arithmetic n.op = true) :
    s.dispatch sv g i n args =
      (do
        let v ← evalPure n args
        return ([], s.publish i [v])) := by
  cases n with
  | mk op => cases op <;> first | rfl | simp [arithmetic] at h

theorem eligible_details {n : Node} (ok : eligible n = true) :
    arithmetic n.op = true ∧ n.flags.dead = false ∧ n.stateIn = [] ∧ n.stateOut = [] := by
  simp only [eligible, Bool.and_eq_true, Bool.not_eq_true', List.isEmpty_iff] at ok
  grind

theorem eligible_linear (g : Graph) {n : Node} (ok : eligible n = true) :
    n.linear g = true := by
  obtain ⟨_, _, hi, ho⟩ := eligible_details ok
  simp [Node.linear, Graph.validChains, hi, ho]

theorem eligible_tokens (t : Tokens) {n : Node} (ok : eligible n = true) :
    t.advance n = t := by
  funext c
  exact Tokens.unrelated _ _ _ (by rw [(eligible_details ok).2.2.1]; simp)

def popHead (s : State) (rest : List Nat) : State :=
  { s with active := { s.active with cursor := { s.active.cursor with pending := rest } } }

theorem advance_eligible (sv : Services) (g : Graph) (s : State)
    {i : Nat} {rest : List Nat} {n : Node} {xs : List Value} {v : Value}
    (pending : s.active.cursor.pending = i :: rest)
    (row : g.node? i = some n) (ok : eligible n = true)
    (home : n.region = s.active.cursor.rid)
    (args : s.active.cursor.env.read n.inputs = some xs)
    (computed : evalPure n xs = .ok v) :
    advance sv g s = .ok ([], (popHead s rest).publish i [v]) := by
  obtain ⟨ar, live, _, _⟩ := eligible_details ok
  have reduction := arithmetic_dispatch sv g (popHead s rest) i n xs ar
  rw [computed] at reduction
  change (popHead s rest).dispatch sv g i n xs = .ok ([], (popHead s rest).publish i [v]) at reduction
  simpa [advance, pending, row, live, home, eligible_linear g ok,
    args, eligible_tokens s.active.tokens ok, popHead] using reduction

theorem folded_advance (sv : Services) (a b : Graph) (s : State)
    {i : Nat} {rest : List Nat} {n : Node} {k : Env} {d : Nat}
    (pending : s.active.cursor.pending = i :: rest)
    (source : a.node? i = some n)
    (target : b.node? i = some (asLiteral n d))
    (ok : eligible n = true) (home : n.region = s.active.cursor.rid)
    (facts : Sound k s.active.cursor.env)
    (fold : potential n k = some d) :
    advance sv b s = advance sv a s := by
  obtain ⟨xs, args, evaluated⟩ := potential_evidence facts fold
  rw [advance_eligible sv a s pending source ok home args evaluated]
  exact advance_eligible sv b s (xs := []) pending target (literal_eligible ok d) home rfl rfl

theorem folded_step (sv : Services) (a b : Graph) (s : State)
    {i : Nat} {rest : List Nat} {n : Node} {k : Env} {d : Nat}
    (pending : s.active.cursor.pending = i :: rest)
    (source : a.node? i = some n)
    (target : b.node? i = some (asLiteral n d))
    (ok : eligible n = true) (home : n.region = s.active.cursor.rid)
    (facts : Sound k s.active.cursor.env)
    (fold : potential n k = some d) :
    stepWith sv b s = stepWith sv a s := by
  cases current : s.current with
  | none =>
    simp only [stepWith, current, Option.getD_none,
      folded_advance sv a b s pending source target ok home facts fold]
  | some g => simp only [stepWith, current, Option.getD_some]

end Flurry.Neo.FlowOpt.Constants
