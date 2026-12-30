import Flurry.Neo.Flow.Pure
import Flurry.Neo.Flow.Verify

namespace Flurry.Neo.Flow

structure Action where
  value : Value
  mem : Memory
  trace : Trace := []

def checked {α : Type} : Option α → Except Fault α
  | none => .error .invalidMemory
  | some x => .ok x

def load (m : Memory) (p : Ptr) (size alignment : Nat) (vol ptr : Bool) :
    Except Fault Action := do
  let x ← checked (m.read p size alignment)
  let v ← if ptr then do
      if size ≠ 8 then throw .badType
      pure (Value.ptr (← checked (m.readPtr p alignment)))
    else pure (.bits (8*size) x)
  return ⟨v, m, if vol then [.volatileRead p size x] else []⟩

def store (m : Memory) (p : Ptr) (size alignment : Nat) (vol : Bool) (v : Value) :
    Except Fault Action := do
  let (m',x) ← match v with
    | .bits _ x => do
      let m' ← checked (m.write p size alignment x)
      pure (m', x % 256^size)
    | .ptr q => do
      if size ≠ 8 then throw .badType
      let m' ← checked (m.writePtr p alignment q)
      pure (m', q.addr)
    | _ => throw .badType
  return ⟨.unit, m', if vol then [.volatileWrite p size x] else []⟩

theorem load_after_store {m m' : Memory} {p : Ptr} {size alignment x : Nat}
    (h : m.write p size alignment x = some m') :
    load m' p size alignment false false =
      .ok ⟨.bits (8*size) (x % 256^size), m', []⟩ := by
  rw [load, Memory.read_write h]
  rfl

theorem stale_load {m : Memory} {p : Ptr} (h : m.alive p = false)
    (size alignment : Nat) (vol ptr : Bool) :
    load m p size alignment vol ptr = .error .invalidMemory := by
  rw [load, Memory.read_rejected h]
  rfl

def vectorAccess (m : Memory) (aux : List Nat) (args : List Value) : Except Fault Action := do
  let code :: bytes :: disp :: tail := aux | throw .invalidIR
  let some mode := SimdMemMode.decode code | throw .invalidIR
  let .ptr base :: rest := args | throw .badType
  let p ← displace base disp
  let bits := tail.head?.getD 8
  unless [16,32,64].contains bytes && [8,16,32,64].contains bits do throw .invalidIR
  let stride := bits/8
  let ids := List.range (bytes/stride)
  match mode, rest with
  | .loadu, [] => load m p bytes 1 false false
  | .loada, [] => load m p bytes bytes false false
  | .storeu, [v] => store m p bytes 1 false v
  | .storea, [v] => store m p bytes bytes false v
  | .masked_load, [.bits _ mask, .bits _ passthrough] =>
    let xs ← ids.mapM fun i =>
      if mask.testBit i then checked (m.read (p.advance (stride*i)) stride 1)
      else pure (lane bits passthrough i)
    return ⟨.bits (bytes*8) (packLanes bits xs),m,[]⟩
  | .masked_store, [.bits _ mask, .bits _ x] =>
    let out ← ids.foldlM (fun mem i =>
      if mask.testBit i then checked (Memory.write mem (p.advance (stride*i)) stride 1 (lane bits x i))
      else pure mem) m
    return ⟨.unit,out,[]⟩
  | _, _ => throw .badType

/-- Single-thread operational projection. The environment supplies weak-CAS
    spurious failure choices. Cross-thread admissibility additionally requires
    a valid execution graph from the concurrency model. -/
def atomicAccess (m : Memory) (tid : Nat) (spurious : Bool) (n : Node) (args : List Value) :
    Except Fault Action := do
  let some pkt := n.packet | throw .invalidIR
  unless pkt.atomicValid do throw .invalidIR
  let raw :: w :: order :: tail := pkt.aux | throw .invalidIR
  let some op := AtomicOp.decode raw | throw .invalidIR
  if [AtomicOp.fence, .compiler_fence, .load_fence, .store_fence].contains op then
    return ⟨.unit,m,[.atomic tid 0 raw order 0 0]⟩
  let .ptr p :: rest := args | throw .badType
  let event := fun ord x y => Event.atomic tid p.addr raw ord x y
  let modulus := 256^w
  let old ← checked (m.read p w w)
  match op,rest with
  | .load, [] => return ⟨.bits (8*w) old,m,[event order old old]⟩
  | .cmpxchg, [.ptr expected,.bits _ desired]
  | .cmpxchg_weak, [.ptr expected,.bits _ desired] =>
    let want ← checked (m.read expected w 1)
    if want == old && !(op == .cmpxchg_weak && spurious) then
      let m' ← checked (m.write p w w desired)
      return ⟨.bits 1 1,m',[event order old (desired % modulus)]⟩
    else
      let m' ← checked (m.write expected w 1 old)
      return ⟨.bits 1 0,m',[event (tail.head?.getD order) old old]⟩
  | _, [.bits _ x] =>
    let newValue ← match op with
      | .store | .swap => pure (x % modulus)
      | .fetch_add => pure ((old+x)%modulus)
      | .fetch_sub => pure ((old+modulus-x%modulus)%modulus)
      | _ => throw .invalidIR
    let m' ← checked (m.write p w w newValue)
    let result := if op == .store then Value.unit else .bits (8*w) old
    return ⟨result,m',[event order old newValue]⟩
  | _, _ => throw .badType

def memoryAction (m : Memory) (n : Node) (args : List Value) : Except Fault Action := do
  let vol := n.flags.volatile
  let ptr := n.ty == 50 || n.ty == 51
  match n.op, args, n.aux with
  | .mem_load, [.ptr p], disp :: size :: _ => load m (← displace p disp) size 1 vol ptr
  | .mem_store, [.ptr p, x], disp :: size :: _ => store m (← displace p disp) size 1 vol x
  | .bit_mem_write, [.ptr p, .bits w x], [] =>
    if w%8 = 0 then store m p (w/8) 1 vol (.bits w x)
    else do
      if vol then throw .unsupported
      let m' ← checked (m.writeBits p ((w+7)/8) 1 ⟨0,w⟩ x)
      return ⟨.unit,m',[]⟩
  | .field_get, [.ptr p], [_,disp,len,1] =>
    let q ← displace p disp
    if len > 8 then return ⟨.ptr q,m,[]⟩
    load m q len 1 vol ptr
  | .simd_mem, _, _ => vectorAccess m n.aux args
  | _, _, _ => throw .invalidIR

/-- A row has a full tag word even when the success payload is void. -/
def rowParts (m : Memory) (v : Value) (okBytes errorBytes : Nat) : Except Fault (Nat × Value) := do
  match v with
  | .aggregate [.bits _ tag,x] => return (tag,x)
  | .ptr p =>
    let tag ← checked (m.read p 8 1)
    let w := if tag = 0 then okBytes else errorBytes
    if w = 0 then return (tag,.unit)
    if w > 8 then return (tag,.ptr (p.advance 8))
    return (tag,.bits (8*w) (← checked (m.read (p.advance 8) w 1)))
  | _ => throw .badType

theorem row_error_void (m : Memory) (tag width : Nat) (x : Value) :
    rowParts m (.aggregate [.bits 64 tag,x]) 0 width = .ok (tag,x) := rfl

end Flurry.Neo.Flow
