import Flurry.Neo.Mach.Control

/-!
Sequential projection of atomic packets after selection. Hardware opcodes
carry less information than Flow packets. A locked XADD may implement a
subtraction following NEG. Only instruction-selection evidence can give
it the source-level subtraction label. A plain MOV is never reclassified
as a volatile or atomic operation solely because it accesses memory.
-/
namespace Flurry.Neo.Mach

structure AtomicAccess where
  ptr : Ptr
  width : Nat
  order : Nat
  op : Nat
  value : Nat := 0
  expected : Nat := 0
  writeback : Option Ptr := none

def AtomicAccess.nextValue (a : AtomicAccess) (old : Nat) : Option Nat :=
  let m := 256^a.width
  match a.op with
  | 0 => some old
  | 1 | 2 => some (a.value % m)
  | 3 => some (if a.expected % m == old then a.value % m else old)
  | 5 => some ((old + a.value) % m)
  | 6 => some ((old + m - a.value%m) % m)
  | _ => none

def AtomicAccess.apply (a : AtomicAccess) (m : Memory) (old next : Nat) : Option Memory :=
  if a.op == 0 then some m
  else if a.op == 3 && a.expected % 256^a.width != old then
    match a.writeback with
    | none => some m
    | some p => m.write p a.width 1 old
  else m.write a.ptr a.width a.width next

theorem cas_failure_writes_observation (a : AtomicAccess) (m m' : Memory) (old next : Nat)
    (cas : a.op = 3) (fail : a.expected % 256^a.width ≠ old) {p : Ptr}
    (wb : a.writeback = some p) (ok : a.apply m old next = some m') :
    m'.read p a.width 1 = some (old % 256^a.width) := by
  have h : m.write p a.width 1 old = some m' := by
    simpa [AtomicAccess.apply, cas, fail, wb] using ok
  exact Memory.read_write h

theorem cas_preserves_other (a : AtomicAccess) (m m' : Memory) (old next : Nat)
    (cas : a.op = 3) (fail : a.expected % 256^a.width ≠ old) {p : Ptr}
    (wb : a.writeback = some p) (ok : a.apply m old next = some m')
    (sep : a.ptr.storage ≠ p.storage) :
    m'.read a.ptr a.width a.width = m.read a.ptr a.width a.width := by
  have h : m.write p a.width 1 old = some m' := by
    simpa [AtomicAccess.apply, cas, fail, wb] using ok
  exact Memory.read_write_disjoint h (Or.inl sep)

def State.operandReg (s : State) (i : Inst) (k : Nat) : Option Nat := do
  let o ← i.operands[k]?
  guard o.isUse
  s.regs o.payload

def Inst.immediate (i : Inst) (k : Nat) : Option Nat := do
  let o ← i.operands[k]?
  guard (o.role = .imm32)
  return o.payload

def x86RMW : X86MachOp → Option (Nat × Nat)
  | .xchg_mr8 => some (2,1)
  | .xchg_mr16 => some (2,2)
  | .xchg_mr32 => some (2,4)
  | .xchg_mr64 => some (2,8)
  | .lock_xadd_mr8 => some (5,1)
  | .lock_xadd_mr16 => some (5,2)
  | .lock_xadd_mr32 => some (5,4)
  | .lock_xadd_mr64 => some (5,8)
  | .lock_cmpxchg_mr8 => some (3,1)
  | .lock_cmpxchg_mr16 => some (3,2)
  | .lock_cmpxchg_mr32 => some (3,4)
  | .lock_cmpxchg_mr64 => some (3,8)
  | _ => none

def decodeAtomic (s : State) (i : Inst) : Option AtomicAccess := do
  match i.op with
  | .x86 op =>
    let (code, width) ← x86RMW op
    let ptr ← s.pointer (← i.operands[2]?)
    let x ← s.operandReg i 1
    if code == 3 then
      return { ptr, width, order := 4, op := code, value := ← s.operandReg i 3, expected := x }
    return { ptr, width, order := 4, op := code, value := x }
  | .arm .atomic_load | .arm .atomic_store =>
    let ptr ← s.pointer (← i.operands[1]?)
    let width ← i.immediate 2
    let order ← i.immediate 3
    if i.op == .arm .atomic_load then return { ptr, width, order, op := 0 }
    return { ptr, width, order, op := 1, value := ← s.operandReg i 0 }
  | .arm .atomic_rmw =>
    let ptr ← s.pointer (← i.operands[1]?)
    let op ← i.immediate 3
    guard (op = 2 ∨ op = 5 ∨ op = 6)
    return { ptr, op, width := ← i.immediate 4, order := ← i.immediate 5, value := ← s.operandReg i 2 }
  | .arm .atomic_cas =>
    let ptr ← s.pointer (← i.operands[1]?)
    let wb ← s.pointer (← i.operands[2]?)
    let width ← i.immediate 4
    guard (width = 1 ∨ width = 2 ∨ width = 4 ∨ width = 8)
    let expected ← s.mem.read wb width 1
    return { ptr, width, expected, op := 3, order := ← i.immediate 5,
             value := ← s.operandReg i 3, writeback := some wb }
  | _ => none

def fenceEvent (i : Inst) : Option Event := do
  match i.op with
  | .x86 .mfence => return .atomic 0 0 7 4 0 0
  | .x86 .lfence => return .atomic 0 0 9 1 0 0
  | .x86 .sfence => return .atomic 0 0 10 2 0 0
  | .arm .dmb_ish => return .atomic 0 0 (← i.immediate 0) (← i.immediate 1) 0 0
  | _ => none

def atomicStep (s : State) (i : Inst) (a : AtomicAccess) : Option (Trace × State) := do
  guard (a.width = 1 ∨ a.width = 2 ∨ a.width = 4 ∨ a.width = 8)
  guard (a.order ≤ 4)
  let old ← s.mem.read a.ptr a.width a.width
  let next ← a.nextValue old
  let mem ← a.apply s.mem old next
  let tr := [Event.atomic 0 a.ptr.addr a.op a.order old next]
  if a.op == 1 then return (tr, { s.advance with mem })
  let yes := a.expected % 256^a.width == old
  let value := if a.op == 3 && i.op.arch == .aarch64 then (if yes then 1 else 0) else old
  let result ← s.result i value
  let flags := if a.op == 3 && i.op.arch == .x86_64 then
      some (compareFlags .x86_64 (8*a.width) a.expected old false)
    else if i.flags.defsFlags then none else s.flags
  return (tr, { result with mem, flags })

end Flurry.Neo.Mach
