import Std

/-!
A certificate is an actual output order, not the claimed DDG, ready list,
latencies or result counters. Replay peels off one output instruction at a
time. Moving it to the front is justified separately for every inversion.
Thus a missing edge in a sparse DDG does not become a premise of soundness.
-/

namespace Flurry.Neo.Schedule

variable {ι σ : Type}

/-- The state may include an absorbing exception with its exact trace. -/
def run (step : ι → σ → σ) : List ι → σ → σ
  | [], s => s
  | i :: xs, s => run step xs (step i s)

theorem run_append (step : ι → σ → σ) (xs ys : List ι) (s : σ) :
    run step (xs ++ ys) s = run step ys (run step xs s) := by
  induction xs generalizing s with
  | nil => rfl
  | cons i xs ih => exact ih (step i s)

/-- `pass a b` asks whether the later b may move before a. -/
def Commutes (pass : ι → ι → Bool) (step : ι → σ → σ) : Prop :=
  ∀ a b, pass a b = true → ∀ s, step b (step a s) = step a (step b s)

variable [DecidableEq ι]

def pull (pass : ι → ι → Bool) (wanted : ι) : List ι → Option (List ι)
  | [] => none
  | a :: xs =>
    if a = wanted then some xs
    else if pass a wanted then (pull pass wanted xs).map (a :: ·)
    else none

def check (pass : ι → ι → Bool) (src : List ι) : List ι → Bool
  | [] => src.isEmpty
  | i :: ys =>
    match pull pass i src with
    | none => false
    | some tail => check pass tail ys

variable {pass : ι → ι → Bool} {step : ι → σ → σ}

theorem pull_spec (comm : Commutes pass step) (wanted : ι) {src tail : List ι}
    (h : pull pass wanted src = some tail) :
    src.Perm (wanted :: tail) ∧
    ∀ s, run step src s = run step tail (step wanted s) := by
  induction src generalizing tail with
  | nil => simp [pull] at h
  | cons a xs ih =>
    rw [pull] at h
    split at h
    · rename_i ha
      subst a
      cases h
      exact ⟨.refl _, fun _ => rfl⟩
    · split at h
      · rename_i allow
        cases e : pull pass wanted xs with
        | none => simp [e] at h
        | some rest =>
          rw [e] at h
          change some (a :: rest) = some tail at h
          cases h
          obtain ⟨p, r⟩ := ih e
          refine ⟨(p.cons a).trans (.swap _ _ _), ?_⟩
          intro s
          exact (r (step a s)).trans (congrArg (run step rest) (comm a wanted allow s))
      · contradiction

theorem check_spec (comm : Commutes pass step) {src dst : List ι}
    (h : check pass src dst = true) :
    src.Perm dst ∧ ∀ s, run step src s = run step dst s := by
  induction dst generalizing src with
  | nil =>
    cases src with
    | nil => exact ⟨.refl _, fun _ => rfl⟩
    | cons => simp [check] at h
  | cons i ys ih =>
    rw [check] at h
    cases e : pull pass i src with
    | none => simp [e] at h
    | some tail =>
      rw [e] at h
      obtain ⟨p, r⟩ := pull_spec comm i e
      obtain ⟨q, t⟩ := ih (src := tail) h
      exact ⟨p.trans (q.cons i), fun s => (r s).trans (t (step i s))⟩

theorem check_perm {src dst : List ι} (h : check pass src dst = true) :
    src.Perm dst :=
  (check_spec (step := fun _ (_ : Unit) => ()) (fun _ _ _ _ => rfl) h).1

theorem check_refl (pass : ι → ι → Bool) (xs : List ι) :
    check pass xs xs = true := by
  induction xs with
  | nil => rfl
  | cons i xs ih => simp [check, pull, ih]

theorem check_length {src dst : List ι} (h : check pass src dst = true) :
    src.length = dst.length :=
  (check_perm h).length_eq

theorem check_inside (comm : Commutes pass step) {src dst : List ι}
    (h : check pass src dst = true) (before after : List ι) (s : σ) :
    run step (before ++ src ++ after) s = run step (before ++ dst ++ after) s := by
  simp only [run_append, (check_spec comm h).2]

/-- Two instructions protected against crossing retain their relative
order. Keeping the whole pinned projection is
often convenient for effect, control-transfer and entry contracts. -/
theorem pull_filter (pin : ι → Bool)
    (protect : ∀ a b, pass a b = true → pin a = false ∨ pin b = false)
    (wanted : ι) {src tail : List ι} (h : pull pass wanted src = some tail) :
    src.filter pin = (wanted :: tail).filter pin := by
  induction src generalizing tail with
  | nil => simp [pull] at h
  | cons a xs ih =>
    rw [pull] at h
    split at h
    · rename_i ha
      subst a
      cases h
      rfl
    · split at h
      · rename_i allow
        cases e : pull pass wanted xs with
        | none => simp [e] at h
        | some rest =>
          rw [e] at h
          change some (a :: rest) = some tail at h
          cases h
          rw [List.filter_cons, ih e]
          rcases protect a wanted allow with ha | hb
          · simp [List.filter_cons, ha]
          · simp [List.filter_cons, hb]
      · contradiction

theorem check_filter (pin : ι → Bool)
    (protect : ∀ a b, pass a b = true → pin a = false ∨ pin b = false)
    {src dst : List ι} (h : check pass src dst = true) :
    src.filter pin = dst.filter pin := by
  induction dst generalizing src with
  | nil =>
    have e : src.length = 0 := check_length h
    rw [List.length_eq_zero_iff.mp e]
  | cons i ys ih =>
    rw [check] at h
    cases e : pull pass i src with
    | none => simp [e] at h
    | some tail =>
      rw [e] at h
      rw [pull_filter pin protect i e]
      simp only [List.filter_cons, ih (src := tail) h]

/-- Rejecting a schedule restores the *whole* input block. Partial
extraction and late failure cannot drop a suffix or duplicate a prefix. -/
def applyChecked (pass : ι → ι → Bool) (src dst : List ι) : List ι :=
  if check pass src dst then dst else src

theorem applyChecked_sound (comm : Commutes pass step) (src dst : List ι) :
    src.Perm (applyChecked pass src dst) ∧
    ∀ s, run step src s = run step (applyChecked pass src dst) s := by
  unfold applyChecked
  split
  · exact check_spec comm (by assumption)
  · exact ⟨.refl _, fun _ => rfl⟩

end Flurry.Neo.Schedule
