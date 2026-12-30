import Flurry.Neo.IIR.Packet
import Flurry.Neo.Lower.Builder

/-!
Recursive native lowering over the instantiated IIR, starting from the root.
Instructions are lowered in operand evaluation order, never by sweeping all
rows of the unit. In particular a shared side-effecting operand is not silently
memoized. Units with resource cleanup, effects, or non-scalar exit protocols
need their own lowering rules. They cannot fall through to a scalar return.
-/
namespace Flurry.Neo.Lower

structure Context where
  pool : IIR.Pool
  unit : IIR.IirUnit
  entry : Bool := false

def Context.inst (c : Context) (id : Nat) : M IIR.Inst :=
  need (.malformed id) (c.unit.get? id)

def Context.layout (c : Context) (t : IIR.Ty) : M IIR.Layout :=
  need (.layout t.core) (c.pool.layout? t)

def Context.inputTy (c : Context) (id : Nat) (i : IIR.Inst) (idx : Nat) : M IIR.Ty := do
  let ref ← need (.malformed id) i.inputs[idx]?
  return (← c.inst ref).ty

def Context.immediate (c : Context) (id : Nat) : Option Nat := do
  let i ← c.unit.get? id
  guard ((i.op == .lit_i64 || i.op == .lit_u64) && i.data < 2^32)
  return i.data

/-- Pre-scan the source before selecting the representation of a binding.
This fragment admits address-of of a local only. Projection addressing and
callee reference deliveries require a broader escape analysis. -/
def Context.addressable (c : Context) (slot : Nat) : Bool :=
  c.unit.body.any fun i =>
    match i.op with
    | .assign_local | .assign_place | .bit_assign | .bit_update
    | .drop_call | .drop_trait_object => i.a 0 == slot
    | .address_of =>
      (i.inputs.head?.bind c.unit.get?).any fun src => src.op == .local && src.data == slot
    | .effect_handle => true
    | _ => false

def bindValue (c : Context) (rid : Nat) (origin : Option Nat)
    (slot : Nat) (ty : IIR.Ty) (v : Flow.Val) : M Unit := do
  if c.addressable slot then
    let bytes := (← c.layout ty).size
    if bytes > 8 then throw (.layout ty.core)
    let addr ← match (← get).slots.lookup slot with
      | some ptr => pure ptr
      | none => do
        let addr ← literal 0 none .stack_slot 22 8
        modify fun s => { s with slots := (slot,addr) :: s.slots }
        pure addr
    store rid origin addr v 0 bytes
  else
    modify fun s => { s with bindings := (slot,v) :: s.bindings }

def readValue (c : Context) (rid id slot : Nat) (ty : IIR.Ty) : M Flow.Val := do
  if !c.addressable slot then return ← need (.unbound slot) ((← get).bindings.lookup slot)
  let addr ← need (.unbound slot) ((← get).slots.lookup slot)
  load rid (some id) addr 0 (← c.layout ty).size ty.core

def emitReturn (c : Context) (rid : Nat) (origin : Option Nat)
    (v : Option Flow.Val) : M Flow.Val := do
  let ty := c.unit.retTy.core
  let result ← if isVoid ty then do
      if c.entry then pure (some (← literal rid none .const_int 16 0))
      else pure none
    else do
      if v.isNone then throw .abi
      pure v
  let _ ← emit (scalarExit rid origin ty .ret_val result)
  return .out 0

def aggregate (c : Context) (rid id : Nat) (i : IIR.Inst)
    (vs : List Flow.Val) : M Flow.Val := do
  let l ← c.layout i.ty
  let op : Flow.Op := match i.op with
    | .tuple => .tuple_make
    | .array => .array_make
    | .union_init => .union_make
    | _ => .record_make
  let types ← i.inputs.mapM fun j => do return (← c.inst j).ty
  let fs ← types.mapM c.layout
  let offsets ← if i.op == .array then do
      let some (.array elem count) := c.pool.kind? i.ty | throw (.layout i.ty.core)
      if vs.length != count then throw (.malformed id)
      let stride := (← c.layout elem).size
      pure ((List.range count).map (· * stride))
    else if i.op == .union_init then pure [0]
    else pure l.offsets
  if l.size > 8 then
    if vs.length != offsets.length then throw (.layout i.ty.core)
    let slot ← literal 0 none .stack_slot 22 (((l.size + 7) / 8) * 8)
    for ((v, f), off) in (vs.zip fs).zip offsets do
      if f.size > 8 || off + f.size > l.size then throw (.layout i.ty.core)
      store rid (some id) slot v off f.size
    return slot
  let decl := if i.op == .record || i.op == .union_init then [i.a 0] else []
  if vs.length ≤ 1 || op == .union_make then
    if types.any (fun t => narrowSigned t.core) && l.size < 8 then throw (.unsupported i.op)
    return ← packet rid (some id) op i.ty.core vs decl
  let ds ← need (.layout i.ty.core) (fieldDescriptors offsets fs)
  packet rid (some id) op i.ty.core vs (0x504B4147 :: vs.length :: ds)

def project (c : Context) (rid id : Nat) (i : IIR.Inst) (base : Flow.Val) : M Flow.Val := do
  let baseTy ← c.inputTy id i 0
  let pointer := i.op == .ptr_field || i.op == .ptr_anon_field
  let owner ← if pointer then do
      let some (.pointer target) := c.pool.kind? baseTy | throw (.layout baseTy.core)
      pure target
    else pure baseTy
  let shape ← c.layout owner
  let off ← need (.layout owner.core) shape.offsets[i.a 0]?
  if pointer then return ← packet rid (some id) .ptr_field i.ty.core [base] [off]
  let size := (← c.layout i.ty).size
  if off + size > shape.size then throw (.layout owner.core)
  if shape.size > 8 then return ← load rid (some id) base off size i.ty.core
  let v ← packet rid (some id) .field_get i.ty.core [base] [i.a 0,off,size,0]
  if narrowSigned i.ty.core then return ← canonical rid (some id) i.ty.core v
  return v

def lowerValues (c : Context) (rid id : Nat) (i : IIR.Inst)
    (vs : List Flow.Val) : M Flow.Val := do
  let k := i.ty.core
  let src := some id
  let pkt := packet rid src
  match i.op, vs with
  | .unit, [] => literal rid src .const_unit k 0
  | .lit_bool, [] | .lit_char, [] => literal rid src .const_int k i.data
  | .lit_i64, [] | .lit_u64, [] =>
    if !isInt k then throw (.layout k)
    literal rid src .const_int k (canonicalize k i.data)
  | .lit_f16, [] | .lit_bf16, [] | .lit_f32, [] | .lit_f64, [] =>
    literal rid src .const_float k i.data
  | .lit_term, [] =>
    match c.pool.values.lookup i.data with
    | some .unit => return .out 0
    | some (.bits w x) =>
      if w != Flow.widthOf k || w > 64 then throw (.layout k)
      if isFloat k then return ← literal rid src .const_float k x
      literal rid src .const_int k (canonicalize k x)
    | _ => throw (.unsupported i.op)
  | .local, [] => readValue c rid id i.data i.ty
  | .let_local, [v] | .assign_local, [v] =>
    let t ← c.inputTy id i 0
    bindValue c rid src (i.a 0) t v
    return if c.addressable (i.a 0) then .out 0 else v
  | .block, _ => return if i.a 0 == 1 then vs.getLast?.getD (.out 0) else .out 0
  | .return_op, _ => emitReturn c rid src vs.head?
  | .discard_op, [_] => return .out 0
  | .unsafe_scope, [v] => return v
  | .int_neg, [_] =>
    if !isInt k then throw (.layout k)
    canonical rid src k (← pkt .int_unary k vs [])
  | .int_binary, [a,b] =>
    if !isInt k then throw (.layout k)
    let op ← need (.malformed id) (intOp (i.a 0) (Flow.isSigned k))
    let v ← bin rid src op (overflow (i.a 1 != 0)) k a b
    canonical rid src k v
  | .float_neg, [_] =>
    if !isFloat k then throw (.layout k)
    pkt .float_unary k vs [Flow.FloatUnOp.neg.code, Flow.widthOf k]
  | .float_binary, [_,_] =>
    if !isFloat k then throw (.layout k)
    let op ← need (.malformed id) (floatOp (i.a 0))
    pkt .float_binary k vs [op.code, Flow.widthOf k]
  | .scalar_cmp, [_,_] =>
    let x := (← c.inputTy id i 0).core
    if !isFloat x && !isInt x then throw (.layout x)
    let op ← need (.malformed id) (cmpOp (i.a 0) (isFloat x || Flow.isSigned x))
    pkt .scalar_cmp k vs (if isFloat x then [op.code, Flow.widthOf x] else [op.code])
  | .not_op, [v] =>
    if k == 2 then return ← pkt .bool_logic 2 [v] [0]
    let w ← need (.layout k) (c.pool.width? i.ty)
    if w > 64 then throw (.layout k)
    let mask ← literal rid none .const_int 22 (2^w - 1)
    bin rid src .bit_xor .wrapping k v mask
  | .bit_eq, [_,_] => pkt .bit_eq k vs [Flow.CmpKind.eq.code]
  | .bit_index, [_,_] => pkt .bit_index k vs []
  | .bit_window, [_,_,_] => pkt .bit_window k vs []
  | .bit_slice, [_] =>
    if i.a 1 > 64 then throw (.layout k)
    pkt .bit_slice k vs [i.a 0, i.a 1]
  | .bit_concat, [_,_] =>
    let w ← need (.layout k) (c.pool.width? i.ty)
    let lo ← need (.layout k) (c.pool.width? (← c.inputTy id i 1))
    if w > 64 || lo > w then throw (.layout k)
    pkt .bit_concat k vs [lo]
  | .read_ptr, [ptr] => load rid src ptr 0 (← c.layout i.ty).size k
  | .write_ptr, [ptr,v] =>
    let t ← c.inputTy id i 1
    store rid src ptr v 0 (← c.layout t).size
    return .out 0
  | .ptr_elem, [_,_] =>
    let t ← c.inputTy id i 0
    let some (.pointer elem) := c.pool.kind? t | throw (.layout t.core)
    pkt .ptr_elem k vs [(← c.layout elem).size,0]
  | .tuple, _ | .array, _ | .record, _ | .union_init, _ | .anon_record, _ => aggregate c rid id i vs
  | .field, [base] | .anon_field, [base] | .ptr_field, [base] | .ptr_anon_field, [base] =>
    project c rid id i base
  | _, _ => throw (.unsupported i.op)

/-- Branch-local SSA bindings cannot leak into a sibling. Addressable
bindings instead share a root stack slot; both paths refer to that slot. -/
def branch (rid id ty : Nat) (cond : Flow.Val) (yes no : Nat → M Flow.Val) : M Flow.Val := do
  let y ← newArm rid
  let n ← newArm rid
  let saved := (← get).bindings
  let a ← yes y
  modify fun s => { s with bindings := saved }
  let b ← no n
  modify fun s => { s with bindings := saved }
  gamma rid id ty cond y n a b

def lowerInst (c : Context) : Nat → Nat → Nat → M Flow.Val
  | 0, _, _ => throw .depth
  | fuel+1, rid, id => do
    let i ← c.inst id
    if !i.shape || i.inputs.any (fun j => j ≥ id) then throw (.malformed id)
    let recur := fun r j => lowerInst c fuel r j
    match i.op, i.inputs with
    | .address_of, [target] =>
      let src ← c.inst target
      if src.op != .local then throw (.unsupported i.op)
      need (.unbound src.data) ((← get).slots.lookup src.data)
    | .if_op, [cond,a,b] =>
      let test ← recur rid cond
      branch rid id i.ty.core test (fun r => recur r a) (fun r => recur r b)
    | .if_op, [cond,a] =>
      if !isVoid i.ty.core then throw (.malformed id)
      let test ← recur rid cond
      branch rid id i.ty.core test (fun r => recur r a) (fun _ => pure (.out 0))
    | .and_op, [a,b] | .or_op, [a,b] =>
      if i.ty.core != 2 then throw (.unsupported i.op)
      let test ← recur rid a
      if i.op == .and_op then
        branch rid id 2 test (fun r => recur r b) (fun r => literal r none .const_int 2 0)
      else
        branch rid id 2 test (fun r => literal r none .const_int 2 1) (fun r => recur r b)
    | .bit_index, [base,k] =>
      let x ← recur rid base
      if let some off := c.immediate k then
        return ← packet rid (some id) .bit_index i.ty.core [x] [off]
      lowerValues c rid id i [x, ← recur rid k]
    | .bit_window, [base,lo,hi] =>
      let x ← recur rid base
      match c.immediate lo, c.immediate hi with
      | some a, some b => packet rid (some id) .bit_window i.ty.core [x] [a,b]
      | _, _ =>
        let l ← recur rid lo
        let h ← recur rid hi
        lowerValues c rid id i [x,l,h]
    | _, _ =>
      let vs ← i.inputs.mapM (recur rid)
      lowerValues c rid id i vs

def Context.arguments (c : Context) : Option (List IIR.Param) := do
  let env ← c.unit.envParams.mapM fun slot => do
    let ty ← c.unit.locals[slot]?
    return ({slot := some slot, ty} : IIR.Param)
  return c.unit.params ++ env

def start (c : Context) (args : List IIR.Param) : Builder :=
  let root : Flow.Region := { kind := .fn_region, args := (List.range args.length).map Flow.Val.arg,
                              stateIn := [0], stateOut := [0], purity := 5 }
  { graph := { symbol := c.unit.symbol, physicalKey := c.unit.physicalKey.erased,
               regions := [root], argTypes := args.map (fun p => some p.ty.core) } }

def Context.scalarABI (c : Context) : Bool :=
  let u := c.unit
  u.errorRow.core == 47 && u.effectRow.core == 49 &&
  u.drops.isEmpty && u.leafDrops.isEmpty && !u.behavior.hasCapturingEffect &&
  !u.link.variadic && u.deliveries.isEmpty &&
  (isVoid u.retTy.core || (c.pool.layout? u.retTy).any (fun l => l.size ≤ 8))

def body (c : Context) (args : List IIR.Param) (fuel : Nat) : M Unit := do
  let _ ← literal 0 none .const_unit 8 0
  for (p, idx) in args.zipIdx do
    let ty := p.ty
    let l ← c.layout ty
    if l.size > 8 || ty.core == 11 then throw .abi
    if let some slot := p.slot then
      let v := Flow.Val.arg idx
      let val ← if narrowSigned ty.core then canonical 0 none ty.core v else pure v
      bindValue c 0 none slot ty val
  let rv ← lowerInst c fuel 0 c.unit.root
  let root ← region 0
  let results := if isVoid c.unit.retTy.core then [] else [rv]
  let g := (← get).graph
  let exits := (root.nodes.getLast?.bind g.node?).any (fun n => n.op == .early_exit)
  if !exits then
    putRegion 0 { root with results }
    let _ ← emitReturn c 0 none results.head?
    pure ()

def build (c : Context) (fuel : Nat) : Except Error Flow.Graph := do
  if !c.scalarABI then throw .abi
  let some args := c.arguments | throw .abi
  if args.length ≥ 2^30 then throw .abi
  let (_, s) ← (body c args fuel).run (start c args)
  return s.graph

/-- The final graph verifier is part of the native delivery contract. -/
def verifyResult : Except Error Flow.Graph → Except Error Flow.Graph
  | .error e => .error e
  | .ok g => if g.valid then .ok g else .error .graphRejected

def lowerWith (pool : IIR.Pool) (fuel : Nat) (u : IIR.IirUnit) (entry : Bool := false) :
    Except Error Flow.Graph :=
  verifyResult (build { pool, unit := u, entry } fuel)

def lower (fuel : Nat) (u : IIR.IirUnit) : Except Error Flow.Graph :=
  lowerWith {} fuel u

theorem verifyResult_valid {r : Except Error Flow.Graph} {g : Flow.Graph}
    (h : verifyResult r = .ok g) : r = .ok g ∧ g.valid = true := by
  cases r with
  | error => simp [verifyResult] at h
  | ok graph =>
    rw [verifyResult] at h
    split at h
    · cases h
      exact ⟨rfl, by assumption⟩
    · contradiction

theorem lower_valid {pool : IIR.Pool} {fuel : Nat} {u : IIR.IirUnit} {entry : Bool}
    {g : Flow.Graph} (h : lowerWith pool fuel u entry = .ok g) : g.valid = true :=
  (verifyResult_valid h).2

theorem bad_abi {c : Context} (h : c.scalarABI = false) (fuel : Nat) :
    build c fuel = .error .abi := by
  simp [build, h] <;> rfl

end Flurry.Neo.Lower
