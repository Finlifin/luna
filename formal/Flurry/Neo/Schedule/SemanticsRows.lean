import Flurry.Neo.Schedule.Execution
import Flurry.Neo.Pipeline.Simulation
import Flurry.Neo.Pipeline.Finite

/-!
The scheduler may commute only operations whose partial register evaluator
describes *all* their possible transitions. For example, a malformed LEA
could otherwise run the frame-address fallback after register evaluation
fails. Requiring one definition and the right arity excludes this case.
No assumption of successful reads is needed, even for cyclic CFGs.
-/

namespace Flurry.Neo.Schedule.Semantics

open Mach

def unary : List Opcode := [
  .x86 .mov_rr64, .x86 .mov_rr32, .x86 .mov_ri64, .x86 .mov_ri32,
  .x86 .movsxd_rr, .x86 .movzx_r64_r8, .x86 .movzx_r64_r16,
  .arm .mov_rr64, .arm .mov_rr32, .arm .sxtw_r64]

def binary : List Opcode := [
  .x86 .lea_disp, .x86 .lea_disp32,
  .arm .add_rr64, .arm .sub_rr64, .arm .mul_rr64, .arm .and_rr64,
  .arm .orr_rr64, .arm .eor_rr64]

def indexed : List Opcode := [.x86 .lea_sib, .x86 .lea_sib32]

set_option maxRecDepth 8192

def ready (i : Inst) : Bool :=
  (i.defs.length == 1) &&
    (((unary.any (fun op => decide (i.op = op))) && i.inputs.length == 1) ||
     ((binary.any (fun op => decide (i.op = op))) && i.inputs.length == 2) ||
     ((indexed.any (fun op => decide (i.op = op))) && i.inputs.length == 4))

private theorem ready_parts {i : Inst} (h : ready i = true) :
    i.defs.length = 1 ∧ ((i.op ∈ unary ∧ i.inputs.length = 1) ∨
     (i.op ∈ binary ∧ i.inputs.length = 2) ∨
     (i.op ∈ indexed ∧ i.inputs.length = 4)) := by
  simpa [ready, List.any_eq_true, or_assoc] using h

private theorem map_size {α β : Type} {k : α → Option β} {xs : List α} {ys : List β}
    (ok : xs.mapM k = some ys) : ys.length = xs.length := by
  induction xs generalizing ys with
  | nil => simp at ok; subst ys; rfl
  | cons x xs ih =>
    cases h : k x <;> cases e : xs.mapM k <;> simp [List.mapM_cons, h, e] at ok
    subst ys
    simp [ih e]

set_option maxRecDepth 4096 in
set_option maxHeartbeats 1000000 in
private theorem result_exists {i : Inst} {xs : List Nat}
    (good : ready i = true) (len : xs.length = i.inputs.length) :
    ∃ v, evalPure i.op xs = some v := by
  rcases (ready_parts good).2 with ⟨op, size⟩ | ⟨op, size⟩ | ⟨op, size⟩
  · rw [size] at len
    obtain ⟨x, rfl⟩ := List.length_eq_one_iff.mp len
    simp only [unary, List.mem_cons, List.not_mem_nil, or_false] at op
    rcases op with h|h|h|h|h|h|h|h|h|h <;> rw [h] <;> exact ⟨_, rfl⟩
  · rw [size] at len
    obtain _|⟨x, xs⟩ := xs
    · simp at len
    obtain ⟨y, rfl⟩ := List.length_eq_one_iff.mp (by simpa using len : xs.length = 1)
    simp only [binary, List.mem_cons, List.not_mem_nil, or_false] at op
    rcases op with h|h|h|h|h|h|h|h <;> rw [h] <;> exact ⟨_, rfl⟩
  · rw [size] at len
    cases xs with | nil => simp at len | cons x xs =>
      cases xs with | nil => simp at len | cons y xs =>
        cases xs with | nil => simp at len | cons z xs =>
          obtain ⟨d, rfl⟩ := List.length_eq_one_iff.mp (by simpa using len : xs.length = 1)
          simp only [indexed, List.mem_cons, List.not_mem_nil, or_false] at op
          rcases op with h|h <;> rw [h] <;> exact ⟨_, rfl⟩

private theorem reads_fail {f : Func} {i : Inst} {r : RegFile}
    (good : ready i = true) (fail : runPure f i r = none) :
    i.inputs.mapM (readInput f r) = none := by
  cases e : i.inputs.mapM (readInput f r) with
  | none => rfl
  | some xs =>
    obtain ⟨d, hd⟩ := List.length_eq_one_iff.mp (ready_parts good).1
    obtain ⟨v, hv⟩ := result_exists good (map_size e)
    rw [runPure_intro hd e hv] at fail
    contradiction

set_option maxHeartbeats 1000000 in
private theorem no_fallback {i : Inst} (good : ready i = true) (s : State) :
    fenceEvent i = none ∧ decodeAtomic s i = none ∧ memOp i.op = none ∧
      invocation s i = none := by
  have opts : i.op ∈ unary ++ binary ++ indexed := by
    simp only [List.mem_append]
    rcases (ready_parts good).2 with h|h|h
    · exact .inl (.inl h.1)
    · exact .inl (.inr h.1)
    · exact .inr h.1
  cases i with
  | mk id op ops flags cls chain =>
    simp only [List.mem_append, unary, binary, indexed, List.mem_cons,
      List.not_mem_nil, or_false] at opts
    unfold invocation
    generalize collectValues _ _ = vs
    rcases opts with ((h|h|h|h|h|h|h|h|h|h) | (h|h|h|h|h|h|h|h)) | (h|h) <;>
      subst op <;> refine ⟨rfl, rfl, rfl, ?_⟩ <;> cases vs <;> rfl

theorem pure_exact {i : Inst} (good : ready i = true) (host : Host) (f : Func) (s : State) :
    execute host f s i = (stateStep f i (some s)).map (fun t => ([], t)) := by
  unfold execute
  cases e : runPure f i s.regs with
  | some r => simp [stateStep, e]
  | none =>
    obtain ⟨ef, ea, em, ec⟩ := no_fallback good s
    simp [ef, ea, em, ec, reads_fail good e, stateStep, e]

end Flurry.Neo.Schedule.Semantics
