import Flurry.Neo.Memory.Access

/-!
The allocation invariant concerns numeric host addresses. Pointer identity
also includes a generation. A retired reservation remains in the geometry
even when it admits no access, so a future reuse cannot collide with an
unrelated allocation or make old pointers valid again.
-/
namespace Flurry.Neo.Memory

/-- Reservation geometry is independent of current contents, permissions,
and whether a slot is live. -/
structure Placed (m : Memory) : Prop where
  bound : m.next ≤ addressLimit
  below : ∀ a, 0 < (m.slots a).capacity →
    0 < a ∧ a + (m.slots a).capacity ≤ m.next
  sized : ∀ a, (m.slots a).extent ≤ (m.slots a).capacity
  reserved : ∀ a, (m.slots a).live = true → 0 < (m.slots a).capacity
  apart : ∀ a b, a ≠ b → 0 < (m.slots a).capacity → 0 < (m.slots b).capacity →
    a + (m.slots a).capacity ≤ b ∨ b + (m.slots b).capacity ≤ a
  positive : 0 < m.next

theorem empty_placed : Placed empty where
  bound := by decide
  below := by intro a ha; exact (Nat.lt_irrefl 0 ha).elim
  sized := fun _ => Nat.le_refl 0
  reserved := by intro a ha; contradiction
  apart := by intro a b _ ha; exact (Nat.lt_irrefl 0 ha).elim
  positive := by decide

theorem Placed.preserve {m : Memory} (h : Placed m) {a : Nat} {s : Slot}
    (cap : s.capacity = (m.slots a).capacity)
    (sz : s.extent ≤ s.capacity)
    (res : s.live = true → 0 < s.capacity) : Placed (m.put a s) := by
  have same : ∀ k, ((m.put a s).slots k).capacity = (m.slots k).capacity := by
    intro k
    by_cases e : k = a <;> simp [put, e, cap]
  refine ⟨h.bound, ?_, ?_, ?_, ?_, h.positive⟩
  · intro k
    rw [same]
    exact h.below k
  · intro k
    by_cases e : k = a
    · subst k; rw [put_here]; exact sz
    · rw [put_other _ _ _ _ e]; exact h.sized k
  · intro k
    by_cases e : k = a
    · subst k; rw [put_here]; exact res
    · rw [put_other _ _ _ _ e]; exact h.reserved k
  · intro i j ne
    rw [same, same]
    exact h.apart i j ne

theorem Placed.patch {m : Memory} (h : Placed m) (p : Ptr) (w : Nat) (data : Bytes) :
    Placed (m.patch p w data) := by
  unfold Memory.patch
  exact h.preserve rfl (h.sized p.storage) (h.reserved p.storage)

theorem Placed.write {m m' : Memory} (h : Placed m) {p : Ptr} {w a v : Nat}
    (ok : m.write p w a v = some m') : Placed m' := by
  unfold Memory.write at ok
  obtain ⟨_, rfl⟩ := stored ok
  exact h.patch _ _ _

theorem Placed.reserve {m : Memory} (h : Placed m) {base n cap : Nat}
    (above : m.next ≤ base) (limit : base + cap ≤ addressLimit)
    (pos : 0 < cap) (sz : n ≤ cap) :
    Placed { m.put base (Slot.fresh 1 n cap) with next := base + cap } := by
  have nextPos := h.positive
  refine ⟨limit, ?_, ?_, ?_, ?_, by change 0 < base + cap; omega⟩
  · intro k
    by_cases e : k = base
    · subst k
      simp only [put_here, Slot.fresh]
      exact fun _ => ⟨by omega, Nat.le_refl _⟩
    · simp only [put_other _ _ _ _ e]
      intro occupied
      obtain ⟨nonzero, bound⟩ := h.below k occupied
      exact ⟨nonzero, by omega⟩
  · intro k
    by_cases e : k = base
    · subst k
      simp only [put_here]
      exact sz
    · simp only [put_other _ _ _ _ e]
      exact h.sized k
  · intro k
    by_cases e : k = base
    · subst k
      simp only [put_here]
      exact fun _ => pos
    · simp only [put_other _ _ _ _ e]
      exact h.reserved k
  · intro i j ne
    by_cases ei : i = base
    · subst i
      have ej : j ≠ base := Ne.symm ne
      simp only [put_here, put_other _ _ _ _ ej]
      exact fun _ liveJ => Or.inr (Nat.le_trans (h.below j liveJ).2 above)
    · by_cases ej : j = base
      · subst j
        simp only [put_here, put_other _ _ _ _ ei]
        exact fun liveI _ => Or.inl (Nat.le_trans (h.below i liveI).2 above)
      · simp only [put_other _ _ _ _ ei, put_other _ _ _ _ ej]
        exact h.apart i j ne

theorem Placed.alloc {m m' : Memory} (h : Placed m) {n a : Nat} {p : Ptr}
    (ok : m.alloc n a = some (m', p)) : Placed m' := by
  dsimp only [Memory.alloc] at ok
  split at ok
  · rename_i cond
    obtain ⟨above, limit⟩ := of_decide_eq_true (Bool.and_eq_true_iff.mp cond).2
    cases ok
    exact h.reserve above limit (by omega) (Nat.le_max_left n 1)
  · contradiction

theorem Placed.reuse {m m' : Memory} (h : Placed m) {base n a : Nat} {p : Ptr}
    (ok : m.reuse base n a = some (m', p)) : Placed m' := by
  dsimp only [Memory.reuse] at ok
  split at ok
  · rename_i cond
    obtain ⟨positive, sz, _⟩ := of_decide_eq_true (Bool.and_eq_true_iff.mp cond).2
    cases ok
    exact h.preserve rfl sz (fun _ => positive)
  · contradiction

theorem Placed.free {m m' : Memory} (h : Placed m) {p : Ptr}
    (ok : m.free p = some m') : Placed m' := by
  dsimp only [Memory.free] at ok
  split at ok
  · cases ok
    exact h.preserve rfl (h.sized p.storage) (by intro hfalse; contradiction)
  · contradiction

theorem Placed.valid_bound {m : Memory} (h : Placed m) {p : Ptr} {n a : Nat}
    (ok : m.valid p n a = true) : p.addr + n ≤ addressLimit := by
  have covered := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).1).1
  obtain ⟨live, fits⟩ := Bool.and_eq_true_iff.mp covered
  have cap := h.reserved p.storage (Bool.and_eq_true_iff.mp live).1
  have bound := (h.below p.storage cap).2
  have extent := h.sized p.storage
  have access : p.offset + n ≤ (m.slots p.storage).extent := of_decide_eq_true fits
  have limit := h.bound
  unfold Ptr.addr
  omega

theorem Placed.valid_separated {m : Memory} (h : Placed m) {p q : Ptr} {n k a b : Nat}
    (vp : m.valid p n a = true) (vq : m.valid q k b = true) (dist : p.storage ≠ q.storage) :
    p.addr + n ≤ q.addr ∨ q.addr + k ≤ p.addr := by
  have bounds : ∀ (r : Ptr) (w c : Nat), m.valid r w c = true →
      0 < (m.slots r.storage).capacity ∧ r.offset + w ≤ (m.slots r.storage).capacity := by
    intro r w c ok
    have covered := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).1).1
    obtain ⟨live, fits⟩ := Bool.and_eq_true_iff.mp covered
    exact ⟨h.reserved r.storage (Bool.and_eq_true_iff.mp live).1,
      Nat.le_trans (of_decide_eq_true fits) (h.sized r.storage)⟩
  obtain ⟨cp, up⟩ := bounds p n a vp
  obtain ⟨cq, uq⟩ := bounds q k b vq
  have sep := h.apart p.storage q.storage dist cp cq
  unfold Ptr.addr
  omega

/-- Numeric equality is sufficient only after both nonempty ranges have
been independently validated against the same allocation geometry. -/
theorem Placed.same_address {m : Memory} (h : Placed m) {p q : Ptr} {n k a b : Nat}
    (vp : m.valid p n a = true) (vq : m.valid q k b = true)
    (pn : 0 < n) (qk : 0 < k) (addr : p.addr = q.addr) : p = q := by
  have key : p.storage = q.storage := by
    apply Decidable.by_contra
    intro ne
    have := h.valid_separated vp vq ne
    omega
  have generation : ∀ (r : Ptr) (w align : Nat), m.valid r w align = true →
      (m.slots r.storage).generation = r.generation := by
    intro r w align ok
    have covered := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).1).1
    have live := (Bool.and_eq_true_iff.mp covered).1
    exact of_decide_eq_true (Bool.and_eq_true_iff.mp live).2
  have gp := generation p n a vp
  have gq := generation q k b vq
  rw [key] at gp
  have off : p.offset = q.offset := by
    unfold Ptr.addr at addr
    omega
  cases p
  cases q
  rw [Ptr.mk.injEq]
  exact ⟨key, gp.symm.trans gq, off⟩

theorem alloc_valid {m out : Memory} {n a : Nat} {p : Ptr}
    (ok : m.alloc n a = some (out, p)) :
    out.valid p n a = true ∧ p.offset = 0 ∧ p.generation = 1 := by
  dsimp only [alloc] at ok
  split at ok
  · rename_i cond
    have aligned := (Bool.and_eq_true_iff.mp cond).1
    cases ok
    simp [valid, covers, alive, Slot.fresh, Ptr.addr, aligned, roundUp]
  · contradiction

theorem alloc_uninitialized {m out : Memory} {n a : Nat} {p : Ptr}
    (ok : m.alloc n a = some (out, p)) (offset w align : Nat) :
    out.read (p.advance offset) (w + 1) align = none := by
  dsimp only [alloc] at ok
  split at ok
  · cases ok
    simp [read, Ptr.advance, Slot.fresh, decode, window, blank]
  · contradiction

theorem Placed.alloc_preserves {m out : Memory} (h : Placed m) {n a : Nat} {p q : Ptr}
    (ok : m.alloc n a = some (out, p)) (live : m.alive q = true) :
    out.slots q.storage = m.slots q.storage := by
  have cap := h.reserved q.storage (Bool.and_eq_true_iff.mp live).1
  have bound := (h.below q.storage cap).2
  dsimp only [Memory.alloc] at ok
  split at ok
  · rename_i cond
    have above := (of_decide_eq_true (Bool.and_eq_true_iff.mp cond).2).1
    cases ok
    exact put_other m (roundUp m.next a) q.storage (Slot.fresh 1 n (max n 1)) (by omega)
  · contradiction

theorem free_checks {m m' : Memory} {p : Ptr} (ok : m.free p = some m') :
    m.alive p = true ∧ p.offset = 0 ∧ (m.slots p.storage).canRelease = true ∧
    (m.slots p.storage).pending = [] ∧ (m.slots p.storage).pins = 0 := by
  dsimp only [free] at ok
  split at ok
  · rename_i cond
    simpa [and_assoc] using cond
  · contradiction

theorem free_dead {m m' : Memory} {p : Ptr} (ok : m.free p = some m') (offset : Nat) :
    m'.alive { p with offset := offset } = false ∧
    (m'.slots p.storage).generation = p.generation := by
  have gen := of_decide_eq_true (Bool.and_eq_true_iff.mp (free_checks ok).1).2
  dsimp only [free] at ok
  split at ok
  · cases ok
    simp [alive, gen]
  · contradiction

theorem double_free_denied {m m' : Memory} {p : Ptr} (ok : m.free p = some m') :
    m'.free p = none := by
  have dead : m'.alive p = false := (free_dead ok p.offset).1
  simp [free, dead]

theorem stale_after_reuse {m m₁ m₂ : Memory} {p q : Ptr} {n a : Nat}
    (retired : m.free p = some m₁) (reused : m₁.reuse p.storage n a = some (m₂, q)) :
    p.addr = q.addr ∧ p.generation < q.generation ∧ m₂.alive q = true ∧
    (∀ i, m₂.alive { p with offset := i } = false) := by
  have base := (free_checks retired).2.1
  have gen := (free_dead retired 0).2
  dsimp only [reuse] at reused
  split at reused
  · cases reused
    simp [Ptr.addr, base, gen, Slot.fresh, alive]
  · contradiction

theorem pin_prevents_free {m m' : Memory} {p : Ptr} {w : Nat}
    (ok : m.pin p w = some m') : m'.free p = none := by
  dsimp only [pin] at ok
  split at ok
  · cases ok
    simp [free]
  · contradiction

end Flurry.Neo.Memory
