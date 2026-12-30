import Flurry.Neo.Memory.Storage

namespace Flurry.Neo.Memory

theorem valid_of_read {m : Memory} {p : Ptr} {w a v : Nat}
    (h : m.read p w a = some v) :
    m.readable p w a = true ∧
      ∀ i, i < w → ((m.slots p.storage).bytes (p.offset + i)).ready = true := by
  unfold read at h
  split at h
  · rename_i ok
    refine ⟨ok, ?_⟩
    apply (decode_ready (f := window (m.slots p.storage).bytes p.offset) (n := w)).mp
    simp [h]
  · contradiction

theorem read_bound {m : Memory} {p : Ptr} {w a x : Nat}
    (ok : m.read p w a = some x) : x < 256 ^ w := by
  have valid := (valid_of_read ok).1
  rw [read, ite_eq_left valid] at ok
  exact decode_bound ok

theorem read_rejected {m : Memory} {p : Ptr} (h : m.alive p = false) (w a : Nat) :
    m.read p w a = none := by
  simp [read, readable, valid, covers, h]

theorem write_rejected {m : Memory} {p : Ptr} (h : m.alive p = false) (w a v : Nat) :
    m.write p w a v = none := by
  simp [write, storeBytes, canStore, writable, valid, covers, h]

theorem stored {m m' : Memory} {p : Ptr} {w a : Nat} {data : Bytes}
    (h : m.storeBytes p w a data = some m') :
    m'.readable p w a = true ∧ m' = m.patch p w data := by
  unfold storeBytes at h
  split at h
  · rename_i ok
    cases h
    have may := (Bool.and_eq_true_iff.mp ok).1
    obtain ⟨hv, rights⟩ := Bool.and_eq_true_iff.mp may
    have readableHere : (m.slots p.storage).mayRead ⟨p.offset, w⟩ = true := by
      apply List.all_eq_true.mpr
      intro i hi
      have hi' := List.all_eq_true.mp rights i hi
      change ((m.slots p.storage).permission (p.offset + i) == .readWrite) = true at hi'
      change ((m.slots p.storage).permission (p.offset + i) != .noAccess) = true
      cases e : (m.slots p.storage).permission (p.offset + i)
      · rw [e] at hi'
        contradiction
      · rfl
      · rfl
    refine ⟨?_, rfl⟩
    have hp : (m.patch p w data).valid p w a = true := by
      simpa [valid, covers, alive, patch] using hv
    rw [readable, hp]
    simpa [patch, Slot.mayRead] using readableHere
  · contradiction

theorem read_storeBytes {m m' : Memory} {p : Ptr} {w a : Nat} {data : Bytes}
    (h : m.storeBytes p w a data = some m') :
    m'.read p w a = decode data w := by
  obtain ⟨ok, rfl⟩ := stored h
  rw [read, ite_eq_left ok]
  simp [patch, decode_replace]

/-- A successful scalar store is visible to every alias of that place.
The result remains true for non-power-of-two integer byte widths. -/
theorem read_write {m m' : Memory} {p : Ptr} {w a v : Nat}
    (h : m.write p w a v = some m') :
    m'.read p w a = some (v % 256 ^ w) := by
  unfold write at h
  rw [read_storeBytes h]
  exact decode_little (Nat.mod_lt _ (Nat.pow_pos (by decide)))

/-- A bit-field update reads the entire layout unit. Neighboring bits
survive a successful update unchanged, even for unaligned subfields. -/
theorem read_writeBits {m m' : Memory} {p : Ptr} {w a old v : Nat} {r : BitRange}
    (hr : m.read p w a = some old) (hw : m.writeBits p w a r v = some m') :
    ∃ x, m'.read p w a = some x ∧ r.extract x = v % 2 ^ r.count ∧
      x % 2 ^ r.first = old % 2 ^ r.first ∧
      x / 2 ^ (r.first + r.count) = old / 2 ^ (r.first + r.count) := by
  by_cases inside : r.first + r.count ≤ w * 8
  · have writeUnit : m.write p w a (r.insert old v) = some m' := by
      simpa [writeBits, inside, hr] using hw
    have value := read_write writeUnit
    rw [Nat.mod_eq_of_lt (BitRange.insert_fits v inside (read_bound hr))] at value
    exact ⟨_, value, r.extract_insert old v, r.unchanged_low old v, r.unchanged_high old v⟩
  · simp [writeBits, inside] at hw

theorem patch_other (m : Memory) (p q : Ptr) (w : Nat) (data : Bytes)
    (sep : q.storage ≠ p.storage) :
    (m.patch p w data).slots q.storage = m.slots q.storage := by
  exact put_other m p.storage q.storage _ sep

theorem patch_preserves_readable (m : Memory) (p q : Ptr) (w n a : Nat) (data : Bytes) :
    (m.patch p w data).readable q n a = m.readable q n a := by
  by_cases key : q.storage = p.storage
  · simp [readable, valid, covers, alive, Slot.mayRead, patch, key]
  · simp [readable, valid, covers, alive, patch_other m p q w data key]

/-- Separate byte regions of one allocation count as independent too.
No implicit noalias premise is derived from the pointer types. -/
theorem read_patch_disjoint (m : Memory) (p q : Ptr) (w n a : Nat) (data : Bytes)
    (sep : q.storage ≠ p.storage ∨ p.offset + w ≤ q.offset ∨ q.offset + n ≤ p.offset) :
    (m.patch p w data).read q n a = m.read q n a := by
  rw [read, read, patch_preserves_readable]
  by_cases key : q.storage = p.storage
  · have apart := sep.resolve_left (not_not_intro key)
    simp only [patch, key, put_here, decode_other _ _ _ _ _ _ apart]
  · rw [patch_other m p q w data key]

theorem read_write_disjoint {m m' : Memory} {p q : Ptr} {w n a b v : Nat}
    (h : m.write p w a v = some m')
    (sep : q.storage ≠ p.storage ∨ p.offset + w ≤ q.offset ∨ q.offset + n ≤ p.offset) :
    m'.read q n b = m.read q n b := by
  unfold write at h
  obtain ⟨_, rfl⟩ := stored h
  exact read_patch_disjoint _ _ _ _ _ _ _ sep

def pointerBytes (p : Ptr) : Bytes := fun i =>
  { little p.addr i with origin := some ⟨p, i⟩
                         dependencies := [⟨p, 0, none⟩] }

/-- The bits can be copied without dereferencing their target. -/
def writePtr (m : Memory) (dst : Ptr) (alignment : Nat) (value : Ptr) : Option Memory :=
  if value.addr < addressLimit then
    m.storeBytes dst 8 alignment (pointerBytes value)
  else none

def laneOf (v : Ptr) (i : Nat) (c : Octet) : Bool :=
  c.ready && decide (c.origin = some ⟨v, i⟩ ∧ c.bits = (little v.addr i).bits)

theorem little_ready (v i : Nat) : (little v i).ready = true := by
  induction i generalizing v with
  | zero => rfl
  | succ i ih => exact ih (v / 256)

def readPtr (m : Memory) (src : Ptr) (alignment : Nat) : Option Ptr :=
  if m.readable src 8 alignment then
    let f := window (m.slots src.storage).bytes src.offset
    (f 0).origin.bind fun frag =>
      if (List.range 8).all (fun i => laneOf frag.ptr i (f i)) then some frag.ptr
      else none
  else none

theorem readPtr_writePtr {m m' : Memory} {p value : Ptr} {a : Nat}
    (h : m.writePtr p a value = some m') : m'.readPtr p a = some value := by
  unfold writePtr at h
  split at h
  · obtain ⟨ok, rfl⟩ := stored h
    let f := window ((m.patch p 8 (pointerBytes value)).slots p.storage).bytes p.offset
    have lanes : ∀ i, i < 8 → f i = pointerBytes value i := by
      intro i hi
      simp only [f, window, patch, put_here]
      exact replace_inside _ _ _ _ _ hi
    have check : (List.range 8).all (fun i => laneOf value i (f i)) = true := by
      apply List.all_eq_true.mpr
      intro i hi
      rw [lanes i (List.mem_range.mp hi)]
      simp [laneOf, pointerBytes, little_ready]
    have first : (f 0).origin = some ⟨value, 0⟩ := by
      simp only [lanes 0 (by decide), pointerBytes]
    unfold readPtr
    rw [ite_eq_left ok]
    change ((f 0).origin.bind (fun frag =>
          if (List.range 8).all (fun i => laneOf frag.ptr i (f i))
          then some frag.ptr else none)) = some value
    rw [first]
    simp only [Option.bind_some, ite_eq_left check]
  · contradiction

theorem scalar_store_loses_origin {m m' : Memory} {p : Ptr} {a v : Nat}
    (h : m.write p 8 a v = some m') : m'.readPtr p a = none := by
  unfold write at h
  obtain ⟨ok, rfl⟩ := stored h
  unfold readPtr
  rw [ite_eq_left ok]
  simp [patch, window, replace, little]

end Flurry.Neo.Memory
