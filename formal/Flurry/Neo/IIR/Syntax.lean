import Flurry.Neo.IIR.Op
import Flurry.Neo.Core

/-!
The logical view of compiler-neo/iir/src/unit.fl. Numeric indices refer to
one snapshot. Codecs for the hot rows, extra words and sparse environment
column live in Packet. No assumption of SSA, unique parents or purity.
-/
namespace Flurry.Neo.IIR

def niche : Nat := 0xffffffff

structure Ty where
  core : Nat
  env : Nat := 0
  deriving BEq, DecidableEq, Repr

def Ty.isUnit (t : Ty) : Bool := t.core == 8 || t.core == 9
def Ty.fits (a b : Ty) : Bool :=
  a == b || a.core == 10 || (a.isUnit && b.isUnit)

inductive Kind where
  | bool | char | string | symbol | unit | never | continuation
  | integer (signed : Bool) (width : Nat)
  | float (width : Nat) (bfloat : Bool)
  | bits (width : Nat)
  | pointer (target : Ty)
  | optional (target : Ty)
  | product (fields : List Ty)
  | array (elem : Ty) (count : Nat)
  | nominal (decl : Nat) (fields : List Ty)
  | enumeration (decl : Nat) (variants : List Ty)
  | union (decl : Nat) (members : List Ty)
  | function (formals : List Ty) (result : Ty) (errors effects : Ty)
  | qualified (result : Ty) (errors : List Ty)
  | computation (result : Ty) (effects : List Ty)
  | dynamic (iface : Nat)
  deriving Repr, BEq

-- TermId codes are from compiler-neo/pool/src/term_ids.fl.
def primitive? (id : Nat) : Option Kind :=
  match id with
  | 2 => some .bool
  | 3 => some .char
  | 4 => some .string
  | 5 => some .symbol
  | 8 | 9 => some .unit
  | 10 => some .never
  | 11 => some .continuation
  | 14 | 15 | 16 | 17 | 18 => some (.integer true (8 * 2 ^ (id - 14)))
  | 19 | 20 | 21 | 22 | 23 => some (.integer false (8 * 2 ^ (id - 19)))
  | 24 | 25 => some (.integer (id == 24) 64)
  | 26 | 27 => some (.float 16 (id == 27))
  | 28 => some (.float 32 false)
  | 29 => some (.float 64 false)
  | 35 => some (.bits 1)
  | 36 | 37 | 38 | 39 => some (.bits (8 * 2 ^ (id - 36)))
  | 50 => some (.pointer {core := 19})
  | 51 => some (.pointer {core := 9})
  | 52 => some (.optional {core := 25})
  | 53 => some (.optional {core := 2})
  | 54 => some (.optional {core := 19})
  | _ => none

def Kind.width? : Kind → Option Nat
  | .integer _ w | .bits w | .float w _ => some w
  | .char => some 32
  | .bool => some 1
  | _ => none

def Kind.signed : Kind → Bool
  | .integer s _ => s
  | _ => false

structure Layout where
  size : Nat
  alignment : Nat
  offsets : List Nat := []
  deriving Repr

inductive Atom where
  | slot (i : Nat)
  | field (i field : Nat)
  | rigid (owner index : Nat)
  | globalAddress (id : Nat)
  | globalValue (id : Nat)
  deriving Repr

-- Pool records *resolved* type components. Looking up by core alone
-- would alias substitutions of runtime-dependent nominal arguments.
structure Pool where
  types : List (Ty × Kind) := []
  environments : List (Nat × List Atom) := []
  layouts : List (Ty × Layout) := []
  values : List (Nat × Value) := []
  errorRows : List (Ty × List Ty) := []
  effectRows : List (Ty × List Ty) := []
  deriving Repr

def Pool.kind? (p : Pool) (t : Ty) : Option Kind :=
  if t.core < 64 then primitive? t.core else p.types.lookup t

def Pool.width? (p : Pool) (t : Ty) : Option Nat := (p.kind? t).bind Kind.width?

def Pool.layout? (p : Pool) (t : Ty) : Option Layout := do
  if let some l := p.layouts.lookup t then return l
  match ← p.kind? t with
  | .unit => return ⟨0, 1, []⟩
  | .pointer _ => return ⟨8, 8, []⟩
  | .integer _ w | .float w _ =>
    let bytes := (w + 7) / 8
    return ⟨bytes, bytes, []⟩
  | .char => return ⟨4, 4, []⟩
  | .bool => return ⟨1, 1, []⟩
  | _ => none

inductive EnvABI where
  | empty | pointers | values
  deriving Repr, BEq, DecidableEq

structure MonoKey where
  decl : Nat
  receiver : Option (Nat × Ty) := none
  args : List Ty := []
  shape : Nat := 0
  deriving Repr, BEq, DecidableEq

structure PhysicalKey where
  decl : Nat
  erased : Nat := 0
  envABI : EnvABI := .empty
  dispatchHash : Nat := 0
  deriving Repr, BEq, DecidableEq

inductive CallConv where
  | flurry_fast | c_abi | system_abi | stdcall | win64 | sysv64 | cold_cc
  deriving Repr, BEq

structure LinkAttrs where
  callConv : CallConv := .flurry_fast
  cold : Bool := false
  noMangle : Bool := false
  exportC : Bool := false
  test : Bool := false
  variadic : Bool := false
  weak : Bool := false
  deriving Repr

structure Behavior where
  terminates : Bool := false
  noTrapOrUnwind : Bool := false
  noFree : Bool := false
  noSync : Bool := false
  readonlyMem : Bool := false
  readnoneMem : Bool := false
  hasCapturingEffect : Bool := false
  deriving Repr

structure Param where
  slot : Option Nat := none
  ty : Ty
  byMove : Bool := false
  ptrAttrs : Nat := 0
  deriving Repr

structure Inst where
  op : Op
  data : Nat := 0
  ty : Ty
  inputs : List Nat := []
  aux : List Nat := []
  deriving Repr, BEq, DecidableEq

inductive Span where
  | synthetic
  | source (start size : Nat)
  | expansion (id : Nat)
  deriving Repr

structure DropInstance where
  subject : Ty
  site : Option Nat
  witness : PhysicalKey
  args : List Ty
  deriving Repr

structure LeafDrop where
  body : Nat
  subject : Nat
  whole : Bool
  fields : List Nat
  bindings : List Nat
  deriving Repr

structure TagView where
  site : Option Nat
  decision : Nat
  methodId : Nat
  iface : Nat
  isDefault : Bool
  subject : Ty
  typeArgs : List Ty
  carried : List Nat
  tagTerm : Nat
  callee : Option PhysicalKey
  deriving Repr

structure Pattern where
  op : Nat
  data : Nat
  extra : List Nat := []
  span : Span := .synthetic
  deriving Repr

structure IirUnit where
  body : List Inst
  root : Nat
  locals : List Ty := []
  params : List Param := []
  envParams : List Nat := []
  deliveries : List Atom := []
  retTy : Ty := {core := 8}
  errorRow : Ty := {core := 47}
  effectRow : Ty := {core := 49}
  key : MonoKey := {decl := 0}
  physicalKey : PhysicalKey := {decl := 0}
  link : LinkAttrs := {}
  behavior : Behavior := {}
  isUnsafe : Bool := false
  nonDirectVerified : Bool := false
  ownerPkg : Nat := 0
  ownerModule : Nat := 0
  symbol : Nat := 0
  simdStorage : Option Nat := none
  asyncSpawnTask : Option Nat := none
  spans : List Span := []
  patterns : List Pattern := []
  callees : List (Nat × PhysicalKey) := []
  nominals : List Nat := []
  statics : List Nat := []
  drops : List DropInstance := []
  cBarriers : List Nat := []
  coldCalls : List Nat := []
  leafDrops : List LeafDrop := []
  copyLocals : List Bool := []
  tagViews : List TagView := []
  callsiteBehaviors : List (Nat × Behavior) := []
  deriving Repr

def IirUnit.get? (u : IirUnit) (i : Nat) : Option Inst := u.body[i]?
def IirUnit.ty? (u : IirUnit) (i : Nat) : Option Ty := (u.get? i).map Inst.ty

/-- A call to the outside world has a result, memory and observable trace.
The external interface is partial. Missing entries yield an explicit fault.
Floating point, FFI, target intrinsics, allocator and runtime callbacks
are separate from recursive calls in the compiled unit set. -/
inductive Service where
  | foreign (key : PhysicalKey)
  | host (op : Nat)
  | intrinsic (family variant : Nat)
  | builtin (binding operation : Nat)
  | floating (op : Op) (subop : Nat) (ty : Ty)
  | convert (kind : Nat) (src dst : Ty)
  | drop (witness : Option Nat) (dynamic : Bool) (env : List Atom)
  | effect (op mode slot : Nat) (signature : Ty)
  | tagView (view : TagView)
  deriving Repr

structure World where
  invoke : Service → List Value → Memory → Option Outcome := fun _ _ _ => none
  globals : List (Nat × Ptr) := []
  dispatch : List ((Nat × Nat × Nat) × PhysicalKey) := []

structure Program where
  units : List IirUnit
  entry : Nat
  pool : Pool := {}
  world : World := {}

def Program.find? (p : Program) (key : PhysicalKey) : Option Nat :=
  p.units.zipIdx.findSome? fun (u, i) =>
    if u.physicalKey == key then some i else none

end Flurry.Neo.IIR
