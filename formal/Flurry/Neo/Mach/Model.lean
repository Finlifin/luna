import Flurry.Neo.Mach.Opcodes
import Flurry.Neo.Core

namespace Flurry.Neo.Mach

/-- Target tags on serialized functions. Wasm is a different code generator. -/
inductive TargetArch where
  | x86_64 | aarch64 | wasm32
  deriving DecidableEq, BEq, Repr, Inhabited

inductive Opcode where
  | x86 (op : X86MachOp)
  | arm (op : Aarch64MachOp)
  deriving DecidableEq, BEq, Repr, Inhabited

def Opcode.arch : Opcode → TargetArch
  | .x86 _ => .x86_64
  | .arm _ => .aarch64

def Opcode.code : Opcode → Nat
  | .x86 op => op.code
  | .arm op => op.code

def Opcode.decode (a : TargetArch) (n : Nat) : Option Opcode :=
  match a with
  | .x86_64 => (X86MachOp.decode n).map .x86
  | .aarch64 => (Aarch64MachOp.decode n).map .arm
  | .wasm32 => none

@[simp] theorem Opcode.roundtrip (op : Opcode) : Opcode.decode op.arch op.code = some op := by
  cases op <;> simp [Opcode.arch, Opcode.code, Opcode.decode]

inductive RegClass where
  | gpr64 | gpr32 | vec128 | vec256 | vec512 | kmask | flags
  deriving DecidableEq, BEq, Repr, Inhabited

def RegClass.bank : RegClass → Nat
  | .gpr64 | .gpr32 => 0
  | .vec128 | .vec256 | .vec512 => 1
  | .kmask => 2
  | .flags => 3

def RegClass.byteSize : RegClass → Nat
  | .gpr32 => 4
  | .gpr64 | .kmask | .flags => 8
  | .vec128 => 16
  | .vec256 => 32
  | .vec512 => 64

/-- PReg is the 8-bit bank:3 × index:5 encoding. 96 denotes the flags
    register. The dense allocation table uses index 72 for this register. -/
abbrev PReg := Nat
abbrev VReg := Nat

def PReg.valid (p : PReg) : Bool := p < 72 || p == 96

def PReg.flat (p : PReg) : Nat := if p == 96 then 72 else p

def RegClass.accepts (c : RegClass) (p : PReg) : Bool := PReg.valid p && p / 32 == c.bank

theorem PReg.flat_injective (p q : PReg) (hp : PReg.valid p = true) (hq : PReg.valid q = true)
    (he : PReg.flat p = PReg.flat q) : p = q := by
  simp [PReg.valid] at hp hq
  unfold PReg.flat at he
  split at he <;> split at he <;> simp_all <;> omega

inductive PhysLoc where
  | reg (p : PReg)
  | stack (slot : Nat)
  | remat (literal : Nat)
  | recipe (inst : Nat)
  deriving DecidableEq, BEq, Repr, Inhabited

def PhysLoc.ofToken (tok : Nat) : Option PhysLoc :=
  if tok < 2^30 then some (.remat tok)
  else if tok < 2^30 + 2^29 then some (.recipe (tok - 2^30))
  else none

def PhysLoc.token? : PhysLoc → Option Nat
  | .remat n => if n < 2^30 then some n else none
  | .recipe i => if i < 2^29 then some (2^30 + i) else none
  | _ => none

theorem PhysLoc.token_roundtrip {l : PhysLoc} {n : Nat} (h : l.token? = some n) :
    PhysLoc.ofToken n = some l := by
  cases l with
  | reg _ | stack _ => simp [PhysLoc.token?] at h
  | remat i =>
    by_cases hlt : i < 2^30
    · have eq : i = n := by simpa [PhysLoc.token?, hlt] using h
      subst n
      simp [PhysLoc.ofToken, hlt]
    · simp [PhysLoc.token?, hlt] at h
  | recipe i =>
    by_cases hlt : i < 2^29
    · have eq : 2^30 + i = n := by simpa [PhysLoc.token?, hlt] using h
      subst n
      have h₁ : ¬2^30 + i < 2^30 := by omega
      have h₂ : 2^30 + i < 2^30 + 2^29 := by omega
      simp [PhysLoc.ofToken, h₁, h₂]
    · simp [PhysLoc.token?, hlt] at h

inductive MachCallConv where
  | flurry_fast | cold_cc | sysv64 | win64 | c_abi
  deriving DecidableEq, BEq, Repr, Inhabited

structure InstFlags where
  isCall : Bool := false
  isTerminator : Bool := false
  isCopy : Bool := false
  isRemat : Bool := false
  isCold : Bool := false
  hasMemRead : Bool := false
  hasMemWrite : Bool := false
  hasSideEffect : Bool := false
  isTwoAddr : Bool := false
  isCommutable : Bool := false
  isMacroFusible : Bool := false
  defsFlags : Bool := false
  usesFlags : Bool := false
  reserved : Nat := 0
  deriving DecidableEq, BEq, Repr, Inhabited

inductive OperandRole where
  | use_vreg | def_vreg | early_def_vreg | tied_use_vreg
  | fixed_use | fixed_def | clobber_preg | imm32 | imm64_idx
  | mem_slot | block_target | sym_ref
  deriving DecidableEq, BEq, Repr, Inhabited

structure Operand where
  role : OperandRole
  cls : RegClass := .gpr64
  payload : Nat := 0
  aux : Nat := 0
  flags : Nat := 0
  deriving DecidableEq, BEq, Repr, Inhabited

def Operand.isUse (o : Operand) : Bool :=
  match o.role with
  | .use_vreg | .tied_use_vreg | .fixed_use => true
  | _ => false

def Operand.isDef (o : Operand) : Bool :=
  match o.role with
  | .def_vreg | .early_def_vreg | .fixed_def => true
  | _ => false

def Operand.isKill (o : Operand) : Bool := o.flags % 2 == 1

def Operand.fixed? (o : Operand) : Option PReg :=
  match o.role with
  | .fixed_use | .fixed_def | .clobber_preg => some o.aux
  | _ => none

structure Inst where
  id : Nat := 0
  op : Opcode
  operands : List Operand := []
  flags : InstFlags := {}
  schedClass : Nat := 0
  memChain : Nat := 0
  deriving DecidableEq, BEq, Repr, Inhabited

def Inst.defs (i : Inst) : List VReg := (i.operands.filter Operand.isDef).map Operand.payload
def Inst.uses (i : Inst) : List VReg := (i.operands.filter Operand.isUse).map Operand.payload
def Inst.inputs (i : Inst) : List Operand :=
  i.operands.filter fun o => o.isUse || o.role == .imm32 || o.role == .imm64_idx

def Inst.schedulingKey (i : Inst) : Nat :=
  if i.schedClass == 0 then i.op.code else i.schedClass

structure Edge where
  target : Nat := 0
  args : List VReg := []
  deriving DecidableEq, BEq, Repr, Inhabited

structure Block where
  params : List VReg := []
  insts : List Inst := []
  succs : List Edge := []
  preds : List Nat := []
  execWeight : Nat := 1
  loopDepth : Nat := 0
  isCold : Bool := false
  isLoopHeader : Bool := false
  alignBytes : Nat := 1
  deriving DecidableEq, BEq, Repr, Inhabited

inductive SplKind where
  | leaf_block (block : Nat)
  | break_edge (block : Nat)
  | continue_edge (block : Nat)
  | seq_pair (first second : Nat)
  | gamma_branch (header thenNode elseNode : Nat) (merge : Option Nat)
  | theta_loop (header body exitBlock tripHint : Nat)
  | early_exit (block : Nat) (isErrorRet : Bool)
  deriving DecidableEq, BEq, Repr, Inhabited

inductive SpillSlotKind where
  | local_var | spill | osdc_drop_node | osdc_drop_frame | callee_save
  | outgoing_arg | parmov_scratch
  deriving DecidableEq, BEq, Repr, Inhabited

structure SpillSlot where
  sizeBytes : Nat := 8
  alignBytes : Nat := 8
  kind : SpillSlotKind := .spill
  discardIfUnused : Bool := false
  hotGroup : Nat := 0
  offset : Int := 0
  liveStart : Nat := 0
  liveEnd : Nat := 0
  deriving DecidableEq, BEq, Repr, Inhabited

structure EditMove where
  block : Nat
  pos : Nat
  beforeInst : Bool
  src : PhysLoc
  dst : PhysLoc
  cls : RegClass
  deriving DecidableEq, BEq, Repr, Inhabited

structure EdgeCopy where
  fromBlock : Nat
  toBlock : Nat
  succPos : Nat := 0
  src : PhysLoc
  dst : PhysLoc
  cls : RegClass
  deriving DecidableEq, BEq, Repr, Inhabited

structure Func where
  arch : TargetArch := .x86_64
  name : Nat := 0
  callConv : MachCallConv := .flurry_fast
  budget : Option Nat := none
  ssaValid : Bool := true
  epoch : Nat := 0
  entry : Nat := 0
  blocks : List Block := []
  classes : List RegClass := []
  defInst : List (Option Nat) := []
  rematConst : List (Option Nat) := []
  origAlias : List (Option VReg) := []
  assigned : List (Option PhysLoc) := []
  splRoot : Option Nat := none
  splNodes : List SplKind := []
  imm64Pool : List Nat := []
  slots : List SpillSlot := []
  edits : List EditMove := []
  copies : List EdgeCopy := []
  deriving DecidableEq, BEq, Repr, Inhabited

abbrev RegFile := VReg → Option Nat
abbrev PhysFile := PhysLoc → Option Nat

def writeReg (r : RegFile) (d v : Nat) : RegFile := fun k => if k = d then some v else r k

@[simp] theorem writeReg_here (r : RegFile) (d v : Nat) : writeReg r d v d = some v := by
  simp [writeReg]

theorem writeReg_other {r : RegFile} {d v k : Nat} (h : k ≠ d) :
    writeReg r d v k = r k := by simp [writeReg, h]

def readInput (f : Func) (r : RegFile) (o : Operand) : Option Nat :=
  if o.isUse then r o.payload else if o.role == .imm32 then some o.payload else f.imm64Pool[o.payload]?

end Flurry.Neo.Mach
