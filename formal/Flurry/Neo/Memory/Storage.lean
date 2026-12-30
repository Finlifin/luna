import Flurry.Neo.Memory.Bytes

/-!
Storage identity, allocation and checked host accesses. An ordinary pointer
carries no ownership or exclusivity. The machine state tracks the authority
of the executing context separately. Byte access is below nominal type and
Copy checking. An invalid transition has no result, never an arbitrary byte.
-/
namespace Flurry.Neo
namespace Memory

def addressLimit : Nat := 2 ^ 64

def alignmentOK (a : Nat) : Bool :=
  decide (0 < a ∧ a < addressLimit ∧ a = 2 ^ a.log2)

def roundUp (n a : Nat) : Nat := ((n + a - 1) / a) * a

structure Span where
  start : Nat
  len : Nat
  deriving DecidableEq, Repr

def Span.stop (s : Span) : Nat := s.start + s.len

def Span.includes (s t : Span) : Bool :=
  decide (s.start ≤ t.start ∧ t.stop ≤ s.stop)

def Span.apart (s t : Span) : Bool :=
  decide (s.stop ≤ t.start ∨ t.stop ≤ s.start)

def Span.interior (s t : Span) : Bool := s.includes t && decide (s ≠ t)

inductive Permission where
  | noAccess
  | readOnly
  | readWrite
  deriving DecidableEq, BEq, Repr

inductive DropPhase where
  | pending
  | running
  | fields
  deriving DecidableEq, BEq, Repr

/-- Self-relative accesses follow the descriptor on a move. External
dependencies, including allocator and handler identities, stay fixed. -/
structure Obligation where
  token : Nat
  destructor : Nat
  place : Span
  requiredFields : List Span
  external : List Dependency
  phase : DropPhase := .pending
  deriving DecidableEq, Repr

/-- A region containing a live object cannot be overwritten. A strict
subfield may be written, subject to its own obligations and to the typed
postcondition on the enclosing aggregate. -/
def Obligation.allowsOverwrite (d : Obligation) (s : Span) : Bool :=
  d.place.apart s || d.place.interior s

structure Slot where
  generation : Nat := 0
  live : Bool := false
  extent : Nat := 0
  capacity : Nat := 0
  bytes : Bytes := blank
  permission : Nat → Permission := fun _ => .noAccess
  canRelease : Bool := false
  layoutEpoch : Nat := 0
  pending : List Obligation := []
  pins : Nat := 0

def Slot.fresh (gen size capacity : Nat) : Slot :=
  { generation := gen, live := true, extent := size, capacity := capacity
    canRelease := true, permission := fun _ => .readWrite }

def Slot.mayRead (b : Slot) (s : Span) : Bool :=
  (List.range s.len).all fun i => b.permission (s.start + i) != .noAccess

def Slot.mayWrite (b : Slot) (s : Span) : Bool :=
  (List.range s.len).all fun i => b.permission (s.start + i) == .readWrite

def Slot.clearFor (b : Slot) (s : Span) : Bool :=
  b.pending.all fun d => d.allowsOverwrite s

end Memory

structure Memory where
  next : Nat := 1
  slots : Nat → Memory.Slot := fun _ => {}
  nextToken : Nat := 0

namespace Memory

def empty : Memory := {}

instance : Inhabited Memory := ⟨empty⟩

def put (m : Memory) (base : Nat) (b : Slot) : Memory :=
  { m with slots := fun key => if key = base then b else m.slots key }

@[simp] theorem put_here (m : Memory) (a : Nat) (b : Slot) :
    (m.put a b).slots a = b := by simp [put]

theorem put_other (m : Memory) (a k : Nat) (b : Slot) (hk : k ≠ a) :
    (m.put a b).slots k = m.slots k := ite_eq_right hk

def alive (m : Memory) (p : Ptr) : Bool :=
  (m.slots p.storage).live && decide ((m.slots p.storage).generation = p.generation)

def covers (m : Memory) (p : Ptr) (width : Nat) : Bool :=
  m.alive p && decide (p.offset + width ≤ (m.slots p.storage).extent)

def valid (m : Memory) (p : Ptr) (width alignment : Nat) : Bool :=
  m.covers p width && alignmentOK alignment && decide (p.addr % alignment = 0)

def readable (m : Memory) (p : Ptr) (width alignment : Nat) : Bool :=
  m.valid p width alignment && (m.slots p.storage).mayRead ⟨p.offset, width⟩

def writable (m : Memory) (p : Ptr) (width alignment : Nat) : Bool :=
  m.valid p width alignment && (m.slots p.storage).mayWrite ⟨p.offset, width⟩

def canStore (m : Memory) (p : Ptr) (width alignment : Nat) : Bool :=
  m.writable p width alignment && (m.slots p.storage).clearFor ⟨p.offset, width⟩

/-- Reserve at least one address, including for zero-sized allocations.
The high-water mark bounds every reservation, including tombstones.
No address is ever obtained by truncating overflowing arithmetic. -/
def alloc (m : Memory) (size alignment : Nat) : Option (Memory × Ptr) :=
  let a := roundUp m.next alignment
  let cap := max size 1
  if alignmentOK alignment && decide (m.next ≤ a ∧ a + cap ≤ addressLimit) then
    let b := Slot.fresh 1 size cap
    some ({ m.put a b with next := a + cap }, ⟨a, b.generation, 0⟩)
  else none

/-- An allocator may instead select any retired reservation large enough
for the request. Generation numbers belong only to the semantics. -/
def reuse (m : Memory) (a size alignment : Nat) : Option (Memory × Ptr) :=
  let old := m.slots a
  if !old.live && alignmentOK alignment &&
      decide (0 < old.capacity ∧ size ≤ old.capacity ∧ a % alignment = 0) then
    let b := Slot.fresh (old.generation + 1) size old.capacity
    some (m.put a b, ⟨a, b.generation, 0⟩)
  else none

def free (m : Memory) (p : Ptr) : Option Memory :=
  let b := m.slots p.storage
  if m.alive p && decide (p.offset = 0) && b.canRelease &&
      b.pending.isEmpty && decide (b.pins = 0) then
    some (m.put p.storage { b with live := false, canRelease := false })
  else none

/-- Projecting a place makes no observation of the bytes. -/
def project (m : Memory) (p : Ptr) (offset width alignment : Nat) : Option Ptr :=
  let field := p.advance offset
  if m.valid field width alignment then some field else none

def read (m : Memory) (p : Ptr) (width alignment : Nat) : Option Nat :=
  if m.readable p width alignment then
    decode (window (m.slots p.storage).bytes p.offset) width
  else none

def patch (m : Memory) (p : Ptr) (width : Nat) (f : Bytes) : Memory :=
  let b := m.slots p.storage
  m.put p.storage { b with bytes := replace b.bytes p.offset width f }

def storeBytes (m : Memory) (p : Ptr) (width alignment : Nat) (f : Bytes) : Option Memory :=
  if m.canStore p width alignment then some (m.patch p width f) else none

def write (m : Memory) (p : Ptr) (width alignment value : Nat) : Option Memory :=
  m.storeBytes p width alignment (little (value % 256 ^ width))

def writeBits (m : Memory) (p : Ptr) (width alignment : Nat) (bits : BitRange)
    (value : Nat) : Option Memory :=
  if bits.first + bits.count ≤ width * 8 then
    (m.read p width alignment).bind fun old =>
      m.write p width alignment (bits.insert old value)
  else none

/-- Read, address, and store through a narrowed view. Narrowing never
improves rights and never changes the storage generation. -/
structure View where
  base : Ptr
  width : Nat
  access : Permission
  deriving DecidableEq, Repr

def View.slice (v : View) (offset n : Nat) : Option View :=
  if offset + n ≤ v.width then
    some { v with base := v.base.advance offset, width := n }
  else none

def View.freeze (v : View) : View :=
  if v.access = .readWrite then { v with access := .readOnly } else v

def loadView (m : Memory) (v : View) (alignment : Nat) : Option Nat :=
  if v.access = .noAccess then none else m.read v.base v.width alignment

def storeView (m : Memory) (v : View) (alignment value : Nat) : Option Memory :=
  if v.access = .readWrite then m.write v.base v.width alignment value else none

theorem freeze_denies (m : Memory) (v : View) (a x : Nat) :
    m.storeView v.freeze a x = none := by
  unfold View.freeze
  split <;> simp_all [storeView]

/-- Restrict a region during sharing. This operation cannot elevate access
to an inaccessible cell. -/
def protect (m : Memory) (p : Ptr) (n : Nat) : Option Memory :=
  let b := m.slots p.storage
  if m.readable p n 1 then
    some (m.put p.storage { b with permission := fun i =>
      if p.offset ≤ i ∧ i < p.offset + n then .readOnly else b.permission i })
  else none

/-- Pin for an outstanding operation. Unpin is issued by its completion,
never by the act of requesting cancellation. Pairing the two operations is
the responsibility of the task/IO protocol. -/
def pin (m : Memory) (p : Ptr) (n : Nat) : Option Memory :=
  let b := m.slots p.storage
  if m.covers p n then some (m.put p.storage { b with pins := b.pins + 1 }) else none

def unpin (m : Memory) (p : Ptr) : Option Memory :=
  let b := m.slots p.storage
  if m.alive p && decide (0 < b.pins) then
    some (m.put p.storage { b with pins := b.pins - 1 })
  else none

end Memory
end Flurry.Neo
