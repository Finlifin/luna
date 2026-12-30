import Flurry.Neo.Mach.Model

/-!
Read the flat arrays in mach_ir/src/ir.fl. The raw object is a snapshot
after a committed epoch. Undo entries and source spans do not participate
in execution. Rejected slices never turn into empty slices.
-/
namespace Flurry.Neo.Mach.Raw

structure Slice where
  start : Nat := 0
  len : Nat := 0
  deriving Repr, DecidableEq, Inhabited

def Slice.get (s : Slice) (xs : List α) : Option (List α) :=
  if s.start + s.len ≤ xs.length ∧ s.start + s.len < 2^32 then
    some ((xs.drop s.start).take s.len)
  else none

theorem Slice.get_spec {xs ys : List α} {s : Slice} (h : s.get xs = some ys) :
    s.start + s.len ≤ xs.length ∧ ys.length = s.len ∧
    ∀ k, k < s.len → ys[k]? = xs[s.start+k]? := by
  unfold get at h
  split at h
  · rename_i ok
    cases h
    refine ⟨ok.1, ?_, ?_⟩
    · rw [List.length_take, List.length_drop, Nat.min_eq_left (by omega)]
    · intro k hk
      simp [hk, List.getElem?_drop]
  · contradiction

structure Row where
  opcode : Nat
  flags : InstFlags := {}
  schedClass : Nat := 0
  memChain : Nat := 0
  operands : Slice := {}

structure BlockRow where
  insts : Slice := {}
  params : Slice := {}
  succs : Slice := {}
  preds : Slice := {}
  edgeArgs : Slice := {}
  execWeight : Nat := 1
  loopDepth : Nat := 0
  isCold : Bool := false
  isLoopHeader : Bool := false
  alignBytes : Nat := 1

structure MachFunc where
  arch : TargetArch
  name : Nat
  callConv : MachCallConv
  budget : Option Nat := none
  ssaValid : Bool := true
  epoch : Nat := 0
  splRoot : Option Nat := none
  hot : List Row := []
  operands : List Operand := []
  vregClasses : List RegClass := []
  vregDefInst : List (Option Nat) := []
  vregRematConst : List (Option Nat) := []
  vregOrigAlias : List (Option Nat) := []
  vregAssigned : List (Option PhysLoc) := []
  blocks : List BlockRow := []
  blockInsts : List Nat := []
  blockParams : List VReg := []
  blockSuccs : List Nat := []
  blockPreds : List Nat := []
  edgeArgs : List VReg := []
  splNodes : List SplKind := []
  imm64Pool : List Nat := []
  spillSlots : List SpillSlot := []
  edits : List EditMove := []
  edgeCopies : List EdgeCopy := []

/-- Neo's `try_new_vreg` extends every per-register column except the
    lazily allocated assignments. `try_assign_vreg` catches that column up
    on demand. The committed wire count is checked *before* completing
    the missing suffix, so a truncated capture cannot invent a null home.
    The ordinary dense decoder below remains strict. -/
def MachFunc.completeAssignments (f : MachFunc) (count : Nat)
    (_checked : f.vregAssigned.length = count ∧ count ≤ f.vregClasses.length) : MachFunc :=
  { f with vregAssigned :=
      f.vregAssigned ++ List.replicate (f.vregClasses.length - count) none }

theorem MachFunc.complete_length (f : MachFunc) (count : Nat)
    (h : f.vregAssigned.length = count ∧ count ≤ f.vregClasses.length) :
    (f.completeAssignments count h).vregAssigned.length = f.vregClasses.length := by
  simp only [completeAssignments, List.length_append, List.length_replicate]
  omega

/-- `assigned_loc` reads a missing index as null, including registers
    appended after an earlier allocation. This agrees pointwise with the
    home lookup used by the allocation checker. -/
theorem MachFunc.complete_lookup (f : MachFunc) (count i : Nat)
    (h : f.vregAssigned.length = count ∧ count ≤ f.vregClasses.length) :
    (f.completeAssignments count h).vregAssigned[i]?.join =
      f.vregAssigned[i]?.join := by
  unfold completeAssignments
  by_cases hi : i < f.vregAssigned.length
  · simp only [List.getElem?_append_left hi]
  · have le := Nat.le_of_not_lt hi
    simp only [List.getElem?_append_right le, List.getElem?_replicate,
      List.getElem?_eq_none_iff.mpr le]
    split <;> rfl

theorem MachFunc.complete_dense (f : MachFunc)
    (h : f.vregAssigned.length = f.vregClasses.length) :
    f.completeAssignments f.vregClasses.length ⟨h, Nat.le_refl _⟩ = f := by
  simp [completeAssignments]

def MachFunc.readInst (f : MachFunc) (id : Nat) : Option Inst := do
  let row ← f.hot[id]?
  let op ← Opcode.decode f.arch row.opcode
  let os ← row.operands.get f.operands
  return { id, op, operands := os, flags := row.flags, schedClass := row.schedClass, memChain := row.memChain }

/-- Slice by the target's arity, even when the target repeats. -/
def partitionEdges (arity : Nat → Option Nat) : List Nat → List Nat → Option (List Edge)
  | [], [] => some []
  | [], _ :: _ => none
  | t :: ts, xs => do
    let n ← arity t
    guard (n ≤ xs.length)
    let tail ← partitionEdges arity ts (xs.drop n)
    return ⟨t, xs.take n⟩ :: tail

theorem partition_exact {arity : Nat → Option Nat} {targets args : List Nat} {es : List Edge}
    (h : partitionEdges arity targets args = some es) :
    es.map Edge.target = targets ∧ es.flatMap Edge.args = args ∧
      ∀ e ∈ es, arity e.target = some e.args.length := by
  induction targets generalizing args es with
  | nil =>
    cases args <;> simp [partitionEdges] at h
    subst es
    simp
  | cons t ts ih =>
    cases ha : arity t with
    | none => simp [partitionEdges, ha] at h
    | some n =>
      by_cases hn : n ≤ args.length
      · cases ht : partitionEdges arity ts (args.drop n) with
        | none => simp [partitionEdges, guard, ha, hn, ht] at h
        | some tail =>
          have eq : (⟨t, args.take n⟩ : Edge) :: tail = es := by
            simpa [partitionEdges, guard, ha, hn, ht] using h
          subst es
          obtain ⟨hts, hxs, hall⟩ := ih ht
          refine ⟨by simp [hts], by simp [hxs], ?_⟩
          intro e he
          rcases List.mem_cons.mp he with rfl | he
          · simp [ha, Nat.min_eq_left hn]
          · exact hall e he
      · simp [partitionEdges, guard, ha, hn] at h
        contradiction

def MachFunc.readBlock (f : MachFunc) (r : BlockRow) : Option Block := do
  let ids ← r.insts.get f.blockInsts
  let insts ← ids.mapM f.readInst
  let params ← r.params.get f.blockParams
  let targets ← r.succs.get f.blockSuccs
  let preds ← r.preds.get f.blockPreds
  let args ← r.edgeArgs.get f.edgeArgs
  let succs ← partitionEdges (fun k => f.blocks[k]?.map (·.params.len)) targets args
  return { insts, params, preds, succs, execWeight := r.execWeight, loopDepth := r.loopDepth,
           isCold := r.isCold, isLoopHeader := r.isLoopHeader, alignBytes := r.alignBytes }

def MachFunc.decode (f : MachFunc) : Option Func := do
  let n := f.vregClasses.length
  guard (n < 2^32 ∧ f.hot.length < 2^32 ∧ f.blocks.length < 2^32)
  guard (f.vregDefInst.length = n ∧ f.vregRematConst.length = n ∧
    f.vregOrigAlias.length = n ∧ f.vregAssigned.length = n)
  let blocks ← f.blocks.mapM f.readBlock
  return { arch := f.arch, name := f.name, callConv := f.callConv, budget := f.budget,
           ssaValid := f.ssaValid, epoch := f.epoch, blocks, classes := f.vregClasses,
           defInst := f.vregDefInst, rematConst := f.vregRematConst, origAlias := f.vregOrigAlias,
           assigned := f.vregAssigned, splRoot := f.splRoot, splNodes := f.splNodes,
           imm64Pool := f.imm64Pool, slots := f.spillSlots, edits := f.edits, copies := f.edgeCopies }

end Flurry.Neo.Mach.Raw
