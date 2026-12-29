import Flurry.Neo.Concurrency.Footprint

/-! Host atomics. The proposal's read-side check and the current library
rank check are deliberately separate predicates. Unsupported Flow packets
have no translation here. Tags describe compiler-neo/flow_ir/src/ops.fl. -/

namespace Flurry.Neo.Concurrency

inductive Order where
  | relaxed | consume | acquire | release | acqRel | seqCst
  deriving DecidableEq, Repr

namespace Order

def flowCode : Order → Nat
  | .relaxed => 0
  | .consume | .acquire => 1
  | .release => 2
  | .acqRel => 3
  | .seqCst => 4

def decodeFlow : Nat → Option Order
  | 0 => some .relaxed
  | 1 => some .acquire
  | 2 => some .release
  | 3 => some .acqRel
  | 4 => some .seqCst
  | _ => none

def canonical : Order → Order
  | .consume => .acquire
  | ord => ord

def readStrength : Order → Nat
  | .relaxed | .release => 0
  | .consume | .acquire | .acqRel => 1
  | .seqCst => 2

def acquires (o : Order) : Bool := decide (0 < o.readStrength)

def releases : Order → Bool
  | .release | .acqRel | .seqCst => true
  | _ => false

def loadOK : Order → Bool
  | .release | .acqRel => false
  | _ => true

def storeOK : Order → Bool
  | .consume | .acquire | .acqRel => false
  | _ => true

def casOK (success failure : Order) : Bool :=
  failure.loadOK && decide (failure.readStrength ≤ success.readStrength)

def libraryRank : Order → Nat
  | .relaxed => 0
  | .consume => 1
  | .acquire => 2
  | .release => 3
  | .acqRel => 4
  | .seqCst => 5

def libraryCAS (success failure : Order) : Bool :=
  failure.loadOK && decide (failure.libraryRank ≤ success.libraryRank)

theorem decode_encode (o : Order) : decodeFlow o.flowCode = some o.canonical := by
  cases o <;> rfl

theorem canonical_acquire (o : Order) : o.canonical.acquires = o.acquires := by
  cases o <;> rfl

theorem canonical_release (o : Order) : o.canonical.releases = o.releases := by
  cases o <;> rfl

theorem canonical_cas (s f : Order) : casOK s.canonical f.canonical = casOK s f := by
  cases s <;> cases f <;> rfl

theorem release_failure (f : Order) : casOK .release f = true ↔ f = .relaxed := by
  cases f <;> decide

theorem library_disagreement : libraryCAS .release .acquire = true ∧
    casOK .release .acquire = false := by decide

end Order

/-- The success bit is supplied by the candidate execution. In the weak
case the comparison can match while the operation still fails. -/
structure CAS where
  expected : Nat
  desired : Nat
  success : Order
  failure : Order
  weak : Bool
  succeeded : Bool
  deriving DecidableEq, Repr

inductive Command where
  | init (value : Nat)
  | load (ord : Order)
  | store (ord : Order) (value : Nat)
  | swap (ord : Order) (value : Nat)
  | compare (plan : CAS)
  | add (ord : Order) (delta : Nat)
  | sub (ord : Order) (delta : Nat)
  | bitAnd (ord : Order) (mask : Nat)
  | bitOr (ord : Order) (mask : Nat)
  | bitXor (ord : Order) (mask : Nat)
  | max (ord : Order) (value : Nat) (signed : Bool)
  | min (ord : Order) (value : Nat) (signed : Bool)
  deriving DecidableEq, Repr

namespace Command

def flowOpcode : Command → Option Nat
  | .load _ => some 0
  | .store .. => some 1
  | .swap .. => some 2
  | .compare c => some (if c.weak then 4 else 3)
  | .add .. => some 5
  | .sub .. => some 6
  | _ => none

def order : Command → Order
  | .init _ => .relaxed
  | .compare c => if c.succeeded then c.success else c.failure
  | .load o | .store o _ | .swap o _ | .add o _ | .sub o _
  | .bitAnd o _ | .bitOr o _ | .bitXor o _ | .max o _ _ | .min o _ _ => o

def reads : Command → Bool
  | .init _ | .store .. => false
  | _ => true

def writes : Command → Bool
  | .load _ => false
  | .compare c => c.succeeded
  | _ => true

def initializes : Command → Bool
  | .init _ => true
  | _ => false

def legal (old : Nat) : Command → Bool
  | .load o => o.loadOK
  | .store o _ => o.storeOK
  | .compare c =>
      c.success.casOK c.failure &&
      if c.succeeded then decide (old = c.expected)
      else c.weak || decide (old ≠ c.expected)
  | _ => true

/-- Biasing the sign bit maps two's complement order to unsigned order. -/
def comparisonKey (modulus : Nat) (signed : Bool) (v : Nat) : Nat :=
  if signed then (v + modulus / 2) % modulus else v % modulus

/-- Return the value in the object after this event. For loads and failed
comparisons it is unchanged and there is no entry in modification order. -/
def update (modulus old : Nat) : Command → Nat
  | .init v | .store _ v | .swap _ v => v % modulus
  | .load _ => old
  | .compare c => if c.succeeded then c.desired % modulus else old
  | .add _ v => (old + v) % modulus
  | .sub _ v => (old + modulus - v % modulus) % modulus
  | .bitAnd _ v => (old &&& v) % modulus
  | .bitOr _ v => (old ||| v) % modulus
  | .bitXor _ v => (old ^^^ v) % modulus
  | .max _ v s =>
      if comparisonKey modulus s old < comparisonKey modulus s v then v % modulus else old
  | .min _ v s =>
      if comparisonKey modulus s v < comparisonKey modulus s old then v % modulus else old

theorem failed_compare {c : CAS} (no : c.succeeded = false) (old modulus : Nat) :
    (Command.compare c).reads = true ∧ (Command.compare c).writes = false ∧
    (Command.compare c).order = c.failure ∧ update modulus old (Command.compare c) = old := by
  simp [reads, writes, order, update, no]

theorem strong_compare_must_match {c : CAS} {old : Nat}
    (strong : c.weak = false) (legalStep : legal old (.compare c) = true) :
    c.succeeded = true ↔ old = c.expected := by
  cases e : c.succeeded <;> simp [legal, e, strong] at legalStep ⊢ <;> exact legalStep.2

theorem weak_spurious_failure (old desired : Nat) :
    legal old (.compare ⟨old, desired, .release, .relaxed, true, false⟩) = true := by
  rfl

theorem bad_load_never_legal (old : Nat) : legal old (.load .release) = false := rfl

end Command

structure Atomic where
  object : Object
  cmd : Command
  /-- The read side, ignored for writes without a read. -/
  old : Nat
  deriving DecidableEq, Repr

def Atomic.modulus (a : Atomic) := 256 ^ a.object.area.width

def Atomic.after (a : Atomic) : Nat := a.cmd.update a.modulus a.old

def Atomic.Valid (a : Atomic) : Prop :=
  0 < a.object.area.width ∧ a.cmd.legal a.old = true ∧
  (a.cmd.reads = true → a.old < a.modulus) ∧
  (a.cmd.writes = true → a.after < a.modulus)

end Flurry.Neo.Concurrency
