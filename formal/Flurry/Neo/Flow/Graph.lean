import Flurry.Neo.Flow.Ops
import Flurry.Neo.Core

namespace Flurry.Neo.Flow

/-- The two namespaces in ids.fl share a 30-bit index but not a definition. -/
inductive Val where
  | arg (slot : Nat)
  | out (id : Nat)
  deriving DecidableEq, Repr, Inhabited

def Val.slotIndex : Val → Nat
  | .arg i | .out i => i

def Val.word : Val → Nat
  | .arg i => i
  | .out i => 0x40000000 + i

def Val.decode (word : Nat) : Option Val :=
  if word < 0x40000000 then some (.arg word)
  else if word < 0x80000000 then some (.out (word - 0x40000000))
  else none

theorem Val.decode_word (v : Val) (h : v.slotIndex < 0x40000000) :
    decode v.word = some v := by
  cases v with
  | arg i => exact ite_eq_left h
  | out i =>
    change i < 0x40000000 at h
    simp [decode, word, show ¬ 0x40000000 + i < 0x40000000 by omega,
      show 0x40000000 + i < 0x80000000 by omega]

inductive StateChainKind where
  | system_io
  | volatile_mmio
  | mem_disjoint (group : Nat)
  | effect_token (effect : Nat)
  | unwind_drop_state
  deriving DecidableEq, Repr, Inhabited

inductive CallAbi where
  | inherited | flurry_fast | platform | cold_cc
  deriving DecidableEq, Repr, Inhabited

def CallAbi.high : CallAbi → Nat
  | .inherited => 0
  | .platform => 4
  | .flurry_fast => 8
  | .cold_cc => 12

def CallAbi.ofReserved (bits : Nat) : CallAbi :=
  match bits / 4 % 4 with
  | 1 => .platform
  | 2 => .flurry_fast
  | 3 => .cold_cc
  | _ => .inherited

structure Flags where
  purity : Nat := 5
  stateful : Bool := false
  noTrap : Bool := true
  terminates : Bool := true
  cold : Bool := false
  volatile : Bool := false
  vectorHint : Bool := false
  dialect : Bool := false
  dead : Bool := false
  tailCall : Bool := false
  explicitSret : Bool := false
  abi : CallAbi := .inherited
  deriving Repr, DecidableEq, Inhabited

def Flags.reserved (f : Flags) : Nat :=
  f.abi.high + (if f.explicitSret then 2 else 0) + (if f.tailCall then 1 else 0)

@[simp] theorem Flags.recover_abi (f : Flags) : CallAbi.ofReserved f.reserved = f.abi := by
  unfold reserved
  cases f.abi <;> cases f.tailCall <;> cases f.explicitSret <;> rfl

def Flags.io : Flags := { purity := 1, stateful := true, noTrap := false, terminates := false }

def Flags.withVolatile (f : Flags) : Flags :=
  { f with purity := 0, volatile := true, stateful := true }

/-- Logical view after decoding the packed offset/length in the hot row. -/
structure Packet where
  inputs : List Val := []
  stateIn : List Nat := []
  outputs : List Nat := []
  stateOut : List Nat := []
  aux : List Nat := []
  deriving DecidableEq, Repr, Inhabited

def Packet.encode (p : Packet) : List Nat :=
  [p.inputs.length, p.stateIn.length, p.outputs.length, p.stateOut.length] ++
    p.inputs.map Val.word ++ p.stateIn ++ p.outputs ++ p.stateOut ++ p.aux

def Packet.decode : List Nat → Option Packet
  | v :: s :: t :: o :: body => do
    guard (v + s + t + o ≤ body.length)
    let inputs ← (body.take v).mapM Val.decode
    let stateIn := (body.drop v).take s
    let outputs := (body.drop (v+s)).take t
    let stateOut := (body.drop (v+s+t)).take o
    return ⟨inputs, stateIn, outputs, stateOut, body.drop (v+s+t+o)⟩
  | _ => none

def Packet.readExtra (extra : List Nat) (data : Nat) : Option Packet := do
  let start := data % 2^32
  let len := data / 2^32
  guard (start + len < 2^32 ∧ start + len ≤ extra.length)
  let words := (extra.drop start).take len
  guard (words.all (fun x => x < 2^32))
  decode words

theorem Packet.encode_length (p : Packet) : p.encode.length =
    4 + p.inputs.length + p.stateIn.length + p.outputs.length + p.stateOut.length + p.aux.length := by
  simp [encode]
  omega

/-- The fourth word, when present with a scalar header, encodes control.
    Neither PAIR16 nor SRET is an unconditional break or continue. -/
def Packet.exitKind (p : Packet) : Option EarlyExitKind :=
  match p.aux with
  | [] | [0] | [1, 16] | [3, _, _] | [4, _, _] => some .ret_val
  | 0 :: 0 :: 0 :: k :: _ => EarlyExitKind.decode k
  | [2, n] => if n = 0 then none else some .ret_val
  | _ => none

theorem Packet.exit_control (p : Packet) (kind : EarlyExitKind) :
    ({ p with aux := [0, 0, 0, kind.code] } : Packet).exitKind = some kind := by
  cases kind <;> rfl

/-- Neo base/src/span.fl reserves this pair for ItemRelSpan.SYNTHETIC.
A zero-length span at byte zero is an ordinary source location. -/
def syntheticSpan : Nat × Nat := (2^32 - 1, 2^32 - 2)

structure Node where
  op : Op
  region : Nat := 0
  ty : Nat := 0
  data : Nat := 0
  packet : Option Packet := none
  flags : Flags := {}
  origin : Option Nat := none
  dialectOp : Option Nat := none
  proofTag : Nat := 0
  env : Nat := 0
  span : Nat × Nat := syntheticSpan
  deriving DecidableEq, Repr, Inhabited

def Node.inputs (n : Node) : List Val := (n.packet.getD {}).inputs
def Node.aux (n : Node) : List Nat := (n.packet.getD {}).aux
def Node.outputs (n : Node) : List Nat := (n.packet.getD {}).outputs
def Node.stateIn (n : Node) : List Nat := (n.packet.getD {}).stateIn
def Node.stateOut (n : Node) : List Nat := (n.packet.getD {}).stateOut

structure Region where
  kind : RegionKind := .seq
  purity : Nat := 0
  owner : Option Nat := none
  parent : Option Nat := none
  args : List Val := []
  results : List Val := []
  stateIn : List Nat := []
  stateOut : List Nat := []
  nodes : List Nat := []
  deriving DecidableEq, Repr, Inhabited

structure Graph where
  nodes : List Node := []
  regions : List Region := []
  root : Nat := 0
  symbol : Nat := 0
  physicalKey : Nat := 0
  epoch : Nat := 0
  chains : List StateChainKind := [.system_io]
  argTypes : List (Option Nat) := []
  sret : Option Val := none
  sretBytes : Nat := 0
  deriving DecidableEq, Repr, Inhabited

def Graph.node? (g : Graph) (id : Nat) : Option Node := g.nodes[id]?
def Graph.region? (g : Graph) (id : Nat) : Option Region := g.regions[id]?
def Graph.valueType (g : Graph) : Val → Option Nat
  | .out i => (g.node? i).map Node.ty
  | .arg i => g.argTypes[i]?.join

/-- Width of the scalar term, not its host register or storage size.
    A non-builtin result defaults to its opaque machine word carrier. -/
def widthOf : Nat → Nat
  | 2 | 35 => 1
  | 14 | 19 | 36 => 8
  | 15 | 20 | 26 | 27 | 37 => 16
  | 3 | 16 | 21 | 28 | 38 => 32
  | 18 | 23 => 128
  | _ => 64

def isSigned : Nat → Bool
  | 14 | 15 | 16 | 17 | 18 | 24 => true
  | _ => false

structure CallPorts where
  callee : Option Val
  hidden : Option Val
  params : List Val
  retAbi : Nat
  retBytes : Nat
  deriving DecidableEq, Repr

def Node.callPorts (n : Node) : Option CallPorts := do
  let p ← n.packet
  let direct := n.op == .apply_direct || n.op == .osdc_drop_call
  guard (direct || n.op == .apply_indirect || n.op == .apply_dyn)
  if n.op == .osdc_drop_call then
    guard (!p.inputs.isEmpty && !n.flags.explicitSret && p.outputs.isEmpty &&
           p.aux.length == 2 && p.aux[1]? == some 0)
  let k := if direct then 1 else 0
  let abi := p.aux[k]?.getD 0
  let bytes := p.aux[k+1]?.getD 0
  let indirect := if direct then 0 else 1
  let hidden := n.flags.explicitSret || abi == 2
  let skip := indirect + (if hidden then 1 else 0)
  guard (skip ≤ p.inputs.length)
  return ⟨if direct then none else p.inputs.head?, if hidden then p.inputs[indirect]? else none,
          p.inputs.drop skip, abi, bytes⟩

abbrev Env := Val → Option Value

def Env.bind (e : Env) (v : Val) (x : Value) : Env :=
  fun y => if y = v then some x else e y

@[simp] theorem Env.bind_same (e : Env) (v : Val) (x : Value) :
    e.bind v x v = some x := ite_eq_left rfl

theorem Env.bind_other (e : Env) (v y : Val) (x : Value) (h : y ≠ v) :
    e.bind v x y = e y := ite_eq_right h

end Flurry.Neo.Flow
