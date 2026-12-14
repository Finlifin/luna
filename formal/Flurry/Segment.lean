import Flurry.Slice

/-! An iterated separating conjunction for a contiguous scalar read view.
    Each address has its own existential entry version. -/
namespace Flurry

def segment (s : Slice) (data : Nat → Nat) (i : Nat) : Nat → Assertion
  | 0 => emp
  | n + 1 =>
    (fun h => ∃ version, owns (s.base + i) (.half ⟨s.generation, version, data i⟩) h) ∗
    segment s data (i + 1) n

private theorem share_extends {x y t : Piece} {c : Cell} (s : Join x y t)
    (present : x = .half c ∨ x = .full c) : t = .half c ∨ t = .full c := by
  cases s <;> simp_all

theorem segment_read {s : Slice} {data : Nat → Nat} {i n : Nat} {h : Heap}
    (p : segment s data i n h) (j : Nat) (lo : i ≤ j) (hi : j < i + n) :
    ∃ c : Cell, c.generation = s.generation ∧ c.value = data j ∧
      (h (s.base + j) = .half c ∨ h (s.base + j) = .full c) := by
  induction n generalizing h i with
  | zero => omega
  | succ n ih =>
    obtain ⟨head, tail, split, ⟨version, eq⟩, rest⟩ := p
    by_cases first : i = j
    · subst i
      refine ⟨⟨s.generation, version, data j⟩, rfl, rfl, share_extends (split _) ?_⟩
      left
      unfold owns at eq
      simp [eq, single, put]
    · obtain ⟨c, gen, v, cell⟩ := ih rest (by omega) (by omega)
      exact ⟨c, gen, v, share_extends (split.comm _) cell⟩

theorem segment_live {s : Slice} {data : Nat → Nat} {h : Heap}
    (p : segment s data 0 s.size h) : s.live data h :=
  fun j hj => segment_read p j (Nat.zero_le _) (by omega)

/-- A concrete finite heap witnesses the spatial precondition for every
    size and base. Slots outside the interval carry no permissions. -/
def segmentHeap (s : Slice) (data : Nat → Nat) (i n : Nat) : Heap := fun slot =>
  if s.base + i ≤ slot ∧ slot < s.base + i + n then
    .half ⟨s.generation, 0, data (slot - s.base)⟩
  else .empty

theorem segment_intro (s : Slice) (data : Nat → Nat) (i n : Nat) :
    segment s data i n (segmentHeap s data i n) := by
  induction n generalizing i with
  | zero =>
    change segmentHeap s data i 0 = empty
    funext slot
    simp only [segmentHeap, empty]
    split <;> first | rfl | omega
  | succ n ih =>
    refine ⟨_, _, ?_, ⟨0, rfl⟩, ih (i + 1)⟩
    intro slot
    by_cases eq : slot = s.base + i
    · subst slot
      have early : ¬ s.base + (i + 1) ≤ s.base + i := by omega
      simp [single, put, segmentHeap, early]
      exact .right _
    · have same : (s.base + (i + 1) ≤ slot ∧ slot < s.base + (i + 1) + n) ↔
          (s.base + i ≤ slot ∧ slot < s.base + i + (n + 1)) := by omega
      simp [single, put, eq, empty, segmentHeap, same]
      exact .left _

end Flurry
