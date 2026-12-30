import Flurry.Neo.TPDE.Scalar
import Flurry.Neo.Flow.Pure
import Flurry.Neo.Flow.Verify

namespace Flurry.Neo.TPDE

def slot (base : Nat) : Flow.Val → Nat
  | .arg i => base + i
  | .out i => i

theorem slot_injective (base : Nat) (x y : Flow.Val)
    (hx : ∀ i, x = .out i → i < base) (hy : ∀ i, y = .out i → i < base)
    (he : slot base x = slot base y) : x = y := by
  cases x <;> cases y <;> simp [slot] at * <;> omega

abbrev Counts := Nat → Nat

def bump (base : Nat) (counts : Counts) (v : Flow.Val) : Counts :=
  let s := slot base v
  put counts s (counts s + 1)

/-- Both targets count region results as uses, including those outside the
    root region. Dead nodes do not consume a reference. -/
def references (g : Flow.Graph) : Counts :=
  let inc := bump g.nodes.length
  let r := g.regions.foldl (fun t region => region.results.foldl inc t) (fun _ => 0)
  g.nodes.foldl (fun t n => if n.flags.dead then t else n.inputs.foldl inc t) r

def pinCandidates (g : Flow.Graph) : List Nat :=
  g.regions.flatMap fun region =>
    if region.kind = .theta then region.args.map (slot g.nodes.length) else []

def lazyConstant (arch : Arch) (n : Flow.Node) : Option Nat :=
  match arch, n.op with
  | _, .const_int | _, .const_float => some n.data
  | .x86_64, .const_unit | .x86_64, .opt_none | .x86_64, .const_sym
  | .x86_64, .const_term => some n.data
  | .aarch64, .const_unit | .aarch64, .opt_none => some 0
  | _, _ => none

/-- Static frame requests from the two preanalysis passes, including x86
    DropNode storage and AArch64 packet-based stack-slot alignment. -/
def stackRequest (arch : Arch) (n : Flow.Node) : Option (Nat × Nat) :=
  match arch, n.op with
  | .x86_64, .stack_slot =>
    some (if n.data = 0 then 8 else alignUp (n.data % 2^32) 8, 8)
  | .x86_64, .osdc_drop_node => some (32, 8)
  | .aarch64, .stack_slot =>
    match n.packet with
    | some p => some (max 8 (p.aux[0]?.getD 8), max 8 (p.aux[1]?.getD 8))
    | none => some (max 8 (n.data % 2^32), 8)
  | _, _ => none

structure Analysis where
  frame : Frame
  refs : Counts
  pins : List Nat
  constants : Nat → Option Nat := fun _ => none
  locals : Nat → Option Int := fun _ => none

def analyzeNode (s : Analysis) (row : Flow.Node × Nat) : Option Analysis := do
  let (n, i) := row
  if n.flags.dead then return s
  if let some v := lazyConstant s.frame.arch n then
    return { s with constants := put s.constants i (some v) }
  if let some (sz, al) := stackRequest s.frame.arch n then
    let (frame, off) ← s.frame.reserve sz al
    return { s with frame, locals := put s.locals i (some off) }
  return s

def analyze (arch : Arch) (g : Flow.Graph) : Option Analysis :=
  let init : Analysis := { frame := Frame.start arch, refs := references g, pins := pinCandidates g }
  g.nodes.zipIdx.foldlM analyzeNode init

/- The concrete validator only certifies straight-line scalar regions.
   The projection rejects state-bearing, volatile or malformed packets,
   missing definitions, forward references, and any operation for which
   this fragment lacks an operational rule. -/

inductive Definition where
  | literal (id value : Nat)
  | binary (id : Nat) (op : Alu) (lhs rhs : Flow.Val)
  deriving DecidableEq, Repr

structure Body where
  args : List Flow.Val
  defs : List Definition
  result : Flow.Val
  deriving DecidableEq, Repr

def scalarType (t : Nat) : Bool := t == 17 || t == 22

def decodeDef (i : Nat) (n : Flow.Node) : Option Definition := do
  guard (scalarType n.ty)
  match n.op with
  | .const_int =>
    guard (n.packet.isNone && decide (n.data < 2^64))
    return .literal i n.data
  | .int_binary =>
    let p ← n.packet
    let [x, y] := p.inputs | none
    let code :: 1 :: tail := p.aux | none
    guard (tail.isEmpty || (tail[0]? == some 64 && decide (tail.length ≤ 2)))
    guard (p.outputs = [n.ty])
    let a ← Alu.decode code
    return .binary i a x y
  | _ => none

def viewRow (g : Flow.Graph) (i : Nat) : Option (Nat × Flow.Node) := do
  let n ← g.node? i
  guard (n.region = g.root)
  return (i, n)

def eligible (n : Flow.Node) : Bool :=
  !n.flags.stateful && !n.flags.volatile && !n.flags.dialect &&
    n.stateIn.isEmpty && n.stateOut.isEmpty

def project (g : Flow.Graph) : Option Body := do
  guard g.valid
  let root ← g.region? g.root
  guard (root.kind = .fn_region ∧ g.sret = none)
  guard (root.stateIn.isEmpty && root.stateOut.isEmpty && root.results.isEmpty)
  guard (root.nodes.Nodup ∧ root.args.Nodup)
  guard (root.args.all fun v =>
    match v with
    | .out _ => false
    | .arg i => decide (i < 0x40000000) && ((g.valueType v).map scalarType).getD false)
  let rows ← root.nodes.mapM (viewRow g)
  let live := rows.filter fun row => !row.2.flags.dead
  guard (live.all fun row => eligible row.2)
  let (_, ret) :: revDefs := live.reverse | none
  guard (ret.op = .early_exit ∧ (ret.aux = [] ∨ ret.aux = [0]) ∧ ret.outputs = [])
  guard (scalarType ret.ty)
  let [result] := ret.inputs | none
  let mut env := root.args
  let mut rev := []
  for (i, n) in revDefs.reverse do
    guard (n.inputs.all fun v => env.contains v)
    let d ← decodeDef i n
    rev := d :: rev
    env := Flow.Val.out i :: env
  guard (env.contains result)
  return ⟨root.args, rev.reverse, result⟩

abbrev Values (α : Type) := Flow.Val → Option α

def Definition.eval {α : Type} (d : Domain α) (e : Values α) : Definition → Values α
  | .literal i x => put e (.out i) (some (d.lit x))
  | .binary i op x y => put e (.out i) (combine (d.bin op) (e x) (e y))

def bindArg {α : Type} (d : Domain α) (e : Values α) (p : Flow.Val × Nat) : Values α :=
  put e p.1 (some (d.arg p.2))

def Body.eval {α : Type} (b : Body) (d : Domain α) : Option α :=
  let inputs := b.args.zipIdx.foldl (bindArg d) (fun _ => none)
  b.defs.foldl (Definition.eval d) inputs b.result

theorem binary_packet (a : Alu) (ty : Nat) (ht : scalarType ty = true)
    (extra : List Nat) (x y : Nat) :
    Flow.evalBinary ty (a.op.code :: 1 :: extra) [.bits 64 x, .bits 64 y] =
      .ok (.bits 64 (a.run x y)) := by
  simp [scalarType] at ht
  rcases ht with rfl | rfl <;> cases a <;> rfl

theorem definition_binary (a : Alu) (ty : Nat) (ht : scalarType ty = true)
    (extra : List Nat) (args : Nat → Nat) (env : Values Nat) (i : Nat)
    (x y : Flow.Val) (vx vy : Nat) (hx : env x = some vx) (hy : env y = some vy) :
    ∃ v, Definition.eval (concrete args) env (.binary i a x y) (.out i) = some v ∧
      Flow.evalBinary ty (a.op.code :: 1 :: extra) [.bits 64 vx, .bits 64 vy] =
        .ok (.bits 64 v) := by
  refine ⟨a.run vx vy, ?_, binary_packet a ty ht extra vx vy⟩
  simp [Definition.eval, concrete, hx, hy, combine]

end Flurry.Neo.TPDE
