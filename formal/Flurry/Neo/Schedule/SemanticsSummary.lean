import Flurry.Neo.Schedule.SemanticsRows

namespace Flurry.Neo.Schedule.Semantics

open Mach

/-- A block denotes a partial pure transfer, followed by zero or more
arbitrary pinned transitions and their pure continuations. The transfers
include the counter, provenance and flags and use the original RegFile. -/
abbrev Transfer := Option State → Option State
abbrev Summary := Transfer × List (Inst × Transfer)

def prepend (f : Func) (i : Inst) (k : Summary) : Summary :=
  if ready i then (k.1 ∘ stateStep f i, k.2) else (id, (i,k.1)::k.2)

def summary (f : Func) : List Inst → Summary
  | [] => (id, [])
  | i :: xs => prepend f i (summary f xs)

theorem same_summary {f g : Func} (pool : f.imm64Pool = g.imm64Pool) (xs : List Inst) :
    summary f xs = summary g xs := by
  induction xs with
  | nil => rfl
  | cons i xs ih => simp only [summary, ih, prepend, same_state_step pool]

private theorem prepend_commutes {c : Context} {a b : Inst}
    (safe : allowed c a b = true) (ha : ready a = true) (hb : ready b = true)
    (k : Summary) :
    prepend c.func a (prepend c.func b k) = prepend c.func b (prepend c.func a k) := by
  simp only [prepend, ha, hb, ite_true, Prod.mk.injEq, and_true]
  funext s
  exact congrArg k.1 (state_commutes c.func a b (Bool.and_eq_true_iff.mp safe).1 s)

def Honest (c : Context) (xs : List Inst) : Prop :=
  ∀ i ∈ xs, barrier c i = false → ready i = true

private theorem summary_pull {c : Context} {i : Inst} {xs ys : List Inst}
    (ok : pull (allowed c) i xs = some ys) (safe : Honest c xs) :
    xs.Perm (i :: ys) ∧ summary c.func xs = prepend c.func i (summary c.func ys) := by
  induction xs generalizing ys with
  | nil => contradiction
  | cons a xs ih =>
    rw [pull] at ok
    split at ok
    · rename_i h
      subst a
      cases ok
      exact ⟨.refl _, rfl⟩
    · split at ok
      · rename_i crossing
        cases e : pull (allowed c) i xs with
        | none => simp [e] at ok
        | some rest =>
          simp [e] at ok
          subst ys
          obtain ⟨perm, eq⟩ := ih e (fun j hj => safe j (List.mem_cons_of_mem _ hj))
          have ha := safe a (by simp) (no_cross crossing).1
          have hi := safe i (List.mem_cons_of_mem a (perm.mem_iff.mpr (by simp))) (no_cross crossing).2
          exact ⟨(perm.cons a).trans (.swap _ _ _),
            (congrArg (prepend c.func a) eq).trans (prepend_commutes crossing ha hi _)⟩
      · contradiction

theorem summary_checked {c : Context} {xs ys : List Inst}
    (ok : check (allowed c) xs ys = true) (safe : Honest c xs) :
    summary c.func xs = summary c.func ys := by
  induction ys generalizing xs with
  | nil =>
    cases xs with
    | nil => rfl
    | cons => contradiction
  | cons i ys ih =>
    rw [check] at ok
    cases e : pull (allowed c) i xs with
    | none => simp [e] at ok
    | some rest =>
      rw [e] at ok
      obtain ⟨perm, eq⟩ := summary_pull e safe
      have h := ih ok (fun j hj => safe j (perm.mem_iff.mpr (List.mem_cons_of_mem i hj)))
      exact eq.trans (congrArg (prepend c.func i) h)

theorem summary_window (f : Func) (xs : List Inst) :
    ∃ front rest, xs = front ++ rest ∧ (∀ i ∈ front, ready i = true) ∧
      (summary f xs).1 = run (stateStep f) front ∧
      ((rest = [] ∧ (summary f xs).2 = []) ∨
       ∃ i tail, rest = i :: tail ∧
         (summary f xs).2 = (i,(summary f tail).1) :: (summary f tail).2) := by
  induction xs with
  | nil => exact ⟨[], [], rfl, by simp, rfl, .inl ⟨rfl,rfl⟩⟩
  | cons i xs ih =>
    cases hi : ready i with
    | false =>
      refine ⟨[], i :: xs, rfl, by simp, ?_, .inr ⟨i, xs, rfl, ?_⟩⟩ <;>
        simp only [summary, prepend, hi, Bool.false_eq_true, ite_false] <;> rfl
    | true =>
      obtain ⟨front, rest, split, allReady, eval, tail⟩ := ih
      refine ⟨i :: front, rest, by rw [List.cons_append, ← split], ?_, ?_, ?_⟩
      · simpa [hi] using allReady
      · simp only [summary, prepend, hi, ite_true, eval]
        rfl
      · simp only [summary, prepend, hi, ite_true]
        exact tail

end Flurry.Neo.Schedule.Semantics
