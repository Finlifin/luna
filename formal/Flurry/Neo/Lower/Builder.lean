import Flurry.Neo.Lower.Encoding
import Flurry.Neo.Lower.Word
import Flurry.Neo.Flow.Verify

/-!
A functional counterpart of FlowLowerer, acting on decoded rows. Graph node
IDs are global. Schedules are per region. Emitting a branch after its children
does not put the children on the parent execution schedule.
-/
namespace Flurry.Neo.Lower

inductive Error where
  | depth
  | malformed (id : Nat)
  | unsupported (op : IIR.Op)
  | layout (ty : Nat)
  | unbound (slot : Nat)
  | abi
  | invalidRegion (rid : Nat)
  | graphRejected
  deriving DecidableEq, Repr

structure Builder where
  graph : Flow.Graph
  bindings : List (Nat × Flow.Val) := []
  slots : List (Nat × Flow.Val) := []
  deriving Repr

abbrev M := StateT Builder (Except Error)

def need (err : Error) (x : Option α) : M α :=
  match x with
  | some v => pure v
  | none => throw err

def region (rid : Nat) : M Flow.Region := do
  need (.invalidRegion rid) ((← get).graph.region? rid)

def putRegion (rid : Nat) (r : Flow.Region) : M Unit := do
  let s ← get
  if rid ≥ s.graph.regions.length then throw (.invalidRegion rid)
  set { s with graph := { s.graph with regions := s.graph.regions.set rid r } }

def newArm (parent : Nat) : M Nat := do
  let s ← get
  let rid := s.graph.regions.length
  let arm : Flow.Region := { kind := .gamma, parent := some parent, purity := 5 }
  set { s with graph := { s.graph with regions := s.graph.regions ++ [arm] } }
  return rid

def pushNode (g : Flow.Graph) (r : Flow.Region) (n : Flow.Node) : Flow.Graph :=
  let r' := { r with nodes := r.nodes ++ [g.nodes.length], purity := min r.purity n.flags.purity }
  { g with nodes := g.nodes ++ [n], regions := g.regions.set n.region r' }

theorem pushNode_length (g : Flow.Graph) (r : Flow.Region) (n : Flow.Node) :
    (pushNode g r n).nodes.length = g.nodes.length + 1 := by simp [pushNode]

theorem pushNode_lookup (g : Flow.Graph) (r : Flow.Region) (n : Flow.Node) :
    (pushNode g r n).node? g.nodes.length = some n := by
  simp [Flow.Graph.node?, pushNode]

theorem pushNode_stable (g : Flow.Graph) (r : Flow.Region) (n : Flow.Node)
    {i : Nat} (hi : i < g.nodes.length) :
    (pushNode g r n).node? i = g.node? i := by
  simp [Flow.Graph.node?, pushNode, List.getElem?_append_left hi]

def emit (n : Flow.Node) : M Flow.Val := do
  let s ← get
  let r ← region n.region
  set { s with graph := pushNode s.graph r n }
  return .out s.graph.nodes.length

def literal (rid : Nat) (origin : Option Nat) (op : Flow.Op) (ty data : Nat) : M Flow.Val :=
  emit { op, region := rid, origin, ty, data }

def packet (rid : Nat) (origin : Option Nat) (op : Flow.Op) (ty : Nat)
    (args : List Flow.Val) (aux : List Nat) : M Flow.Val :=
  emit { op, region := rid, origin, ty,
         packet := some { inputs := args, outputs := [ty], aux } }

def binaryNode (rid : Nat) (origin : Option Nat) (op : Flow.IntBinOp)
    (mode : Flow.OverflowMode) (ty : Nat) (a b : Flow.Val) : Flow.Node :=
  { op := .int_binary, region := rid, origin, ty,
    packet := some (intPacket op mode ty a b), flags := {noTrap := mode != .checked_trap} }

def bin (rid : Nat) (origin : Option Nat) (op : Flow.IntBinOp)
    (mode : Flow.OverflowMode) (ty : Nat) (a b : Flow.Val) : M Flow.Val :=
  emit (binaryNode rid origin op mode ty a b)

def canonical (rid : Nat) (origin : Option Nat) (ty : Nat) (v : Flow.Val) : M Flow.Val := do
  if ty == 14 || ty == 15 then
    let sh ← literal rid none .const_int 22 (64 - Flow.widthOf ty)
    let hi ← bin rid none .bit_shl .wrapping 22 v sh
    return ← bin rid origin .bit_sar .wrapping 17 hi sh
  if ty == 16 then return ← packet rid origin .scalar_conv ty [v] [1]
  if let some mask := narrowMask ty then
    let m ← literal rid none .const_int ty mask
    return ← bin rid origin .bit_and .wrapping ty v m
  return v

/-- The conservative state partition has a single system chain. No access
gets the immutable flag based on a read effect alone. -/
def memNode (rid : Nat) (origin : Option Nat) (ptr : Flow.Val)
    (disp bytes ty : Nat) (value : Option Flow.Val) (vol : Bool) : Flow.Node :=
  let write := value.isSome
  let p : Flow.Packet :=
    { inputs := ptr :: value.toList, outputs := if write then [] else [ty],
      stateIn := [0], stateOut := [0], aux := [disp, bytes] }
  { op := if write then .mem_store else .mem_load, region := rid, origin,
    ty := if write then 8 else ty, packet := some p,
    flags := if vol then Flow.Flags.io.withVolatile else Flow.Flags.io }

theorem memNode_preserves_chain (rid : Nat) (origin : Option Nat) (ptr : Flow.Val)
    (disp bytes ty : Nat) (value : Option Flow.Val) (vol : Bool) :
    let n := memNode rid origin ptr disp bytes ty value vol
    n.stateIn = [0] ∧ n.stateOut = [0] ∧ n.flags.volatile = vol := by
  cases vol <;> exact ⟨rfl, rfl, rfl⟩

def partTy (size : Nat) : Nat :=
  match size with
  | 1 => 19
  | 2 => 20
  | 4 => 21
  | _ => 22

def store (rid : Nat) (origin : Option Nat) (ptr value : Flow.Val)
    (disp width : Nat) (vol : Bool := false) : M Unit := do
  if width == 0 && !vol then return
  if width == 0 || width > 8 then throw .abi
  for part in Word.parts width do
    let v ← if part.disp == 0 then pure value else do
      let sh ← literal rid none .const_int 22 (part.disp * 8)
      bin rid origin .bit_shr .wrapping 22 value sh
    let _ ← emit (memNode rid origin ptr (disp + part.disp) part.bytes 8 (some v) vol)
    pure ()

def load (rid : Nat) (origin : Option Nat) (ptr : Flow.Val)
    (disp width ty : Nat) (vol : Bool := false) : M Flow.Val := do
  let first :: rest := Word.parts width | throw (.layout ty)
  let firstTy := if rest.isEmpty then ty else partTy first.bytes
  let mut value ← emit (memNode rid origin ptr disp first.bytes firstTy none vol)
  for part in rest do
    let lo ← emit (memNode rid origin ptr (disp + part.disp) part.bytes (partTy part.bytes) none vol)
    let sh ← literal rid none .const_int 22 (part.disp * 8)
    let hi ← bin rid origin .bit_shl .wrapping 22 lo sh
    value ← bin rid origin .bit_or .wrapping ty value hi
  if narrowSigned ty then return ← canonical rid origin ty value
  return value

def scalarExit (rid : Nat) (origin : Option Nat) (ty : Nat)
    (kind : Flow.EarlyExitKind) (v : Option Flow.Val) : Flow.Node :=
  { op := .early_exit, region := rid, origin, ty,
    packet := some { inputs := v.toList, aux := [0,0,0,kind.code] } }

theorem exit_preserves_kind (rid : Nat) (origin : Option Nat) (ty : Nat)
    (k : Flow.EarlyExitKind) (v : Option Flow.Val) :
    ((scalarExit rid origin ty k v).packet.bind Flow.Packet.exitKind) = some k := by
  cases k <;> rfl

def finishArm (rid owner : Nat) (chains : List Nat) (out : List Flow.Val) : M Unit := do
  let arm ← region rid
  let terminated := (← get).graph.exits arm
  putRegion rid { arm with
    owner := some owner, stateIn := chains, stateOut := chains,
    results := if terminated then [] else out }

def gamma (rid id ty : Nat) (cond : Flow.Val) (yes no : Nat)
    (a b : Flow.Val) : M Flow.Val := do
  let g := (← get).graph
  let l ← region yes
  let r ← region no
  let carries := fun (arm : Flow.Region) =>
    g.exits arm || arm.nodes.any (fun i => (g.node? i).any (fun n => n.flags.stateful))
  let eff := carries l || carries r
  let chains := if eff then [0] else []
  let vout := if isVoid ty then [] else [ty]
  let purity := min (min l.purity r.purity) (if eff then 1 else 5)
  let out ← emit {
    op := .gamma_branch, region := rid, origin := some id, ty := if isVoid ty then 8 else ty
    packet := some { inputs := [cond], outputs := vout, aux := [yes,no],
                     stateIn := chains, stateOut := chains }
    flags := { stateful := eff, noTrap := !eff, purity } }
  finishArm yes g.nodes.length chains (if isVoid ty then [] else [a])
  finishArm no g.nodes.length chains (if isVoid ty then [] else [b])
  return if isVoid ty then .out 0 else out

end Flurry.Neo.Lower
