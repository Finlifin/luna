import Flurry.Neo.Memory.Resources
import Flurry.Neo.Memory.Lifetimes

/-!
Monotonicity of storage epochs. A theorem for a single free/reuse pair is
insufficient for a stale pointer carried across calls. Epoch extension
composes over arbitrary intervening allocations, updates and transfers.
Private frame projection is deliberately outside this order. It requires
its own no-escape argument.
-/
namespace Flurry.Neo.Memory

def Retired (m : Memory) (p : Ptr) : Prop :=
  let b := m.slots p.storage
  0 < b.capacity ∧
    (p.generation < b.generation ∨ (p.generation = b.generation ∧ b.live = false))

def Slot.Advances (old newSlot : Slot) : Prop :=
  old.capacity = newSlot.capacity ∧
    (old.generation < newSlot.generation ∨
      (old.generation = newSlot.generation ∧ (old.live = false → newSlot.live = false)))

def Advances (m n : Memory) : Prop :=
  ∀ a, 0 < (m.slots a).capacity → (m.slots a).Advances (n.slots a)

theorem Slot.Advances.refl (b : Slot) : b.Advances b :=
  ⟨rfl, .inr ⟨rfl, id⟩⟩

theorem Slot.Advances.trans {a b c : Slot} (ab : a.Advances b) (bc : b.Advances c) :
    a.Advances c := by
  refine ⟨ab.1.trans bc.1, ?_⟩
  rcases ab.2 with ht | ⟨he, hd⟩ <;> rcases bc.2 with kt | ⟨ke, kd⟩
  · exact .inl (Nat.lt_trans ht kt)
  · exact .inl (by omega)
  · exact .inl (by omega)
  · exact .inr ⟨he.trans ke, fun h => kd (hd h)⟩

theorem Advances.refl (m : Memory) : m.Advances m :=
  fun _ _ => Slot.Advances.refl _

theorem Advances.trans {a b c : Memory} (ab : a.Advances b) (bc : b.Advances c) :
    a.Advances c := by
  intro k hk
  have h := ab k hk
  have mid : 0 < (b.slots k).capacity := by rw [← h.1]; exact hk
  exact h.trans (bc k mid)

theorem Advances.put {m : Memory} {a : Nat} {s : Slot} (ok : (m.slots a).Advances s) :
    m.Advances (m.put a s) := by
  intro key _
  by_cases e : key = a
  · subst key; rw [put_here]; exact ok
  · rw [put_other _ _ _ _ e]; exact Slot.Advances.refl _

theorem Advances.patch (m : Memory) (p : Ptr) (n : Nat) (src : Bytes) :
    m.Advances (m.patch p n src) :=
  Advances.put ⟨rfl, .inr ⟨rfl, id⟩⟩

theorem Advances.store {m m' : Memory} {p : Ptr} {w a : Nat} {src : Bytes}
    (ok : m.storeBytes p w a src = some m') : m.Advances m' := by
  obtain ⟨_, rfl⟩ := stored ok
  exact Advances.patch _ _ _ _

theorem Advances.alloc {m m' : Memory} {n a : Nat} {p : Ptr} (placed : Placed m)
    (ok : m.alloc n a = some (m', p)) : m.Advances m' := by
  intro k hk
  have bound := (placed.below k hk).2
  dsimp only [Memory.alloc] at ok
  split at ok
  · rename_i cond
    have above := (of_decide_eq_true (Bool.and_eq_true_iff.mp cond).2).1
    have untouched : k ≠ roundUp m.next a := by omega
    cases ok
    simp only [put_other _ _ _ _ untouched]
    exact Slot.Advances.refl _
  · contradiction

theorem Advances.free {m m' : Memory} {p : Ptr} (ok : m.free p = some m') :
    m.Advances m' := by
  dsimp only [Memory.free] at ok
  split at ok
  · cases ok
    exact Advances.put ⟨rfl, .inr ⟨rfl, fun _ => rfl⟩⟩
  · contradiction

theorem Advances.reuse {m m' : Memory} {base n a : Nat} {p : Ptr}
    (ok : m.reuse base n a = some (m', p)) : m.Advances m' := by
  dsimp only [Memory.reuse] at ok
  split at ok
  · cases ok
    exact Advances.put ⟨rfl, .inl (Nat.lt_succ_self _)⟩
  · contradiction

theorem Advances.transfer (m : Memory) (src dst : Ptr) (n : Nat) :
    m.Advances (m.transfer src dst n) := by
  let b := m.slots src.storage
  let s : Span := ⟨src.offset, n⟩
  let detached := m.put src.storage
    { markMoved b s with pending := leftBehind b.pending s }
  have first : m.Advances detached := Advances.put ⟨rfl, .inr ⟨rfl, id⟩⟩
  exact first.trans (Advances.put ⟨rfl, .inr ⟨rfl, id⟩⟩)

theorem Retired.of_free {m m' : Memory} {p : Ptr} (placed : Placed m)
    (ok : m.free p = some m') : m'.Retired p := by
  have cap := placed.reserved p.storage (Bool.and_eq_true_iff.mp (free_checks ok).1).1
  have same := (Advances.free ok p.storage cap).1
  have g := (free_dead ok 0).2
  refine ⟨by rw [← same]; exact cap, .inr ⟨g.symm, ?_⟩⟩
  dsimp only [free] at ok
  split at ok
  · cases ok; simp only [put_here]
  · contradiction

theorem Retired.preserved {m n : Memory} {p : Ptr} (dead : m.Retired p)
    (step : m.Advances n) : n.Retired p := by
  obtain ⟨pos, old⟩ := dead
  obtain ⟨cap, advance⟩ := step p.storage pos
  refine ⟨by rw [← cap]; exact pos, ?_⟩
  rcases old with expired | ⟨same, last⟩ <;>
    rcases advance with newer | ⟨eq, inactive⟩
  · exact .inl (Nat.lt_trans expired newer)
  · exact .inl (by omega)
  · exact .inl (by omega)
  · exact .inr ⟨same.trans eq, inactive last⟩

theorem Retired.dead {m : Memory} {p : Ptr} (h : m.Retired p) (offset : Nat) :
    m.alive { p with offset := offset } = false := by
  rcases h.2 with lt | ⟨_, inactive⟩
  · simp [alive, Nat.ne_of_gt lt]
  · simp [alive, inactive]

theorem Retired.inaccessible {m n : Memory} {p : Ptr} (h : m.Retired p)
    (future : m.Advances n) (offset width alignment value : Nat) :
    n.read (p.advance offset) width alignment = none ∧
    n.write (p.advance offset) width alignment value = none := by
  have stale : n.alive (p.advance offset) = false :=
    (h.preserved future).dead (p.offset + offset)
  exact ⟨read_rejected stale _ _, write_rejected stale _ _ _⟩

end Flurry.Neo.Memory
