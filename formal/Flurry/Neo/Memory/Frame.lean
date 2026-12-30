import Flurry.Neo.Memory.Lifetimes

/-!
Compiler-private frame projection for spill slots, saved registers and
temporary return buffers. Fresh frames must be popped in stack order. A
pre-reserved private arena can instead be activated without perturbing the
heap cursor. Only a checked pop licenses hiding a frame at a public boundary.
The calling convention must also exclude an escape in registers and events.
-/
namespace Flurry.Neo.Memory

structure Frame where
  ptr : Ptr
  saved : Slot
  cursors : Option (Nat × Nat)

namespace Frame

def push (m : Memory) (size alignment : Nat) : Option (Frame × Memory) :=
  (m.alloc size alignment).map fun result =>
    let f : Frame := ⟨result.2, m.slots result.2.storage, some (m.next, result.1.next)⟩
    (f, result.1)

def activate (m : Memory) (base size alignment : Nat) : Option (Frame × Memory) :=
  (m.reuse base size alignment).map fun result =>
    (⟨result.2, m.slots base, none⟩, result.1)

def project (f : Frame) (m : Memory) : Memory :=
  let restored := m.put f.ptr.storage f.saved
  match f.cursors with
  | none => restored
  | some (before, _) => { restored with next := before }

def Balanced (f : Frame) (m : Memory) : Prop :=
  ∀ before after, f.cursors = some (before, after) → m.next = after

def Public (f : Frame) (p : Ptr) : Prop := p.storage ≠ f.ptr.storage

/-- Spilled pointers may reference the caller. Public memory must retain
no reference to the private frame. This also checks each byte of a partially
overwritten pointer and external dependencies of pending destructors. -/
def NoEscape (f : Frame) (m : Memory) : Prop :=
  ∀ a, a ≠ f.ptr.storage → (m.slots a).live = true →
    (∀ i, i < (m.slots a).extent →
      (∀ fragment, ((m.slots a).bytes i).origin = some fragment → f.Public fragment.ptr) ∧
      (∀ d ∈ ((m.slots a).bytes i).dependencies, f.Public d.base)) ∧
    (∀ task ∈ (m.slots a).pending, ∀ dep ∈ task.external, f.Public dep.base)

/-- This is the relation for machine final states. `free` checks generation,
base, authority, outstanding IO and cleanup, before hiding the reservation. -/
structure Pop (f : Frame) (m caller : Memory) : Prop where
  balanced : f.Balanced m
  noEscape : f.NoEscape m
  release : ∃ retired, m.free f.ptr = some retired
  result : caller = f.project m

theorem ext_memory {m m' : Memory} (hn : m.next = m'.next)
    (ht : m.nextToken = m'.nextToken) (hs : ∀ a, m.slots a = m'.slots a) : m = m' := by
  have hf := funext hs
  cases m
  cases m'
  rw [Memory.mk.injEq]
  exact ⟨hn, hf, ht⟩

theorem slots (f : Frame) (m : Memory) (a : Nat) :
    (f.project m).slots a = if a = f.ptr.storage then f.saved else m.slots a := by
  unfold project
  cases f.cursors with
  | none => rfl
  | some pair => cases pair; rfl

theorem cursor (f : Frame) (m : Memory) :
    (f.project m).next = match f.cursors with
      | none => m.next
      | some (before, _) => before := by
  unfold project
  cases f.cursors with
  | none => rfl
  | some pair => cases pair; rfl

theorem token (f : Frame) (m : Memory) :
    (f.project m).nextToken = m.nextToken := by
  unfold project
  cases f.cursors with
  | none => rfl
  | some pair => cases pair; rfl

theorem public_slot (f : Frame) (m : Memory) (p : Ptr) (hp : f.Public p) :
    (f.project m).slots p.storage = m.slots p.storage := by
  rw [slots, ite_eq_right hp]

theorem push_project {m m' : Memory} {n a : Nat} {f : Frame}
    (h : push m n a = some (f, m')) : f.project m' = m := by
  dsimp only [push, alloc] at h
  split at h
  · simp only [Option.map_some, Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    refine ext_memory rfl rfl ?_
    intro k
    simp only [slots, put]
    split <;> simp_all
  · contradiction

theorem activate_project {m m' : Memory} {base n a : Nat} {f : Frame}
    (h : activate m base n a = some (f, m')) : f.project m' = m := by
  dsimp only [activate, reuse] at h
  split at h
  · simp only [Option.map_some, Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    refine ext_memory rfl rfl ?_
    intro k
    simp only [slots, put]
    split <;> simp_all
  · contradiction

theorem read_project (f : Frame) (m : Memory) (p : Ptr) (w a : Nat)
    (hp : f.Public p) : (f.project m).read p w a = m.read p w a := by
  simp only [read, readable, valid, covers, alive, f.public_slot m p hp]
  rfl

theorem readPtr_project (f : Frame) (m : Memory) (p : Ptr) (a : Nat)
    (hp : f.Public p) : (f.project m).readPtr p a = m.readPtr p a := by
  simp only [readPtr, readable, valid, covers, alive, f.public_slot m p hp]
  rfl

theorem private_put (f : Frame) (m : Memory) (s : Slot) :
    f.project (m.put f.ptr.storage s) = f.project m := by
  apply ext_memory
  · simp only [cursor, put]
  · simp only [token, put]
  · intro a
    rw [slots, slots]
    by_cases e : a = f.ptr.storage <;> simp [put, e]

theorem private_store {f : Frame} {m m' : Memory} {p : Ptr} {w a : Nat} {src : Bytes}
    (hp : p.storage = f.ptr.storage) (h : m.storeBytes p w a src = some m') :
    f.project m' = f.project m := by
  obtain ⟨_, rfl⟩ := stored h
  dsimp only [patch]
  rw [hp]
  exact f.private_put m _

theorem public_put (f : Frame) (m : Memory) (p : Ptr) (s : Slot) (hp : f.Public p) :
    f.project (m.put p.storage s) = (f.project m).put p.storage s := by
  apply ext_memory
  · simp only [cursor, put]
  · simp only [token, put]
  · intro k
    rw [slots]
    by_cases e : k = p.storage
    · subst k
      rw [ite_eq_right hp, put_here, put_here]
    · rw [put_other _ _ _ _ e, put_other _ _ _ _ e, slots]

/-- Stores commute with projection including failure. In particular,
projection cannot remove permission, liveness or outstanding Drop checks. -/
theorem public_store (f : Frame) (m : Memory) (p : Ptr) (w a : Nat) (bytes : Bytes)
    (hp : f.Public p) :
    (m.storeBytes p w a bytes).map f.project = (f.project m).storeBytes p w a bytes := by
  have same : (f.project m).canStore p w a = m.canStore p w a := by
    simp only [canStore, writable, valid, covers, alive, f.public_slot m p hp]
  unfold storeBytes
  rw [same]
  split
  · simp only [Option.map_some, patch, public_put _ _ _ _ hp, f.public_slot m p hp]
  · rfl

theorem pop_read {f : Frame} {m caller : Memory} (h : f.Pop m caller)
    (p : Ptr) (w a : Nat) (hp : f.Public p) :
    caller.read p w a = m.read p w a := by
  rw [h.result]
  exact f.read_project m p w a hp

theorem pop_safe {f : Frame} {m caller : Memory} (h : f.Pop m caller) :
    (m.slots f.ptr.storage).pending = [] ∧ (m.slots f.ptr.storage).pins = 0 := by
  obtain ⟨_, released⟩ := h.release
  exact (free_checks released).2.2.2

inductive Spill (f : Frame) : Memory → Memory → Prop where
  | done (m) : Spill f m m
  | more {m mid last : Memory} {p : Ptr} {w a : Nat} {bytes : Bytes} : p.storage = f.ptr.storage →
      storeBytes m p w a bytes = some mid → Spill f mid last → Spill f m last

theorem Spill.invisible {f : Frame} {m m' : Memory} (h : f.Spill m m') :
    f.project m' = f.project m := by
  induction h with
  | done => rfl
  | more hp hstore _ ih => exact ih.trans (private_store hp hstore)

/-- The pop premise is preserved constructively, so an arbitrary finite
sequence of successful spills cannot block frame removal. -/
theorem Pop.after_store {f : Frame} {m m' caller : Memory} {p : Ptr} {w a : Nat} {src : Bytes}
    (pop : f.Pop m caller) (hp : p.storage = f.ptr.storage)
    (h : m.storeBytes p w a src = some m') : f.Pop m' caller := by
  have invisible := private_store hp h
  obtain ⟨_, rfl⟩ := stored h
  refine ⟨pop.balanced, ?_, ?_, pop.result.trans invisible.symm⟩
  · intro key different
    have diff : key ≠ p.storage := fun eq => different (eq.trans hp)
    have untouched : (m.patch p w src).slots key = m.slots key :=
      patch_other m p ⟨key, 0, 0⟩ w src diff
    rw [untouched]
    exact pop.noEscape key different
  · obtain ⟨_, release⟩ := pop.release
    obtain ⟨live, offset, authority, pending, pins⟩ := free_checks release
    have live' : (m.patch p w src).alive f.ptr = true := by
      simpa [alive, patch, hp] using live
    dsimp only [free]
    rw [live']
    simp [offset, patch, hp, authority, pending, pins]

theorem Pop.after_spills {f : Frame} {m m' caller : Memory}
    (pop : f.Pop m caller) (writes : f.Spill m m') : f.Pop m' caller := by
  induction writes with
  | done => exact pop
  | more hp hstore _ ih => exact ih (pop.after_store hp hstore)

theorem noEscape_of_projection {f : Frame} {m : Memory}
    (h : f.NoEscape (f.project m)) : f.NoEscape m := by
  intro key ne
  have ok := h key ne
  rw [slots, ite_eq_right ne] at ok
  exact ok

theorem pushed_removable {f : Frame} {m entered : Memory} {n a : Nat}
    (h : push m n a = some (f, entered)) (unaliased : f.NoEscape m) : f.Pop entered m := by
  refine ⟨?_, noEscape_of_projection ?_, ?_, (push_project h).symm⟩
  · unfold push at h
    cases call : m.alloc n a with
    | none => rw [call] at h; contradiction
    | some result =>
      rw [call, Option.map_some] at h
      obtain ⟨ef, em⟩ := Prod.mk.inj (Option.some.inj h)
      subst f
      subst entered
      intro before after pair
      exact (Prod.mk.inj (Option.some.inj pair)).2
  · rw [push_project h]
    exact unaliased
  · dsimp only [push, alloc] at h
    split at h
    · simp only [Option.map_some, Option.some.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      simp [free, alive, Slot.fresh]
    · contradiction

/-- A push followed by spills admits a checked return to the exact caller
memory. No postulated witness of an already successful pop is needed. -/
theorem push_spill_returns {f : Frame} {m entered finished : Memory} {n a : Nat}
    (h : push m n a = some (f, entered)) (unaliased : f.NoEscape m)
    (writes : f.Spill entered finished) : f.Pop finished m :=
  (pushed_removable h unaliased).after_spills writes

theorem push_spill_pop {f : Frame} {m entered finished caller : Memory} {n a : Nat}
    (h : push m n a = some (f, entered)) (writes : f.Spill entered finished)
    (pop : f.Pop finished caller) : caller = m :=
  pop.result.trans (writes.invisible.trans (push_project h))

end Frame
end Flurry.Neo.Memory
