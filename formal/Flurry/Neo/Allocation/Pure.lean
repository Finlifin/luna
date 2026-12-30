import Flurry.Neo.Allocation.Simulation
import Flurry.Neo.Mach.Pure

/-! Specialization to the actual Mach evaluator. Neither immediates nor
    literals in the constant pool occupy an allocator use position. -/
namespace Flurry.Neo.Allocation
open Mach

def logicalRegs (f : Func) (s : File (Option Nat)) : RegFile :=
  fun v => s (.v (canon f v))

def allocatedRegs (f : Func) (p : Point) (s : File (Option Nat)) : RegFile :=
  fun v => edits s (editsAt f p true) (place (binding f v).2)

private theorem collect_congr {xs : List Operand} {a b : Operand → Option Nat}
    (h : ∀ x ∈ xs, a x = b x) : xs.mapM a = xs.mapM b := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    have head := h x List.mem_cons_self
    have tail := ih (fun y hy => h y (List.mem_cons_of_mem _ hy))
    rw [List.mapM_cons, List.mapM_cons, head, tail]

variable {f : Func} {cfg : Config} {cert : Certificate} {p : Point}
  {i : Inst} {s : File (Option Nat)}

theorem collect_inputs (ok : validate f cfg cert = true)
    (ha : rowArc f cfg p i ∈ arcs f cfg) (h : Models s (factsAt cert p)) :
    i.inputs.mapM (readInput f (logicalRegs f s)) =
      i.inputs.mapM (readInput f (allocatedRegs f p s)) := by
  apply collect_congr
  intro o ho
  by_cases hu : o.isUse = true
  · have member : o.payload ∈ i.uses :=
      List.mem_map.mpr ⟨o, List.mem_filter.mpr ⟨(List.mem_filter.mp ho).1,hu⟩,rfl⟩
    have eq := List.map_eq_map_iff.mp (row_inputs ok ha h) _ member
    simp only [readInput, hu, ite_true]
    exact eq
  · simp [readInput, hu]

def compute (f : Func) (i : Inst) (rf : RegFile) : Option Nat := do
  let args ← i.inputs.mapM (readInput f rf)
  evalPure i.op args

/-- Includes refusal on an undefined input, bad constant index, unsupported
    opcode or exceptional arithmetic. No totalization of those cases. -/
theorem compute_equal (ok : validate f cfg cert = true)
    (ha : rowArc f cfg p i ∈ arcs f cfg) (h : Models s (factsAt cert p)) :
    compute f i (logicalRegs f s) = compute f i (allocatedRegs f p s) := by
  unfold compute
  rw [collect_inputs ok ha h]

theorem pure_step (ok : validate f cfg cert = true)
    (ha : rowArc f cfg p i ∈ arcs f cfg) (h : Models s (factsAt cert p))
    {r : RegFile} (hs : runPure f i (logicalRegs f s) = some r) :
    ∃ d v, i.defs = [d] ∧ r = writeReg (logicalRegs f s) d v ∧
      runPure f i (allocatedRegs f p s) = some (writeReg (allocatedRegs f p s) d v) ∧
      compute f i (allocatedRegs f p s) = some v := by
  obtain ⟨d,xs,v,hd,hx,hv,hr⟩ := runPure_effect hs
  rw [collect_inputs ok ha h] at hx
  refine ⟨d,v,hd,hr,?_,?_⟩
  · simp [runPure, hd, hx, hv]
  · simp [compute, hx, hv]

end Flurry.Neo.Allocation
