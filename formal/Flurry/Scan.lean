import Flurry.Cost
import Flurry.Segment

/-! First zero of a logical slice. The loop is indexed by the number of
    remaining elements. Both check strategies use the same search body. -/
namespace Flurry.Scan

inductive Strategy where
  | checked
  | certified
  deriving DecidableEq

/-- The caller proves the loop invariant before using the certified read.
    The checked implementation keeps a debug check as a comparison. -/
def load (mode : Strategy) (s : Slice) (i : Nat) : Cmd Nat :=
  match mode with
  | .checked => checkedRead s i
  | .certified => .step (.read (s.refAt i))

def search (mode : Strategy) (s : Slice) (i : Nat) : Nat → Cmd (OptionalValue Nat)
  | 0 => .ret .absent
  | n + 1 => .bind (load mode s i) fun v =>
    if v = 0 then .ret (.present i) else search mode s (i + 1) n

def firstZero (data : Nat → Nat) (i n : Nat) : OptionalValue Nat → Prop
  | .present j => i ≤ j ∧ j < i + n ∧ data j = 0 ∧
      ∀ k, i ≤ k → k < j → data k ≠ 0
  | .absent => ∀ k, i ≤ k → k < i + n → data k ≠ 0

def events (mode : Strategy) (s : Slice) (i : Nat) : List Event :=
  match mode with
  | .checked => [.check "in_bounds" .pass, .read (s.refAt i)]
  | .certified => [.read (s.refAt i)]

def path (mode : Strategy) (s : Slice) (i : Nat) : Nat → List Event
  | 0 => []
  | n + 1 => events mode s i ++ path mode s (i + 1) n

def visited (i n : Nat) : OptionalValue Nat → Nat
  | .present j => j - i + 1
  | .absent => n

variable {s : Slice} {data : Nat → Nat} {h : Heap} {i n : Nat}

theorem load_trace (mode : Strategy) (live : s.live data h) (ok : i < s.size) :
    run (load mode s i) h = [⟨.ok (data i), h, events mode s i⟩] := by
  cases mode <;>
    simp [load, checkedRead, checkedBounds, bounds, protect, ok, run, advance, Prim.eval,
      Slice.load live ok, Obs.prepend, events]

private theorem skip {z : OptionalValue Nat} (nz : data i ≠ 0)
    (found : firstZero data (i + 1) n z) :
    firstZero data i (n + 1) z ∧ visited i (n + 1) z = visited (i + 1) n z + 1 := by
  have extend (j : Nat) (rest : ∀ k, i + 1 ≤ k → k < j → data k ≠ 0) :
      ∀ k, i ≤ k → k < j → data k ≠ 0 := by
    intro k lo hi
    by_cases same : k = i
    · exact same.symm ▸ nz
    · exact rest k (by omega) hi
  cases z with
  | absent =>
    simp only [firstZero, visited] at *
    rw [show i + (n + 1) = i + 1 + n by omega]
    exact ⟨extend _ found, trivial⟩
  | present j =>
    obtain ⟨lo, hi, zero, prev⟩ := found
    exact ⟨⟨by omega, by omega, zero, extend _ prev⟩, by simp [visited]; omega⟩

/-- The returned index is first, the entry heap is preserved, and the
    trace includes exactly the inspected prefix (also for n = 0). -/
theorem search_trace (mode : Strategy) (live : s.live data h) (fit : i + n ≤ s.size) :
    ∃ z, firstZero data i n z ∧ run (search mode s i n) h =
      [⟨.ok z, h, path mode s i (visited i n z)⟩] := by
  induction n generalizing i with
  | zero =>
    refine ⟨.absent, ?_, rfl⟩
    intro k lo hi
    omega
  | succ n ih =>
    have ok : i < s.size := by omega
    by_cases zero : data i = 0
    · refine ⟨.present i, ⟨Nat.le_refl _, by omega, zero, ?_⟩, ?_⟩
      · intro k lo hi
        omega
      · rw [search, run, load_trace mode live ok]
        simp [advance, zero, run, Obs.prepend, visited, path]
    · obtain ⟨z, found, trace⟩ := ih (i := i + 1) (by omega)
      obtain ⟨spec, count⟩ := skip zero found
      refine ⟨z, spec, ?_⟩
      rw [search, run, load_trace mode live ok, count, path]
      simp [advance, zero, trace, Obs.prepend]

theorem search_contract (mode : Strategy) (s : Slice) (data : Nat → Nat) :
    Contract (s.live data) (search mode s 0 s.size)
      (fun _ ev => ∃ i, i < s.size ∧ ev ∈ events mode s i)
      (fun entry => atom fun o => ∃ z, firstZero data 0 s.size z ∧
        o = ⟨.ok z, entry, path mode s 0 (visited 0 s.size z)⟩) := by
  intro h live
  obtain ⟨z, found, trace⟩ := search_trace mode live (i := 0) (n := s.size) (by omega)
  have count : visited 0 s.size z ≤ s.size := by
    cases z <;> simp [firstZero, visited] at found ⊢ <;> omega
  have inRange (i k : Nat) (fit : i + k ≤ s.size) (ev : Event)
      (mem : ev ∈ path mode s i k) : ∃ j, j < s.size ∧ ev ∈ events mode s j := by
    induction k generalizing i with
    | zero => simp [path] at mem
    | succ k ih =>
      rw [path] at mem
      rcases List.mem_append.mp mem with m | m
      · exact ⟨i, by omega, m⟩
      · exact ih (i + 1) (by omega) m
  simp only [exec, support, trace, Safe, within, must, atom, List.mem_singleton]
  exact ⟨by simp, by rintro _ rfl; exact inRange 0 _ (by omega),
    ⟨_, rfl⟩, by rintro _ rfl; exact ⟨z, found, rfl⟩⟩

theorem first_unique {x y : OptionalValue Nat} (a : firstZero data i n x)
    (b : firstZero data i n y) : x = y := by
  cases x <;> cases y
  · obtain ⟨al, _, az, ap⟩ := a
    obtain ⟨bl, _, bz, bp⟩ := b
    have left := fun h => ap _ bl h bz
    have right := fun h => bp _ al h az
    exact congrArg OptionalValue.present
      (Nat.le_antisymm (Nat.le_of_not_gt left) (Nat.le_of_not_gt right))
  · obtain ⟨lo, hi, z, _⟩ := a
    exact (b _ lo hi z).elim
  · obtain ⟨lo, hi, z, _⟩ := b
    exact (a _ lo hi z).elim
  · rfl

/-- Comparison projection for this scan. Keep failed checks observable. -/
def keep : Event → Bool
  | .check "in_bounds" .pass => false
  | _ => true

def withoutChecks (o : Obs (OptionalValue Nat)) : Obs (OptionalValue Nat) :=
  { o with trace := o.trace.filter keep }

theorem erase_path (s : Slice) (i n : Nat) :
    (path .checked s i n).filter keep = path .certified s i n := by
  induction n generalizing i with
  | zero => rfl
  | succ n ih =>
    rw [path, List.filter_append, ih, path]
    rfl

/-- Equality of observations after removing only successful bounds checks.
    The loop invariant is essential even when the input contains no zero. -/
theorem erase_search (live : s.live data h) (fit : i + n ≤ s.size) :
    (run (search .checked s i n) h).map withoutChecks =
      run (search .certified s i n) h := by
  obtain ⟨a, pa, ta⟩ := search_trace .checked live fit
  obtain ⟨b, pb, tb⟩ := search_trace .certified live fit
  rw [ta, tb, first_unique pa pb]
  simp [withoutChecks, erase_path]

def unitCost (_ : Event) : Nat := 1

def rate : Strategy → Nat
  | .checked => 2
  | .certified => 1

theorem path_work (mode : Strategy) (s : Slice) (i n : Nat) :
    work unitCost (path mode s i n) = rate mode * n := by
  induction n generalizing i with
  | zero => simp [work, path]
  | succ n ih =>
    rw [path, work_append, ih, Nat.mul_succ, Nat.add_comm]
    cases mode <;> simp [work, unitCost, events, rate]

/-- Fix a logical base and generation, then vary only the input size. -/
def view (n : Nat) : Slice := ⟨0, 0, n⟩
def inputs (n : Nat) : Assertion := fun h => ∃ data, (view n).live data h
def program (mode : Strategy) (n : Nat) := search mode (view n) 0 n

def ones (n : Nat) : Heap := segmentHeap (view n) (fun _ => 1) 0 n

theorem ones_live (n : Nat) : (view n).live (fun _ => 1) (ones n) :=
  segment_live (segment_intro _ _ _ _)

theorem worst_case (mode : Strategy) :
    WorstCase unitCost inputs (program mode) (fun n => rate mode * n) := by
  constructor
  · rintro n h ⟨data, live⟩
    obtain ⟨safe, _, ⟨_, all⟩⟩ := search_contract mode (view n) data h live
    refine ⟨safe, ?_⟩
    intro o ho
    obtain ⟨z, found, rfl⟩ := all o ho
    simp only [path_work]
    apply Nat.mul_le_mul_left
    cases z <;> simp [firstZero, visited, view] at found ⊢ <;> omega
  · intro n
    obtain ⟨z, found, trace⟩ := search_trace mode (ones_live n) (i := 0) (n := n)
      (by simp [view])
    cases z with
    | present j => simp [firstZero] at found
    | absent =>
      refine ⟨ones n, ⟨_, ones_live n⟩,
        ⟨.ok .absent, ones n, path mode (view n) 0 n⟩, ?_, ?_⟩
      · simp [exec, support, program, trace, visited]
      · exact path_work mode (view n) 0 n

/-- The bound remains valid in an arbitrary compatible caller context. -/
theorem framed_scan (mode : Strategy) (n : Nat) (data : Nat → Nat) (R : Assertion) :
    Triple (segment (view n) data 0 n ∗ R) (program mode n)
      (budget unitCost (rate mode * n)) := by
  apply budget_frame
  apply consequence ((worst_case mode).upper n) _ (fun _ => id)
  exact fun _ p => ⟨data, segment_live p⟩

theorem linear (mode : Strategy) : Theta (fun n => rate mode * n) (fun n => n) := by
  constructor
  · exact ⟨rate mode, 0, by cases mode <;> decide, fun _ _ => Nat.le_refl _⟩
  · refine ⟨1, 0, by decide, ?_⟩
    intro n _
    cases mode <;> simp [rate] <;> omega

theorem linear_budget (mode : Strategy) :
    ∃ C N : Nat, 0 < C ∧ ∀ n, N ≤ n →
      Triple (inputs n) (program mode n) (budget unitCost (C * n)) :=
  (worst_case mode).asymptotic (linear mode).1

end Flurry.Scan
