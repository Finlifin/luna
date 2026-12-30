import Flurry.Neo.Mach.Raw
import Flurry.Neo.Mach.Machine

namespace Flurry.Neo.Mach

def Operand.wellTyped (f : Func) (i : Inst) (o : Operand) : Bool :=
  let inRange := decide (o.payload < 2^32 ∧ o.aux < 256 ∧ o.flags < 256)
  let typed := decide (f.classes[o.payload]? = some o.cls)
  let register := if o.isUse || o.isDef then typed else true
  let detail := match o.role with
    | .fixed_use | .fixed_def | .clobber_preg => o.cls.accepts o.aux
    | .tied_use_vreg =>
      match i.operands[o.aux]? with
      | none => false
      | some d => d.isDef && d.cls.bank == o.cls.bank
    | .mem_slot => decide (o.payload < f.slots.length)
    | .block_target => decide (o.payload < f.blocks.length)
    | .imm64_idx => decide (o.payload < f.imm64Pool.length)
    | .sym_ref => decide (o.payload < 2^32 - 1)
    | _ => true
  inRange && register && detail

def Inst.valid (f : Func) (i : Inst) : Bool :=
  decide (i.id < 2^32 - 1 ∧ i.op.arch = f.arch ∧ i.memChain < 2^16 ∧
    i.schedClass < 2^16 ∧ i.flags.reserved = 0 ∧ i.defs.Nodup) &&
    i.operands.all (Operand.wellTyped f i)

def Edge.valid (f : Func) (src : Nat) (e : Edge) : Bool :=
  match f.blocks[e.target]? with
  | none => false
  | some dst =>
    decide (src ∈ dst.preds ∧ e.args.length = dst.params.length) &&
    (e.args.zip dst.params).all (fun pair =>
      decide (pair.1 < f.classes.length ∧ f.classes[pair.1]? = f.classes[pair.2]?))

theorem Edge.valid_target {f : Func} {src : Nat} {e : Edge}
    (ok : e.valid f src = true) :
    ∃ dst, f.blocks[e.target]? = some dst ∧ src ∈ dst.preds ∧
      e.args.length = dst.params.length := by
  cases h : f.blocks[e.target]? with
  | none => simp [Edge.valid, h] at ok
  | some dst =>
    simp only [Edge.valid, h, Bool.and_eq_true_iff, decide_eq_true_eq] at ok
    exact ⟨dst, rfl, ok.1⟩

def Block.valid (f : Func) (src : Nat) (b : Block) : Bool :=
  let targets := b.succs.map Edge.target
  let branches := b.insts.flatMap Inst.targets
  let parameters := b.params.all fun v => decide (v < f.classes.length)
  let forward := b.succs.all (Edge.valid f src)
  let backward := b.preds.all fun pred =>
    match f.blocks[pred]? with
    | none => false
    | some p => p.succs.any fun e => e.target == src
  let occurrences := branches.all fun dst =>
    targets.contains dst && (targets.count dst == 1 || targets.count dst == branches.count dst)
  decide (b.params.Nodup ∧ 0 < b.alignBytes ∧ b.alignBytes < 256 ∧
          b.alignBytes = 2^b.alignBytes.log2 ∧ b.execWeight < 2^32 ∧ b.loopDepth < 2^16) &&
    parameters && forward && backward && occurrences && b.insts.all (Inst.valid f)

def Func.definitions (f : Func) : List VReg :=
  f.blocks.flatMap fun b => b.params ++ b.insts.flatMap Inst.defs

def Func.instructions (f : Func) : List Inst := f.blocks.flatMap Block.insts

def Func.checkShape (f : Func) : Bool :=
  decide (f.entry < f.blocks.length ∧ f.arch ≠ .wasm32 ∧
    (f.instructions.map Inst.id).Nodup ∧ (f.ssaValid = true → f.definitions.Nodup)) &&
  (List.range f.blocks.length).all fun idx =>
    match f.blocks[idx]? with
    | none => false
    | some b => b.valid f idx

theorem Func.checkShape_block {f : Func} {b : Block} {idx : Nat}
    (ok : f.checkShape = true) (lookup : f.blocks[idx]? = some b) :
    b.valid f idx = true := by
  have bound : idx < f.blocks.length := by
    apply Decidable.by_contra
    intro h
    have hx : f.blocks[idx]? = none := List.getElem?_eq_none_iff.mpr (by omega)
    rw [hx] at lookup
    contradiction
  have good := List.all_eq_true.mp (Bool.and_eq_true_iff.mp ok).2 idx (List.mem_range.mpr bound)
  simpa only [lookup] using good

theorem Func.valid_inst {f : Func} {b : Block} {idx : Nat} {i : Inst}
    (ok : f.checkShape = true) (lookup : f.blocks[idx]? = some b) (mem : i ∈ b.insts) :
    i.valid f = true :=
  List.all_eq_true.mp (Bool.and_eq_true_iff.mp (Func.checkShape_block ok lookup)).2 _ mem

/-- A global invariant stronger than shape. The witness at each block
    consists of registers defined on all incoming paths, before binding
    its parameters. It is intentionally independent of the order of blocks. -/
def Available (before : Nat → Prop) (b : Block) (pos v : Nat) : Prop :=
  before v ∨ v ∈ b.params ∨ ∃ i ∈ b.insts.take pos, v ∈ i.defs

structure Defined (f : Func) (before : Nat → Nat → Prop) : Prop where
  entry : ∀ v, ¬before f.entry v
  inst : ∀ k b, f.blocks[k]? = some b → ∀ pos i, b.insts[pos]? = some i →
    ∀ v ∈ i.uses, Available (before k) b pos v
  target : ∀ k b, f.blocks[k]? = some b → ∀ pos i, b.insts[pos]? = some i →
    ∀ dest ∈ i.targets, ∀ edge, b.branchEdge pos dest = some edge →
      ∀ v, (v ∈ edge.args ∨ before edge.target v) → Available (before k) b pos v

structure WellFormed (f : Func) : Prop where
  shape : f.checkShape = true
  ssa : f.ssaValid = true
  dataflow : ∃ before, Defined f before

theorem WellFormed.unique {f : Func} (h : WellFormed f) : f.definitions.Nodup := by
  have hs := of_decide_eq_true (Bool.and_eq_true_iff.mp h.shape).1
  exact hs.2.2.2 h.ssa

theorem WellFormed.no_entry_undef {f : Func} {b : Block} {i : Inst}
    (h : WellFormed f) (entry : f.blocks[f.entry]? = some b)
    (first : b.insts[0]? = some i) {v : Nat} (use : v ∈ i.uses) : v ∈ b.params := by
  obtain ⟨before, hd⟩ := h.dataflow
  have seen := hd.inst _ _ entry _ _ first v use
  rcases seen with earlier | param | ⟨j, hj, _⟩
  · exact False.elim (hd.entry v earlier)
  · exact param
  · simp at hj

def accepted (r : Raw.MachFunc) : Option Func := do
  let f ← r.decode
  guard f.checkShape
  return f

theorem accepted_shape {r : Raw.MachFunc} {f : Func} (ok : accepted r = some f) :
    r.decode = some f ∧ f.checkShape = true := by
  cases h : r.decode with
  | none => simp [accepted, h] at ok
  | some g =>
    cases v : g.checkShape with
    | false => simp [accepted, guard, h, v] at ok; contradiction
    | true =>
      have eq : g = f := by simpa [accepted, guard, h, v] using ok
      subst f
      exact ⟨rfl, v⟩

end Flurry.Neo.Mach
