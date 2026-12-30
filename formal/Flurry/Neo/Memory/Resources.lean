import Flurry.Neo.Memory.Access

/-!
Resource operations on byte-addressable places. These functions implement
the storage portion of a typed operation. Nominal Copy evidence, field
selection, dispatch of Drop bodies and lexical cleanup order come from IIR.
No host register or memory word stores a destructor token.
-/
namespace Flurry.Neo.Memory

def satisfies (m : Memory) (d : Dependency) : Bool :=
  m.covers d.base d.size &&
    match d.layoutEpoch with
    | none => true
    | some epoch => decide ((m.slots d.base.storage).layoutEpoch = epoch)

def layoutDependency (m : Memory) (p : Ptr) (size : Nat) : Dependency :=
  ⟨p, size, some (m.slots p.storage).layoutEpoch⟩

def changeLayout (m : Memory) (p : Ptr) : Option Memory :=
  let b := m.slots p.storage
  if m.alive p && b.canRelease && decide (b.pins = 0) then
    some (m.put p.storage { b with layoutEpoch := b.layoutEpoch + 1 })
  else none

theorem changed_layout_invalidates {m m' : Memory} {p : Ptr}
    (h : m.changeLayout p = some m') (n : Nat) :
    m'.satisfies (m.layoutDependency p n) = false := by
  dsimp only [changeLayout] at h
  split at h
  · cases h
    simp [satisfies, layoutDependency]
  · contradiction

/-- Attach a dependence without acquiring an ownership token. Overwriting
the slot replaces the dependency, as in the strong-update pointer rule. -/
def connect (m : Memory) (p : Ptr) (n : Nat) (d : Dependency) : Option Memory :=
  if m.satisfies d && (m.read p n 1).isSome then
    let old := window (m.slots p.storage).bytes p.offset
    some (m.patch p n fun i => { old i with dependencies := d :: (old i).dependencies })
  else none

def reach (m : Memory) (p : Ptr) (n : Nat) : List Dependency :=
  (List.range n).flatMap fun i => ((m.slots p.storage).bytes (p.offset + i)).dependencies

def usable (m : Memory) (p : Ptr) (n : Nat) : Bool :=
  (m.read p n 1).isSome && (m.reach p n).all m.satisfies

theorem connect_ownership {m m' : Memory} {p : Ptr} {n : Nat} {d : Dependency}
    (h : m.connect p n d = some m') (a : Nat) :
    (m'.slots a).pending = (m.slots a).pending := by
  unfold connect at h
  split at h
  · cases h
    by_cases e : a = p.storage <;> simp [patch, put, e]
  · contradiction

/-- Byte copying preserves pointer fragments and dependencies. At the
typed level it requires an independent Copy derivation. The source is
snapshotted, so overlapping copies have memmove semantics. -/
def copyBytes (m : Memory) (src dst : Ptr) (n srcAlign dstAlign : Nat) : Option Memory :=
  if (m.read src n srcAlign).isSome && (m.slots src.storage).clearFor ⟨src.offset, n⟩ then
    m.storeBytes dst n dstAlign (window (m.slots src.storage).bytes src.offset)
  else none

theorem copy_value {m m' : Memory} {src dst : Ptr} {n a b x : Nat}
    (copy : m.copyBytes src dst n a b = some m') (readSrc : m.read src n a = some x) :
    m'.read dst n b = some x := by
  unfold copyBytes at copy
  split at copy
  · rw [read_storeBytes copy]
    unfold read at readSrc
    split at readSrc
    · exact readSrc
    · contradiction
  · contradiction

def Obligation.transferable (d : Obligation) (s : Span) : Bool :=
  if s.includes d.place then d.phase == .pending
  else d.allowsOverwrite s

def Obligation.rebase (d : Obligation) (old newBase : Nat) : Obligation :=
  { d with place := ⟨newBase + (d.place.start - old), d.place.len⟩ }

def transferred (ds : List Obligation) (src : Span) (dst : Nat) : List Obligation :=
  (ds.filter fun d => src.includes d.place).map fun d => d.rebase src.start dst

def leftBehind (ds : List Obligation) (src : Span) : List Obligation :=
  ds.filter fun d => !(src.includes d.place)

/-- Conservation counts each token separately, including two instances of
the same destructor. A moved descriptor's allocator identity is unchanged. -/
theorem transfer_token_count (ds : List Obligation) (s : Span) (dst token : Nat) :
    (transferred ds s dst).countP (fun d => d.token == token) +
    (leftBehind ds s).countP (fun d => d.token == token) =
    ds.countP (fun d => d.token == token) := by
  induction ds with
  | nil => rfl
  | cons d ds ih =>
    cases e : s.includes d.place <;> cases t : d.token == token <;>
      simp [transferred, leftBehind, e, t, Obligation.rebase] at * <;> omega

theorem rebase_external (d : Obligation) (a b : Nat) :
    (d.rebase a b).external = d.external := rfl

def markMoved (b : Slot) (s : Span) : Slot :=
  let old := window b.bytes s.start
  { b with bytes := replace b.bytes s.start s.len fun i => (old i).asMoved }

theorem markMoved_bits (b : Slot) (s : Span) (i : Nat) :
    ((markMoved b s).bytes i).bits = (b.bytes i).bits := by
  by_cases h : s.start ≤ i ∧ i < s.start + s.len
  · have eq : s.start + (i - s.start) = i := by omega
    simp [markMoved, replace, h, Octet.asMoved, window, eq]
  · simp [markMoved, replace, h]

theorem markMoved_uninitialized (b : Slot) (s : Span) (i : Nat) (hi : i < s.len) :
    ((markMoved b s).bytes (s.start + i)).ready = false := by
  simp [markMoved, replace_inside _ _ _ _ _ hi, Octet.asMoved]

/-- The old storage is updated before looking up the new storage. This
matters for distinct fields of the very same allocation. -/
def transfer (m : Memory) (src dst : Ptr) (n : Nat) : Memory :=
  let fromSlot := m.slots src.storage
  let s : Span := ⟨src.offset, n⟩
  let detached := m.put src.storage
    { markMoved fromSlot s with pending := leftBehind fromSlot.pending s }
  let toSlot := detached.slots dst.storage
  detached.put dst.storage
    { toSlot with
      bytes := replace toSlot.bytes dst.offset n (window fromSlot.bytes src.offset)
      pending := transferred fromSlot.pending s dst.offset ++ toSlot.pending }

def move (m : Memory) (src dst : Ptr) (n srcAlign dstAlign : Nat) : Option Memory :=
  let s : Span := ⟨src.offset, n⟩
  let t : Span := ⟨dst.offset, n⟩
  if (m.read src n srcAlign).isSome && m.writable src n srcAlign &&
     m.canStore dst n dstAlign && (decide (src.storage ≠ dst.storage) || s.apart t) &&
     (m.slots src.storage).pending.all (fun d => d.transferable s) then
    some (m.transfer src dst n)
  else none

theorem transfer_lane (m : Memory) (src dst : Ptr) (n i : Nat) (hi : i < n) :
    ((m.transfer src dst n).slots dst.storage).bytes (dst.offset + i) =
      (m.slots src.storage).bytes (src.offset + i) := by
  simp only [transfer, put_here]
  exact replace_inside _ (window (m.slots src.storage).bytes src.offset) _ _ _ hi

theorem transfer_empties (m : Memory) (src dst : Ptr) (n i : Nat) (hi : i < n)
    (sep : src.storage ≠ dst.storage ∨ src.offset + n ≤ dst.offset ∨
      dst.offset + n ≤ src.offset) :
    (((m.transfer src dst n).slots src.storage).bytes (src.offset + i)).ready = false := by
  have marked := markMoved_uninitialized (m.slots src.storage) ⟨src.offset, n⟩ i hi
  by_cases e : src.storage = dst.storage
  · have apart : src.offset + i < dst.offset ∨ dst.offset + n ≤ src.offset + i := by
      omega
    simp only [transfer, e, put_here, replace_outside _ _ _ _ _ apart]
    rw [← e]
    exact marked
  · simp only [transfer, put_other _ _ _ _ e, put_here]
    exact marked

theorem move_to_field {m m' : Memory} {src dst : Ptr} {n a b : Nat}
    (h : m.move src dst n a b = some m') (i : Nat) (hi : i < n) :
    (m'.slots dst.storage).bytes (dst.offset + i) =
      (m.slots src.storage).bytes (src.offset + i) := by
  dsimp only [move] at h
  split at h
  · cases h
    exact transfer_lane m src dst n i hi
  · contradiction

/-- Moving invalidates a source read even though the hardware bytes left
in the source still equal their previous contents. -/
theorem move_no_second_read {m m' : Memory} {src dst : Ptr} {n a b : Nat}
    (h : m.move src dst n a b = some m') (positive : 0 < n) (align : Nat) :
    m'.read src n align = none := by
  dsimp only [move] at h
  split at h
  · rename_i ok
    have separate := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).1).2
    have sep := (Bool.or_eq_true_iff.mp separate).imp of_decide_eq_true of_decide_eq_true
    cases h
    have emptyByte := transfer_empties m src dst n 0 positive sep
    cases e : (m.transfer src dst n).read src n align with
    | none => rfl
    | some x =>
      have ready := (valid_of_read e).2 0 positive
      rw [emptyByte] at ready
      contradiction
  · contradiction

theorem transfer_access (m : Memory) (src dst : Ptr) (n a : Nat) :
    (m.transfer src dst n).readable dst n a = m.readable dst n a := by
  by_cases same : dst.storage = src.storage
  · simp [readable, valid, covers, alive, Slot.mayRead, transfer, same, markMoved]
  · simp [readable, valid, covers, alive, Slot.mayRead, transfer, put_other _ _ _ _ same]

theorem move_value {m m' : Memory} {src dst : Ptr} {n a b x : Nat}
    (h : m.move src dst n a b = some m') (hr : m.read src n a = some x) :
    m'.read dst n b = some x := by
  dsimp only [move] at h
  split at h
  · rename_i ok
    have canStoreDst :=
      (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).1).1).2
    have installed : m.storeBytes dst n b blank = some (m.patch dst n blank) :=
      ite_eq_left canStoreDst
    have dest := (stored installed).1
    rw [patch_preserves_readable] at dest
    cases h
    rw [read, transfer_access, ite_eq_left dest]
    have eq : decode (window ((m.transfer src dst n).slots dst.storage).bytes dst.offset) n =
        decode (window (m.slots src.storage).bytes src.offset) n :=
      decode_congr (fun i hi => transfer_lane m src dst n i hi)
    rw [eq]
    have source := (valid_of_read hr).1
    rw [read, ite_eq_left source] at hr
    exact hr
  · contradiction

/-- Register only after initialization. Child obligations may already
exist when the encompassing aggregate is finally constructed. -/
def register (m : Memory) (p : Ptr) (n destructor : Nat) (fields : List Span)
    (deps : List Dependency) : Option (Memory × Nat) :=
  let b := m.slots p.storage
  let d : Obligation := ⟨m.nextToken, destructor, ⟨p.offset, n⟩, fields, deps, .pending⟩
  if (m.read p n 1).isSome && fields.all (fun f => decide (f.stop ≤ n)) &&
      b.pending.all (fun other => d.place.includes other.place || other.allowsOverwrite d.place) then
    let m' := m.put p.storage { b with pending := d :: b.pending }
    some ({ m' with nextToken := m.nextToken + 1 }, d.token)
  else none

theorem register_blocks_release {m m' : Memory} {p : Ptr} {n destructor token : Nat}
    {fields : List Span} {deps : List Dependency}
    (h : m.register p n destructor fields deps = some (m', token)) (q : Ptr)
    (same : q.storage = p.storage) : m'.free q = none := by
  dsimp only [register] at h
  split at h
  · cases h
    simp [free, same]
  · contradiction

/-- Overwriting any complete live object (or an aggregate containing it)
requires discharging that object's obligation first. -/
theorem outstanding_blocks_overwrite {m : Memory} {p : Ptr} {d : Obligation}
    (present : d ∈ (m.slots p.storage).pending) {n : Nat} (coversD : p.offset ≤ d.place.start)
    (contains : d.place.stop ≤ p.offset + n) (nonempty : 0 < d.place.len)
    (align v : Nat) : m.write p n align v = none := by
  have blocked : (m.slots p.storage).clearFor ⟨p.offset, n⟩ = false := by
    cases e : (m.slots p.storage).clearFor ⟨p.offset, n⟩ with
    | false => rfl
    | true =>
      have allowed := List.all_eq_true.mp e d present
      cases d with
      | mk token destructor place fs env phase =>
        cases place with
        | mk start len =>
          change p.offset ≤ start at coversD
          change 0 < len at nonempty
          change start + len ≤ p.offset + n at contains
          rcases Bool.or_eq_true_iff.mp allowed with apart | inner
          · have h : start + len ≤ p.offset ∨ p.offset + n ≤ start := of_decide_eq_true apart
            omega
          · obtain ⟨inside, ne⟩ := Bool.and_eq_true_iff.mp inner
            have h : start ≤ p.offset ∧ p.offset + n ≤ start + len := of_decide_eq_true inside
            exfalso
            apply of_decide_eq_true ne
            change (⟨start, len⟩ : Span) = ⟨p.offset, n⟩
            congr 1 <;> omega
  simp [write, storeBytes, canStore, blocked]

def findObligation (m : Memory) (p : Ptr) (token : Nat) : Option Obligation :=
  if m.alive p then
    (m.slots p.storage).pending.find? fun d =>
      decide (d.token = token ∧ d.place.start = p.offset)
  else none

def setPhase (m : Memory) (p : Ptr) (token : Nat) (phase : DropPhase) : Memory :=
  let b := m.slots p.storage
  m.put p.storage { b with pending := b.pending.map fun d =>
    if d.token = token then { d with phase := phase } else d }

/-- Only the actual read set of a user destructor has to remain initialized
after partial moves. The user body runs before automatic field cleanup. -/
def startDrop (m : Memory) (p : Ptr) (token : Nat) : Option (Memory × Nat) := do
  let d ← m.findObligation p token
  guard (d.phase == .pending)
  guard (m.covers p d.place.len)
  guard (d.external.all m.satisfies)
  guard (d.requiredFields.all fun f => (m.read (p.advance f.start) f.len 1).isSome)
  return (m.setPhase p token .running, d.destructor)

def bodyReturned (m : Memory) (p : Ptr) (token : Nat) : Option Memory := do
  let d ← m.findObligation p token
  guard (d.phase == .running)
  return m.setPhase p token .fields

/-- Completion is separate from entering a body. Any children moved out by
the body already left the local ledger. Outstanding children block exit.
Parent and child with identical storage intervals are ordered by registration,
with the parent preceding its children in the current place's ledger. -/
def finishDrop (m : Memory) (p : Ptr) (token : Nat) : Option Memory := do
  let d ← m.findObligation p token
  guard (d.phase == .fields)
  let b := m.slots p.storage
  let later := (b.pending.dropWhile (fun x => x.token != token)).drop 1
  guard (later.all (fun x => !(d.place.includes x.place)))
  guard (b.pending.all fun x => !(d.place.interior x.place))
  return m.put p.storage { markMoved b d.place with
    pending := b.pending.filter fun x => x.token != token }

/-- A typed destructor interpreter supplies the body transition and its
observable trace. Reaching a suspended body does not witness a completed
cleanup. The fixed list orders the child actions and the surrounding scope. -/
inductive Cleanup {α : Type} (body : Nat → Ptr → Memory → List α → Memory → Prop) :
    List (Ptr × Nat) → Memory → List α → Memory → Prop where
  | done (m) : Cleanup body [] m [] m
  | invoke {m entered returned fields doneOne finalState endState p token fnId actions rest t u v} :
      startDrop m p token = some (entered, fnId) →
      body fnId p entered t returned →
      bodyReturned returned p token = some fields →
      Cleanup body actions fields u doneOne →
      finishDrop doneOne p token = some finalState →
      Cleanup body rest finalState v endState →
      Cleanup body ((p, token) :: (actions ++ rest)) m (t ++ u ++ v) endState

end Flurry.Neo.Memory
