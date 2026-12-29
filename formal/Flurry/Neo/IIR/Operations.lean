import Flurry.Neo.IIR.State

namespace Flurry.Neo.IIR

def inputType (u : IirUnit) (i : Inst) (pos : Nat) : Except Fault Ty := do
  let id ← need .invalidIR i.inputs[pos]?
  need .invalidIR (u.ty? id)

def pointerTarget (pool : Pool) (t : Ty) : Except Fault Ty := do
  let .pointer target ← need .badType (pool.kind? t) | throw .badType
  return target

def bitsAt (vs : List Value) (j : Nat) : Option Nat := do
  let .bits _ n ← vs[j]? | none
  return n

/-- Successive selections narrow a window. Dynamic bounds refer to
already evaluated operands and cannot cause expression replay. -/
def selectRange (vs : List Value) : Nat → List Nat → Nat → Nat → Option (Nat × Nat)
  | 0, [], start, width => some (start, start + width)
  | n+1, 0 :: lo :: hi :: ws, start, width => do
    guard (lo ≤ hi && hi ≤ width)
    selectRange vs n ws (start + lo) (hi - lo)
  | n+1, 1 :: idx :: ws, start, width => do
    let j ← bitsAt vs idx
    guard (j < width)
    selectRange vs n ws (start + j) 1
  | n+1, 2 :: x :: y :: w :: ws, start, width => do
    let lo ← bitsAt vs x
    let hi ← bitsAt vs y
    guard (lo ≤ hi && hi ≤ width && hi - lo == w)
    selectRange vs n ws (start + lo) w
  | _, _, _, _ => none

def patchBits (vs : List Value) (ws : List Nat) (base : Value) : Except Fault Value := do
  let .bits width x := base | throw .badType
  let some (.bits w y) := vs.getLast? | throw .badType
  let n :: spec := ws | throw .invalidIR
  let (lo, hi) ← need .bounds (selectRange vs n spec 0 width)
  let updated ← need .bounds (Scalar.replace width x lo hi w y)
  return .bits width updated

def storeBits (s : State) (pool : Pool) (u : IirUnit) (i : Inst) (vs : List Value) : StepM := do
  let slot := i.a 0
  let old ← s.read pool u slot
  let path ← need .invalidIR (stepsToFields ((i.aux.drop 4).take (2 * i.a 3)))
  let piece ← need .bounds (projectPath [] path old)
  let sel := i.aux.drop (4 + 2 * i.a 3)
  let ws := if i.op == .bit_assign then 1 :: 0 :: sel else sel
  let patched ← patchBits vs ws piece
  let updated ← need .bounds (updateField patched path old)
  give (← s.write pool u slot updated) .unit

def storePlace (s : State) (pool : Pool) (u : IirUnit) (i : Inst) (vs : List Value) : StepM := do
  let slot := i.a 0
  let value ← need .invalidIR vs.getLast?
  let old ← s.read pool u slot
  let path ← match i.a 1 with
    | 0 => need .invalidIR (stepsToFields (i.aux.drop 2))
    | 1 => do
      let j ← need .badType (bitsAt vs 0)
      pure [j]
    | 2 => pure [i.a 2]
    | _ => throw .invalidIR
  let updated ← need .bounds (updateField value path old)
  give (← s.write pool u slot updated) .unit

def evalBinary (p : Program) (s : State) (u : IirUnit) (i : Inst) (vs : List Value) : StepM := do
  let t ← inputType u i 0
  let k ← need .badType (p.pool.kind? t)
  if k matches .float _ _ then
    return ← service p s (.floating i.op (i.a 0) t) vs
  if let [.ptr a, .ptr b] := vs then
    if i.op != .scalar_cmp then throw .badType
    let truth ← need .invalidIR (Scalar.cmp (i.a 0) 64 false a.addr b.addr)
    return ← give s (boolValue truth)
  let [.bits w x, .bits r y] := vs | throw .badType
  if i.op != .bit_index && i.op != .bit_concat && w != r then throw .badType
  match i.op with
  | .int_binary =>
    if (i.a 0 == 67 || i.a 0 == 68) && Scalar.interpret w k.signed y == 0 then
      throw .divisionByZero
    let res ← need .overflow (Scalar.binary (i.a 0) w k.signed x y)
    give s (.bits w res)
  | .scalar_cmp =>
    let truth ← need .invalidIR (Scalar.cmp (i.a 0) w k.signed x y)
    give s (boolValue truth)
  | .bit_eq => give s (boolValue (x == y))
  | .and_op => give s (.bits w (x &&& y))
  | .or_op => give s (.bits w (x ||| y))
  | .bit_index => give s (← need .bounds (Scalar.slice w x y (y + 1)))
  | .bit_concat => give s (.bits (w + r) (x * 2 ^ r + y))
  | _ => throw .invalidIR

def evalMemory (p : Program) (s : State) (u : IirUnit) (i : Inst) (vs : List Value) : StepM := do
  let t ← inputType u i 0
  match i.op, vs with
  | .read_ptr, [.ptr q] => give s (← load p.pool s.mem q i.ty)
  | .write_ptr, [.ptr q, v] =>
    let dest ← pointerTarget p.pool t
    let mem ← store p.pool s.mem q dest v
    give {s with mem} .unit
  | .bit_write_ptr, .ptr q :: _ =>
    let dest ← pointerTarget p.pool t
    let word ← load p.pool s.mem q dest
    let updated ← patchBits vs i.aux word
    let mem ← store p.pool s.mem q dest updated
    give {s with mem} .unit
  | .ptr_elem, [.ptr q, .bits _ n] =>
    let elem ← pointerTarget p.pool t
    let l ← need .badType (p.pool.layout? elem)
    give s (← load p.pool s.mem (q.advance (n * l.size)) elem)
  | .ptr_elem, [.aggregate xs, .bits _ n] => give s (← need .bounds xs[n]?)
  | .ptr_field, [.ptr q] | .ptr_anon_field, [.ptr q] =>
    let dest ← pointerTarget p.pool t
    let layout ← need .badType (p.pool.layout? dest)
    let target ← pointerTarget p.pool i.ty
    let child ← need .badType (p.pool.layout? target)
    if i.aux.length > 1 then throw .unsupported
    let off ← need .bounds layout.offsets[i.a 0]?
    if off + child.size > layout.size then throw .bounds
    let ptr ← need .invalidMemory (s.mem.project q off child.size child.alignment)
    give s (.ptr ptr)
  | .enum_variant_index, [.ptr q] =>
    let dest ← pointerTarget p.pool t
    let .enumeration _ variants ← need .badType (p.pool.kind? dest) | throw .badType
    let width := if variants.length ≤ 256 then 1 else if variants.length ≤ 65536 then 2 else 4
    let n ← need .invalidMemory (s.mem.read q width width)
    if n ≥ variants.length then throw .badType
    give s (.bits 64 n)
  | _, _ => throw .badType

def evalDrop (p : Program) (s : State) (u : IirUnit) (id : Nat) (i : Inst) : StepM := do
  let slot := i.a 0
  let temp := i.op == .drop_call_ptr
  let path := if i.aux.length > 7 then i.aux.drop 7
    else if temp || i.a 1 == niche then [] else [i.a 1]
  let key := (if temp then niche + slot else slot, path)
  if s.act.consumed.contains key || (!temp && s.act.consumed.contains (slot, [])) then
    if i.a 4 == 1 then return ← give s .unit
    throw .invalidMemory
  let v ← if temp then need .invalidMemory (s.act.computed.lookup slot) else s.read p.pool u slot
  let target ← need .bounds (projectPath [] path v)
  let s' := s.setAct {s.act with consumed := key :: s.act.consumed}
  let witness := optionalId (i.a 3)
  let env := (u.deliveries.drop (i.a 5)).take (i.a 6)
  service p s' (.drop witness (i.op == .drop_trait_object) env) [target] [.cleanup id]

def callUnit (p : Program) (s : State) (answer : Ty) (key : PhysicalKey)
    (args env : List Value) : StepM := do
  let some index := p.find? key | service p s (.foreign key) (args ++ env)
  let u ← need .badCall p.units[index]?
  let act ← need .badCall (activate index u args env)
  let callee := {s with active := s.nextId, nextId := s.nextId + 1,
                        stack := .call s.active answer :: s.stack}
  evalAt (callee.setAct act) u.root

def callClosure (p : Program) (s : State) (answer : Ty) (owner site : Nat)
    (captured args : List Value) : StepM := do
  let u ← need .badCall p.units[owner]?
  let i ← need .badCall (u.get? site)
  let (params, captures) ← need .invalidIR i.closure?
  if params.length != args.length then throw .badCall
  let a : Activation := {unitIndex := owner}
  let a := (params.zip args).foldl (fun act (j, v) => act.bind j v) a
  let a ← captures.foldlM (fun act c => do
    match c.initial with
    | none => pure act
    | some k => do
      let v ← need .badCall captured[k]?
      pure (act.bind c.slot v)) a
  let callee := {s with active := s.nextId, nextId := s.nextId + 1,
                        stack := .call s.active answer :: s.stack}
  evalAt (callee.setAct a) (← need .badCall i.inputs.head?)

def evalCall (p : Program) (s : State) (u : IirUnit) (id : Nat) (i : Inst)
    (vs : List Value) : StepM := do
  if i.op == .dyn_call then
    let .aggregate [.symbol iface, .symbol selected, .aggregate captured] :: args := vs
      | throw .badCall
    if i.a 1 != iface then throw .badCall
    let key ← need .badCall (p.world.dispatch.lookup (iface, selected, i.a 3))
    let receiver :: env := captured | throw .badCall
    return ← callUnit p s i.ty key (receiver :: args) env
  let details ← need .invalidIR i.invocation?
  if details.args.any (fun a => a.passing != .value) then throw .unsupported
  let actual := if i.op == .call_direct then vs else vs.drop 1
  let (args, env) ← need .badCall (details.arrange actual)
  if i.op == .call_direct then
    let key := (u.callees.lookup id).getD {decl := i.a 0}
    return ← callUnit p s i.ty key args env
  match vs.head? with
  | some (.symbol decl) => callUnit p s i.ty {decl} args env
  | some (.aggregate [.symbol owner, .symbol site, .aggregate captured]) =>
    if !env.isEmpty then throw .unsupported
    callClosure p s i.ty owner site captured args
  | _ => throw .badCall

end Flurry.Neo.IIR
