import Flurry.Neo.Core
import Flurry.Neo.Flow.Graph
import Flurry.Neo.Flow.Scalar
import Flurry.Neo.Mach.Pure

/-!
Register-register selection in `target_x86_64/src/isel_arith.fl` and
`target_aarch64/src/isel.fl`, in the absence of immediate or other fusions.
The x86 copy has its own SSA definition. Tying the source Flow value to the
destination directly would constrain a value which may have later uses.
-/
namespace Flurry.Neo.Select

inductive Bin where
  | add | sub | mul | band | bor | bxor
  deriving DecidableEq, Repr

def Bin.flow : Bin → Flow.IntBinOp
  | .add => .int_add
  | .sub => .int_sub
  | .mul => .int_mul
  | .band => .bit_and
  | .bor => .bit_or
  | .bxor => .bit_xor

def Bin.decode : Flow.IntBinOp → Option Bin
  | .int_add => some .add
  | .int_sub => some .sub
  | .int_mul => some .mul
  | .bit_and => some .band
  | .bit_or => some .bor
  | .bit_xor => some .bxor
  | _ => none

@[simp] theorem Bin.decode_flow (op : Bin) : Bin.decode op.flow = some op := by
  cases op <;> rfl

theorem Bin.flow_decode {raw : Flow.IntBinOp} {op : Bin} (h : Bin.decode raw = some op) :
    op.flow = raw := by
  cases raw <;> simp [Bin.decode] at h <;> subst op <;> rfl

def Bin.x86 : Bin → Mach.X86MachOp
  | .add => .add_rr64
  | .sub => .sub_rr64
  | .mul => .imul_rr64
  | .band => .and_rr64
  | .bor => .or_rr64
  | .bxor => .xor_rr64

def Bin.arm : Bin → Mach.Aarch64MachOp
  | .add => .add_rr64
  | .sub => .sub_rr64
  | .mul => .mul_rr64
  | .band => .and_rr64
  | .bor => .orr_rr64
  | .bxor => .eor_rr64

def Bin.opcode (op : Bin) : Arch → Mach.Opcode
  | .x86_64 => .x86 op.x86
  | .aarch64 => .arm op.arm

abbrev modulus : Nat := 2 ^ 64

def Bin.expr (op : Bin) (a b : Nat) : Nat :=
  match op with
  | .add => a + b
  | .sub => a + modulus - b
  | .mul => a * b
  | .band => a &&& b
  | .bor => a ||| b
  | .bxor => a ^^^ b

def Bin.result (op : Bin) (a b : Nat) := op.expr a b % modulus

theorem Bin.result_lt (op : Bin) (a b : Nat) : op.result a b < modulus :=
  Nat.mod_lt _ (by decide)

/-- Register numbering is up to renaming before allocation. The three
residue classes separate arguments, node results and x86 temporaries. -/
def loc : Flow.Val → Nat
  | .arg i => 3 * i
  | .out i => 3 * i + 1

def scratch (i : Nat) : Nat := 3 * i + 2

theorem loc_inj {v w : Flow.Val} (h : loc v = loc w) : v = w := by
  cases v <;> cases w <;> simp only [loc] at h <;> simp <;> omega

@[simp] theorem loc_ne_scratch (v : Flow.Val) (i : Nat) : loc v ≠ scratch i := by
  cases v <;> simp only [loc, scratch] <;> omega

def rd (r : Nat) : Mach.Operand := { role := .use_vreg, cls := .gpr64, payload := r }
def wr (r : Nat) : Mach.Operand := { role := .def_vreg, cls := .gpr64, payload := r }
def tied (r : Nat) : Mach.Operand :=
  { role := .tied_use_vreg, cls := .gpr64, payload := r, aux := 0 }
def imm (n : Nat) : Mach.Operand := { role := .imm32, cls := .gpr32, payload := n }

def copyInst (id dst src : Nat) : Mach.Inst :=
  { id, op := .x86 .mov_rr64, operands := [wr dst, rd src], flags := { isCopy := true } }

def aluInst (target : Arch) (op : Bin) (id dst x y : Nat) : Mach.Inst :=
  let x86 := decide (target = .x86_64)
  { id, op := op.opcode target
    operands := [wr dst, if x86 then tied x else rd x, rd y]
    flags := { isTwoAddr := x86, defsFlags := x86, isCommutable := decide (op ≠ .sub) } }

/-- Captured operands of the ordinary scalar packet. The checked arithmetic
path has different opcodes. An elided check still requires a range proof. -/
structure Capture where
  op : Bin
  x : Flow.Val
  y : Flow.Val
  elided : Bool

def Capture.mode (c : Capture) : Flow.OverflowMode :=
  if c.elided then .elided_proven else .wrapping

/-- Native `emit_int_binop` uses [subop, overflow], not the wider
dialect-specific packets with explicit widths. Restrict to TermId.ty_u64. -/
def candidate (n : Flow.Node) : Option Capture := do
  let [x, y] := n.inputs | none
  let [raw, ovf] := n.aux | none
  let op ← Bin.decode (← Flow.IntBinOp.decode raw)
  return ⟨op, x, y, decide (ovf = Flow.OverflowMode.elided_proven.code)⟩

def Capture.Valid (c : Capture) (n : Flow.Node) : Prop :=
  n.op = .int_binary ∧ n.ty = 22 ∧
  n.inputs = [c.x, c.y] ∧ n.aux = [c.op.flow.code, c.mode.code] ∧
  n.outputs = [22] ∧ n.stateIn = [] ∧ n.stateOut = [] ∧
  n.flags.stateful = false ∧ n.flags.volatile = false ∧ n.flags.dead = false

instance (c : Capture) (n : Flow.Node) : Decidable (c.Valid n) := by
  unfold Capture.Valid
  infer_instance

def capture (n : Flow.Node) : Option Capture :=
  match candidate n with
  | none => none
  | some c => if c.Valid n then some c else none

theorem capture_valid {n : Flow.Node} {c : Capture} (h : capture n = some c) :
    c.Valid n := by
  unfold capture at h
  split at h
  · cases h
  · split at h
    · cases h
      assumption
    · cases h

def Capture.node (c : Capture) : Flow.Node :=
  { op := .int_binary, ty := 22,
    packet := some { inputs := [c.x,c.y], aux := [c.op.flow.code,c.mode.code], outputs := [22] } }

theorem Capture.roundtrip (c : Capture) : capture c.node = some c := by
  have parse : candidate c.node = some c := by
    rcases c with ⟨op,x,y,e⟩
    cases op <;> cases e <;> rfl
  have good : c.Valid c.node :=
    ⟨rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl⟩
  simp [capture, parse, good]

def emit (target : Arch) (i : Nat) (c : Capture) : List Mach.Inst :=
  let dst := loc (.out i)
  let l := loc c.x
  let r := loc c.y
  match target with
  | .x86_64 =>
    [copyInst (2 * i) (scratch i) l,
     aluInst .x86_64 c.op (2 * i + 1) dst (scratch i) r]
  | .aarch64 => [aluInst .aarch64 c.op i dst l r]

theorem emit_length (target : Arch) (i : Nat) (c : Capture) :
    (emit target i c).length = (if target = .x86_64 then 2 else 1) := by
  cases target <;> rfl

theorem tied_temp (i : Nat) (c : Capture) :
    ((emit .x86_64 i c).map Mach.Inst.operands) =
      [[wr (scratch i), rd (loc c.x)],
       [wr (loc (.out i)), tied (scratch i), rd (loc c.y)]] := by
  rfl

/-- The order is supplied by the region's node list. Unsupported nodes are
a rejection of this selection rule, never silently dropped. -/
def select (target : Arch) (g : Flow.Graph) : List Nat → Option (List Mach.Inst)
  | [] => some []
  | i :: rest => do
    let c ← capture (← g.node? i)
    return emit target i c ++ (← select target g rest)

end Flurry.Neo.Select
