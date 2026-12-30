import Flurry.Neo.Allocation.Replay

/-! Target masks and structural checks corresponding to mach_ir/src/{ir,
ra_liveness, ra_verify, ra_spill}. The input is the post-materialization
Mach.Func. Register numbers are raw PReg encodings, including 96 for FLAGS.
The certificate checker is deliberately conservative for malformed metadata. -/
namespace Flurry.Neo.Allocation
open Mach

structure Config where
  avx512 : Bool := false
  /-- Set when the prologue and epilogue are explicit allocator edits.
      Otherwise caller-visible saves must be justified by the emitter. -/
  explicitSaves : Bool := false
  deriving Repr, Inhabited

def allRegs : List Nat := List.range 72 ++ [96]

def physicalCount (a : TargetArch) (cfg : Config) : Nat → Nat
  | 0 => if a == .aarch64 then 32 else 16
  | 1 => if a == .aarch64 || cfg.avx512 then 32 else 16
  | 2 => if a == .aarch64 then 0 else 8
  | 3 => 1
  | _ => 0

def allocableMask (a : TargetArch) (cfg : Config) : Nat → Nat
  | 0 => if a == .aarch64 then 0x1ff8ffff else 0xf3cf
  | 1 => if a == .aarch64 then 0x3fffffff else if cfg.avx512 then 0xffff3fff else 0x3fff
  | 2 => if a == .aarch64 then 0 else 0x3e
  | 3 => 1
  | _ => 0

def callerMask (a : TargetArch) (cfg : Config) : Nat → Nat
  | 0 => if a == .aarch64 then 0x3ffff else 0xfc7
  | 1 => if a == .aarch64 then 0xffff00ff else if cfg.avx512 then 0xffffffff else 0xffff
  | 2 => if a == .aarch64 then 0 else 0xff
  | 3 => 1
  | _ => 0

def calleeMask (a : TargetArch) : Nat → Nat
  | 0 => if a == .aarch64 then 0x1ff80000 else 0xf008
  | 1 => if a == .aarch64 then 0xff00 else 0
  | _ => 0

def inMask (m : Nat → Nat) (p : Nat) : Bool := (m (p / 32)).testBit (p % 32)

def calleeRegs (f : Func) : List Nat := allRegs.filter (inMask (calleeMask f.arch))

def enforceSaves (f : Func) (cfg : Config) : Bool :=
  cfg.explicitSaves || f.slots.any (fun d => d.kind == .callee_save)

/-- clobber_preg, implicit FLAGS writers and calls are cumulative. -/
def killed (f : Func) (cfg : Config) (i : Inst) (p : Nat) : Bool :=
  (i.flags.isCall && inMask (callerMask f.arch cfg) p) ||
  ((i.flags.defsFlags || i.flags.isMacroFusible) && p == 96) ||
  i.operands.any fun o => o.role == .clobber_preg && o.aux == p

/-- AAPCS64 preserves D8..D15, not the upper half of Q8..Q15. At a
    whole-register abstraction a call conservatively destroys the entire
    vector. Restoring an explicit full-width spill proves the value again. -/
def killedWhole (f : Func) (cfg : Config) (i : Inst) (p : Nat) : Bool :=
  killed f cfg i p || (i.flags.isCall && f.arch == .aarch64 && 40 ≤ p && p < 48)

def home (f : Func) (v : Nat) : Option PhysLoc := f.assigned[v]?.join

def canonFuel (f : Func) : Nat → Nat → Nat
  | 0, v => v
  | n+1, v =>
    match f.origAlias[v]?.join with
    | none => v
    | some u => if u == v then v else canonFuel f n u

def canon (f : Func) (v : Nat) : Nat := canonFuel f 16 v

def stableAlias (f : Func) (v : Nat) : Bool :=
  let w := canon f v
  w < f.classes.length && f.classes[w]? == f.classes[v]? &&
    (f.origAlias[w]?.join).getD w == w

def capacity (d : SpillSlot) : Nat := if d.sizeBytes == 0 then 8 else d.sizeBytes

def alignment (d : SpillSlot) : Nat := if d.alignBytes == 0 then 8 else d.alignBytes

def validPlace (f : Func) (cfg : Config) (c : RegClass) (dst : Bool) : PhysLoc → Bool
  | .reg p => c.accepts p && p % 32 < physicalCount f.arch cfg c.bank
  | .stack j =>
    match f.slots[j]? with
    | none => false
    | some d => j < 2^30 && decide (c ≠ .flags) && c.byteSize ≤ capacity d
  | .remat k => !dst && k < 2^30
  | .recipe id =>
    !dst && id < 2^29 && f.blocks.any (fun b => b.insts.any (fun i => i.id == id))

def validVReg (f : Func) (cfg : Config) (v : Nat) : Bool :=
  match f.classes[v]?, home f v with
  | some c, some l =>
    stableAlias f v && validPlace f cfg c false l &&
      (l.token?.isNone || l.token? == f.rematConst[v]?.join)
  | _, _ => false

def distinctHomes (f : Func) (vs : List Nat) : Bool :=
  let writable := (vs.filterMap (home f)).filter (fun l => l.token?.isNone)
  decide (writable.Nodup ∧ (vs.map (canon f)).Nodup)

def operandOK (f : Func) (cfg : Config) (i : Inst) (o : Operand) : Bool :=
  let bound := o.payload < 2^32 && o.aux < 256 && o.flags < 256
  let atHome := home f o.payload
  let vOk := validVReg f cfg o.payload &&
    (f.classes[o.payload]?.map RegClass.bank == some o.cls.bank)
  bound && match o.role with
  | .fixed_def | .fixed_use =>
    vOk && validPlace f cfg o.cls true (.reg o.aux) && decide (atHome = some (.reg o.aux))
  | .clobber_preg => validPlace f cfg o.cls true (.reg o.aux)
  | .tied_use_vreg =>
    match i.operands[o.aux]? with
    | some d => vOk && d.isDef && decide (home f d.payload = atHome)
    | none => false
  | .early_def_vreg => vOk && i.uses.all (fun u => decide (home f u ≠ atHome))
  | .use_vreg | .def_vreg => vOk
  | .mem_slot => o.payload < f.slots.length
  | .block_target => o.payload < f.blocks.length
  | .imm64_idx => o.payload < f.imm64Pool.length
  | .imm32 | .sym_ref => true

def instOK (f : Func) (cfg : Config) (i : Inst) : Bool :=
  i.op.arch == f.arch && distinctHomes f i.defs && i.operands.all (operandOK f cfg i)

def edgeOK (f : Func) (cfg : Config) (e : Edge) : Bool :=
  match f.blocks[e.target]? with
  | none => false
  | some dest =>
    e.args.length == dest.params.length &&
    e.args.all (validVReg f cfg) &&
    (e.args.zip dest.params).all (fun p => f.classes[p.1]? == f.classes[p.2]?)

def blockOK (f : Func) (cfg : Config) (b : Block) : Bool :=
  distinctHomes f b.params && b.params.all (validVReg f cfg) &&
  b.insts.all (instOK f cfg) && b.succs.all (edgeOK f cfg)

def editOK (f : Func) (cfg : Config) (m : EditMove) : Bool :=
  match f.blocks[m.block]? with
  | none => false
  | some b => m.pos < b.insts.length &&
    validPlace f cfg m.cls false m.src && validPlace f cfg m.cls true m.dst

def copyOK (f : Func) (cfg : Config) (m : EdgeCopy) : Bool :=
  match f.blocks[m.fromBlock]?.bind (fun b => b.succs[m.succPos]?) with
  | none => false
  | some e => e.target == m.toBlock &&
    validPlace f cfg m.cls false m.src && validPlace f cfg m.cls true m.dst

def rowsOK (f : Func) (cfg : Config) : Bool :=
  f.arch != .wasm32 && f.entry < f.blocks.length &&
  f.edits.all (editOK f cfg) && f.copies.all (copyOK f cfg) &&
  f.blocks.all (blockOK f cfg)

theorem entry_exists {f : Func} {cfg : Config} (h : rowsOK f cfg = true) :
    f.entry < f.blocks.length := by
  simp only [rowsOK, Bool.and_eq_true, decide_eq_true_eq] at h
  exact h.1.1.1.2

theorem valid_tie {f : Func} {cfg : Config} {i : Inst} {o : Operand}
    (h : operandOK f cfg i o = true) (ht : o.role = .tied_use_vreg) :
    ∃ d, i.operands[o.aux]? = some d ∧ d.isDef = true ∧ home f d.payload = home f o.payload := by
  simp only [operandOK, ht, Bool.and_eq_true] at h
  obtain ⟨_, h⟩ := h
  cases he : i.operands[o.aux]? with
  | none => simp [he] at h
  | some d =>
    simp [he] at h
    exact ⟨d, rfl, h.1.2, h.2⟩

theorem early_disjoint {f : Func} {cfg : Config} {i : Inst} {o : Operand}
    (h : operandOK f cfg i o = true) (ht : o.role = .early_def_vreg)
    {v : Nat} (hv : v ∈ i.uses) : home f v ≠ home f o.payload := by
  simp only [operandOK, ht, Bool.and_eq_true] at h
  have ne := List.all_eq_true.mp h.2.2 v hv
  simpa using ne

theorem fixed_home {f : Func} {cfg : Config} {i : Inst} {o : Operand}
    (h : operandOK f cfg i o = true) (ht : o.role = .fixed_def ∨ o.role = .fixed_use) :
    home f o.payload = some (.reg o.aux) := by
  rcases ht with ht | ht <;> simp [operandOK, ht] at h <;> exact h.2.2

theorem stack_capacity {f : Func} {cfg : Config} {c : RegClass} {j : Nat} {dst : Bool}
    (h : validPlace f cfg c dst (.stack j) = true) :
    ∃ d, f.slots[j]? = some d ∧ c ≠ .flags ∧ c.byteSize ≤ capacity d := by
  cases he : f.slots[j]? with
  | none => simp [validPlace, he] at h
  | some d =>
    simp [validPlace, he] at h
    exact ⟨d, rfl, h.1.2, h.2⟩

end Flurry.Neo.Allocation
